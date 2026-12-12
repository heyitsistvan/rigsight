// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Processor temperatures and power, read through the PawnIO driver ([`super::pawnio`]) with its signed modules.
//!
//! AMD Ryzen and newer (families 17h–1Ah) keep their temperatures in System Management Network registers; Intel
//! processors keep theirs in per-core and per-package thermal status MSRs, as a distance below TjMax. The register
//! layout comes from AMD's Processor Programming Reference and Intel's Software Developer's Manual, as used by
//! LibreHardwareMonitor (MPL-2.0); this is written from those register facts, without its code.
//!
//! Power comes from the processor's energy counters (AMD and Intel "RAPL"): each counts the energy used, in units the
//! processor states, and the power is how much it grew since the previous read.
//!
//! [`Reader::read`] is meant to be called once a second. It opens the device and loads the module once; until that
//! works it tries again at most every 10 s. It never reports a value it did not read.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateMutexW, GetActiveProcessorCount, GetCurrentThread, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, SetThreadAffinityMask,
    WaitForSingleObject,
};
use windows::core::w;

use super::pawnio::{self, Device};

/// AMDFamily17.bin and IntelMSR.bin from PawnIO.Modules 0.2.12, signed by their author (see assets/pawnio/README.md).
static AMD_MODULE: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");
static INTEL_MODULE: &[u8] = include_bytes!("../../assets/pawnio/IntelMSR.bin");

const RETRY: Duration = Duration::from_secs(10);
/// How long a temperature is kept when another monitoring program holds the PCI lock at the moment of a read.
const HOLD: Duration = Duration::from_secs(3);
/// Set by [`retry_soon`]: the next read tries the driver at once instead of waiting out [`RETRY`].
static RETRY_NOW: AtomicBool = AtomicBool::new(false);
/// What PawnIO answers when a module refuses the processor (STATUS_NOT_SUPPORTED as a Win32 code).
const ERROR_NOT_SUPPORTED: u32 = 50;

/// SMN address of THM_TCON_CUR_TMP, the control temperature (Tctl).
const AMD_TCTL: u32 = 0x0005_9800;
const IA32_THERM_STATUS: i64 = 0x19C;
const IA32_PACKAGE_THERM_STATUS: i64 = 0x1B1;
const MSR_TEMPERATURE_TARGET: i64 = 0x1A2;
/// Energy counters: the unit register, then each 32-bit counter (wrapping) with the name it is shown under.
const AMD_PWR_UNIT: i64 = 0xC001_0299;
const AMD_ENERGY: &[(&str, i64)] = &[("Package power", 0xC001_029B)];
const INTEL_RAPL_UNIT: i64 = 0x606;
const INTEL_ENERGY: &[(&str, i64)] = &[("Package power", 0x611), ("Cores power", 0x639), ("Graphics power", 0x641)];
/// Intel Atom models whose energy unit is counted differently (Linux's intel_rapl: Bay Trail, Merrifield, Cherry Trail,
/// Moorefield) and SoFIA; Rigsight reads no power there rather than a wrong one.
const INTEL_OTHER_ENERGY_UNIT: &[u32] = &[0x37, 0x4A, 0x4C, 0x5A, 0x5D];

/// Whether the processor temperature can be read, and if not, why.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SensorDriver {
    /// PawnIO is not installed.
    #[default]
    NotInstalled,
    /// PawnIO is installed, but opening it needs administrator rights.
    NeedsAdmin,
    /// PawnIO is installed but could not be opened, did not take the module, or stopped answering (Win32 error code).
    NotRunning(u32),
    /// The bundled modules cannot read this processor; a sentence saying why.
    Unsupported(String),
    /// Temperatures are being read.
    Reading,
}

/// One reading of the processor temperatures.
#[derive(Clone, Debug, Default)]
pub struct CpuSensors {
    pub driver: SensorDriver,
    /// The installed PawnIO version; None when it is not installed (it may still be loaded after being removed, until
    /// Windows restarts).
    pub version: Option<String>,
    /// The processor temperature to show, °C: Tdie on AMD, the package sensor on Intel (the hottest core on Intel
    /// processors without a package sensor).
    pub package: Option<f32>,
    /// Every sensor read this time, by name, °C.
    pub sensors: Vec<(String, f32)>,
    /// The processor's power, W: from the second read on, while its energy counter can be read.
    pub package_power: Option<f32>,
    /// Every power reading, by name ("Package power", and on Intel "Cores power", "Graphics power"), W.
    pub powers: Vec<(String, f32)>,
    /// Plain lines for a details view: the processor, the module, TjMax, the last problem.
    pub diag: Vec<String>,
}

/// Reads the processor temperatures. Create one and keep it: it holds the open device.
pub struct Reader {
    kind: Result<Kind, String>,
    cpu_line: String,
    device: Option<Device>,
    /// "Global\Access_PCI", the lock monitoring tools share around PCI configuration access (AMD only).
    pci: Option<PciMutex>,
    /// Intel only: TjMax, and whether it came from the processor or is the 100 °C fallback.
    tjmax: (f32, bool),
    /// Intel only: MSR_TEMPERATURE_TARGET as read when the module was loaded.
    tjmax_raw: Option<u64>,
    /// The raw register values of the last read, for the details view (`--dump`): what a wrong reading came from.
    raw: Vec<String>,
    /// Joules per count of the energy counters, and the unit register it came from; None when power is not read.
    energy_unit: Option<(f64, u64)>,
    counters: Vec<Counter>,
    /// AMD only: each sensor's last reading and when it was read, for a read that meets a busy PCI lock.
    held: Vec<(String, f32, Instant)>,
    driver: SensorDriver,
    version: Option<String>,
    last_try: Option<Instant>,
    problem: Option<String>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    /// Identifies the processor. Does not touch the driver: the first [`read`](Self::read) does that.
    pub fn new() -> Self {
        let cpu = detect();
        let kind = classify(cpu.as_ref());
        let cpu_line = match &cpu {
            Some(c) => format!("Processor: {} ({}, family {:X}h, model {:X}h)", c.brand, c.vendor, c.family, c.model),
            None => "Processor: not an x86-64 processor".to_owned(),
        };
        let driver = match &kind {
            Err(why) => SensorDriver::Unsupported(why.clone()),
            Ok(_) => SensorDriver::NotInstalled,
        };
        Reader {
            kind,
            cpu_line,
            device: None,
            pci: None,
            tjmax: (100.0, false),
            tjmax_raw: None,
            raw: Vec::new(),
            energy_unit: None,
            counters: Vec::new(),
            held: Vec::new(),
            driver,
            version: None,
            last_try: None,
            problem: None,
        }
    }

    /// Reads the temperatures now. Cheap enough to call every second.
    pub fn read(&mut self) -> CpuSensors {
        if RETRY_NOW.swap(false, Ordering::Relaxed) {
            self.last_try = None;
        }
        let unsupported = matches!(self.driver, SensorDriver::Unsupported(_));
        if self.device.is_none() && !unsupported && self.last_try.is_none_or(|t| t.elapsed() >= RETRY) {
            self.connect();
        }
        let mut out = CpuSensors { driver: self.driver.clone(), version: self.version.clone(), ..Default::default() };
        self.raw.clear();
        if self.device.is_some() {
            let read = match self.kind {
                Ok(Kind::Amd(layout)) => self.read_amd(layout, &mut out),
                Ok(Kind::Intel { package_sensor, .. }) => self.read_intel(package_sensor, &mut out),
                Err(_) => Ok(()),
            };
            if read.is_ok() {
                self.read_power(&mut out);
            }
            if let Err(code) = read {
                // The driver stopped answering: drop the handle and try again later.
                self.device = None;
                self.driver = SensorDriver::NotRunning(code);
                self.last_try = Some(Instant::now());
                self.problem = Some(format!("Reading stopped (error {code})."));
                self.held.clear();
                out.driver = self.driver.clone();
                out.package = None;
                out.sensors.clear();
                out.package_power = None;
                out.powers.clear();
            }
        }
        out.diag = self.diag();
        out
    }

    /// Opens the device and loads the module for this processor, setting `driver` to what happened.
    fn connect(&mut self) {
        self.last_try = Some(Instant::now());
        self.version = pawnio::installed_version();
        let Ok(kind) = self.kind else { return };
        let (module, name) = match kind {
            Kind::Amd(_) => (AMD_MODULE, "AMDFamily17"),
            Kind::Intel { .. } => (INTEL_MODULE, "IntelMSR"),
        };
        let device = match Device::open() {
            Ok(d) => d,
            Err(code) => {
                self.driver = match code {
                    5 => SensorDriver::NeedsAdmin,
                    2 | 3 if self.version.is_none() => SensorDriver::NotInstalled,
                    c => SensorDriver::NotRunning(c),
                };
                self.problem = Some(format!("Opening PawnIO failed (error {code})."));
                return;
            }
        };
        if let Err(code) = device.load(module) {
            self.driver = if code == ERROR_NOT_SUPPORTED {
                SensorDriver::Unsupported("The bundled sensor module does not support this processor.".to_owned())
            } else {
                SensorDriver::NotRunning(code)
            };
            self.problem = Some(format!("Loading the {name} module failed (error {code})."));
            return;
        }
        match kind {
            Kind::Amd(_) => {
                if self.pci.is_none() {
                    self.pci = PciMutex::open();
                }
            }
            Kind::Intel { .. } => {
                let raw = device.execute("ioctl_read_msr", &[MSR_TEMPERATURE_TARGET], 1).ok().and_then(|v| v.first().map(|&r| r as u64));
                self.tjmax_raw = raw;
                self.tjmax = match raw {
                    Some(r) if (r >> 16) & 0xFF != 0 => (tjmax(r), true),
                    _ => (100.0, false),
                };
            }
        }
        self.setup_energy(&device, kind);
        self.device = Some(device);
        self.driver = SensorDriver::Reading;
        self.problem = None;
    }

    /// Reads the energy unit and lists the counters to follow. A processor without them (an Intel older than Sandy
    /// Bridge) refuses the read; PawnIO turns that into an error code, and power is simply not shown.
    fn setup_energy(&mut self, device: &Device, kind: Kind) {
        self.energy_unit = None;
        self.counters.clear();
        let (unit_msr, list) = match kind {
            Kind::Amd(_) => (AMD_PWR_UNIT, AMD_ENERGY),
            Kind::Intel { power: true, .. } => (INTEL_RAPL_UNIT, INTEL_ENERGY),
            Kind::Intel { power: false, .. } => return,
        };
        match device.execute("ioctl_read_msr", &[unit_msr], 1) {
            Ok(v) => {
                let raw = v.first().map(|&r| r as u64).unwrap_or(0);
                self.energy_unit = energy_unit(raw).map(|u| (u, raw));
                if self.energy_unit.is_some() {
                    self.counters = list.iter().map(|&(name, msr)| Counter { name, msr, last: None }).collect();
                }
            }
            Err(code) => self.problem = Some(format!("No energy counters (error {code}); power is not shown.")),
        }
    }

    /// Power from each energy counter's growth since the previous read. A counter that cannot be read is dropped.
    fn read_power(&mut self, out: &mut CpuSensors) {
        let (Some(dev), Some((unit, _))) = (self.device.as_ref(), self.energy_unit) else { return };
        let now = Instant::now();
        let mut failed = Vec::new();
        for c in &mut self.counters {
            match dev.execute("ioctl_read_msr", &[c.msr], 1) {
                Ok(v) => {
                    let Some(&r) = v.first() else { continue };
                    let count = r as u32;
                    self.raw.push(format!("0x{:X} 0x{count:08X}", c.msr));
                    if let Some((prev, at)) = c.last {
                        if let Some(w) = watts(prev, count, unit, now.duration_since(at).as_secs_f64()) {
                            out.powers.push((c.name.to_owned(), w));
                        }
                    }
                    c.last = Some((count, now));
                }
                Err(code) => failed.push((c.msr, code)),
            }
        }
        for (msr, code) in failed {
            self.counters.retain(|c| c.msr != msr);
            self.problem = Some(format!("Energy counter 0x{msr:X} could not be read (error {code})."));
        }
        // on a processor without integrated graphics (or with it idle and off) that counter stays at 0
        out.powers.retain(|(name, w)| !(name == "Graphics power" && *w == 0.0));
        out.package_power = out.powers.iter().find(|(n, _)| n == "Package power").map(|p| p.1);
    }

    /// Tctl (and Tdie where AMD documents an offset) and each CCD. Err only when Tctl itself cannot be read.
    fn read_amd(&mut self, layout: AmdLayout, out: &mut CpuSensors) -> Result<(), u32> {
        let Some(dev) = self.device.as_ref() else { return Ok(()) };
        let pci = self.pci.as_ref();
        let tctl_raw = smn(dev, pci, AMD_TCTL)?;
        self.raw.push(match tctl_raw {
            Some(r) => format!("Tctl 0x{r:08X}"),
            None => "Tctl (PCI lock busy)".to_owned(),
        });
        match tctl_raw {
            Some(raw) => match amd_tctl(raw) {
                Some(tctl) if layout.offset < 0.0 => {
                    // Tdie first: the pages take the first package / Tctl / Tdie row as the processor temperature
                    let tdie = tctl + layout.offset;
                    out.sensors.push(("Core (Tdie)".to_owned(), tdie));
                    out.sensors.push(("Core (Tctl)".to_owned(), tctl));
                    out.package = Some(tdie);
                }
                Some(tctl) => {
                    out.sensors.push(("Core (Tctl/Tdie)".to_owned(), tctl));
                    out.package = Some(tctl);
                }
                None => self.problem = Some(format!("The Tctl register gave an unusable value (0x{raw:08X}).")),
            },
            None => {} // another tool held the PCI lock for 10 ms: no value this time
        }
        let mut busy = tctl_raw.is_none();
        for i in 0..layout.ccd_count {
            match smn(dev, pci, layout.ccd_base + i * 4) {
                Ok(Some(raw)) => {
                    self.raw.push(format!("CCD{} 0x{raw:08X}", i + 1));
                    if let Some(t) = amd_ccd(raw, layout.family_1a) {
                        out.sensors.push((format!("CCD {}", i + 1), t));
                    }
                }
                Ok(None) => busy = true,
                Err(code) => {
                    self.problem = Some(format!("Reading CCD {} failed (error {code}).", i + 1));
                    break;
                }
            }
        }
        // Another monitoring program polling at the same moment would otherwise blank the temperature for a second.
        hold(&mut self.held, &mut out.sensors, busy, Instant::now());
        if busy && out.package.is_none() {
            out.package = out.sensors.iter().find(|(n, _)| n == "Core (Tdie)" || n == "Core (Tctl/Tdie)").map(|s| s.1);
        }
        Ok(())
    }

    /// The hottest core of processor group 0 and the package. Err only when no read at all succeeded.
    fn read_intel(&mut self, package_sensor: bool, out: &mut CpuSensors) -> Result<(), u32> {
        let Some(dev) = self.device.as_ref() else { return Ok(()) };
        let tjmax = self.tjmax.0;
        let mut any_ok = false;
        let mut first_err = None;

        // IA32_THERM_STATUS belongs to the core that reads it, so the thread visits each logical processor in turn.
        let thread = unsafe { GetCurrentThread() };
        let count = unsafe { GetActiveProcessorCount(0) }.min(usize::BITS);
        let mut original = 0usize;
        let mut core_max: Option<f32> = None;
        for cpu in 0..count {
            let previous = unsafe { SetThreadAffinityMask(thread, 1usize << cpu) };
            if previous == 0 {
                continue; // not allowed for this process
            }
            if original == 0 {
                original = previous;
            }
            match dev.execute("ioctl_read_msr", &[IA32_THERM_STATUS], 1) {
                Ok(v) => {
                    any_ok = true;
                    if let Some(&r) = v.first() {
                        self.raw.push(format!("0x19C cpu{cpu} 0x{:X}", r as u64));
                    }
                    if let Some(t) = v.first().and_then(|&s| intel_temp(s as u64, tjmax, true)) {
                        core_max = Some(core_max.map_or(t, |m| m.max(t)));
                    }
                }
                Err(code) => {
                    first_err.get_or_insert(code);
                }
            }
        }
        if original != 0 {
            unsafe { SetThreadAffinityMask(thread, original) };
        }

        let mut package = None;
        if package_sensor {
            match dev.execute("ioctl_read_msr", &[IA32_PACKAGE_THERM_STATUS], 1) {
                Ok(v) => {
                    any_ok = true;
                    if let Some(&r) = v.first() {
                        self.raw.push(format!("0x1B1 0x{:X}", r as u64));
                    }
                    package = v.first().and_then(|&s| intel_temp(s as u64, tjmax, false));
                }
                Err(code) => {
                    first_err.get_or_insert(code);
                }
            }
        }

        if let Some(code) = first_err {
            if !any_ok {
                return Err(code);
            }
            self.problem = Some(format!("Some temperature reads failed (error {code})."));
        }
        if let Some(p) = package {
            out.sensors.push(("Package".to_owned(), p));
        }
        if let Some(m) = core_max {
            out.sensors.push(("Core max".to_owned(), m));
        }
        out.package = package.or(core_max);
        Ok(())
    }

    fn diag(&self) -> Vec<String> {
        let mut d = vec![self.cpu_line.clone()];
        match &self.kind {
            Ok(Kind::Amd(l)) => {
                d.push(format!("Sensor module: AMDFamily17 ({} CCD registers from 0x{:08X})", l.ccd_count, l.ccd_base));
                if l.offset < 0.0 {
                    d.push(format!("Tdie = Tctl {} °C for this model", l.offset));
                }
                if self.device.is_some() && self.pci.is_none() {
                    d.push("The shared PCI lock could not be opened; reading without it.".to_owned());
                }
            }
            Ok(Kind::Intel { .. }) => {
                d.push("Sensor module: IntelMSR".to_owned());
                if self.device.is_some() {
                    let (t, read) = self.tjmax;
                    d.push(format!("TjMax: {t} °C ({})", if read { "from the processor" } else { "not reported, 100 °C assumed" }));
                    if let Some(r) = self.tjmax_raw {
                        d.push(format!("Raw 0x1A2: 0x{r:X}"));
                    }
                }
            }
            Err(_) => {}
        }
        if let Some((unit, raw)) = self.energy_unit {
            d.push(format!("Energy unit: {:.3} µJ (unit register 0x{raw:X})", unit * 1e6));
        }
        if !self.raw.is_empty() {
            d.push(format!("Raw: {}", self.raw.join(", ")));
        }
        if let Some(p) = &self.problem {
            d.push(p.clone());
        }
        d
    }
}

/// Makes the next [`Reader::read`], on whichever thread holds the reader, try the driver again at once: for right
/// after PawnIO was installed.
pub fn retry_soon() {
    RETRY_NOW.store(true, Ordering::Relaxed);
}

// ───────────────────────────── the PCI lock ─────────────────────────────

/// The named mutex other monitoring tools also hold while they use the PCI configuration ports, so SMN reads from
/// two programs do not interleave.
struct PciMutex(HANDLE);

// SAFETY: the handle can be used from any thread; each lock is taken and released within one read on one thread.
unsafe impl Send for PciMutex {}

impl PciMutex {
    fn open() -> Option<PciMutex> {
        let name = w!("Global\\Access_PCI");
        unsafe { CreateMutexW(None, false, name).or_else(|_| OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name)) }.ok().map(PciMutex)
    }

    /// Waits up to 10 ms for the lock; None if another program kept it.
    fn lock(&self) -> Option<PciGuard<'_>> {
        let r = unsafe { WaitForSingleObject(self.0, 10) };
        (r == WAIT_OBJECT_0 || r == WAIT_ABANDONED).then_some(PciGuard(self))
    }
}

impl Drop for PciMutex {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct PciGuard<'a>(&'a PciMutex);

impl Drop for PciGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0.0);
        }
    }
}

/// Records this read's values in `held`. When the read met a busy PCI lock, `read` becomes every held value at most
/// [`HOLD`] old (this read's where it has one), in the order the sensors were first read.
fn hold(held: &mut Vec<(String, f32, Instant)>, read: &mut Vec<(String, f32)>, busy: bool, now: Instant) {
    for (name, v) in read.iter() {
        match held.iter_mut().find(|h| h.0 == *name) {
            Some(h) => (h.1, h.2) = (*v, now),
            None => held.push((name.clone(), *v, now)),
        }
    }
    if busy {
        *read = held.iter().filter(|h| now.duration_since(h.2) <= HOLD).map(|h| (h.0.clone(), h.1)).collect();
    }
}

/// One SMN read holding the PCI lock. Ok(None) when the lock was busy or nothing came back.
fn smn(dev: &Device, pci: Option<&PciMutex>, addr: u32) -> Result<Option<u32>, u32> {
    let _guard = match pci {
        Some(m) => match m.lock() {
            Some(g) => Some(g),
            None => return Ok(None),
        },
        None => None,
    };
    let v = dev.execute("ioctl_read_smn", &[i64::from(addr)], 1)?;
    Ok(v.first().map(|&x| x as u32))
}

// ───────────────────────────── the processor ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
struct Cpu {
    vendor: String,
    family: u32,
    model: u32,
    brand: String,
    /// CPUID 06h EAX bit 0: digital thermal sensor (Intel per-core temperatures).
    dts: bool,
    /// CPUID 06h EAX bit 6: package thermal management (Intel package temperature).
    ptm: bool,
}

#[cfg(target_arch = "x86_64")]
fn detect() -> Option<Cpu> {
    use core::arch::x86_64::__cpuid;
    let l0 = __cpuid(0);
    let vendor_bytes: Vec<u8> = [l0.ebx, l0.edx, l0.ecx].iter().flat_map(|r| r.to_le_bytes()).collect();
    let vendor = String::from_utf8_lossy(&vendor_bytes).into_owned();
    let (family, model) = if l0.eax >= 1 { signature(__cpuid(1).eax) } else { (0, 0) };
    let thermal = if l0.eax >= 6 { __cpuid(6).eax } else { 0 };
    let brand = if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
        let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004u32)
            .flat_map(|leaf| {
                let r = __cpuid(leaf);
                [r.eax, r.ebx, r.ecx, r.edx]
            })
            .flat_map(|r| r.to_le_bytes())
            .collect();
        brand_string(&bytes)
    } else {
        String::new()
    };
    Some(Cpu { vendor, family, model, brand, dts: thermal & 1 != 0, ptm: thermal & (1 << 6) != 0 })
}

/// CPUID is x86 only; other processors are reported as unsupported.
#[cfg(not(target_arch = "x86_64"))]
fn detect() -> Option<Cpu> {
    None
}

/// Family and model from CPUID 01h EAX, with the extended fields added where the vendors define them.
fn signature(eax: u32) -> (u32, u32) {
    let base_family = (eax >> 8) & 0xF;
    let base_model = (eax >> 4) & 0xF;
    let family = if base_family == 0xF { base_family + ((eax >> 20) & 0xFF) } else { base_family };
    let model = if base_family == 0x6 || base_family == 0xF { base_model | (((eax >> 16) & 0xF) << 4) } else { base_model };
    (family, model)
}

/// The 48-byte brand string, cut at its NUL with runs of spaces collapsed.
fn brand_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where the CCD temperatures are and how Tdie relates to Tctl, for one AMD processor.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AmdLayout {
    ccd_base: u32,
    ccd_count: u32,
    family_1a: bool,
    offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Amd(AmdLayout),
    /// `power`: whether the energy counters use the usual unit (see [`INTEL_OTHER_ENERGY_UNIT`]).
    Intel { package_sensor: bool, power: bool },
}

/// One energy counter and its last reading.
struct Counter {
    name: &'static str,
    msr: i64,
    last: Option<(u32, Instant)>,
}

fn classify(cpu: Option<&Cpu>) -> Result<Kind, String> {
    let Some(cpu) = cpu else { return Err("Processor temperatures can only be read on x86-64 processors.".to_owned()) };
    match cpu.vendor.as_str() {
        "AuthenticAMD" if (0x17..=0x1A).contains(&cpu.family) => {
            let (ccd_base, ccd_count, family_1a) = amd_ccd_layout(cpu.family, cpu.model);
            Ok(Kind::Amd(AmdLayout { ccd_base, ccd_count, family_1a, offset: amd_offset(&cpu.brand) }))
        }
        "AuthenticAMD" => Err(format!("The bundled sensor module reads AMD Ryzen and newer processors; this one is family {:X}h.", cpu.family)),
        "GenuineIntel" if cpu.dts => {
            let power = !(cpu.family == 6 && INTEL_OTHER_ENERGY_UNIT.contains(&cpu.model));
            Ok(Kind::Intel { package_sensor: cpu.ptm, power })
        }
        "GenuineIntel" => Err("This Intel processor has no digital thermal sensor.".to_owned()),
        other => Err(format!("The bundled sensor modules read AMD and Intel processors; this one reports \"{other}\".")),
    }
}

// ───────────────────────────── decoding ─────────────────────────────

/// Tctl from THM_TCON_CUR_TMP: bits 31:21 in 1/8 °C, 49 °C lower when the range-select bit (19) is set or both
/// TJ-select bits (17:16) are. None for a register that reads all zeros or all ones, or a value outside 0–150 °C.
fn amd_tctl(raw: u32) -> Option<f32> {
    if raw == 0 || raw == u32::MAX {
        return None;
    }
    let mut t = (raw >> 21) as f32 * 0.125;
    if raw & 0x8_0000 != 0 || raw & 0x3_0000 == 0x3_0000 {
        t -= 49.0;
    }
    (t > 0.0 && t < 150.0).then_some(t)
}

/// Tdie − Tctl for the first Ryzen and Threadripper models, which report Tctl above the die temperature.
fn amd_offset(brand: &str) -> f32 {
    if ["1600X", "1700X", "1800X"].iter().any(|m| brand.contains(m)) {
        -20.0
    } else if brand.contains("Threadripper 19") || brand.contains("Threadripper 29") {
        -27.0
    } else if brand.contains("2700X") {
        -10.0
    } else {
        0.0
    }
}

/// First CCD temperature register, how many there are, and whether they use the family 1Ah valid bit.
fn amd_ccd_layout(family: u32, model: u32) -> (u32, u32, bool) {
    match (family, model) {
        (0x1A, m) if m <= 0x2F => (0x0005_99F0, 16, true),
        (_, 0x61 | 0x44) => (0x0005_9B08, 8, false),
        _ => (0x0005_9954, 8, false), // models 31h, 71h, 21h and the rest
    }
}

/// One CCD temperature register: bits 11:0 in 1/8 °C from −305 °C (bit 11 is the valid bit on family 1Ah). None for
/// an absent CCD or a value outside 0–125 °C.
fn amd_ccd(raw: u32, family_1a: bool) -> Option<f32> {
    let v = raw & 0xFFF;
    let present = if family_1a { raw & 0x800 != 0 } else { v > 0 };
    if !present {
        return None;
    }
    let t = (v as f32 * 125.0 - 305_000.0) / 1000.0;
    (t > 0.0 && t < 125.0).then_some(t)
}

/// A thermal status MSR: bits 22:16 are how far below TjMax the sensor is. Per-core readings also carry a valid bit
/// (31). None for an invalid reading or a result at or below 0 °C.
fn intel_temp(status: u64, tjmax: f32, need_valid_bit: bool) -> Option<f32> {
    if need_valid_bit && status & (1 << 31) == 0 {
        return None;
    }
    let t = tjmax - ((status >> 16) & 0x7F) as f32;
    (t > 0.0).then_some(t)
}

/// Joules per count from the power-unit register: bits 12:8 give the energy unit as 1/2^n J (the same layout on AMD
/// and Intel). None for a unit outside what processors use (n of 0 would be 1 J per count).
fn energy_unit(raw: u64) -> Option<f64> {
    let n = (raw >> 8) & 0x1F;
    (n > 0).then(|| 1.0 / f64::from(1u32 << n))
}

/// Watts from two readings of a 32-bit energy counter `secs` apart. The counter wraps, so the difference is taken
/// modulo 2^32. None for an interval too short to measure, or a result no processor reaches.
fn watts(prev: u32, now: u32, unit: f64, secs: f64) -> Option<f32> {
    if secs < 0.05 {
        return None;
    }
    let w = f64::from(now.wrapping_sub(prev)) * unit / secs;
    (w < 1000.0).then_some(w as f32)
}

/// TjMax from MSR_TEMPERATURE_TARGET bits 23:16; 100 °C when the processor reports 0.
fn tjmax(raw: u64) -> f32 {
    match (raw >> 16) & 0xFF {
        0 => 100.0,
        t => t as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(vendor: &str, family: u32, model: u32, brand: &str, dts: bool, ptm: bool) -> Cpu {
        Cpu { vendor: vendor.to_owned(), family, model, brand: brand.to_owned(), dts, ptm }
    }

    #[test]
    fn busy_lock_keeps_recent_readings() {
        let row = |n: &str, v: f32| (n.to_owned(), v);
        let t0 = Instant::now();
        let mut held = Vec::new();
        let mut read = vec![row("Core (Tdie)", 50.0), row("Core (Tctl)", 60.0), row("CCD 1", 55.0)];
        hold(&mut held, &mut read, false, t0);
        assert_eq!(read.len(), 3);
        // Tctl met a busy lock, CCD 1 was read: the held Tdie and Tctl come back, in their order, with the new CCD 1
        let mut read = vec![row("CCD 1", 57.0)];
        hold(&mut held, &mut read, true, t0 + Duration::from_secs(1));
        assert_eq!(read, vec![row("Core (Tdie)", 50.0), row("Core (Tctl)", 60.0), row("CCD 1", 57.0)]);
        // a reading older than HOLD is not shown again
        let mut read = vec![row("CCD 1", 58.0)];
        hold(&mut held, &mut read, true, t0 + Duration::from_secs(5));
        assert_eq!(read, vec![row("CCD 1", 58.0)]);
        // without a busy lock, only what was read is shown
        let mut read = vec![row("CCD 1", 59.0)];
        hold(&mut held, &mut read, false, t0 + Duration::from_secs(6));
        assert_eq!(read, vec![row("CCD 1", 59.0)]);
    }

    #[test]
    fn tctl() {
        assert_eq!(amd_tctl(400 << 21), Some(50.0));
        assert_eq!(amd_tctl((400 << 21) | 0x14_FFFF), Some(50.0)); // other low bits ignored
        assert_eq!(amd_tctl((800 << 21) | 0x8_0000), Some(51.0)); // range select
        assert_eq!(amd_tctl((800 << 21) | 0x3_0000), Some(51.0)); // both TJ-select bits
        assert_eq!(amd_tctl((800 << 21) | 0x1_0000), Some(100.0)); // one TJ-select bit only
        assert_eq!(amd_tctl(1440 << 21), None); // 180 °C: out of range
        assert_eq!(amd_tctl(0), None);
        assert_eq!(amd_tctl(u32::MAX), None);
        assert_eq!(amd_tctl(0x8_0000), None); // range select with a zero reading: −49 °C
    }

    #[test]
    fn offsets() {
        assert_eq!(amd_offset("AMD Ryzen 7 1800X Eight-Core Processor"), -20.0);
        assert_eq!(amd_offset("AMD Ryzen 5 1600X Six-Core Processor"), -20.0);
        assert_eq!(amd_offset("AMD Ryzen Threadripper 1950X 16-Core Processor"), -27.0);
        assert_eq!(amd_offset("AMD Ryzen Threadripper 2990WX 32-Core Processor"), -27.0);
        assert_eq!(amd_offset("AMD Ryzen 7 2700X Eight-Core Processor"), -10.0);
        assert_eq!(amd_offset("AMD Ryzen 7 5800X 8-Core Processor"), 0.0);
        assert_eq!(amd_offset("AMD Ryzen 5 1600 Six-Core Processor"), 0.0);
        assert_eq!(amd_offset("AMD Ryzen Threadripper 3970X 32-Core Processor"), 0.0);
    }

    #[test]
    fn ccds() {
        // 60 °C: (0xB68 × 125 − 305000) / 1000
        assert_eq!(amd_ccd(0xB68, false), Some(60.0));
        assert_eq!(amd_ccd(0xFFFF_FB68, false), Some(60.0)); // bits above 11 ignored
        assert_eq!(amd_ccd(0, false), None); // no CCD
        assert_eq!(amd_ccd(0x368, false), None); // −196 °C
        assert_eq!(amd_ccd(0xFFF, false), None); // 206.875 °C
        assert_eq!(amd_ccd(0x800 | 1000, false), Some(76.0)); // 0xBE8: 3048 × 0.125 − 305
        assert_eq!(amd_ccd(0xB68, true), Some(60.0));
        assert_eq!(amd_ccd(0x368, true), None); // valid bit clear
        assert_eq!(amd_ccd(0x800, true), None); // valid, but −49 °C
    }

    #[test]
    fn ccd_layouts() {
        assert_eq!(amd_ccd_layout(0x17, 0x71), (0x0005_9954, 8, false));
        assert_eq!(amd_ccd_layout(0x17, 0x31), (0x0005_9954, 8, false));
        assert_eq!(amd_ccd_layout(0x19, 0x21), (0x0005_9954, 8, false));
        assert_eq!(amd_ccd_layout(0x17, 0x01), (0x0005_9954, 8, false));
        assert_eq!(amd_ccd_layout(0x19, 0x61), (0x0005_9B08, 8, false));
        assert_eq!(amd_ccd_layout(0x19, 0x44), (0x0005_9B08, 8, false));
        assert_eq!(amd_ccd_layout(0x1A, 0x44), (0x0005_9B08, 8, false));
        assert_eq!(amd_ccd_layout(0x1A, 0x02), (0x0005_99F0, 16, true));
        assert_eq!(amd_ccd_layout(0x1A, 0x2F), (0x0005_99F0, 16, true));
    }

    #[test]
    fn intel_readings() {
        // readout 64 below TjMax 100, valid bit set
        assert_eq!(intel_temp(0x8840_0000, 100.0, true), Some(36.0));
        assert_eq!(intel_temp(0x0040_0000, 100.0, true), None); // valid bit clear
        assert_eq!(intel_temp(0x0040_0000, 100.0, false), Some(36.0)); // the package MSR has no valid bit
        assert_eq!(intel_temp(0xFFFF_FFFF_8000_0000, 105.0, true), Some(105.0)); // readout 0: at TjMax; high half ignored
        assert_eq!(intel_temp(0x807F_0000, 100.0, true), None); // 127 below 100: −27 °C
    }

    #[test]
    fn energy() {
        // bits 12:8 = 16 (AMD Zen, Intel Sandy Bridge): 15.259 µJ per count
        assert_eq!(energy_unit(0x000A_1003), Some(1.0 / 65536.0));
        // bits 12:8 = 14 (most later Intel): 61.035 µJ per count
        assert_eq!(energy_unit(0x000A_0E03), Some(1.0 / 16384.0));
        assert_eq!(energy_unit(0x0000_0003), None);
        // 15 W for one second at 1/16384 J per count
        let unit = 1.0 / 16384.0;
        assert_eq!(watts(1_000_000, 1_000_000 + 15 * 16384, unit, 1.0), Some(15.0));
        // the counter wrapped between the reads
        assert_eq!(watts(u32::MAX - 16383, 16384, unit, 1.0), Some(2.0));
        assert_eq!(watts(5, 5, unit, 1.0), Some(0.0));
        assert_eq!(watts(0, 16384, unit, 0.01), None); // too short to measure
        assert_eq!(watts(0, 2_000_000_000, unit, 1.0), None); // 122 kW: not a reading
    }

    #[test]
    fn tjmax_values() {
        assert_eq!(tjmax(0x0064_0000), 100.0);
        assert_eq!(tjmax(0x0069_0000), 105.0);
        assert_eq!(tjmax(0x1F5F_0000), 95.0); // bits outside 23:16 ignored
        assert_eq!(tjmax(0), 100.0);
    }

    #[test]
    fn signatures() {
        assert_eq!(signature(0x00A2_0F10), (0x19, 0x21)); // Ryzen 7 5800X
        assert_eq!(signature(0x0080_0F11), (0x17, 0x01)); // Ryzen 7 1800X
        assert_eq!(signature(0x00B4_0F40), (0x1A, 0x44)); // Ryzen 9000
        assert_eq!(signature(0x0009_06EA), (0x06, 0x9E)); // Core i7-8700
        assert_eq!(signature(0x0000_0F29), (0x0F, 0x02)); // Pentium 4: family F, no extension
        assert_eq!(signature(0x0000_0695), (0x06, 0x09)); // Pentium M
    }

    #[test]
    fn brand_strings() {
        assert_eq!(brand_string(b"  Intel(R) Core(TM) i7-8700 CPU @ 3.20GHz\0\0\0\0\0\0\0"), "Intel(R) Core(TM) i7-8700 CPU @ 3.20GHz");
        assert_eq!(brand_string(b"AMD Ryzen 7 5800X 8-Core Processor             \0"), "AMD Ryzen 7 5800X 8-Core Processor");
        assert_eq!(brand_string(&[0; 48]), "");
    }

    #[test]
    fn classification() {
        let amd = classify(Some(&cpu("AuthenticAMD", 0x17, 0x01, "AMD Ryzen 7 1800X Eight-Core Processor", true, false)));
        assert_eq!(amd, Ok(Kind::Amd(AmdLayout { ccd_base: 0x0005_9954, ccd_count: 8, family_1a: false, offset: -20.0 })));
        let zen5 = classify(Some(&cpu("AuthenticAMD", 0x1A, 0x24, "AMD Ryzen AI 9 HX 370", false, false)));
        assert_eq!(zen5, Ok(Kind::Amd(AmdLayout { ccd_base: 0x0005_99F0, ccd_count: 16, family_1a: true, offset: 0.0 })));
        assert!(classify(Some(&cpu("AuthenticAMD", 0x15, 0x30, "AMD A10-7850K", false, false))).unwrap_err().contains("family 15h"));
        assert_eq!(classify(Some(&cpu("GenuineIntel", 6, 0x9E, "", true, true))), Ok(Kind::Intel { package_sensor: true, power: true }));
        assert_eq!(classify(Some(&cpu("GenuineIntel", 6, 0x1A, "", true, false))), Ok(Kind::Intel { package_sensor: false, power: true }));
        // Bay Trail counts energy in other units: no power
        assert_eq!(classify(Some(&cpu("GenuineIntel", 6, 0x37, "", true, true))), Ok(Kind::Intel { package_sensor: true, power: false }));
        assert!(classify(Some(&cpu("GenuineIntel", 0xF, 0x02, "", false, false))).is_err());
        assert!(classify(Some(&cpu("HygonGenuine", 0x18, 0x00, "", true, false))).unwrap_err().contains("HygonGenuine"));
        assert!(classify(None).is_err());
    }

    #[test]
    fn modules_are_the_pinned_release() {
        use sha2::{Digest, Sha256};
        let hex = |b: &[u8]| Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(AMD_MODULE), "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91");
        assert_eq!(hex(INTEL_MODULE), "30a5a302283de1e080dfee99e686eca91d7e53e911095cb91a320fb961f1ce12");
    }

    #[test]
    fn this_processor_is_recognised() {
        let c = detect().expect("x86-64");
        assert!(!c.vendor.is_empty() && c.family > 0);
        println!("{c:?} -> {:?}", classify(Some(&c)));
    }

    #[test]
    fn reader_on_this_pc_does_not_panic() {
        let mut r = Reader::new();
        let t = r.read();
        println!("{t:?}");
        assert!(!t.diag.is_empty());
        if t.driver != SensorDriver::Reading {
            assert!(t.package.is_none() && t.sensors.is_empty());
        }
        // No device and no install: not installed. (A removed PawnIO stays loaded until Windows restarts, and then
        // answers as an installed one does.)
        let no_device = t.diag.iter().any(|d| d.contains("Opening PawnIO failed (error 2)") || d.contains("Opening PawnIO failed (error 3)"));
        if t.version.is_none() && no_device {
            assert_eq!(t.driver, SensorDriver::NotInstalled);
        }
        // Within 10 s a second read does not try the driver again.
        let tried = r.last_try;
        let again = r.read();
        assert_eq!(again.driver, t.driver);
        if t.driver != SensorDriver::Reading {
            assert_eq!(r.last_try, tried);
        }
        retry_soon();
        let _ = r.read();
        assert!(!RETRY_NOW.load(Ordering::Relaxed));
    }
}
