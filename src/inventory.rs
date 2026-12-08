// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The hardware and Windows inventory, read once at start on a worker thread (WMI + registry).
//! Every field is optional in practice: whatever Windows does not report stays empty and is shown as "—".

use crate::util::{or_dash, wmi_date};
use crate::wmiq::{self, Row, RowExt};
use serde::Serialize;
use winreg::RegKey;
use winreg::enums::*;

#[derive(Clone, Debug, Default, Serialize)]
pub struct SystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub family: String,
    pub sku: String,
    pub serial: String,
    pub uuid: String,
    pub chassis: String,
    pub is_laptop: bool,
    pub computer_name: String,
    pub domain: String,
    pub part_of_domain: bool,
    pub user: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BoardInfo {
    pub manufacturer: String,
    pub product: String,
    pub version: String,
    pub bios_vendor: String,
    pub bios_version: String,
    pub bios_date: String,
    pub firmware: String,
    pub secure_boot: Option<bool>,
    pub tpm: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CpuInfo {
    pub name: String,
    pub manufacturer: String,
    pub cores: u32,
    pub threads: u32,
    pub max_mhz: u32,
    pub l2_kb: u32,
    pub l3_kb: u32,
    pub socket: String,
    pub virtualization: Option<bool>,
    pub architecture: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuInfo {
    pub name: String,
    pub vram: Option<u64>,
    pub driver_version: String,
    pub driver_date: String,
    pub resolution: String,
    pub refresh_hz: Option<u32>,
    pub pnp_id: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MonitorInfo {
    pub name: String,
    pub manufacturer: String,
    pub year: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RamModule {
    pub slot: String,
    pub bank: String,
    pub capacity: u64,
    pub speed_mhz: Option<u32>,
    pub configured_mhz: Option<u32>,
    pub manufacturer: String,
    pub part_number: String,
    pub serial: String,
    pub kind: String,
    pub form_factor: String,
    pub voltage_mv: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MemoryInfo {
    pub total: u64,
    pub modules: Vec<RamModule>,
    pub slots: Option<u32>,
    pub max_capacity: Option<u64>,
}

impl MemoryInfo {
    /// "8 GB · DDR4 · 2 × 4 GB · 3200 MHz"
    pub fn summary(&self) -> String {
        let total_gb = (self.total as f64 / 1_073_741_824.0).round();
        let mut parts = vec![format!("{total_gb:.0} GB")];
        if let Some(m) = self.modules.first() {
            if !m.kind.is_empty() {
                parts.push(m.kind.clone());
            }
            let n = self.modules.len();
            let same = self.modules.iter().all(|x| x.capacity == m.capacity);
            if n > 1 && same {
                parts.push(format!("{n} × {:.0} GB", m.capacity as f64 / 1_073_741_824.0));
            } else if n == 1 {
                parts.push(format!("1 × {:.0} GB", m.capacity as f64 / 1_073_741_824.0));
            }
            if let Some(s) = m.configured_mhz.or(m.speed_mhz) {
                parts.push(format!("{s} MHz"));
            }
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PartitionInfo {
    pub letter: String,
    pub size: u64,
    pub free: Option<u64>,
    pub label: String,
    pub fs: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DiskInfo {
    pub index: u32,
    pub model: String,
    pub serial: String,
    pub size: u64,
    pub interface: String,
    /// "NVMe SSD", "SATA SSD", "HDD", "USB", "Unknown"
    pub kind: String,
    pub bus: String,
    pub media: String,
    pub firmware: String,
    pub health_status: String,
    pub rpm: Option<u32>,
    pub device_path: String,
    pub partitions: Vec<PartitionInfo>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct OsInfo {
    pub caption: String,
    pub version: String,
    pub build: String,
    pub display_version: String,
    pub ubr: Option<u32>,
    pub architecture: String,
    pub install_date: String,
    pub last_boot: String,
    pub system_drive: String,
    pub locale: String,
    pub license: String,
    pub last_update: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetAdapter {
    pub name: String,
    pub connection_id: String,
    pub mac: String,
    pub connected: bool,
    pub status: String,
    pub speed_bps: Option<u64>,
    pub kind: String,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
    pub gateway: Vec<String>,
    pub dns: Vec<String>,
    pub dhcp: Option<bool>,
    pub index: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BatteryInfo {
    pub present: bool,
    pub name: String,
    pub manufacturer: String,
    pub serial: String,
    pub chemistry: String,
    pub design_mwh: Option<u64>,
    pub full_mwh: Option<u64>,
    pub cycles: Option<u64>,
    pub design_voltage_mv: Option<u64>,
}

impl BatteryInfo {
    /// Full-charge capacity vs. design capacity, in percent.
    pub fn health_pct(&self) -> Option<f64> {
        match (self.design_mwh, self.full_mwh) {
            (Some(d), Some(f)) if d > 0 && f > 0 => Some((f as f64 * 100.0 / d as f64).min(100.0)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Inventory {
    pub system: SystemInfo,
    pub board: BoardInfo,
    pub cpu: CpuInfo,
    pub gpus: Vec<GpuInfo>,
    pub monitors: Vec<MonitorInfo>,
    pub memory: MemoryInfo,
    pub disks: Vec<DiskInfo>,
    pub os: OsInfo,
    pub adapters: Vec<NetAdapter>,
    pub battery: BatteryInfo,
    pub audio: Vec<String>,
    pub bluetooth: Vec<String>,
    pub elevated: bool,
    pub errors: Vec<String>,
}

impl Inventory {
    pub fn title(&self) -> String {
        let m = self.system.manufacturer.trim();
        let model = self.system.model.trim();
        let generic = |s: &str| {
            let l = s.to_ascii_lowercase();
            l.is_empty() || l.contains("to be filled") || l.contains("system product name") || l == "default string"
        };
        if generic(model) {
            if !self.board.product.is_empty() {
                return format!("{} {}", self.board.manufacturer, self.board.product).trim().to_string();
            }
            return self.system.computer_name.clone();
        }
        if model.to_ascii_lowercase().starts_with(&m.to_ascii_lowercase()) || generic(m) {
            model.to_string()
        } else {
            format!("{m} {model}")
        }
    }

    pub fn primary_adapter(&self) -> Option<&NetAdapter> {
        self.adapters.iter().find(|a| a.connected && !a.gateway.is_empty()).or_else(|| self.adapters.iter().find(|a| a.connected))
    }
}

fn q(inv: &mut Inventory, wql: &str) -> Vec<Row> {
    match wmiq::query(wql) {
        Ok(r) => r,
        Err(e) => {
            inv.errors.push(e);
            Vec::new()
        }
    }
}

fn chassis_name(t: u64) -> (&'static str, bool) {
    match t {
        3 => ("Desktop", false),
        4 => ("Low-profile desktop", false),
        5 => ("Pizza box", false),
        6 => ("Mini tower", false),
        7 => ("Tower", false),
        8 => ("Portable", true),
        9 => ("Laptop", true),
        10 => ("Notebook", true),
        11 => ("Handheld", true),
        12 => ("Docking station", false),
        13 => ("All-in-one", false),
        14 => ("Sub-notebook", true),
        15 => ("Space-saving", false),
        16 => ("Lunch box", false),
        17 => ("Main server chassis", false),
        23 => ("Rack mount", false),
        24 => ("Sealed-case PC", false),
        30 => ("Tablet", true),
        31 => ("Convertible", true),
        32 => ("Detachable", true),
        33 => ("IoT gateway", false),
        34 => ("Embedded PC", false),
        35 => ("Mini PC", false),
        36 => ("Stick PC", false),
        _ => ("", false),
    }
}

pub fn memory_type_name(smbios: u64, legacy: u64) -> String {
    let s = match smbios {
        20 => "DDR",
        21 => "DDR2",
        22 => "DDR2 FB-DIMM",
        24 => "DDR3",
        26 => "DDR4",
        27 => "LPDDR",
        28 => "LPDDR2",
        29 => "LPDDR3",
        30 => "LPDDR4",
        34 => "DDR5",
        35 => "LPDDR5",
        _ => "",
    };
    if !s.is_empty() {
        return s.into();
    }
    match legacy {
        20 => "DDR",
        21 => "DDR2",
        24 => "DDR3",
        26 => "DDR4",
        _ => "",
    }
    .into()
}

fn form_factor_name(f: u64) -> String {
    match f {
        8 => "DIMM",
        12 => "SO-DIMM",
        13 => "SRIMM",
        0 | 1 => "",
        _ => "Other",
    }
    .into()
}

fn read_reg_str(root: &RegKey, path: &str, name: &str) -> String {
    root.open_subkey(path).and_then(|k| k.get_value::<String, _>(name)).unwrap_or_default()
}

fn read_reg_u32(root: &RegKey, path: &str, name: &str) -> Option<u32> {
    root.open_subkey(path).and_then(|k| k.get_value::<u32, _>(name)).ok()
}

fn firmware_type() -> String {
    use windows::Win32::System::SystemInformation::{FIRMWARE_TYPE, FirmwareTypeBios, FirmwareTypeUefi, GetFirmwareType};
    let mut t = FIRMWARE_TYPE::default();
    if unsafe { GetFirmwareType(&mut t) }.is_ok() {
        if t == FirmwareTypeUefi {
            return "UEFI".into();
        }
        if t == FirmwareTypeBios {
            return "Legacy BIOS".into();
        }
    }
    String::new()
}

/// Collects everything. Takes 1–4 s; call from a worker thread.
pub fn collect() -> Inventory {
    let mut inv = Inventory { elevated: crate::util::is_elevated(), ..Default::default() };
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);

    // ── system ──
    if let Some(r) = q(&mut inv, "SELECT Manufacturer, Model, SystemFamily, SystemSKUNumber, Name, Domain, PartOfDomain, UserName, TotalPhysicalMemory FROM Win32_ComputerSystem").first() {
        inv.system.manufacturer = r.s("Manufacturer");
        inv.system.model = r.s("Model");
        inv.system.family = r.s("SystemFamily");
        inv.system.sku = r.s("SystemSKUNumber");
        inv.system.computer_name = r.s("Name");
        inv.system.domain = r.s("Domain");
        inv.system.part_of_domain = r.b("PartOfDomain").unwrap_or(false);
        inv.system.user = r.s("UserName");
        inv.memory.total = r.u("TotalPhysicalMemory").unwrap_or(0);
    }
    if let Some(r) = q(&mut inv, "SELECT IdentifyingNumber, UUID FROM Win32_ComputerSystemProduct").first() {
        inv.system.serial = r.s("IdentifyingNumber");
        inv.system.uuid = r.s("UUID");
    }
    if let Some(r) = q(&mut inv, "SELECT ChassisTypes FROM Win32_SystemEnclosure").first() {
        if let Some(t) = r.arr("ChassisTypes").first().and_then(|v| v.as_u64()) {
            let (n, laptop) = chassis_name(t);
            inv.system.chassis = n.into();
            inv.system.is_laptop = laptop;
        }
    }

    // ── board / BIOS ──
    if let Some(r) = q(&mut inv, "SELECT Manufacturer, Product, Version FROM Win32_BaseBoard").first() {
        inv.board.manufacturer = r.s("Manufacturer");
        inv.board.product = r.s("Product");
        inv.board.version = r.s("Version");
    }
    if let Some(r) = q(&mut inv, "SELECT Manufacturer, SMBIOSBIOSVersion, ReleaseDate FROM Win32_BIOS").first() {
        inv.board.bios_vendor = r.s("Manufacturer");
        inv.board.bios_version = r.s("SMBIOSBIOSVersion");
        inv.board.bios_date = wmi_date(&r.s("ReleaseDate"));
    }
    inv.board.firmware = firmware_type();
    inv.board.secure_boot = read_reg_u32(&hklm, r"SYSTEM\CurrentControlSet\Control\SecureBoot\State", "UEFISecureBootEnabled").map(|v| v != 0);
    inv.board.tpm = match wmiq::query_ns(r"ROOT\CIMV2\Security\MicrosoftTpm", "SELECT SpecVersion, IsEnabled_InitialValue FROM Win32_Tpm") {
        Ok(rows) => match rows.first() {
            Some(r) => {
                let v = r.s("SpecVersion");
                let ver = v.split(',').next().unwrap_or("").trim().to_string();
                if ver.is_empty() { "Present".into() } else { format!("TPM {ver}") }
            }
            None => "Not present".into(),
        },
        Err(_) => {
            if inv.elevated { "Not present".into() } else { "Needs administrator".into() }
        }
    };

    // ── CPU ──
    if let Some(r) = q(&mut inv, "SELECT Name, Manufacturer, NumberOfCores, NumberOfLogicalProcessors, MaxClockSpeed, L2CacheSize, L3CacheSize, SocketDesignation, VirtualizationFirmwareEnabled, Architecture FROM Win32_Processor").first() {
        inv.cpu.name = r.s("Name").split_whitespace().collect::<Vec<_>>().join(" ");
        inv.cpu.manufacturer = r.s("Manufacturer");
        inv.cpu.cores = r.u("NumberOfCores").unwrap_or(0) as u32;
        inv.cpu.threads = r.u("NumberOfLogicalProcessors").unwrap_or(0) as u32;
        inv.cpu.max_mhz = r.u("MaxClockSpeed").unwrap_or(0) as u32;
        inv.cpu.l2_kb = r.u("L2CacheSize").unwrap_or(0) as u32;
        inv.cpu.l3_kb = r.u("L3CacheSize").unwrap_or(0) as u32;
        inv.cpu.socket = r.s("SocketDesignation");
        inv.cpu.virtualization = r.b("VirtualizationFirmwareEnabled");
        inv.cpu.architecture = match r.u("Architecture") {
            Some(0) => "x86",
            Some(5) => "ARM",
            Some(9) => "x64",
            Some(12) => "ARM64",
            _ => "",
        }
        .into();
    }
    let cpu_count = q(&mut inv, "SELECT DeviceID FROM Win32_Processor").len();
    if cpu_count > 1 {
        inv.cpu.name = format!("{} × {}", cpu_count, inv.cpu.name);
    }

    // ── GPUs (VRAM from the registry: AdapterRAM is a 32-bit value and wraps at 4 GB) ──
    let mut vram_by_desc: Vec<(String, u64)> = Vec::new();
    if let Ok(class) = hklm.open_subkey(r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}") {
        for sub in class.enum_keys().flatten() {
            if let Ok(k) = class.open_subkey(&sub) {
                let desc: String = k.get_value("DriverDesc").unwrap_or_default();
                let q64: Option<u64> = k.get_value::<u64, _>("HardwareInformation.qwMemorySize").ok();
                let bin: Option<u64> = k.get_raw_value("HardwareInformation.MemorySize").ok().and_then(|v| {
                    let b = &v.bytes;
                    if b.len() >= 8 {
                        Some(u64::from_le_bytes(b[..8].try_into().ok()?))
                    } else if b.len() >= 4 {
                        Some(u32::from_le_bytes(b[..4].try_into().ok()?) as u64)
                    } else {
                        None
                    }
                });
                if let Some(v) = q64.or(bin).filter(|v| *v > 0) {
                    vram_by_desc.push((desc, v));
                }
            }
        }
    }
    for r in q(&mut inv, "SELECT Name, AdapterRAM, DriverVersion, DriverDate, CurrentHorizontalResolution, CurrentVerticalResolution, CurrentRefreshRate, PNPDeviceID, Status FROM Win32_VideoController") {
        let name = r.s("Name");
        let reg_vram = vram_by_desc.iter().find(|(d, _)| d == &name).map(|(_, v)| *v);
        let (w, h) = (r.u("CurrentHorizontalResolution"), r.u("CurrentVerticalResolution"));
        inv.gpus.push(GpuInfo {
            vram: reg_vram.or(r.u("AdapterRAM").filter(|v| *v > 0)),
            driver_version: r.s("DriverVersion"),
            driver_date: wmi_date(&r.s("DriverDate")),
            resolution: match (w, h) {
                (Some(w), Some(h)) if w > 0 => format!("{w} × {h}"),
                _ => String::new(),
            },
            refresh_hz: r.u("CurrentRefreshRate").filter(|v| *v > 1).map(|v| v as u32),
            pnp_id: r.s("PNPDeviceID"),
            status: r.s("Status"),
            name,
        });
    }
    for r in wmiq::query_or_empty(r"ROOT\WMI", "SELECT UserFriendlyName, ManufacturerName, YearOfManufacture FROM WmiMonitorID") {
        let name = r.get("UserFriendlyName").map(|v| v.as_u16_text()).unwrap_or_default();
        inv.monitors.push(MonitorInfo {
            name: if name.is_empty() { "Generic monitor".into() } else { name },
            manufacturer: r.get("ManufacturerName").map(|v| v.as_u16_text()).unwrap_or_default(),
            year: r.u("YearOfManufacture").map(|v| v as u32).filter(|v| *v > 1990),
        });
    }

    // ── memory ──
    for r in q(&mut inv, "SELECT Capacity, Speed, ConfiguredClockSpeed, Manufacturer, PartNumber, SerialNumber, DeviceLocator, BankLabel, FormFactor, SMBIOSMemoryType, MemoryType, ConfiguredVoltage FROM Win32_PhysicalMemory") {
        inv.memory.modules.push(RamModule {
            slot: r.s("DeviceLocator"),
            bank: r.s("BankLabel"),
            capacity: r.u("Capacity").unwrap_or(0),
            speed_mhz: r.u("Speed").filter(|v| *v > 0).map(|v| v as u32),
            configured_mhz: r.u("ConfiguredClockSpeed").filter(|v| *v > 0).map(|v| v as u32),
            manufacturer: r.s("Manufacturer"),
            part_number: r.s("PartNumber"),
            serial: r.s("SerialNumber"),
            kind: memory_type_name(r.u("SMBIOSMemoryType").unwrap_or(0), r.u("MemoryType").unwrap_or(0)),
            form_factor: form_factor_name(r.u("FormFactor").unwrap_or(0)),
            voltage_mv: r.u("ConfiguredVoltage").filter(|v| *v > 0).map(|v| v as u32),
        });
    }
    let mut slots = 0u64;
    let mut maxcap = 0u64;
    for r in q(&mut inv, "SELECT MemoryDevices, MaxCapacityEx, MaxCapacity, Use FROM Win32_PhysicalMemoryArray") {
        if r.u("Use") == Some(3) || r.u("Use").is_none() {
            slots += r.u("MemoryDevices").unwrap_or(0);
            maxcap += r.u("MaxCapacityEx").or_else(|| r.u("MaxCapacity")).unwrap_or(0) * 1024;
        }
    }
    inv.memory.slots = (slots > 0).then_some(slots as u32);
    inv.memory.max_capacity = (maxcap > 0).then_some(maxcap);
    let module_sum: u64 = inv.memory.modules.iter().map(|m| m.capacity).sum();
    if module_sum > 0 {
        inv.memory.total = module_sum;
    }

    // ── disks ──
    collect_disks(&mut inv);

    // ── OS ──
    if let Some(r) = q(&mut inv, "SELECT Caption, Version, BuildNumber, OSArchitecture, InstallDate, LastBootUpTime, SystemDrive, Locale FROM Win32_OperatingSystem").first() {
        inv.os.caption = r.s("Caption").trim_start_matches("Microsoft ").to_string();
        inv.os.version = r.s("Version");
        inv.os.build = r.s("BuildNumber");
        inv.os.architecture = r.s("OSArchitecture");
        inv.os.install_date = wmi_date(&r.s("InstallDate"));
        inv.os.last_boot = crate::util::wmi_datetime(&r.s("LastBootUpTime")).map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
        inv.os.system_drive = r.s("SystemDrive");
        inv.os.locale = r.s("Locale");
    }
    let cv = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    inv.os.display_version = read_reg_str(&hklm, cv, "DisplayVersion");
    if inv.os.display_version.is_empty() {
        inv.os.display_version = read_reg_str(&hklm, cv, "ReleaseId");
    }
    inv.os.ubr = read_reg_u32(&hklm, cv, "UBR");
    // Windows 11 still reports "Windows 10" in ProductName; WMI Caption is right, so it is used above.
    if let Some(r) = q(&mut inv, "SELECT InstalledOn FROM Win32_QuickFixEngineering").iter().filter_map(|r| {
        let s = r.s("InstalledOn");
        // M/D/YYYY on all locales (WMI returns it in en-US form)
        let p: Vec<&str> = s.split('/').collect();
        if p.len() == 3 {
            Some(format!("{:0>4}-{:0>2}-{:0>2}", p[2], p[0], p[1]))
        } else {
            None
        }
    }).max() {
        inv.os.last_update = r;
    }
    inv.os.license = match wmiq::query("SELECT LicenseStatus, Description FROM SoftwareLicensingProduct WHERE PartialProductKey IS NOT NULL AND ApplicationID='55c92734-d682-4d71-983e-d6ec3f16059f'") {
        Ok(rows) => match rows.first() {
            Some(r) => {
                let channel = r.s("Description");
                let ch = if channel.contains("RETAIL") {
                    " · Retail"
                } else if channel.contains("OEM") {
                    " · OEM"
                } else if channel.contains("VOLUME") {
                    " · Volume"
                } else {
                    ""
                };
                match r.u("LicenseStatus") {
                    Some(1) => format!("Licensed{ch}"),
                    Some(0) => "Unlicensed".into(),
                    Some(2) | Some(3) | Some(4) => "Grace period".into(),
                    Some(5) => "Notification mode".into(),
                    _ => "Unknown".into(),
                }
            }
            None => "Unknown".into(),
        },
        Err(_) => String::new(),
    };

    // ── network adapters ──
    let configs = q(&mut inv, "SELECT Index, IPAddress, DefaultIPGateway, DNSServerSearchOrder, DHCPEnabled, IPEnabled FROM Win32_NetworkAdapterConfiguration WHERE IPEnabled = TRUE");
    for r in q(&mut inv, "SELECT Name, NetConnectionID, MACAddress, NetConnectionStatus, Speed, AdapterType, Index, PhysicalAdapter, PNPDeviceID FROM Win32_NetworkAdapter WHERE PhysicalAdapter = TRUE") {
        let pnp = r.s("PNPDeviceID");
        if pnp.starts_with("ROOT\\") || pnp.starts_with("SWD\\") {
            continue; // virtual adapters
        }
        let index = r.u("Index").map(|v| v as u32);
        let cfg = configs.iter().find(|c| c.u("Index").map(|v| v as u32) == index);
        let ips: Vec<String> = cfg.map(|c| c.arr("IPAddress").iter().map(|v| v.as_str()).collect()).unwrap_or_default();
        let name = r.s("Name");
        let lname = name.to_ascii_lowercase();
        let kind = if lname.contains("wi-fi") || lname.contains("wireless") || lname.contains("wlan") || lname.contains("802.11") {
            "Wi-Fi"
        } else if lname.contains("bluetooth") {
            "Bluetooth"
        } else {
            "Ethernet"
        };
        let status = r.u("NetConnectionStatus").unwrap_or(0);
        inv.adapters.push(NetAdapter {
            connection_id: r.s("NetConnectionID"),
            mac: r.s("MACAddress"),
            connected: status == 2,
            status: match status {
                0 => "Disconnected",
                1 => "Connecting",
                2 => "Connected",
                3 => "Disconnecting",
                4 => "Hardware not present",
                5 => "Hardware disabled",
                6 => "Hardware malfunction",
                7 => "Media disconnected",
                8 => "Authenticating",
                11 => "Invalid address",
                12 => "Credentials required",
                _ => "Unknown",
            }
            .into(),
            speed_bps: r.u("Speed").filter(|v| *v > 0 && *v < u64::MAX / 2),
            kind: kind.into(),
            ipv4: ips.iter().filter(|i| i.contains('.')).cloned().collect(),
            ipv6: ips.iter().filter(|i| i.contains(':')).cloned().collect(),
            gateway: cfg.map(|c| c.arr("DefaultIPGateway").iter().map(|v| v.as_str()).collect()).unwrap_or_default(),
            dns: cfg.map(|c| c.arr("DNSServerSearchOrder").iter().map(|v| v.as_str()).collect()).unwrap_or_default(),
            dhcp: cfg.and_then(|c| c.b("DHCPEnabled")),
            index,
            name,
        });
    }
    inv.adapters.sort_by_key(|a| (!a.connected, a.kind != "Ethernet"));

    // ── battery ──
    let wb = q(&mut inv, "SELECT Name, DesignVoltage, Chemistry FROM Win32_Battery");
    if let Some(r) = wb.first() {
        inv.battery.present = true;
        inv.battery.name = r.s("Name");
        // Many batteries report their present voltage as DesignVoltage. Read the present one too: a "design" value
        // equal to it is not the nominal voltage, and comparing against it would hide a low battery.
        let now_mv = wmiq::query_ns(r"ROOT\WMI", "SELECT Voltage FROM BatteryStatus").ok().and_then(|rows| rows.first().and_then(|r| r.u("Voltage")));
        inv.battery.design_voltage_mv = nominal_voltage_mv(r.u("DesignVoltage"), now_mv);
        inv.battery.chemistry = match r.u("Chemistry") {
            Some(3) => "Lead acid",
            Some(4) => "Nickel cadmium",
            Some(5) => "Nickel metal hydride",
            Some(6) => "Lithium-ion",
            Some(8) => "Lithium polymer",
            _ => "",
        }
        .into();
        if let Some(s) = wmiq::query_or_empty(r"ROOT\WMI", "SELECT DesignedCapacity, ManufactureName, DeviceName, SerialNumber FROM BatteryStaticData").first() {
            inv.battery.design_mwh = s.u("DesignedCapacity").filter(|v| *v > 0);
            inv.battery.manufacturer = s.s("ManufactureName");
            let dn = s.s("DeviceName");
            if !dn.is_empty() {
                inv.battery.name = dn;
            }
            inv.battery.serial = s.s("SerialNumber");
        }
        if let Some(s) = wmiq::query_or_empty(r"ROOT\WMI", "SELECT FullChargedCapacity FROM BatteryFullChargedCapacity").first() {
            inv.battery.full_mwh = s.u("FullChargedCapacity").filter(|v| *v > 0);
        }
        if let Some(s) = wmiq::query_or_empty(r"ROOT\WMI", "SELECT CycleCount FROM BatteryCycleCount").first() {
            inv.battery.cycles = s.u("CycleCount").filter(|v| *v > 0);
        }
    }

    // ── audio / bluetooth ──
    inv.audio = q(&mut inv, "SELECT Name FROM Win32_SoundDevice").iter().map(|r| r.s("Name")).filter(|s| !s.is_empty()).collect();
    inv.bluetooth = wmiq::query_or_empty(r"ROOT\CIMV2", "SELECT Name FROM Win32_PnPEntity WHERE PNPClass = 'Bluetooth'")
        .iter()
        .map(|r| r.s("Name"))
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l.contains("adapter") || l.contains("radio") || l.contains("wireless bluetooth") || (l.contains("bluetooth") && (l.contains("intel") || l.contains("realtek") || l.contains("qualcomm") || l.contains("mediatek")))
        })
        .collect();

    inv
}

fn collect_disks(inv: &mut Inventory) {
    let storage_ns = r"ROOT\Microsoft\Windows\Storage";
    // MSFT_PhysicalDisk: DeviceId = disk number; MediaType 3 = HDD, 4 = SSD, 5 = SCM; BusType 7 = USB, 11 = SATA, 17 = NVMe
    let msft = wmiq::query_or_empty(storage_ns, "SELECT DeviceId, MediaType, BusType, HealthStatus, SpindleSpeed, FirmwareVersion FROM MSFT_PhysicalDisk");
    let parts = wmiq::query_or_empty(storage_ns, "SELECT DiskNumber, DriveLetter, Size FROM MSFT_Partition");
    let vols = wmiq::query_or_empty(r"ROOT\CIMV2", "SELECT DeviceID, FreeSpace, Size, VolumeName, FileSystem FROM Win32_LogicalDisk");
    let rows = q(inv, "SELECT Index, Model, SerialNumber, Size, InterfaceType, MediaType, FirmwareRevision, PNPDeviceID, DeviceID, Status FROM Win32_DiskDrive");
    for r in rows {
        let index = r.u("Index").unwrap_or(0) as u32;
        let m = msft.iter().find(|m| m.s("DeviceId") == index.to_string());
        let bus_code = m.and_then(|m| m.u("BusType"));
        let bus = match bus_code {
            Some(1) => "SCSI",
            Some(3) => "ATA",
            Some(7) => "USB",
            Some(8) => "RAID",
            Some(10) => "SAS",
            Some(11) => "SATA",
            Some(12) => "SD",
            Some(13) => "MMC",
            Some(17) => "NVMe",
            Some(15) => "File-backed virtual",
            Some(14) => "Virtual",
            _ => "",
        }
        .to_string();
        let media_code = m.and_then(|m| m.u("MediaType"));
        let rpm = m.and_then(|m| m.u("SpindleSpeed")).filter(|v| *v > 0 && *v < 30000).map(|v| v as u32);
        let model = r.s("Model");
        let interface = r.s("InterfaceType");
        let kind = if bus == "NVMe" {
            "NVMe SSD"
        } else if bus == "USB" || interface == "USB" {
            if model.to_ascii_lowercase().contains("flash") || model.to_ascii_lowercase().contains("stick") { "USB stick" } else { "External drive" }
        } else if media_code == Some(4) {
            "SATA SSD"
        } else if media_code == Some(3) || rpm.is_some() {
            "HDD"
        } else if model.to_ascii_lowercase().contains("ssd") {
            "SATA SSD"
        } else {
            "Unknown"
        };
        let health = match m.and_then(|m| m.u("HealthStatus")) {
            Some(0) => "Healthy",
            Some(1) => "Warning",
            Some(2) => "Unhealthy",
            _ => "",
        };
        let mut partitions: Vec<PartitionInfo> = parts
            .iter()
            .filter(|p| p.u("DiskNumber") == Some(index as u64))
            .filter_map(|p| {
                let letter = match p.get("DriveLetter") {
                    Some(crate::wmiq::WVal::Str(s)) => s.chars().next(),
                    Some(v) => v.as_u64().and_then(|c| char::from_u32(c as u32)),
                    None => None,
                }
                .filter(|c| c.is_ascii_alphabetic())?;
                let id = format!("{letter}:");
                let v = vols.iter().find(|v| v.s("DeviceID") == id);
                Some(PartitionInfo {
                    letter: id,
                    size: v.and_then(|v| v.u("Size")).or_else(|| p.u("Size")).unwrap_or(0),
                    free: v.and_then(|v| v.u("FreeSpace")),
                    label: v.map(|v| v.s("VolumeName")).unwrap_or_default(),
                    fs: v.map(|v| v.s("FileSystem")).unwrap_or_default(),
                })
            })
            .collect();
        partitions.sort_by(|a, b| a.letter.cmp(&b.letter));
        inv.disks.push(DiskInfo {
            index,
            serial: r.s("SerialNumber").trim().to_string(),
            size: r.u("Size").unwrap_or(0),
            kind: kind.into(),
            bus: if bus.is_empty() { interface.clone() } else { bus },
            interface,
            media: r.s("MediaType"),
            firmware: {
                let f = r.s("FirmwareRevision");
                if f.is_empty() { m.map(|m| m.s("FirmwareVersion")).unwrap_or_default() } else { f }
            },
            health_status: health.into(),
            rpm,
            device_path: or_dash(&r.s("DeviceID")),
            partitions,
            model,
        });
    }
    inv.disks.sort_by_key(|d| d.index);
}

/// The battery's nominal voltage, or None when Windows' "design voltage" is really the present one (within 50 mV
/// of the voltage measured at the same moment) or missing.
pub fn nominal_voltage_mv(design_mv: Option<u64>, now_mv: Option<u64>) -> Option<u64> {
    let d = design_mv.filter(|v| *v > 0)?;
    if now_mv.is_some_and(|n| n.abs_diff(d) <= 50) { None } else { Some(d) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn design_voltage_equal_to_the_present_one_is_not_nominal() {
        assert_eq!(super::nominal_voltage_mv(Some(16_962), Some(16_962)), None);
        assert_eq!(super::nominal_voltage_mv(Some(16_962), Some(16_930)), None);
        assert_eq!(super::nominal_voltage_mv(Some(15_360), Some(16_962)), Some(15_360));
        assert_eq!(super::nominal_voltage_mv(Some(15_360), None), Some(15_360));
        assert_eq!(super::nominal_voltage_mv(Some(0), Some(16_962)), None);
    }
}
