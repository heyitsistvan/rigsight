// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Reads SMART for every drive through smartctl (smartmontools) when it is installed, mapped to the Windows disk
//! numbers; falls back to Windows' own reliability counters (MSFT_StorageReliabilityCounter). Both need administrator.

use crate::inventory::DiskInfo;
use crate::logic::smart::{self, NvmeRow, SmartReport, Verdict};
use crate::wmiq::{self, RowExt};
use std::path::PathBuf;

#[derive(Clone, Debug, serde::Serialize)]
pub struct DriveSmart {
    /// Windows disk number (PhysicalDriveN), when it could be matched
    pub disk_index: Option<u32>,
    pub device: String,
    pub report: SmartReport,
    pub nvme_rows: Vec<NvmeRow>,
    pub score: i32,
    pub score_notes: String,
    pub verdict: Verdict,
}

/// Windows' own counters for a disk (used when smartctl is not available).
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct WinReliability {
    pub disk_index: u32,
    pub temperature: Option<u64>,
    pub temperature_max: Option<u64>,
    pub wear: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub read_errors_uncorrected: Option<u64>,
    pub write_errors_uncorrected: Option<u64>,
    pub start_stop_cycles: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SmartScan {
    pub smartctl: Option<String>,
    pub drives: Vec<DriveSmart>,
    pub windows: Vec<WinReliability>,
    pub errors: Vec<String>,
}

impl SmartScan {
    pub fn for_disk(&self, index: u32) -> Option<&DriveSmart> {
        self.drives.iter().find(|d| d.disk_index == Some(index))
    }
    pub fn windows_for(&self, index: u32) -> Option<&WinReliability> {
        self.windows.iter().find(|w| w.disk_index == index)
    }
    /// Temperature of a disk from whichever source has it.
    pub fn temperature(&self, index: u32) -> Option<f64> {
        self.for_disk(index).and_then(|d| d.report.temperature).or_else(|| self.windows_for(index).and_then(|w| w.temperature).map(|t| t as f64))
    }
}

/// smartctl.exe: the path in Settings, then PATH, then the usual install folders and a Tools folder next to the exe.
pub fn find_smartctl() -> Option<PathBuf> {
    let o = crate::settings::smartctl_override();
    if !o.trim().is_empty() {
        let p = PathBuf::from(o.trim());
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("smartctl.exe");
            if p.exists() {
                return Some(p);
            }
        }
    }
    let mut c = vec![
        PathBuf::from(r"C:\Program Files\smartmontools\bin\smartctl.exe"),
        PathBuf::from(r"C:\Program Files (x86)\smartmontools\bin\smartctl.exe"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            c.push(d.join("smartctl.exe"));
            c.push(d.join("Tools").join("smartctl.exe"));
        }
    }
    c.into_iter().find(|p| p.exists())
}

/// "/dev/sdc" → 2 (smartctl on Windows maps /dev/sdX to PhysicalDriveN).
fn index_from_dev(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("/dev/sd")?;
    let letters: Vec<char> = rest.chars().take_while(|c| c.is_ascii_lowercase()).collect();
    match letters.len() {
        1 => Some(letters[0] as u32 - 'a' as u32),
        2 => Some((letters[0] as u32 - 'a' as u32 + 1) * 26 + (letters[1] as u32 - 'a' as u32)),
        _ => None,
    }
}

fn norm_serial(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()
}

/// Scans all drives. Takes a few seconds; call from a worker thread.
pub fn scan(disks: &[DiskInfo]) -> SmartScan {
    let mut out = SmartScan { windows: windows_counters(), ..Default::default() };
    let Some(exe) = find_smartctl() else {
        out.errors.push("smartctl (smartmontools) was not found — install it from smartmontools.org or set its path in Settings for full SMART data.".into());
        return out;
    };
    out.smartctl = Some(exe.to_string_lossy().into_owned());
    let exe_s = exe.to_string_lossy().into_owned();
    let scan_txt = crate::util::run_text(&exe_s, &["--scan-open", "--json"]);
    let mut devices: Vec<(String, String)> = Vec::new();
    match serde_json::from_str::<serde_json::Value>(&scan_txt) {
        Ok(v) => {
            if let Some(arr) = v.get("devices").and_then(|d| d.as_array()) {
                for d in arr {
                    let name = d.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let ty = d.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if !name.is_empty() {
                        devices.push((name, ty));
                    }
                }
            }
        }
        Err(_) => out.errors.push("smartctl --scan-open gave no usable output.".into()),
    }
    if devices.is_empty() {
        // fall back to the disks Windows knows
        for d in disks {
            let letter = char::from_u32('a' as u32 + d.index).unwrap_or('a');
            devices.push((format!("/dev/sd{letter}"), String::new()));
        }
    }
    let elevated = crate::util::is_elevated();
    for (name, ty) in devices {
        let mut args: Vec<&str> = vec!["--json", "-a"];
        if !ty.is_empty() {
            args.push("-d");
            args.push(&ty);
        }
        args.push(&name);
        let txt = crate::util::run_text(&exe_s, &args);
        let report = match smart::parse_smartctl_json(&txt) {
            Ok(r) => r,
            Err(e) => {
                out.errors.push(format!("{name}: {e}"));
                continue;
            }
        };
        if !report.has_data() {
            let msg = report.messages.first().cloned().unwrap_or_else(|| "no SMART data".into());
            let hint = if !elevated { " (run as administrator)" } else { "" };
            out.errors.push(format!("{name}: {msg}{hint}"));
            continue;
        }
        let serial = norm_serial(&report.serial);
        let disk_index = disks
            .iter()
            .find(|d| !serial.is_empty() && (norm_serial(&d.serial) == serial || norm_serial(&d.serial).contains(&serial) || serial.contains(&norm_serial(&d.serial)) && !d.serial.is_empty()))
            .map(|d| d.index)
            .or_else(|| index_from_dev(&name));
        let nvme_rows = smart::nvme_rows(&report);
        let (score, score_notes) = smart::health_score(&report.attrs, 100);
        let verdict = smart::verdict_of(&smart::DriveInput {
            is_hdd: report.is_hdd(),
            health_percent: score,
            attrs: &report.attrs,
            nvme_rows: &nvme_rows,
            predicts_failure: report.passed == Some(false),
        });
        out.drives.push(DriveSmart { disk_index, device: name, report, nvme_rows, score, score_notes, verdict });
    }
    out
}

/// MSFT_StorageReliabilityCounter (administrator only); empty otherwise.
pub fn windows_counters() -> Vec<WinReliability> {
    let ns = r"ROOT\Microsoft\Windows\Storage";
    let rows = wmiq::query_or_empty(ns, "SELECT DeviceId, Temperature, TemperatureMax, Wear, PowerOnHours, ReadErrorsUncorrected, WriteErrorsUncorrected, StartStopCycleCount FROM MSFT_StorageReliabilityCounter");
    rows.iter()
        .filter_map(|r| {
            let idx: u32 = r.s("DeviceId").parse().ok()?;
            Some(WinReliability {
                disk_index: idx,
                temperature: r.u("Temperature").filter(|t| *t > 0 && *t < 120),
                temperature_max: r.u("TemperatureMax").filter(|t| *t > 0 && *t < 150),
                wear: r.u("Wear"),
                power_on_hours: r.u("PowerOnHours"),
                read_errors_uncorrected: r.u("ReadErrorsUncorrected"),
                write_errors_uncorrected: r.u("WriteErrorsUncorrected"),
                start_stop_cycles: r.u("StartStopCycleCount"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_names() {
        assert_eq!(index_from_dev("/dev/sda"), Some(0));
        assert_eq!(index_from_dev("/dev/sdc"), Some(2));
        assert_eq!(index_from_dev("/dev/sdaa"), Some(26));
        assert_eq!(index_from_dev("/dev/nvme0"), None);
    }
}
