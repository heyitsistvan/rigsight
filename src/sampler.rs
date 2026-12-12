// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The live sampler: one background thread that reads loads, clocks, temperatures, traffic and top processes every second
//! and keeps short histories for the charts. The UI only reads the shared snapshot.
//!
//! Temperature sources, best first: LibreHardwareMonitor / OpenHardwareMonitor WMI (when that app is running),
//! the PawnIO sensor driver (processor temperature, when installed and Rigsight runs as administrator),
//! nvidia-smi (NVIDIA GPUs), what a graphics card's driver reports to Windows (cards of any make, `gpusensor`), the
//! ACPI thermal-zone counter. Missing values stay `None` and are shown as "—".

use crate::collect::cpusensor::{self, CpuSensors, SensorDriver};
use crate::collect::gpusensor;
use crate::collect::taskmgr::{self, Luid, ProcessTable};
use crate::pdh::Pdh;
use crate::wmiq::{self, RowExt};
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const HISTORY_LEN: usize = 600; // 10 minutes at 1 s

#[derive(Clone, Debug, Default)]
pub struct Ring {
    data: VecDeque<f32>,
}

#[allow(dead_code)] // small helper API, not every method is used by every page
impl Ring {
    pub fn push(&mut self, v: f32) {
        if self.data.len() >= HISTORY_LEN {
            self.data.pop_front();
        }
        self.data.push_back(v);
    }
    pub fn values(&self) -> Vec<f32> {
        self.data.iter().copied().collect()
    }
    /// The last `n` values (or fewer).
    pub fn last_n(&self, n: usize) -> Vec<f32> {
        let skip = self.data.len().saturating_sub(n);
        self.data.iter().skip(skip).copied().collect()
    }
    pub fn last(&self) -> Option<f32> {
        self.data.back().copied()
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    pub fn max_last(&self, n: usize) -> Option<f32> {
        self.last_n(n).into_iter().filter(|v| v.is_finite()).reduce(f32::max)
    }
    pub fn min_last(&self, n: usize) -> Option<f32> {
        self.last_n(n).into_iter().filter(|v| v.is_finite()).reduce(f32::min)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum SensorKind {
    Temperature,
    Load,
    Clock,
    Power,
    Voltage,
    Fan,
    Data,
    Other,
}

#[allow(dead_code)]
impl SensorKind {
    pub fn unit(self) -> &'static str {
        match self {
            Self::Temperature => "°C",
            Self::Load => "%",
            Self::Clock => "MHz",
            Self::Power => "W",
            Self::Voltage => "V",
            Self::Fan => "RPM",
            Self::Data => "GB",
            Self::Other => "",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Sensor {
    pub group: String,
    pub hardware: String,
    pub name: String,
    pub kind: SensorKind,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub source: &'static str,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct GpuLive {
    pub name: String,
    pub vendor: String,
    pub load: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temp: Option<f32>,
    pub clock_mhz: Option<f32>,
    pub mem_clock_mhz: Option<f32>,
    pub power_w: Option<f32>,
    pub fan_pct: Option<f32>,
    /// Where `load` comes from: "Windows" (Task Manager's figure) or "nvidia-smi".
    pub load_source: &'static str,
    /// Where the temperature and clocks come from when not from LibreHardwareMonitor: "nvidia-smi", "Windows"
    /// (what the card's driver reports to Windows; its temperature is the one Task Manager shows) or "" without any.
    pub source: &'static str,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct DiskLive {
    /// PDH instance, e.g. "0 C: D:"
    pub instance: String,
    pub index: Option<u32>,
    pub active_pct: f32,
    pub read_bps: f64,
    pub write_bps: f64,
    /// Average time per transfer in milliseconds (0 while the disk is idle); None when Windows has no counter for it.
    pub response_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct NetLive {
    pub name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub total_rx: u64,
    pub total_tx: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct BatteryLive {
    pub present: bool,
    pub percent: Option<u8>,
    pub on_ac: Option<bool>,
    pub charging: bool,
    pub remaining_secs: Option<u32>,
    /// mW, positive when charging, negative when discharging
    pub rate_mw: Option<i64>,
    pub voltage_v: Option<f64>,
    pub remaining_mwh: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ProcLive {
    pub name: String,
    pub count: usize,
    /// percent of the whole machine (0–100)
    pub cpu: f32,
    pub mem: u64,
}

#[derive(Default)]
pub struct History {
    pub cpu_load: Ring,
    /// `Live::cpu_util` over time, for the charts
    pub cpu_util: Ring,
    pub cpu_temp: Ring,
    pub cpu_mhz: Ring,
    pub cpu_power: Ring,
    pub gpu_load: Ring,
    pub gpu_temp: Ring,
    pub gpu_clock: Ring,
    pub mem_pct: Ring,
    pub disk_active: Ring,
    pub disk_read: Ring,
    pub disk_write: Ring,
    pub net_rx: Ring,
    pub net_tx: Ring,
    /// per sensor key (group/name) for the "click a sensor to chart it" table
    pub sensors: HashMap<String, Ring>,
}

#[derive(Default)]
pub struct Live {
    pub tick: u64,
    #[allow(dead_code)]
    pub started: Option<Instant>,
    /// Share of time the logical processors were busy (% Processor Time). The rules (throttling, full load,
    /// the benchmark's busy check) use this: it reaches 100 % when every thread is busy, at any clock.
    pub cpu_load: f32,
    /// The load as Task Manager shows it (% Processor Utility, capped at 100): busy time scaled by the clock
    /// against the base clock. For display.
    pub cpu_util: f32,
    pub cpu_per_core: Vec<f32>,
    pub cpu_mhz: Option<f64>,
    pub cpu_base_mhz: Option<f64>,
    pub cpu_temp: Option<f32>,
    pub cpu_temp_source: String,
    /// What the PawnIO sensor driver gave: its state (installed, elevated, supported) and its readings.
    pub cpu_sensor: CpuSensors,
    pub cpu_core_temps: Vec<f32>,
    pub cpu_power_w: Option<f32>,
    pub cpu_vcore: Option<f32>,
    pub gpus: Vec<GpuLive>,
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disk_active: Option<f32>,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    /// Average time per transfer over all disks, in milliseconds (see `DiskLive::response_ms`).
    pub disk_response_ms: Option<f64>,
    pub disks: Vec<DiskLive>,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub nets: Vec<NetLive>,
    pub battery: BatteryLive,
    pub top_cpu: Vec<ProcLive>,
    pub top_mem: Vec<ProcLive>,
    pub process_count: usize,
    pub uptime_secs: u64,
    pub fans: Vec<(String, f32)>,
    pub sensors: Vec<Sensor>,
    pub sources: Vec<String>,
    pub history: History,
}

impl Live {
    pub fn mem_pct(&self) -> f32 {
        if self.mem_total == 0 { 0.0 } else { self.mem_used as f32 * 100.0 / self.mem_total as f32 }
    }
    /// The GPU shown on the dashboard: the one with the most VRAM, ignoring the basic display adapter.
    pub fn primary_gpu(&self) -> Option<&GpuLive> {
        self.gpus.iter().max_by_key(|g| g.vram_total.unwrap_or(0))
    }
    /// Why no processor temperature is readable and what would make one readable: one sentence for the pages
    /// that would show it.
    pub fn cpu_temp_hint(&self) -> String {
        match &self.cpu_sensor.driver {
            SensorDriver::NotInstalled => "Windows does not give the processor temperature. Install the sensor driver in Settings → Sensors, \
                                           or run LibreHardwareMonitor."
                .into(),
            SensorDriver::NeedsAdmin => "The sensor driver is installed; reading it needs administrator rights. Restart Rigsight as administrator.".into(),
            SensorDriver::NotRunning(code) => format!("The sensor driver is installed but {} (error {code}).", not_running(*code)),
            SensorDriver::Unsupported(why) => format!("{why} LibreHardwareMonitor may read it."),
            SensorDriver::Reading => "The sensor driver gave no processor temperature.".into(),
        }
    }
}

/// What a `SensorDriver::NotRunning` code means: 2 and 3 say the driver's device does not exist, so the driver is not
/// loaded; anything else came from the driver itself.
pub fn not_running(code: u32) -> &'static str {
    if matches!(code, 2 | 3) { "not loaded" } else { "did not answer" }
}

pub type Shared = Arc<RwLock<Live>>;

/// Starts the sampler thread.
pub fn start(ctx: egui::Context) -> Shared {
    let shared: Shared = Arc::new(RwLock::new(Live { started: Some(Instant::now()), ..Default::default() }));
    let s2 = shared.clone();
    std::thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            let mut sampler = Sampler::new();
            loop {
                let t0 = Instant::now();
                sampler.sample(&s2);
                ctx.request_repaint();
                let spent = t0.elapsed();
                std::thread::sleep(Duration::from_millis(1000).saturating_sub(spent).max(Duration::from_millis(200)));
            }
        })
        .expect("spawn sampler");
    shared
}

/// Takes one complete sample synchronously (for `--dump`). Takes ~2 s: the second sample gives per-process CPU.
pub fn sample_once() -> Live {
    let shared: Shared = Arc::new(RwLock::new(Live::default()));
    let mut s = Sampler::new();
    s.sample(&shared);
    std::thread::sleep(Duration::from_millis(1100));
    s.sample(&shared);
    let mut g = shared.write();
    std::mem::take(&mut *g)
}

struct PdhIdx {
    perf: Option<usize>,
    freq: Option<usize>,
    disk_idle: Option<usize>,
    disk_read: Option<usize>,
    disk_write: Option<usize>,
    pdisk_idle: Option<usize>,
    pdisk_read: Option<usize>,
    pdisk_write: Option<usize>,
    pdisk_latency: Option<usize>,
    thermal: Option<usize>,
    utility: Option<usize>,
    gpu_engine: Option<usize>,
}

struct Sampler {
    sys: sysinfo::System,
    nets: Option<sysinfo::Networks>,
    gpus: Option<sysinfo::Gpus>,
    pdh: Option<Pdh>,
    idx: PdhIdx,
    last: Instant,
    tick: u64,
    hw_ns: Option<&'static str>,
    hw_check_at: u64,
    nvsmi: Option<PathBuf>,
    nv_cache: Vec<NvRow>,
    lhm_cache: Vec<Sensor>,
    minmax: HashMap<String, (f32, f32)>,
    battery_wmi_ok: bool,
    /// graphics adapter names by LUID, to match the GPU Engine counters to the GPUs
    adapters: HashMap<Luid, String>,
    /// Windows' process table: processor share and private memory of every process, those it cannot open included.
    procs: ProcessTable,
    /// When the rate counters (PDH, sysinfo CPU) took their first reading. The first sample waits a full interval
    /// after it, so its loads cover a second, not the few milliseconds the setup took.
    primed: Instant,
    /// The PawnIO sensor driver, and its last reading (the reader itself waits between attempts to open it).
    cpu_reader: cpusensor::Reader,
    cpu_sensor: CpuSensors,
    /// What the graphics drivers report to Windows (temperature and clocks), for cards nothing else reads.
    gpu_reader: gpusensor::Reader,
}

#[derive(Clone, Debug, Default)]
struct NvRow {
    name: String,
    temp: Option<f32>,
    util: Option<f32>,
    clock: Option<f32>,
    mem_clock: Option<f32>,
    power: Option<f32>,
    mem_used_mb: Option<f32>,
    mem_total_mb: Option<f32>,
    fan: Option<f32>,
}

fn find_nvidia_smi() -> Option<PathBuf> {
    let win = crate::util::windows_dir();
    let candidates = [
        win.join(r"System32\nvidia-smi.exe"),
        PathBuf::from(r"C:\Program Files\NVIDIA Corporation\NVSMI\nvidia-smi.exe"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn parse_nv(v: &str) -> Option<f32> {
    let t = v.trim();
    if t.starts_with('[') || t.is_empty() { None } else { t.parse().ok() }
}

impl Sampler {
    fn new() -> Self {
        let mut sys = sysinfo::System::new_with_specifics(sysinfo::RefreshKind::nothing())
            .unwrap_or_else(|_| sysinfo::System::new_with_specifics(sysinfo::RefreshKind::nothing()).expect("sysinfo"));
        sys.refresh_cpu_usage();
        let nets = sysinfo::Networks::new_with_refreshed_list().ok();
        let gpus = sysinfo::Gpus::new_with_refreshed_list().ok();
        let mut pdh = Pdh::new();
        let mut idx = PdhIdx {
            perf: None,
            freq: None,
            disk_idle: None,
            disk_read: None,
            disk_write: None,
            pdisk_idle: None,
            pdisk_read: None,
            pdisk_write: None,
            pdisk_latency: None,
            thermal: None,
            utility: None,
            gpu_engine: None,
        };
        if let Some(p) = pdh.as_mut() {
            idx.perf = p.add(r"\Processor Information(_Total)\% Processor Performance");
            idx.freq = p.add(r"\Processor Information(_Total)\Processor Frequency");
            idx.disk_idle = p.add(r"\PhysicalDisk(_Total)\% Idle Time");
            idx.disk_read = p.add(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec");
            idx.disk_write = p.add(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec");
            idx.pdisk_idle = p.add(r"\PhysicalDisk(*)\% Idle Time");
            idx.pdisk_read = p.add(r"\PhysicalDisk(*)\Disk Read Bytes/sec");
            idx.pdisk_write = p.add(r"\PhysicalDisk(*)\Disk Write Bytes/sec");
            idx.pdisk_latency = p.add(r"\PhysicalDisk(*)\Avg. Disk sec/Transfer");
            idx.thermal = p.add(r"\Thermal Zone Information(*)\High Precision Temperature");
            idx.utility = p.add(r"\Processor Information(_Total)\% Processor Utility");
            idx.gpu_engine = p.add(r"\GPU Engine(*)\Utilization Percentage");
            p.collect();
        }
        let mut procs = ProcessTable::default();
        let _ = procs.read();
        let primed = Instant::now();
        Self {
            sys,
            nets,
            gpus,
            pdh,
            idx,
            last: Instant::now(),
            tick: 0,
            hw_ns: None,
            hw_check_at: 0,
            nvsmi: find_nvidia_smi(),
            nv_cache: Vec::new(),
            lhm_cache: Vec::new(),
            minmax: HashMap::new(),
            battery_wmi_ok: true,
            adapters: taskmgr::adapter_names(),
            procs,
            primed,
            cpu_reader: cpusensor::Reader::new(),
            cpu_sensor: CpuSensors::default(),
            gpu_reader: gpusensor::Reader::default(),
        }
    }

    fn track(&mut self, key: &str, v: f32) -> (f32, f32) {
        let e = self.minmax.entry(key.to_string()).or_insert((v, v));
        e.0 = e.0.min(v);
        e.1 = e.1.max(v);
        *e
    }

    fn probe_hw_monitor(&mut self) {
        // LibreHardwareMonitor / OpenHardwareMonitor publish their sensors in WMI while running.
        self.hw_ns = None;
        for ns in [r"ROOT\LibreHardwareMonitor", r"ROOT\OpenHardwareMonitor"] {
            if wmiq::query_ns(ns, "SELECT Identifier FROM Hardware").map(|r| !r.is_empty()).unwrap_or(false) {
                self.hw_ns = Some(ns);
                break;
            }
        }
        if self.hw_ns.is_none() {
            wmiq::reset_thread_connections();
        }
    }

    fn read_hw_monitor(&mut self) -> Vec<Sensor> {
        let Some(ns) = self.hw_ns else { return Vec::new() };
        let hw = wmiq::query_or_empty(ns, "SELECT Identifier, Name, HardwareType FROM Hardware");
        let names: HashMap<String, (String, String)> =
            hw.iter().map(|r| (r.s("Identifier"), (r.s("Name"), r.s("HardwareType")))).collect();
        let rows = match wmiq::query_ns(ns, "SELECT Name, SensorType, Value, Min, Max, Parent FROM Sensor") {
            Ok(r) => r,
            Err(_) => {
                self.hw_ns = None;
                return Vec::new();
            }
        };
        let source: &'static str = if ns.contains("Libre") { "LibreHardwareMonitor" } else { "OpenHardwareMonitor" };
        rows.iter()
            .filter_map(|r| {
                let value = r.f("Value")? as f32;
                let parent = r.s("Parent");
                let (hw_name, hw_type) = names.get(&parent).cloned().unwrap_or_default();
                let p = parent.to_ascii_lowercase();
                let group = if p.contains("cpu") || hw_type.eq_ignore_ascii_case("Cpu") {
                    "CPU"
                } else if p.contains("gpu") || hw_type.to_ascii_lowercase().starts_with("gpu") {
                    "GPU"
                } else if p.contains("ram") || hw_type.eq_ignore_ascii_case("Memory") {
                    "Memory"
                } else if p.contains("hdd") || p.contains("nvme") || p.contains("ssd") || hw_type.eq_ignore_ascii_case("Storage") {
                    "Storage"
                } else if p.contains("lpc") || p.contains("mainboard") || hw_type.eq_ignore_ascii_case("SuperIO") {
                    "Motherboard"
                } else if p.contains("battery") {
                    "Battery"
                } else {
                    "Other"
                };
                let kind = match r.s("SensorType").as_str() {
                    "Temperature" => SensorKind::Temperature,
                    "Load" => SensorKind::Load,
                    "Clock" => SensorKind::Clock,
                    "Power" => SensorKind::Power,
                    "Voltage" => SensorKind::Voltage,
                    "Fan" => SensorKind::Fan,
                    "Data" | "SmallData" => SensorKind::Data,
                    _ => SensorKind::Other,
                };
                Some(Sensor {
                    group: group.into(),
                    hardware: hw_name,
                    name: r.s("Name"),
                    kind,
                    value,
                    min: r.f("Min").map(|v| v as f32).unwrap_or(value),
                    max: r.f("Max").map(|v| v as f32).unwrap_or(value),
                    source,
                })
            })
            .collect()
    }

    fn read_nvidia_smi(&self) -> Vec<NvRow> {
        let Some(p) = &self.nvsmi else { return Vec::new() };
        let out = crate::util::run_text(
            &p.to_string_lossy(),
            &[
                "--query-gpu=name,temperature.gpu,utilization.gpu,clocks.gr,clocks.mem,power.draw,memory.used,memory.total,fan.speed",
                "--format=csv,noheader,nounits",
            ],
        );
        out.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(',').collect();
                if f.len() < 9 {
                    return None;
                }
                Some(NvRow {
                    name: f[0].trim().to_string(),
                    temp: parse_nv(f[1]),
                    util: parse_nv(f[2]),
                    clock: parse_nv(f[3]),
                    mem_clock: parse_nv(f[4]),
                    power: parse_nv(f[5]),
                    mem_used_mb: parse_nv(f[6]),
                    mem_total_mb: parse_nv(f[7]),
                    fan: parse_nv(f[8]),
                })
            })
            .collect()
    }

    fn read_battery(&mut self) -> BatteryLive {
        use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        let mut st = SYSTEM_POWER_STATUS::default();
        let mut b = BatteryLive::default();
        if unsafe { GetSystemPowerStatus(&mut st) }.is_ok() {
            // BatteryFlag 128 = no system battery, 255 = unknown
            b.present = st.BatteryFlag != 128 && st.BatteryFlag != 255;
            b.on_ac = match st.ACLineStatus {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            };
            b.percent = (st.BatteryLifePercent <= 100).then_some(st.BatteryLifePercent);
            b.charging = st.BatteryFlag & 8 != 0;
            b.remaining_secs = (st.BatteryLifeTime != u32::MAX).then_some(st.BatteryLifeTime);
        }
        if b.present && self.battery_wmi_ok {
            match wmiq::query_ns(r"ROOT\WMI", "SELECT ChargeRate, DischargeRate, Voltage, RemainingCapacity, Charging FROM BatteryStatus") {
                Ok(rows) => {
                    if let Some(r) = rows.first() {
                        let charge = r.i("ChargeRate").unwrap_or(0);
                        let dis = r.i("DischargeRate").unwrap_or(0);
                        b.rate_mw = if charge > 0 { Some(charge) } else if dis > 0 { Some(-dis) } else { Some(0) };
                        b.voltage_v = r.f("Voltage").filter(|v| *v > 0.0).map(|mv| mv / 1000.0);
                        b.remaining_mwh = r.u("RemainingCapacity");
                        if r.b("Charging") == Some(true) {
                            b.charging = true;
                        }
                    }
                }
                Err(_) => self.battery_wmi_ok = false,
            }
        }
        b
    }

    fn sample(&mut self, shared: &Shared) {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        if self.tick == 0 {
            std::thread::sleep(Duration::from_millis(1000).saturating_sub(self.primed.elapsed()));
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64().max(0.2);
        self.last = now;
        self.tick += 1;

        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        if let Some(p) = &self.pdh {
            p.collect();
        }
        if let Some(n) = self.nets.as_mut() {
            n.refresh(true);
        }
        if let Some(g) = self.gpus.as_mut() {
            g.refresh(true);
        }
        let do_procs = self.tick <= 2 || self.tick % 2 == 1;
        if do_procs {
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
        }
        if self.tick == 1 || self.tick >= self.hw_check_at {
            self.probe_hw_monitor();
            self.hw_check_at = self.tick + 30;
        }
        if self.tick % 2 == 1 || self.tick <= 2 {
            self.lhm_cache = self.read_hw_monitor();
            self.nv_cache = self.read_nvidia_smi();
        }
        self.cpu_sensor = self.cpu_reader.read();
        let battery = if self.tick % 5 == 1 || self.tick <= 2 { Some(self.read_battery()) } else { None };

        // ── CPU ──
        let cpu_load = self.sys.global_cpu_usage();
        let cpu_util = match (&self.pdh, self.idx.utility) {
            (Some(p), Some(i)) => p.value(i).map(|v| v.clamp(0.0, 100.0) as f32),
            _ => None,
        }
        .unwrap_or(cpu_load);
        let per_core: Vec<f32> = self.sys.cpus().iter().map(|c| c.usage()).collect();
        let ncpu = per_core.len().max(1) as f32;
        let (mut cpu_mhz, mut base_mhz) = (None, None);
        if let Some(p) = &self.pdh {
            let base = self.idx.freq.and_then(|i| p.value(i)).filter(|v| *v > 0.0);
            let perf = self.idx.perf.and_then(|i| p.value(i)).filter(|v| *v > 0.0);
            base_mhz = base;
            if let (Some(b), Some(pf)) = (base, perf) {
                cpu_mhz = Some(b * pf / 100.0);
            }
        }
        if cpu_mhz.is_none() {
            cpu_mhz = self.sys.cpus().first().map(|c| c.frequency() as f64).filter(|v| *v > 0.0);
        }

        // ── temperatures and other sensors ──
        let mut sensors: Vec<Sensor> = self.lhm_cache.clone();
        let mut sources: Vec<String> = Vec::new();
        if !sensors.is_empty() {
            sources.push(sensors[0].source.to_string());
        }
        let lhm_cpu_temp = {
            let cpu_t: Vec<&Sensor> =
                sensors.iter().filter(|s| s.group == "CPU" && s.kind == SensorKind::Temperature).collect();
            cpu_t
                .iter()
                .find(|s| {
                    let n = s.name.to_ascii_lowercase();
                    n.contains("package") || n.contains("tctl") || n.contains("tdie")
                })
                .map(|s| s.value)
                .or_else(|| cpu_t.iter().map(|s| s.value).reduce(f32::max))
        };
        // The sensor driver's readings, when LibreHardwareMonitor gives no processor temperature.
        let driver_temp = if lhm_cpu_temp.is_none() && matches!(self.cpu_sensor.driver, SensorDriver::Reading) {
            let hardware = self.sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default();
            for (name, t) in self.cpu_sensor.sensors.clone() {
                let (mn, mx) = self.track(&format!("CPU/PawnIO/{name}"), t);
                sensors.push(Sensor {
                    group: "CPU".into(),
                    hardware: hardware.clone(),
                    name,
                    kind: SensorKind::Temperature,
                    value: t,
                    min: mn,
                    max: mx,
                    source: "PawnIO",
                });
            }
            // "Package power" is what `cpu_power` below takes as the processor's power
            for (name, w) in self.cpu_sensor.powers.clone() {
                let (mn, mx) = self.track(&format!("CPU/PawnIO/power/{name}"), w);
                sensors.push(Sensor {
                    group: "CPU".into(),
                    hardware: hardware.clone(),
                    name,
                    kind: SensorKind::Power,
                    value: w,
                    min: mn,
                    max: mx,
                    source: "PawnIO",
                });
            }
            self.cpu_sensor.package
        } else {
            None
        };
        if driver_temp.is_some() {
            sources.push("PawnIO".into());
        }
        let core_temps: Vec<f32> = sensors
            .iter()
            .filter(|s| s.group == "CPU" && s.kind == SensorKind::Temperature && s.name.starts_with("CPU Core #"))
            .map(|s| s.value)
            .collect();
        let cpu_power = sensors
            .iter()
            .find(|s| s.group == "CPU" && s.kind == SensorKind::Power && s.name.to_ascii_lowercase().contains("package"))
            .map(|s| s.value);
        let vcore = sensors
            .iter()
            .find(|s| s.group == "CPU" && s.kind == SensorKind::Voltage && s.name.to_ascii_lowercase().contains("core"))
            .map(|s| s.value);
        let fans: Vec<(String, f32)> =
            sensors.iter().filter(|s| s.kind == SensorKind::Fan).map(|s| (format!("{} · {}", s.hardware, s.name), s.value)).collect();

        let mut thermal_zone: Option<f32> = None;
        if let (Some(p), Some(i)) = (&self.pdh, self.idx.thermal) {
            // tenths of a kelvin
            let zones: Vec<f32> = p
                .array(i)
                .into_iter()
                .map(|(_, v)| (v / 10.0 - 273.15) as f32)
                .filter(|c| *c > 5.0 && *c < 125.0)
                .collect();
            thermal_zone = zones.into_iter().reduce(f32::max);
        }
        let (cpu_temp, cpu_temp_source) = match (lhm_cpu_temp, driver_temp, thermal_zone) {
            (Some(t), _, _) => (Some(t), sources.first().cloned().unwrap_or_default()),
            (None, Some(t), _) => (Some(t), "PawnIO".to_string()),
            (None, None, Some(t)) => (Some(t), "ACPI thermal zone".to_string()),
            _ => (None, String::new()),
        };
        if lhm_cpu_temp.is_none() {
            if let Some(t) = thermal_zone {
                sources.push("ACPI thermal zone".into());
                let (mn, mx) = self.track("System/ACPI thermal zone", t);
                sensors.push(Sensor {
                    group: "System".into(),
                    hardware: "Motherboard / ACPI".into(),
                    name: "Thermal zone".into(),
                    kind: SensorKind::Temperature,
                    value: t,
                    min: mn,
                    max: mx,
                    source: "ACPI",
                });
            }
        }

        // ── GPUs ──
        let mut gpus: Vec<GpuLive> = Vec::new();
        if let Some(g) = &self.gpus {
            for gpu in g.iter() {
                let model = gpu.model().unwrap_or("").to_string();
                if model.is_empty() || model.contains("Basic Render") || model.contains("Basic Display") {
                    continue;
                }
                gpus.push(GpuLive {
                    name: model,
                    vendor: gpu.vendor().unwrap_or("").to_string(),
                    load: gpu.usage(),
                    load_source: "Windows",
                    vram_used: gpu.used_memory(),
                    vram_total: gpu.total_memory(),
                    ..Default::default()
                });
            }
        }
        if !self.nv_cache.is_empty() {
            sources.push("nvidia-smi".into());
        }
        for nv in &self.nv_cache {
            let target = gpus.iter_mut().find(|g| g.name.eq_ignore_ascii_case(&nv.name) || g.name.contains(&nv.name));
            let g = match target {
                Some(g) => g,
                None => {
                    gpus.push(GpuLive { name: nv.name.clone(), vendor: "NVIDIA".into(), ..Default::default() });
                    gpus.last_mut().expect("just pushed")
                }
            };
            g.temp = g.temp.or(nv.temp);
            g.source = "nvidia-smi";
            if nv.util.is_some() {
                g.load = nv.util;
                g.load_source = "nvidia-smi";
            }
            g.clock_mhz = nv.clock;
            g.mem_clock_mhz = nv.mem_clock;
            g.power_w = nv.power;
            g.fan_pct = nv.fan;
            if let Some(u) = nv.mem_used_mb {
                g.vram_used = Some((u as u64) * 1024 * 1024);
            }
            if let Some(t) = nv.mem_total_mb {
                g.vram_total = Some((t as u64) * 1024 * 1024);
            }
        }
        // Task Manager's load (the busiest engine) wins over nvidia-smi's, which counts the time anything ran at
        // the current clock and so reads 25-45 % on an idle card at 300 MHz, and over sysinfo's, which adds all
        // engines together.
        if let (Some(p), Some(i)) = (&self.pdh, self.idx.gpu_engine) {
            let by_luid = taskmgr::busiest_engine(&p.array(i));
            for g in gpus.iter_mut() {
                let found = by_luid.iter().find(|(luid, _)| self.adapters.get(luid).is_some_and(|n| n.eq_ignore_ascii_case(&g.name) || n.contains(&g.name) || g.name.contains(n.as_str())));
                if let Some((_, v)) = found {
                    g.load = Some(*v);
                    g.load_source = "Windows";
                }
            }
        }
        // LHM GPU sensors fill what is still missing
        for g in gpus.iter_mut() {
            let mine = |s: &&Sensor| s.group == "GPU" && (s.hardware.is_empty() || g.name.contains(&s.hardware) || s.hardware.contains(&g.name));
            if g.temp.is_none() {
                g.temp = sensors.iter().filter(mine).find(|s| s.kind == SensorKind::Temperature).map(|s| s.value);
            }
            if g.clock_mhz.is_none() {
                g.clock_mhz = sensors.iter().filter(mine).find(|s| s.kind == SensorKind::Clock && s.name.contains("Core")).map(|s| s.value);
            }
            if g.power_w.is_none() {
                g.power_w = sensors.iter().filter(mine).find(|s| s.kind == SensorKind::Power).map(|s| s.value);
            }
        }
        // what the card's own driver reports to Windows fills what is still missing: the temperature of an AMD or
        // Intel card without LibreHardwareMonitor running, for one
        for g in gpus.iter_mut().filter(|g| g.temp.is_none() || g.clock_mhz.is_none() || g.mem_clock_mhz.is_none()) {
            let luid = self.adapters.iter().find(|(_, n)| n.eq_ignore_ascii_case(&g.name) || n.contains(&g.name) || g.name.contains(n.as_str())).map(|(l, _)| *l);
            let Some(r) = luid.and_then(|l| self.gpu_reader.read(l)) else { continue };
            let before = (g.temp, g.clock_mhz, g.mem_clock_mhz);
            g.temp = g.temp.or(r.temp);
            g.clock_mhz = g.clock_mhz.or(r.clock_mhz);
            g.mem_clock_mhz = g.mem_clock_mhz.or(r.mem_clock_mhz);
            if g.source.is_empty() && (g.temp, g.clock_mhz, g.mem_clock_mhz) != before {
                g.source = "Windows";
            }
        }
        // the sensor table also lists the GPU values we have from other sources
        if self.lhm_cache.iter().all(|s| s.group != "GPU") {
            for g in &gpus {
                let src: &'static str = if g.source.is_empty() { "Windows" } else { g.source };
                let mut add = |name: &str, kind: SensorKind, v: Option<f32>, src: &'static str| {
                    if let Some(v) = v {
                        let key = format!("GPU/{}/{}", g.name, name);
                        let (mn, mx) = self.track(&key, v);
                        sensors.push(Sensor {
                            group: "GPU".into(),
                            hardware: g.name.clone(),
                            name: name.into(),
                            kind,
                            value: v,
                            min: mn,
                            max: mx,
                            source: src,
                        });
                    }
                };
                add("Temperature", SensorKind::Temperature, g.temp, src);
                add("Load", SensorKind::Load, g.load, if g.load_source.is_empty() { "Windows" } else { g.load_source });
                add("Clock", SensorKind::Clock, g.clock_mhz, src);
                add("Memory clock", SensorKind::Clock, g.mem_clock_mhz, src);
                add("Power", SensorKind::Power, g.power_w, src);
                add("VRAM used", SensorKind::Data, g.vram_used.map(|b| b as f32 / 1_073_741_824.0), "Windows");
            }
        }
        // CPU values from Windows when no hardware monitor runs
        if self.lhm_cache.iter().all(|s| s.group != "CPU") {
            let mut add = |name: &str, kind: SensorKind, v: Option<f32>| {
                if let Some(v) = v {
                    let key = format!("CPU/{name}");
                    let (mn, mx) = self.track(&key, v);
                    sensors.push(Sensor {
                        group: "CPU".into(),
                        hardware: String::new(),
                        name: name.into(),
                        kind,
                        value: v,
                        min: mn,
                        max: mx,
                        source: "Windows",
                    });
                }
            };
            add("Load", SensorKind::Load, Some(cpu_util));
            add("Frequency", SensorKind::Clock, cpu_mhz.map(|v| v as f32));
        }
        {
            let mem_pct = if self.sys.total_memory() > 0 {
                self.sys.used_memory() as f32 * 100.0 / self.sys.total_memory() as f32
            } else {
                0.0
            };
            let (mn, mx) = self.track("System/RAM used", mem_pct);
            sensors.push(Sensor {
                group: "System".into(),
                hardware: String::new(),
                name: "RAM used".into(),
                kind: SensorKind::Load,
                value: mem_pct,
                min: mn,
                max: mx,
                source: "Windows",
            });
        }

        // ── disks ──
        let mut disk_active = None;
        let (mut dr, mut dw) = (0.0, 0.0);
        let mut disk_response_ms = None;
        let mut disks = Vec::new();
        if let Some(p) = &self.pdh {
            disk_active = self.idx.disk_idle.and_then(|i| p.value(i)).map(|idle| (100.0 - idle).clamp(0.0, 100.0) as f32);
            dr = self.idx.disk_read.and_then(|i| p.value(i)).unwrap_or(0.0);
            dw = self.idx.disk_write.and_then(|i| p.value(i)).unwrap_or(0.0);
            let idle = self.idx.pdisk_idle.map(|i| p.array(i)).unwrap_or_default();
            let rd: HashMap<String, f64> = self.idx.pdisk_read.map(|i| p.array(i)).unwrap_or_default().into_iter().collect();
            let wr: HashMap<String, f64> = self.idx.pdisk_write.map(|i| p.array(i)).unwrap_or_default().into_iter().collect();
            let lat: HashMap<String, f64> = self.idx.pdisk_latency.map(|i| p.array(i)).unwrap_or_default().into_iter().collect();
            disk_response_ms = lat.get("_Total").map(|s| s * 1000.0);
            for (inst, idle_v) in idle {
                if inst == "_Total" {
                    continue;
                }
                let index = inst.split_whitespace().next().and_then(|n| n.parse().ok());
                disks.push(DiskLive {
                    active_pct: (100.0 - idle_v).clamp(0.0, 100.0) as f32,
                    read_bps: rd.get(&inst).copied().unwrap_or(0.0),
                    write_bps: wr.get(&inst).copied().unwrap_or(0.0),
                    response_ms: lat.get(&inst).map(|s| s * 1000.0),
                    index,
                    instance: inst,
                });
            }
            disks.sort_by_key(|d| d.index.unwrap_or(999));
        }

        // ── network ──
        let mut nets = Vec::new();
        let (mut rx, mut tx) = (0.0, 0.0);
        if let Some(n) = &self.nets {
            for (name, data) in n.iter() {
                let name = name.to_string_lossy().into_owned();
                let lname = name.to_ascii_lowercase();
                // sysinfo also lists the NDIS filter / scheduler layers of each adapter: they repeat its traffic
                let tail_digits = name.rsplit('-').next().map(|t| t.len() == 4 && t.chars().all(|c| c.is_ascii_digit())).unwrap_or(false);
                if lname.contains("loopback") || lname.contains("pseudo") || lname.contains(" filter") || lname.contains("scheduler") || tail_digits {
                    continue;
                }
                let r = data.received() as f64 / dt;
                let t = data.transmitted() as f64 / dt;
                rx += r;
                tx += t;
                nets.push(NetLive {
                    name: name.clone(),
                    rx_bps: r,
                    tx_bps: t,
                    total_rx: data.total_received(),
                    total_tx: data.total_transmitted(),
                });
            }
            nets.sort_by(|a, b| (b.total_rx + b.total_tx).cmp(&(a.total_rx + a.total_tx)));
        }

        // ── processes ──
        let mut top_cpu = Vec::new();
        let mut top_mem = Vec::new();
        let mut pcount = 0;
        if do_procs {
            // From Windows' process table, as Task Manager: it covers the processes this program cannot open (sysinfo
            // reads 0 % for those), and "Memory" is the private working set (the full one counts shared memory in
            // every process). sysinfo's figures only when the table cannot be read.
            let table = self.procs.read();
            let mut by_name: HashMap<String, ProcLive> = HashMap::new();
            for p in self.sys.processes().values() {
                pcount += 1;
                let name = p.name().to_string_lossy().trim_end_matches(".exe").to_string();
                if !taskmgr::is_program(&name) {
                    continue;
                }
                let pid = p.pid().as_u32();
                let (cpu, mem) = match &table {
                    // a process seen for the first time has no share yet
                    Some(t) => (t.cpu.get(&pid).copied().unwrap_or(0.0), t.private.get(&pid).copied().unwrap_or_else(|| p.memory())),
                    None => (p.cpu_usage() / ncpu, p.memory()),
                };
                let e = by_name.entry(name.clone()).or_insert_with(|| ProcLive { name, ..Default::default() });
                e.count += 1;
                e.cpu += cpu;
                e.mem += mem;
            }
            let mut v: Vec<ProcLive> = by_name.into_values().collect();
            v.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal));
            top_cpu = v.iter().take(10).cloned().collect();
            v.sort_by(|a, b| b.mem.cmp(&a.mem));
            top_mem = v.into_iter().take(10).collect();
        }

        let uptime = sysinfo::System::uptime().unwrap_or(0);

        // per-sensor min/max for LHM values is tracked by LHM itself; history for all
        let mut g = shared.write();
        g.tick = self.tick;
        g.cpu_load = cpu_load;
        g.cpu_util = cpu_util;
        g.cpu_per_core = per_core;
        g.cpu_mhz = cpu_mhz;
        g.cpu_base_mhz = base_mhz;
        g.cpu_temp = cpu_temp;
        g.cpu_temp_source = cpu_temp_source;
        g.cpu_sensor = self.cpu_sensor.clone();
        g.cpu_core_temps = core_temps;
        g.cpu_power_w = cpu_power;
        g.cpu_vcore = vcore;
        g.gpus = gpus;
        g.mem_total = self.sys.total_memory();
        g.mem_used = self.sys.used_memory();
        g.swap_total = self.sys.total_swap();
        g.swap_used = self.sys.used_swap();
        g.disk_active = disk_active;
        g.disk_read_bps = dr;
        g.disk_write_bps = dw;
        g.disk_response_ms = disk_response_ms;
        g.disks = disks;
        g.net_rx_bps = rx;
        g.net_tx_bps = tx;
        g.nets = nets;
        if let Some(b) = battery {
            g.battery = b;
        }
        if do_procs {
            g.top_cpu = top_cpu;
            g.top_mem = top_mem;
            g.process_count = pcount;
        }
        g.uptime_secs = uptime;
        g.fans = fans;
        sources.dedup();
        g.sources = sources;

        let mem_pct = g.mem_pct();
        let gpu = g.primary_gpu().cloned();
        let h = &mut g.history;
        h.cpu_load.push(cpu_load);
        h.cpu_util.push(cpu_util);
        h.cpu_temp.push(cpu_temp.unwrap_or(f32::NAN));
        h.cpu_mhz.push(cpu_mhz.map(|v| v as f32).unwrap_or(f32::NAN));
        h.cpu_power.push(cpu_power.unwrap_or(f32::NAN));
        h.gpu_load.push(gpu.as_ref().and_then(|g| g.load).unwrap_or(f32::NAN));
        h.gpu_temp.push(gpu.as_ref().and_then(|g| g.temp).unwrap_or(f32::NAN));
        h.gpu_clock.push(gpu.as_ref().and_then(|g| g.clock_mhz).unwrap_or(f32::NAN));
        h.mem_pct.push(mem_pct);
        h.disk_active.push(disk_active.unwrap_or(f32::NAN));
        h.disk_read.push(dr as f32);
        h.disk_write.push(dw as f32);
        h.net_rx.push(rx as f32);
        h.net_tx.push(tx as f32);
        for s in &sensors {
            let key = format!("{}/{}/{}", s.group, s.hardware, s.name);
            h.sensors.entry(key).or_default().push(s.value);
        }
        g.sensors = sensors;
    }
}

/// History key of a sensor (for `History::sensors`).
pub fn sensor_key(s: &Sensor) -> String {
    format!("{}/{}/{}", s.group, s.hardware, s.name)
}
