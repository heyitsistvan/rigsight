// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The health check: real problems only (overheating, failing or full drives, crashes, unexpected shutdowns,
//! devices without working drivers, a worn or non-charging battery, old updates). Pure function of its inputs.

use crate::logic::battery;
use crate::logic::smart::Level;
use crate::pages::PageId;
use crate::settings::fmt_temp;
use crate::widgets::Status;

#[derive(Clone, Debug)]
pub struct Finding {
    pub status: Status,
    pub area: &'static str,
    pub title: String,
    pub detail: String,
    pub page: Option<PageId>,
}

#[derive(Clone, Debug, Default)]
pub struct DriveIn {
    pub name: String,
    pub level: Option<Level>,
    pub percent_text: String,
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct VolumeIn {
    pub letter: String,
    pub free: u64,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CrashIn {
    pub days_ago: i64,
    pub name: String,
    pub culprit: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceIn {
    pub name: String,
    pub code: u32,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct BatteryIn {
    pub percent: i32,
    pub on_ac: bool,
    pub charging: bool,
    pub voltage_v: f64,
    pub design_voltage_v: f64,
    pub health_pct: Option<f64>,
    pub cycles: Option<u64>,
    /// the same reading was seen at least twice (a stuck battery is not judged on one sample)
    pub confirmed: bool,
}

/// Everything the check looks at. `None` = not known (yet), so no finding either way.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub cpu_temp_max: Option<f32>,
    pub cpu_temp_warn: f32,
    pub cpu_temp_crit: f32,
    pub gpu_temp_max: Option<f32>,
    pub mem_pct: Option<f32>,
    pub mem_total_gb: Option<f64>,
    pub uptime_days: Option<f64>,
    pub drives: Option<Vec<DriveIn>>,
    pub smart_note: Option<String>,
    pub volumes: Vec<VolumeIn>,
    pub crashes: Option<Vec<CrashIn>>,
    pub shutdowns_30d: Option<usize>,
    pub devices: Option<Vec<DeviceIn>>,
    pub battery: Option<BatteryIn>,
    pub license: Option<String>,
    pub days_since_update: Option<i64>,
    pub elevated: bool,
}

fn f(status: Status, area: &'static str, title: impl Into<String>, detail: impl Into<String>, page: Option<PageId>) -> Finding {
    Finding { status, area, title: title.into(), detail: detail.into(), page }
}

pub fn evaluate(i: &Inputs) -> Vec<Finding> {
    let mut out = Vec::new();

    // ── temperatures ──
    if let Some(t) = i.cpu_temp_max {
        if t >= i.cpu_temp_crit {
            out.push(f(Status::Crit, "Processor", format!("Processor overheating ({})", fmt_temp(Some(t))), "The processor reached its hot limit in the last minutes. Clean the cooling system (fans, heatsink), renew the thermal paste and check the fans spin. On laptops, use it on a hard surface.", Some(PageId::TempStress)));
        } else if t >= i.cpu_temp_warn {
            out.push(f(Status::Warn, "Processor", format!("Processor runs hot ({})", fmt_temp(Some(t))), "The processor is warmer than it should be. Dust in the cooler or dried thermal paste are the usual causes.", Some(PageId::TempStress)));
        }
    }
    if let Some(t) = i.gpu_temp_max {
        if t >= 90.0 {
            out.push(f(Status::Crit, "Graphics", format!("Graphics card overheating ({})", fmt_temp(Some(t))), "Clean the graphics card cooler and check its fans; remove any overclock.", Some(PageId::TempStress)));
        } else if t >= 82.0 {
            out.push(f(Status::Warn, "Graphics", format!("Graphics card runs hot ({})", fmt_temp(Some(t))), "Check the airflow in the case and the card's fans.", Some(PageId::TempStress)));
        }
    }

    // ── drives ──
    if let Some(drives) = &i.drives {
        for d in drives {
            match d.level {
                Some(Level::Failing) => out.push(f(
                    Status::Crit,
                    "Storage",
                    format!("{} may be failing ({})", d.name, d.percent_text),
                    format!("SMART reports: {}. Back up the data on this drive now and plan its replacement.", if d.problems.is_empty() { "a critical value".into() } else { d.problems.join(", ") }),
                    Some(PageId::Storage),
                )),
                Some(Level::Watch) => out.push(f(
                    Status::Warn,
                    "Storage",
                    format!("{} needs attention ({})", d.name, d.percent_text),
                    format!("Values out of range: {}. Keep a backup and check it again in a few weeks.", if d.problems.is_empty() { "health below 90 %".into() } else { d.problems.join(", ") }),
                    Some(PageId::Storage),
                )),
                _ => {}
            }
        }
    }
    if let Some(n) = &i.smart_note {
        out.push(f(Status::Info, "Storage", "Drive health was not read", n.clone(), Some(PageId::Storage)));
    }
    for v in &i.volumes {
        if v.size == 0 {
            continue;
        }
        let pct = v.free as f64 * 100.0 / v.size as f64;
        let gb = v.free as f64 / 1_073_741_824.0;
        if pct < 5.0 || gb < 5.0 {
            out.push(f(Status::Crit, "Storage", format!("Drive {} is almost full ({gb:.1} GB free)", v.letter), "Windows slows down and updates fail with this little space. Delete large files, empty the recycle bin and clean temporary files (Tools).", Some(PageId::Tools)));
        } else if pct < 10.0 || gb < 15.0 {
            out.push(f(Status::Warn, "Storage", format!("Low free space on {} ({gb:.0} GB, {pct:.0} %)", v.letter), "Free some space: large files, old downloads, temporary files.", Some(PageId::Tools)));
        }
    }

    // ── memory ──
    if let Some(p) = i.mem_pct {
        if p >= 92.0 {
            out.push(f(Status::Warn, "Memory", format!("Memory almost full ({p:.0} %)"), "Programs are competing for memory and Windows uses the disk instead — close what is not needed, or add RAM.", Some(PageId::Ram)));
        }
    }
    if let Some(gb) = i.mem_total_gb {
        if gb > 0.0 && gb < 7.5 {
            out.push(f(Status::Info, "Memory", format!("Only {gb:.0} GB of memory"), "8 GB is the practical minimum for Windows 10/11 with a browser today.", Some(PageId::Ram)));
        }
    }

    // ── crashes / shutdowns ──
    if let Some(cr) = &i.crashes {
        let recent: Vec<&CrashIn> = cr.iter().filter(|c| c.days_ago <= 30).collect();
        if let Some(last) = recent.iter().min_by_key(|c| c.days_ago) {
            let advice = crate::logic::bsod::advise(&last.name, None, last.culprit.as_deref(), false);
            let st = if recent.len() >= 3 { Status::Crit } else { Status::Warn };
            out.push(f(
                st,
                "Windows",
                format!("{} blue screen(s) in the last 30 days", recent.len()),
                format!("Last: {} — likely area: {}. {}", last.name, advice.area, advice.summary),
                Some(PageId::Crashes),
            ));
        }
    }
    if let Some(n) = i.shutdowns_30d {
        if n > 0 {
            let st = if n >= 3 { Status::Crit } else { Status::Warn };
            out.push(f(st, "Windows", format!("{n} unexpected shutdown(s) in the last 30 days"), "The PC turned off without a clean shutdown (power loss, freeze, overheating or a power-supply problem).", Some(PageId::Events)));
        }
    }

    // ── devices ──
    if let Some(devs) = &i.devices {
        for d in devs.iter().take(8) {
            let st = if d.code == 22 { Status::Info } else { Status::Warn };
            out.push(f(st, "Drivers", format!("{} — {}", d.name, if d.text.is_empty() { format!("error code {}", d.code) } else { d.text.clone() }), if d.code == 22 { "Disabled on purpose? If not, enable it in Device Manager." } else { "Open Drivers for details; usually installing the manufacturer's driver fixes it." }, Some(PageId::Drivers)));
        }
        if devs.len() > 8 {
            out.push(f(Status::Warn, "Drivers", format!("…and {} more devices with problems", devs.len() - 8), "", Some(PageId::Drivers)));
        }
    }

    // ── battery ──
    if let Some(b) = &i.battery {
        let a = battery::assess(b.percent, b.on_ac, b.charging, b.percent >= battery::FULL_FROM_PERCENT, b.voltage_v, b.design_voltage_v, b.confirmed);
        if a.verdict == battery::Verdict::NotCharging {
            out.push(f(Status::Crit, "Battery", "The battery does not charge", "Plugged in but stuck near 0 % — check the charger and its connector; the battery may be dead.", Some(PageId::Power)));
        }
        if let Some(h) = b.health_pct.filter(|_| a.health_trusted) {
            let (word, sev) = battery::wear_status(h);
            if sev >= 1 {
                out.push(f(
                    if sev >= 2 { Status::Crit } else { Status::Warn },
                    "Battery",
                    format!("Battery worn: {h:.0} % of its design capacity ({word})"),
                    format!("It holds noticeably less charge than when new{}.", b.cycles.map(|c| format!(" after {c} cycles")).unwrap_or_default()),
                    Some(PageId::Power),
                ));
            }
        }
    }

    // ── Windows ──
    if let Some(l) = &i.license {
        if !l.is_empty() && !l.starts_with("Licensed") && l != "Unknown" {
            out.push(f(Status::Warn, "Windows", format!("Windows is not activated ({l})"), "Some settings are locked and reminders appear until Windows is activated.", Some(PageId::SystemInfo)));
        }
    }
    if let Some(d) = i.days_since_update {
        if d > 90 {
            out.push(f(Status::Warn, "Windows", format!("No Windows update installed for {d} days"), "Security fixes are missing. Open Windows Update (Tools) and install the pending updates.", Some(PageId::Tools)));
        }
    }
    if let Some(u) = i.uptime_days {
        if u >= 14.0 {
            out.push(f(Status::Info, "Windows", format!("Running for {u:.0} days without a restart"), "A restart applies pending updates and clears memory leaks.", None));
        }
    }
    if !i.elevated {
        out.push(f(Status::Info, "App", "Some checks need administrator rights", "SMART data, the crash dumps and a few counters are only readable as administrator.", None));
    }

    out.sort_by_key(|x| std::cmp::Reverse(x.status));
    out
}

/// One figure for the whole PC: 100 minus penalties (critical 25, warning 8, info 0).
pub fn score(findings: &[Finding]) -> u8 {
    let mut s: i32 = 100;
    for x in findings {
        s -= match x.status {
            Status::Crit => 25,
            Status::Warn => 8,
            _ => 0,
        };
    }
    s.clamp(0, 100) as u8
}

pub fn overall(findings: &[Finding]) -> Status {
    findings.iter().map(|f| f.status).filter(|s| matches!(s, Status::Crit | Status::Warn)).max().unwrap_or(Status::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Inputs {
        Inputs { cpu_temp_warn: 85.0, cpu_temp_crit: 95.0, elevated: true, ..Default::default() }
    }

    #[test]
    fn healthy_pc_has_no_findings() {
        let mut i = base();
        i.cpu_temp_max = Some(60.0);
        i.mem_pct = Some(50.0);
        i.volumes = vec![VolumeIn { letter: "C:".into(), free: 200 * 1_073_741_824, size: 500 * 1_073_741_824 }];
        i.crashes = Some(vec![]);
        i.devices = Some(vec![]);
        let f = evaluate(&i);
        assert!(f.is_empty(), "{f:?}");
        assert_eq!(score(&f), 100);
        assert_eq!(overall(&f), Status::Ok);
    }

    #[test]
    fn hot_cpu_and_full_disk_are_critical() {
        let mut i = base();
        i.cpu_temp_max = Some(98.0);
        i.volumes = vec![VolumeIn { letter: "C:".into(), free: 2 * 1_073_741_824, size: 250 * 1_073_741_824 }];
        let f = evaluate(&i);
        assert_eq!(f.iter().filter(|x| x.status == Status::Crit).count(), 2);
        assert_eq!(overall(&f), Status::Crit);
        assert_eq!(score(&f), 50);
    }

    #[test]
    fn recent_crashes_use_bsod_advice() {
        let mut i = base();
        i.crashes = Some(vec![CrashIn { days_ago: 2, name: "MEMORY_MANAGEMENT".into(), culprit: None }, CrashIn { days_ago: 90, name: "VIDEO_TDR_FAILURE".into(), culprit: None }]);
        let f = evaluate(&i);
        assert_eq!(f.len(), 1);
        assert!(f[0].title.starts_with("1 blue screen"));
        assert!(f[0].detail.contains("Memory (RAM)"));
    }

    #[test]
    fn worn_battery_is_reported_only_when_trusted() {
        let mut i = base();
        i.battery = Some(BatteryIn { percent: 80, on_ac: true, health_pct: Some(55.0), ..Default::default() });
        assert!(evaluate(&i).iter().any(|x| x.area == "Battery" && x.status == Status::Crit));
        // plugged in, stuck at 0 %: the health counter means nothing — only "does not charge" is reported
        i.battery = Some(BatteryIn { percent: 0, on_ac: true, health_pct: Some(55.0), confirmed: true, ..Default::default() });
        let f = evaluate(&i);
        assert!(f.iter().any(|x| x.title == "The battery does not charge"));
        assert!(!f.iter().any(|x| x.title.starts_with("Battery worn")));
    }
}
