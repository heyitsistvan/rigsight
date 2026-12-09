// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Processor temperatures, read through the PawnIO driver ([`super::pawnio`]) with its signed modules.
//!
//! AMD Ryzen and newer (families 17h–1Ah) keep their temperatures in System Management Network registers; Intel
//! processors keep theirs in per-core and per-package thermal status MSRs, as a distance below TjMax. The register
//! layout comes from AMD's Processor Programming Reference and Intel's Software Developer's Manual, as used by
//! LibreHardwareMonitor (MPL-2.0); this is written from those register facts, without its code.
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
/// Set by [`retry_soon`]: the next read tries the driver at once instead of waiting out [`RETRY`].
static RETRY_NOW: AtomicBool = AtomicBool::new(false);
/// What PawnIO answers when a module refuses the processor (STATUS_NOT_SUPPORTED as a Win32 code).
const ERROR_NOT_SUPPORTED: u32 = 50;

/// SMN address of THM_TCON_CUR_TMP, the control temperature (Tctl).
const AMD_TCTL: u32 = 0x0005_9800;
const IA32_THERM_STATUS: i64 = 0x19C;
const IA32_PACKAGE_THERM_STATUS: i64 = 0x1B1;
const MSR_TEMPERATURE_TARGET: i64 = 0x1A2;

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
pub struct CpuTemps {
    pub driver: SensorDriver,
    /// The installed PawnIO version: None when it is not installed, "" when it is installed without a version entry.
    pub version: Option<String>,
    /// The processor temperature to show, °C: Tdie on AMD, the package sensor on Intel (the hottest core on Intel
    /// processors without a package sensor).
    pub package: Option<f32>,
    /// Every sensor read this time, by name, °C.
    pub sensors: Vec<(String, f32)>,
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
            driver,
            version: None,
            last_try: None,
            problem: None,
        }
    }

    /// Reads the temperatures now. Cheap enough to call every second.
    pub fn read(&mut self) -> CpuTemps {
        if RETRY_NOW.swap(false, Ordering::Relaxed) {
            self.last_try = None;
        }
        let unsupported = matches!(self.driver, SensorDriver::Unsupported(_));
        if self.device.is_none() && !unsupported && self.last_try.is_none_or(|t| t.elapsed() >= RETRY) {
            self.connect();
        }
        let mut out = CpuTemps { driver: self.driver.clone(), version: self.version.clone(), ..Default::default() };
        self.raw.clear();
        if self.device.is_some() {
            let read = match self.kind {
                Ok(Kind::Amd(layout)) => self.read_amd(layout, &mut out),
                Ok(Kind::Intel { package_sensor }) => self.read_intel(package_sensor, &mut out),
                Err(_) => Ok(()),
            };
            if let Err(code) = read {
                // The driver stopped answering: drop the handle and try again later.
                self.device = None;
                self.driver = SensorDriver::NotRunning(code);
                self.last_try = Some(Instant::now());
                self.problem = Some(format!("Reading stopped (error {code})."));
                out.driver = self.driver.clone();
                out.package = None;
                out.sensors.clear();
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
        self.device = Some(device);
        self.driver = SensorDriver::Reading;
        self.problem = None;
    }

    /// Tctl (and Tdie where AMD documents an offset) and each CCD. Err only when Tctl itself cannot be read.
    fn read_amd(&mut self, layout: AmdLayout, out: &mut CpuTemps) -> Result<(), u32> {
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
        for i in 0..layout.ccd_count {
            match smn(dev, pci, layout.ccd_base + i * 4) {
                Ok(Some(raw)) => {
                    self.raw.push(format!("CCD{} 0x{raw:08X}", i + 1));
                    if let Some(t) = amd_ccd(raw, layout.family_1a) {
                        out.sensors.push((format!("CCD {}", i + 1), t));
                    }
                }
                Ok(None) => {}
                Err(code) => {
                    self.problem = Some(format!("Reading CCD {} failed (error {code}).", i + 1));
                    break;
                }
            }
        }
        Ok(())
    }

    /// The hottest core of processor group 0 and the package. Err only when no read at all succeeded.
    fn read_intel(&mut self, package_sensor: bool, out: &mut CpuTemps) -> Result<(), u32> {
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
    Intel { package_sensor: bool },
}

fn classify(cpu: Option<&Cpu>) -> Result<Kind, String> {
    let Some(cpu) = cpu else { return Err("Processor temperatures can only be read on x86-64 processors.".to_owned()) };
    match cpu.vendor.as_str() {
        "AuthenticAMD" if (0x17..=0x1A).contains(&cpu.family) => {
            let (ccd_base, ccd_count, family_1a) = amd_ccd_layout(cpu.family, cpu.model);
            Ok(Kind::Amd(AmdLayout { ccd_base, ccd_count, family_1a, offset: amd_offset(&cpu.brand) }))
        }
        "AuthenticAMD" => Err(format!("The bundled sensor module reads AMD Ryzen and newer processors; this one is family {:X}h.", cpu.family)),
        "GenuineIntel" if cpu.dts => Ok(Kind::Intel { package_sensor: cpu.ptm }),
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
        assert_eq!(classify(Some(&cpu("GenuineIntel", 6, 0x9E, "", true, true))), Ok(Kind::Intel { package_sensor: true }));
        assert_eq!(classify(Some(&cpu("GenuineIntel", 6, 0x1A, "", true, false))), Ok(Kind::Intel { package_sensor: false }));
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
        if t.version.is_none() {
            assert!(matches!(t.driver, SensorDriver::NotInstalled | SensorDriver::Unsupported(_)), "{:?}", t.driver);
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
