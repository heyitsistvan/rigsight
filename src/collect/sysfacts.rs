// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The facts the System Information page shows that the startup inventory does not read: the screens as Windows
//! arranges them, the protections (antivirus, firewall, TPM, BitLocker), the power plan's screen and sleep timers and the
//! USB devices. Everything is a read-only query that needs no administrator rights, except BitLocker, which stays unknown
//! without them. Call from a worker thread (WMI).

use crate::wmiq::{self, RowExt};
use winreg::RegKey;
use winreg::enums::HKEY_LOCAL_MACHINE;

#[derive(Clone, Debug, Default)]
pub struct Screen {
    /// The number Windows gives the display (`\\.\DISPLAY2` → 2), as in Settings → Display; 0 when it has none.
    pub number: u32,
    /// The model name the monitor reports, empty when it reports none.
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub hz: Option<u32>,
    /// Left edge on the Windows desktop, to order the screens as they are arranged.
    pub x: i32,
    pub primary: bool,
    /// Image size in cm as the monitor reports it; 0 = not reported.
    pub width_cm: u32,
    pub height_cm: u32,
    /// `WmiMonitorConnectionParams.VideoOutputTechnology`; None when the monitor could not be matched.
    pub technology: Option<u32>,
}

impl Screen {
    /// The device's own panel (laptop, all-in-one): internal, LVDS, embedded DisplayPort or embedded UDI.
    pub fn built_in(&self) -> bool {
        matches!(self.technology, Some(6 | 11 | 13 | 0x8000_0000))
    }

    /// The cable the monitor is connected with; empty for the built-in panel and for unknown codes.
    pub fn connection(&self) -> &'static str {
        match self.technology {
            Some(0) => "VGA",
            Some(4) => "DVI",
            Some(5) => "HDMI",
            Some(10) => "DisplayPort",
            Some(15) => "Miracast",
            _ => "",
        }
    }

    /// Diagonal in inches from the reported image size.
    pub fn diagonal_in(&self) -> Option<f64> {
        (self.width_cm > 0 && self.height_cm > 0).then(|| ((self.width_cm.pow(2) + self.height_cm.pow(2)) as f64).sqrt() / 2.54)
    }
}

#[derive(Clone, Debug)]
pub struct Antivirus {
    pub name: String,
    pub enabled: bool,
    pub up_to_date: bool,
}

impl Antivirus {
    /// `AntiVirusProduct.productState`: the middle byte says whether protection is on, the low one whether the
    /// signatures are up to date (0 = current).
    fn from_state(name: String, state: u64) -> Self {
        Antivirus { name, enabled: (state >> 12) & 0xF == 1, up_to_date: (state >> 4) & 0xF == 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tpm {
    /// The TPM specification version ("2.0", "1.2"); empty when TBS reports another value.
    Present(&'static str),
    Absent,
}

#[derive(Clone, Debug, Default)]
pub struct PowerFacts {
    /// The active power plan's name as Windows shows it; empty when it could not be read.
    pub plan: String,
    /// Seconds, 0 = never; on mains (ac) and on battery (dc).
    pub screen_off_ac: Option<u32>,
    pub screen_off_dc: Option<u32>,
    pub sleep_ac: Option<u32>,
    pub sleep_dc: Option<u32>,
    pub fast_startup: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct SysFacts {
    pub screens: Vec<Screen>,
    /// The products registered in Windows Security; None when it could not be asked (Windows Server, WMI error).
    pub antivirus: Option<Vec<Antivirus>>,
    pub firewall: Option<bool>,
    pub tpm: Option<Tpm>,
    /// The Windows drive is protected by BitLocker; None without administrator rights or on editions without it.
    pub bitlocker: Option<bool>,
    pub power: PowerFacts,
    /// Names of the USB devices, without root hubs, host controllers and Bluetooth (which has its own place).
    pub usb: Vec<String>,
}

impl SysFacts {
    /// The antivirus actually protecting the PC: the first one that is on (Defender stays listed, switched off, when
    /// another product is installed); with none on, the first listed.
    pub fn active_antivirus(&self) -> Option<&Antivirus> {
        let list = self.antivirus.as_ref()?;
        list.iter().find(|a| a.enabled).or_else(|| list.first())
    }
}

/// Reads everything; a part that cannot be read stays empty / None.
pub fn collect() -> SysFacts {
    SysFacts {
        screens: screens(),
        antivirus: antivirus(),
        firewall: firewall(),
        tpm: tpm(),
        bitlocker: bitlocker(),
        power: power(),
        usb: usb_devices(),
    }
}

// ───────────────────────────── screens ─────────────────────────────

// The display enumeration functions live in the `Win32_Graphics_Gdi` part of the `windows` crate, which this build does
// not include; the two calls and their structures are declared here instead (layouts from wingdi.h). Fields Windows
// fills but this code never reads keep a leading underscore.

#[repr(C)]
struct DisplayDevice {
    _cb: u32,
    device_name: [u16; 32],
    _device_string: [u16; 128],
    state_flags: u32,
    device_id: [u16; 128],
    _device_key: [u16; 128],
}

impl DisplayDevice {
    fn new() -> Self {
        DisplayDevice { _cb: size_of::<Self>() as u32, device_name: [0; 32], _device_string: [0; 128], state_flags: 0, device_id: [0; 128], _device_key: [0; 128] }
    }
}

/// DEVMODEW, with the display branch of its union (position, orientation, fixed output).
#[repr(C)]
struct DevMode {
    _device_name: [u16; 32],
    _spec_version: u16,
    _driver_version: u16,
    _size: u16,
    _driver_extra: u16,
    _fields: u32,
    position_x: i32,
    _position_y: i32,
    _orientation_and_fixed_output: [u32; 2],
    _color_duplex_y_resolution_tt_option_collate: [i16; 5],
    _form_name: [u16; 32],
    _log_pixels: u16,
    _bits_per_pel: u32,
    pels_width: u32,
    pels_height: u32,
    _display_flags: u32,
    display_frequency: u32,
    _icm_media_dither_reserved_panning: [u32; 8],
}

impl DevMode {
    fn new() -> Self {
        // SAFETY: DEVMODEW is plain old data; all-zero is its documented initial state before dmSize is set.
        let mut dm: DevMode = unsafe { std::mem::zeroed() };
        dm._size = size_of::<Self>() as u16;
        dm
    }
}

#[link(name = "user32", kind = "raw-dylib")]
unsafe extern "system" {
    fn EnumDisplayDevicesW(device: *const u16, dev_num: u32, display_device: *mut DisplayDevice, flags: u32) -> i32;
    fn EnumDisplaySettingsW(device_name: *const u16, mode_num: u32, dev_mode: *mut DevMode) -> i32;
}

const ATTACHED_TO_DESKTOP: u32 = 0x1;
const PRIMARY_DEVICE: u32 = 0x4;
const MIRRORING_DRIVER: u32 = 0x8;
const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x1;
const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;

fn wide_text(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

/// `\\?\DISPLAY#BOE0000#4&1a2b3c&0&UID256#{guid}` (monitor interface) → `DISPLAY\BOE0000\4&1a2b3c&0&UID256`, the form
/// the WMI monitor classes use in `InstanceName` (there followed by `_0`).
fn instance_of_interface(path: &str) -> String {
    let p = path.trim_start_matches(r"\\?\");
    p.split('#').take(3).collect::<Vec<_>>().join("\\").to_ascii_uppercase()
}

fn instance_of_wmi(name: &str) -> String {
    let n = name.trim().to_ascii_uppercase();
    match n.rsplit_once('_') {
        Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => head.to_string(),
        _ => n,
    }
}

/// What the WMI monitor classes say about one monitor, keyed by instance.
#[derive(Default)]
struct MonitorWmi {
    name: String,
    width_cm: u32,
    height_cm: u32,
    technology: Option<u32>,
}

fn monitors_wmi() -> Vec<(String, MonitorWmi)> {
    let mut out: Vec<(String, MonitorWmi)> = Vec::new();
    fn entry<'a>(out: &'a mut Vec<(String, MonitorWmi)>, key: String) -> &'a mut MonitorWmi {
        if let Some(i) = out.iter().position(|(k, _)| *k == key) {
            return &mut out[i].1;
        }
        out.push((key, MonitorWmi::default()));
        &mut out.last_mut().expect("just pushed").1
    }
    for r in wmiq::query_or_empty(r"ROOT\WMI", "SELECT InstanceName, MaxHorizontalImageSize, MaxVerticalImageSize FROM WmiMonitorBasicDisplayParams") {
        let m = entry(&mut out, instance_of_wmi(&r.s("InstanceName")));
        m.width_cm = r.u("MaxHorizontalImageSize").unwrap_or(0) as u32;
        m.height_cm = r.u("MaxVerticalImageSize").unwrap_or(0) as u32;
    }
    for r in wmiq::query_or_empty(r"ROOT\WMI", "SELECT InstanceName, VideoOutputTechnology FROM WmiMonitorConnectionParams") {
        // 0x80000000 (internal) may arrive as a negative 32-bit number
        let tech = r.i("VideoOutputTechnology").map(|v| (v & 0xFFFF_FFFF) as u32);
        entry(&mut out, instance_of_wmi(&r.s("InstanceName"))).technology = tech;
    }
    for r in wmiq::query_or_empty(r"ROOT\WMI", "SELECT InstanceName, UserFriendlyName FROM WmiMonitorID") {
        let name = r.get("UserFriendlyName").map(|v| v.as_u16_text()).unwrap_or_default();
        entry(&mut out, instance_of_wmi(&r.s("InstanceName"))).name = name;
    }
    out
}

/// The screens attached to the desktop, with their current mode, ordered left to right.
fn screens() -> Vec<Screen> {
    let wmi = monitors_wmi();
    let mut out = Vec::new();
    for i in 0..32 {
        let mut dd = DisplayDevice::new();
        // SAFETY: `dd` is a correctly sized DISPLAY_DEVICEW with `cb` set; a null device name enumerates the adapters.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        if dd.state_flags & ATTACHED_TO_DESKTOP == 0 || dd.state_flags & MIRRORING_DRIVER != 0 {
            continue;
        }
        let mut dm = DevMode::new();
        // SAFETY: `device_name` is the NUL-terminated name Windows just returned; `dm` has dmSize set.
        if unsafe { EnumDisplaySettingsW(dd.device_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } == 0 || dm.pels_width == 0 {
            continue;
        }
        let mut mon = DisplayDevice::new();
        // SAFETY: as above; asking for the first monitor on this output, by its interface path.
        let has_monitor = unsafe { EnumDisplayDevicesW(dd.device_name.as_ptr(), 0, &mut mon, EDD_GET_DEVICE_INTERFACE_NAME) } != 0;
        let key = if has_monitor { instance_of_interface(&wide_text(&mon.device_id)) } else { String::new() };
        let found = wmi.iter().find(|(k, _)| !key.is_empty() && *k == key).map(|(_, m)| m).or_else(|| {
            // one monitor on each side: they are the same one even when the paths differ in form
            (wmi.len() == 1 && has_monitor).then(|| &wmi[0].1)
        });
        let device = wide_text(&dd.device_name);
        out.push(Screen {
            number: device.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(0),
            name: found.map(|m| m.name.clone()).unwrap_or_default(),
            width: dm.pels_width,
            height: dm.pels_height,
            hz: (dm.display_frequency > 1).then_some(dm.display_frequency),
            x: dm.position_x,
            primary: dd.state_flags & PRIMARY_DEVICE != 0,
            width_cm: found.map(|m| m.width_cm).unwrap_or(0),
            height_cm: found.map(|m| m.height_cm).unwrap_or(0),
            technology: found.and_then(|m| m.technology),
        });
    }
    out.sort_by_key(|s| s.x);
    out
}

// ───────────────────────────── protection ─────────────────────────────

fn antivirus() -> Option<Vec<Antivirus>> {
    let rows = wmiq::query_ns(r"ROOT\SecurityCenter2", "SELECT displayName, productState FROM AntiVirusProduct").ok()?;
    Some(
        rows.iter()
            .map(|r| Antivirus::from_state(r.s("displayName"), r.u("productState").unwrap_or(0)))
            .filter(|a| !a.name.is_empty())
            .collect(),
    )
}

fn reg_u32(hklm: &RegKey, path: &str, name: &str) -> Option<u32> {
    hklm.open_subkey(path).and_then(|k| k.get_value::<u32, _>(name)).ok()
}

/// A firewall product registered in Windows Security replaces Windows Firewall; otherwise Windows Firewall must be on
/// for every network profile, a group policy value taking precedence over the local one.
fn firewall() -> Option<bool> {
    if let Ok(rows) = wmiq::query_ns(r"ROOT\SecurityCenter2", "SELECT productState FROM FirewallProduct")
        && !rows.is_empty()
    {
        return Some(rows.iter().any(|r| {
            let s = r.u("productState").unwrap_or(0);
            (s >> 12) & 0xF == 1 || (s >> 4) & 0xF == 1
        }));
    }
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let mut seen = false;
    let mut all_on = true;
    for profile in ["DomainProfile", "StandardProfile", "PublicProfile"] {
        let policy = reg_u32(&hklm, &format!(r"SOFTWARE\Policies\Microsoft\WindowsFirewall\{profile}"), "EnableFirewall");
        let local = reg_u32(&hklm, &format!(r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\{profile}"), "EnableFirewall");
        if let Some(v) = policy.or(local) {
            seen = true;
            all_on &= v != 0;
        }
    }
    seen.then_some(all_on)
}

#[repr(C)]
#[derive(Default)]
struct TpmDeviceInfo {
    _struct_version: u32,
    tpm_version: u32,
    _tpm_interface_type: u32,
    _tpm_imp_revision: u32,
}

// TBS (`Win32_System_TpmBaseServices`) is not part of this build's `windows` features either. Unlike the Win32_Tpm WMI
// class, Tbsi_GetDeviceInfo needs no administrator rights.
#[link(name = "tbs", kind = "raw-dylib")]
unsafe extern "system" {
    fn Tbsi_GetDeviceInfo(size: u32, info: *mut TpmDeviceInfo) -> u32;
}

const TBS_E_TPM_NOT_FOUND: u32 = 0x8028_400F;

fn tpm() -> Option<Tpm> {
    let mut info = TpmDeviceInfo { _struct_version: 1, ..Default::default() };
    // SAFETY: `info` is a TPM_DEVICE_INFO and the size passed is its size.
    match unsafe { Tbsi_GetDeviceInfo(size_of::<TpmDeviceInfo>() as u32, &mut info) } {
        0 => Some(Tpm::Present(match info.tpm_version {
            1 => "1.2",
            2 => "2.0",
            _ => "",
        })),
        TBS_E_TPM_NOT_FOUND => Some(Tpm::Absent),
        _ => None,
    }
}

/// BitLocker on the Windows drive (`Win32_EncryptableVolume.ProtectionStatus`, 1 = protected, 0 = not). The class only
/// answers administrators, so it is not asked otherwise.
fn bitlocker() -> Option<bool> {
    if !crate::util::is_elevated() {
        return None;
    }
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let rows = wmiq::query_ns(r"ROOT\CIMV2\Security\MicrosoftVolumeEncryption", "SELECT DriveLetter, ProtectionStatus FROM Win32_EncryptableVolume").ok()?;
    let r = rows.iter().find(|r| r.s("DriveLetter").eq_ignore_ascii_case(drive.trim_end_matches('\\')))?;
    match r.u("ProtectionStatus") {
        Some(1) => Some(true),
        Some(0) => Some(false),
        _ => None,
    }
}

// ───────────────────────────── power ─────────────────────────────

fn power() -> PowerFacts {
    use windows::Win32::System::Power::{PowerReadACValueIndex, PowerReadDCValueIndex};
    use windows::Win32::System::SystemServices::{GUID_SLEEP_SUBGROUP, GUID_STANDBY_TIMEOUT, GUID_VIDEO_POWERDOWN_TIMEOUT, GUID_VIDEO_SUBGROUP};
    use windows::core::GUID;
    let plans = crate::collect::power::plans().unwrap_or_default();
    let Some(active) = plans.iter().find(|p| p.active) else {
        return PowerFacts { fast_startup: crate::collect::power::settings().fast_startup, ..Default::default() };
    };
    let scheme = active.guid;
    // the effective value: the user's setting, or the plan's default when the user never changed it
    let read = |sub: &GUID, setting: &GUID, ac: bool| -> Option<u32> {
        let mut v = 0u32;
        // SAFETY: the GUID pointers are valid for the call and `v` receives the value.
        let rc = unsafe {
            if ac {
                PowerReadACValueIndex(None, Some(&scheme), Some(sub), Some(setting), &mut v).0
            } else {
                PowerReadDCValueIndex(None, Some(&scheme), Some(sub), Some(setting), &mut v)
            }
        };
        (rc == 0).then_some(v)
    };
    PowerFacts {
        plan: active.name.clone(),
        screen_off_ac: read(&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT, true),
        screen_off_dc: read(&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT, false),
        sleep_ac: read(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT, true),
        sleep_dc: read(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT, false),
        fast_startup: crate::collect::power::settings().fast_startup,
    }
}

// ───────────────────────────── USB ─────────────────────────────

fn usb_devices() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in wmiq::query_or_empty(r"ROOT\CIMV2", r"SELECT Name FROM Win32_PnPEntity WHERE PNPDeviceID LIKE 'USB\\%'") {
        let name = r.s("Name");
        let l = name.to_ascii_lowercase();
        if name.is_empty() || l.contains("root hub") || l.contains("usb host") || l.contains("bluetooth") || out.contains(&name) {
            continue;
        }
        out.push(name);
    }
    out.truncate(30);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_structures_have_their_c_sizes() {
        assert_eq!(size_of::<DisplayDevice>(), 840);
        assert_eq!(size_of::<DevMode>(), 220);
        assert_eq!(size_of::<TpmDeviceInfo>(), 16);
    }

    #[test]
    fn monitor_paths_match_wmi_instances() {
        let iface = r"\\?\DISPLAY#ABC1234#4&1a2b3c4d&0&UID265988#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let wmi = r"DISPLAY\ABC1234\4&1a2b3c4d&0&UID265988_0";
        assert_eq!(instance_of_interface(iface), instance_of_wmi(wmi));
        assert_eq!(instance_of_wmi("DISPLAY\\X\\Y"), "DISPLAY\\X\\Y");
    }

    #[test]
    fn antivirus_state_bytes() {
        // on and current, off, on with old signatures
        let a = Antivirus::from_state("A".into(), 0x06_11_00);
        assert!(a.enabled && a.up_to_date);
        let b = Antivirus::from_state("B".into(), 0x06_01_00);
        assert!(!b.enabled);
        let c = Antivirus::from_state("C".into(), 0x06_10_10);
        assert!(c.enabled && !c.up_to_date);
        let f = SysFacts { antivirus: Some(vec![b.clone(), c.clone()]), ..Default::default() };
        assert_eq!(f.active_antivirus().map(|a| a.name.as_str()), Some("C"));
        let none_on = SysFacts { antivirus: Some(vec![b]), ..Default::default() };
        assert_eq!(none_on.active_antivirus().map(|a| a.name.as_str()), Some("B"));
    }

    #[test]
    fn screen_connection_and_size() {
        let s = Screen { width_cm: 60, height_cm: 34, technology: Some(5), ..Default::default() };
        assert_eq!(s.connection(), "HDMI");
        assert!(!s.built_in());
        assert!((s.diagonal_in().unwrap() - 27.15).abs() < 0.05);
        let panel = Screen { technology: Some(0x8000_0000), ..Default::default() };
        assert!(panel.built_in());
        assert_eq!(panel.connection(), "");
        assert_eq!(panel.diagonal_in(), None);
    }
}
