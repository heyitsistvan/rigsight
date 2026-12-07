// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Devices with a problem code (Device Manager's yellow marks) and the installed drivers, with an age flag.

use crate::util::wmi_datetime;
use crate::wmiq::{self, RowExt};
use chrono::NaiveDate;

/// A device Windows reports a problem for.
#[derive(Clone, Debug)]
pub struct DeviceProblem {
    pub name: String,
    pub class: String,
    pub error_code: u32,
    pub error_text: String,
    pub device_id: String,
}

/// Device Manager problem codes (CM_PROB_*), as Microsoft describes them.
pub fn problem_text(code: u32) -> &'static str {
    match code {
        1 => "This device is not configured correctly.",
        2 => "Windows cannot load the driver for this device.",
        3 => "The driver for this device might be corrupted, or the system may be low on memory.",
        4 => "This device is not working properly: one of its drivers or the registry might be corrupted.",
        5 => "The driver for this device needs a resource that Windows cannot manage.",
        6 => "The boot configuration for this device conflicts with other devices.",
        7 => "Cannot filter.",
        8 => "The driver loader for the device is missing.",
        9 => "Windows cannot identify this hardware because it does not have a valid hardware identification number.",
        10 => "This device cannot start.",
        11 => "This device failed.",
        12 => "This device cannot find enough free resources that it can use.",
        13 => "Windows cannot verify this device's resources.",
        14 => "This device cannot work properly until you restart your computer.",
        15 => "This device is causing a resource conflict.",
        16 => "Windows cannot identify all the resources this device uses.",
        17 => "The driver information file tells this child device to use a resource the parent device does not have.",
        18 => "Reinstall the drivers for this device.",
        19 => "Windows cannot start this device because its configuration in the registry is incomplete or damaged.",
        20 => "Windows could not load one of the drivers for this device.",
        21 => "Windows is removing this device.",
        22 => "This device is disabled.",
        23 => "The driver loader for this device is not ready.",
        24 => "This device is not present, is not working properly, or does not have all its drivers installed.",
        25 | 26 => "Windows is still setting up this device.",
        27 => "Windows cannot specify the resources for this device.",
        28 => "The drivers for this device are not installed.",
        29 => "This device is disabled because its firmware did not give it the required resources.",
        30 => "This device is using an IRQ that another device is using.",
        31 => "This device is not working properly because Windows cannot load the drivers it needs.",
        32 => "A driver (service) for this device has been disabled.",
        33 => "Windows cannot determine which resources are required for this device.",
        34 => "Windows cannot determine the settings for this device.",
        35 => "The system firmware does not include enough information to configure this device.",
        36 => "This device requests a PCI interrupt but is configured for an ISA interrupt (or the other way round).",
        37 => "Windows cannot initialize the device driver for this hardware.",
        38 => "Windows cannot load the driver because a previous instance of it is still in memory.",
        39 => "Windows cannot load the device driver for this hardware. The driver may be corrupted or missing.",
        40 => "Windows cannot access this hardware because its service key in the registry is missing or wrong.",
        41 => "Windows loaded the driver for this hardware but cannot find the hardware device.",
        42 => "Windows cannot load the driver because a duplicate device is already running.",
        43 => "Windows has stopped this device because it has reported problems.",
        44 => "An application or service has shut down this hardware device.",
        45 => "This hardware device is not connected to the computer at the moment.",
        46 => "Windows cannot access this device because the system is shutting down.",
        47 => "This device was prepared for safe removal but has not been removed.",
        48 => "The software for this device was blocked from starting because it is known to have problems with Windows.",
        49 => "Windows cannot start new hardware devices because the system hive is too large.",
        50 => "Windows cannot apply all of the properties for this device.",
        51 => "This device is waiting on another device or set of devices to start.",
        52 => "Windows cannot verify the digital signature of the drivers required for this device.",
        53 => "This device has been reserved for use by the Windows kernel debugger.",
        54 => "This device has failed and is undergoing a reset.",
        55 => "This device is not available while the console is locked.",
        56 => "Windows is still setting up the class configuration for this device.",
        _ => "Unknown problem code.",
    }
}

/// A short next step for the common codes.
pub fn problem_hint(code: u32) -> &'static str {
    match code {
        1 | 18 | 28 | 31 | 39 | 40 => "Install or reinstall the driver from the device or PC maker (or Windows Update → Optional updates).",
        10 | 43 => "Unplug and reconnect the device, try another port, then update or roll back its driver.",
        14 => "Restart the PC.",
        19 => "Uninstall the device in Device Manager and restart so Windows sets it up again.",
        22 => "Disabled on purpose? If not, enable it in Device Manager.",
        24 | 45 => "Usually a device that was unplugged; ignore it unless it should be connected.",
        32 => "A driver service is disabled; reinstalling the driver usually restores it.",
        48 | 52 => "Get a newer, signed driver from the maker.",
        _ => "Open Device Manager for details, then update or reinstall the driver.",
    }
}

/// Devices with a non-zero problem code; disabled ones (code 22) last.
pub fn problem_devices() -> Result<Vec<DeviceProblem>, String> {
    let rows = wmiq::query("SELECT Name, PNPClass, ConfigManagerErrorCode, DeviceID FROM Win32_PnPEntity WHERE ConfigManagerErrorCode <> 0")?;
    let mut out: Vec<DeviceProblem> = rows
        .iter()
        .filter_map(|r| {
            let code = r.u("ConfigManagerErrorCode")? as u32;
            if code == 0 {
                return None;
            }
            let device_id = r.s("DeviceID");
            let mut name = r.s("Name").trim().to_string();
            if name.is_empty() {
                name = device_id.clone();
            }
            Some(DeviceProblem { name, class: r.s("PNPClass").trim().to_string(), error_code: code, error_text: problem_text(code).to_string(), device_id })
        })
        .collect();
    out.sort_by(|a, b| (a.error_code == 22).cmp(&(b.error_code == 22)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// An installed driver package bound to a device.
#[derive(Clone, Debug)]
pub struct DriverInfo {
    pub device: String,
    pub class: String,
    pub version: String,
    pub date: Option<NaiveDate>,
    pub provider: String,
    pub inf: String,
    pub signed: Option<bool>,
    pub device_id: String,
    /// The first hardware ID ("PCI\VEN_…&DEV_…"), which names the hardware rather than this instance of it.
    pub hardware_id: String,
    /// More than 5 years old, from someone other than Microsoft.
    pub old: bool,
    /// Dated with the placeholder Windows gives its in-box drivers, so the date says nothing about its age.
    pub inbox: bool,
}

/// Windows' in-box drivers all carry this placeholder date.
const INBOX_DATE: (i32, u32, u32) = (2006, 6, 21);

fn is_inbox_date(date: Option<NaiveDate>) -> bool {
    date.is_some() && date == NaiveDate::from_ymd_opt(INBOX_DATE.0, INBOX_DATE.1, INBOX_DATE.2)
}

pub fn is_old(date: Option<NaiveDate>, provider: &str, today: NaiveDate) -> bool {
    let Some(d) = date else {
        return false;
    };
    if is_inbox_date(date) || provider.to_lowercase().contains("microsoft") {
        return false;
    }
    (today - d).num_days() > 5 * 365
}

/// All drivers Windows lists for present devices (slow: WMI takes several seconds).
pub fn signed_drivers() -> Result<Vec<DriverInfo>, String> {
    let rows = wmiq::query("SELECT DeviceName, DeviceClass, DriverVersion, DriverDate, DriverProviderName, InfName, IsSigned, DeviceID, HardWareID FROM Win32_PnPSignedDriver")?;
    let today = chrono::Local::now().date_naive();
    let mut out: Vec<DriverInfo> = rows
        .iter()
        .filter_map(|r| {
            let device = r.s("DeviceName").trim().to_string();
            if device.is_empty() {
                return None;
            }
            let date = wmi_datetime(&r.s("DriverDate")).map(|d| d.date());
            let provider = r.s("DriverProviderName").trim().to_string();
            let mut class = r.s("DeviceClass").trim().to_string();
            if class.is_empty() {
                class = "OTHER".into();
            }
            Some(DriverInfo {
                old: is_old(date, &provider, today),
                inbox: is_inbox_date(date),
                device,
                class,
                version: r.s("DriverVersion").trim().to_string(),
                date,
                provider,
                inf: r.s("InfName").trim().to_string(),
                signed: r.b("IsSigned"),
                device_id: r.s("DeviceID"),
                hardware_id: r.s("HardWareID").trim().to_string(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.class.cmp(&b.class).then_with(|| a.device.to_lowercase().cmp(&b.device.to_lowercase())));
    Ok(out)
}

/// A web search URL for the user's browser (only opened when the user clicks a "Search online" button).
pub fn web_search_url(query: &str) -> String {
    let mut q = String::with_capacity(query.len() * 3);
    for b in query.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    format!("https://www.google.com/search?q={q}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_flag_skips_inbox_and_microsoft() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let old = NaiveDate::from_ymd_opt(2015, 3, 1);
        assert!(is_old(old, "Realtek", today));
        assert!(!is_old(old, "Microsoft", today));
        assert!(!is_old(NaiveDate::from_ymd_opt(2006, 6, 21), "Intel", today));
        assert!(!is_old(NaiveDate::from_ymd_opt(2024, 1, 1), "Intel", today));
        assert!(!is_old(None, "Intel", today));
        assert!(is_inbox_date(NaiveDate::from_ymd_opt(2006, 6, 21)));
        assert!(!is_inbox_date(NaiveDate::from_ymd_opt(2015, 3, 1)));
        assert!(!is_inbox_date(None));
    }

    #[test]
    fn problem_codes_have_text() {
        for c in 1..=56 {
            assert_ne!(problem_text(c), "Unknown problem code.", "code {c}");
        }
        assert_eq!(problem_text(99), "Unknown problem code.");
    }

    #[test]
    fn search_url_is_encoded() {
        assert_eq!(web_search_url("Intel(R) Wi-Fi 6 driver"), "https://www.google.com/search?q=Intel%28R%29+Wi-Fi+6+driver");
    }
}
