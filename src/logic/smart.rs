// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (SmartAttributeEntry traffic light, NvmeHealthRow.FromReport, HardwareService.ComputeSmartHealthScores,
// DriveVerdict.cs) © Paul Chirilă — unofficial Rust port.
//
//! SMART data from `smartctl --json`, the per-attribute traffic light, the health score and the one verdict of a drive
//! that every screen shows.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Light {
    Green,
    Amber,
    Red,
    #[allow(dead_code)] // kept from the original's colour set
    Gray,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SmartAttr {
    pub id: u8,
    /// Display name (underscores of smartctl replaced by spaces)
    pub name: String,
    pub current: u8,
    pub worst: u8,
    pub threshold: u8,
    pub raw: i64,
    pub raw_str: String,
    /// smartctl "pre-failure" flag
    pub critical: bool,
}

impl SmartAttr {
    pub fn is_runtime_bad_block(&self) -> bool {
        self.id == 0xB7 && self.name.to_ascii_lowercase().contains("bad block")
    }

    pub fn name_says_life(&self) -> bool {
        let n = self.name.to_ascii_lowercase();
        n.contains("life") || n.contains("wearout") || n.contains("remaining") || n.contains("percent")
    }

    pub fn light(&self) -> Light {
        let (cur, thr, raw) = (self.current, self.threshold, self.raw);
        if thr > 0 && cur <= thr {
            return Light::Red;
        }
        match self.id {
            0x05 | 0xC5 | 0xC6 | 0xBB => {
                if raw > 0 { Light::Red } else { Light::Green }
            }
            0xBC => {
                if raw > 5 || (cur > 0 && cur < 100) { Light::Amber } else { Light::Green }
            }
            0xC2 | 0xBE => {
                let t = raw & 0xFF;
                if t >= 60 {
                    Light::Red
                } else if t >= 50 {
                    Light::Amber
                } else {
                    Light::Green
                }
            }
            0xA9 | 0xE7 | 0xE9 | 0xD1 | 0xAA => {
                if thr == 0 {
                    Light::Green
                } else if cur <= 10 {
                    Light::Red
                } else if cur <= 40 {
                    Light::Amber
                } else {
                    Light::Green
                }
            }
            0xC4 => {
                if raw >= 100 {
                    Light::Red
                } else if raw > 0 {
                    Light::Amber
                } else {
                    Light::Green
                }
            }
            0xC7 | 0xB7 | 0xB8 => {
                if raw >= 10 {
                    Light::Red
                } else if raw > 0 {
                    Light::Amber
                } else {
                    Light::Green
                }
            }
            _ => {
                if self.critical && raw > 0 { Light::Red } else { Light::Green }
            }
        }
    }

    /// Plain explanation for an ordinary user.
    pub fn friendly(&self) -> String {
        let r = self.raw;
        let c = self.current;
        let n = |v: i64| group(v);
        match self.id {
            0x01 => if r == 0 { "No read errors — OK".into() } else { format!("Raw counter {} — judge by the normalized value vs. threshold (large raw values are normal on many drives)", n(r)) },
            0x05 => if r == 0 { "No bad sectors — OK".into() } else { format!("⚠ {r} bad sector(s) remapped — disk may be failing") },
            0x09 => format!("{} hours powered on ({} days)", n(r), n(r / 24)),
            0x0C => format!("{} power cycles (on/off)", n(r)),
            0xBB => if r == 0 { "No uncorrectable errors — OK".into() } else { format!("⚠ {r} uncorrectable error(s) — data loss risk") },
            0xBC => if r == 0 { "No command timeouts — OK".into() } else { format!("{r} timeout(s) — possible cable/controller issue") },
            0xBE | 0xC2 => {
                let t = r & 0xFF;
                if t < 45 { format!("{t} °C — normal") } else if t < 55 { format!("{t} °C — warm") } else { format!("{t} °C — ⚠ hot") }
            }
            0xC4 => if r == 0 { "No reallocation events — OK".into() } else { format!("{r} reallocation attempt(s)") },
            0xC5 => if r == 0 { "No unstable sectors — OK".into() } else { format!("⚠ {r} unstable sector(s) pending — back up data now") },
            0xC6 => if r == 0 { "No unreadable sectors — OK".into() } else { format!("⚠ {r} unreadable sector(s) — data loss risk") },
            0xC7 => if r == 0 { "No transfer errors — OK".into() } else { format!("{r} CRC error(s) — check cable/port") },
            0xE7 | 0xA9 | 0xE9 if !self.name_says_life() => if r == 0 { "0 — OK".into() } else { format!("Maker-specific counter: {} (normalized {c}/100, within limits)", n(r)) },
            0xE7 | 0xA9 | 0xE9 => {
                if self.threshold == 0 { format!("{c}% life remaining (reported by the drive)") }
                else if c > 50 { format!("{c}% life remaining — good") }
                else if c > 20 { format!("{c}% life remaining — degraded") }
                else { format!("{c}% life remaining — ⚠ near end of life") }
            }
            0xAA | 0xE8 => format!("Spare blocks: normalized {c}/100{}", if self.threshold > 0 && c <= self.threshold { " — ⚠ reserve used up" } else { " — OK" }),
            0xAB | 0xB5 => if r == 0 { "No write (program) failures — OK".into() } else { format!("{} write failure(s) — the drive replaced the blocks", n(r)) },
            0xAC | 0xB6 => if r == 0 { "No erase failures — OK".into() } else { format!("{} erase failure(s) — the drive replaced the blocks", n(r)) },
            0xAE | 0xC0 => if r == 0 { "No unsafe shutdowns".into() } else { format!("{} unsafe shutdown(s) — power lost while running (not an error by itself)", n(r)) },
            0xB1 => format!("Wear spread between blocks: normalized {c}/100"),
            0xB3 | 0xB4 => if c > 20 { format!("Unused reserve blocks: normalized {c}/100 — OK") } else { format!("Unused reserve blocks: normalized {c}/100 — ⚠ low") },
            0xB7 if self.is_runtime_bad_block() => if r == 0 { "No bad blocks appeared in use — OK".into() } else { format!("⚠ {} block(s) went bad in use and were replaced from the reserve", n(r)) },
            0xB7 => if r == 0 { "No SATA speed drops — OK".into() } else { format!("{} SATA speed drop(s) — check cable/port", n(r)) },
            0xB8 => if r == 0 { "No internal data errors — OK".into() } else { format!("⚠ {} internal data error(s)", n(r)) },
            0xC1 => format!("{} head park cycles", n(r)),
            0xC3 => format!("Errors corrected by the drive: {} (normal on many drives)", n(r)),
            0x03 => format!("Spin-up time: normalized {c}/100"),
            0x04 => format!("{} start/stop cycles", n(r)),
            0x07 => format!("Seek errors: normalized {c}/100 (raw values are vendor-encoded)"),
            0x0A => if r == 0 { "No spin-up retries — OK".into() } else { format!("⚠ {} spin-up retries — motor problem", n(r)) },
            0xF0 => format!("{} head flying hours", n(r)),
            0xF9 => format!("{} GB written to the flash memory (lifetime)", n(r)),
            0xAD => if c > 50 { format!("Wear leveling normalized: {c}/100 — good") } else if c > 20 { format!("Wear leveling normalized: {c}/100 — degraded") } else { format!("Wear leveling normalized: {c}/100 — ⚠ near end of life") },
            0xF1 => format!("{} written (lifetime, drive units)", n(r)),
            0xF2 => format!("{} read (lifetime, drive units)", n(r)),
            _ => if r == 0 { "0 — OK".into() } else { format!("Maker-specific counter: {} (normalized {c}/100, within limits)", n(r)) },
        }
    }
}

fn group(v: i64) -> String {
    let s = v.abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if v < 0 { format!("-{out}") } else { out }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct NvmeLog {
    pub critical_warning: Option<i64>,
    pub temperature: Option<f64>,
    pub available_spare: Option<i64>,
    pub spare_threshold: Option<i64>,
    pub percentage_used: Option<i64>,
    pub data_read_gb: Option<f64>,
    pub data_written_gb: Option<f64>,
    pub host_reads: Option<i64>,
    pub host_writes: Option<i64>,
    pub busy_minutes: Option<i64>,
    pub power_cycles: Option<i64>,
    pub power_on_hours: Option<i64>,
    pub unsafe_shutdowns: Option<i64>,
    pub media_errors: Option<i64>,
    pub err_log_entries: Option<i64>,
    pub warn_temp_minutes: Option<i64>,
    pub crit_temp_minutes: Option<i64>,
    pub throttle_light_count: Option<i64>,
    pub throttle_heavy_count: Option<i64>,
    pub throttle_light_secs: Option<i64>,
    pub throttle_heavy_secs: Option<i64>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NvmeRow {
    pub id: u8,
    pub name: String,
    pub raw: String,
    pub desc: String,
    pub light: Light,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SmartReport {
    pub device: String,
    pub dev_type: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub capacity: u64,
    /// 0 = solid state, rpm = spinning, None = not reported
    pub rotation_rate: Option<i64>,
    pub form_factor: String,
    pub passed: Option<bool>,
    pub temperature: Option<f64>,
    pub power_on_hours: Option<i64>,
    pub power_cycles: Option<i64>,
    pub attrs: Vec<SmartAttr>,
    pub nvme: Option<NvmeLog>,
    pub messages: Vec<String>,
    pub exit_status: i64,
}

impl SmartReport {
    pub fn is_nvme(&self) -> bool {
        self.nvme.is_some() || self.dev_type.eq_ignore_ascii_case("nvme")
    }
    pub fn has_data(&self) -> bool {
        !self.attrs.is_empty() || self.nvme.is_some()
    }
    pub fn is_hdd(&self) -> bool {
        self.rotation_rate.map(|r| r > 0).unwrap_or(false)
    }
}

fn gi(v: &Value, path: &[&str]) -> Option<i64> {
    let mut cur = v;
    for k in path {
        cur = cur.get(*k)?;
    }
    cur.as_i64().or_else(|| cur.as_u64().map(|x| x as i64)).or_else(|| cur.as_f64().map(|x| x as i64))
}

fn gs(v: &Value, path: &[&str]) -> String {
    let mut cur = v;
    for k in path {
        match cur.get(*k) {
            Some(x) => cur = x,
            None => return String::new(),
        }
    }
    cur.as_str().unwrap_or("").trim().to_string()
}

/// Parses the JSON printed by `smartctl --json -a <device>`.
pub fn parse_smartctl_json(text: &str) -> Result<SmartReport, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("smartctl output is not JSON: {e}"))?;
    let mut r = SmartReport {
        device: gs(&v, &["device", "name"]),
        dev_type: gs(&v, &["device", "type"]),
        model: gs(&v, &["model_name"]),
        serial: gs(&v, &["serial_number"]),
        firmware: gs(&v, &["firmware_version"]),
        capacity: gi(&v, &["user_capacity", "bytes"]).unwrap_or(0).max(0) as u64,
        rotation_rate: gi(&v, &["rotation_rate"]),
        form_factor: gs(&v, &["form_factor", "name"]),
        passed: v.get("smart_status").and_then(|s| s.get("passed")).and_then(|b| b.as_bool()),
        temperature: v.get("temperature").and_then(|t| t.get("current")).and_then(|t| t.as_f64()),
        power_on_hours: gi(&v, &["power_on_time", "hours"]),
        power_cycles: gi(&v, &["power_cycle_count"]),
        exit_status: gi(&v, &["smartctl", "exit_status"]).unwrap_or(0),
        ..Default::default()
    };
    if r.model.is_empty() {
        r.model = gs(&v, &["scsi_model_name"]);
    }
    if r.capacity == 0 {
        r.capacity = gi(&v, &["nvme_total_capacity"]).unwrap_or(0).max(0) as u64;
    }
    if let Some(msgs) = v.get("smartctl").and_then(|s| s.get("messages")).and_then(|m| m.as_array()) {
        r.messages = msgs.iter().filter_map(|m| m.get("string").and_then(|s| s.as_str()).map(String::from)).collect();
    }
    if let Some(table) = v.get("ata_smart_attributes").and_then(|a| a.get("table")).and_then(|t| t.as_array()) {
        for a in table {
            let id = gi(a, &["id"]).unwrap_or(0);
            if !(1..=255).contains(&id) {
                continue;
            }
            r.attrs.push(SmartAttr {
                id: id as u8,
                name: gs(a, &["name"]).replace('_', " "),
                current: gi(a, &["value"]).unwrap_or(0).clamp(0, 255) as u8,
                worst: gi(a, &["worst"]).unwrap_or(0).clamp(0, 255) as u8,
                threshold: gi(a, &["thresh"]).unwrap_or(0).clamp(0, 255) as u8,
                raw: gi(a, &["raw", "value"]).unwrap_or(0),
                raw_str: gs(a, &["raw", "string"]),
                critical: a.get("flags").and_then(|f| f.get("prefailure")).and_then(|b| b.as_bool()).unwrap_or(false),
            });
        }
    }
    if let Some(n) = v.get("nvme_smart_health_information_log") {
        let units_gb = |k: &str| gi(n, &[k]).map(|u| u as f64 * 512_000.0 / 1e9);
        let log = NvmeLog {
            critical_warning: gi(n, &["critical_warning"]),
            temperature: gi(n, &["temperature"]).map(|t| t as f64),
            available_spare: gi(n, &["available_spare"]),
            spare_threshold: gi(n, &["available_spare_threshold"]),
            percentage_used: gi(n, &["percentage_used"]),
            data_read_gb: units_gb("data_units_read"),
            data_written_gb: units_gb("data_units_written"),
            host_reads: gi(n, &["host_reads"]),
            host_writes: gi(n, &["host_writes"]),
            busy_minutes: gi(n, &["controller_busy_time"]),
            power_cycles: gi(n, &["power_cycles"]),
            power_on_hours: gi(n, &["power_on_hours"]),
            unsafe_shutdowns: gi(n, &["unsafe_shutdowns"]),
            media_errors: gi(n, &["media_errors"]),
            err_log_entries: gi(n, &["num_err_log_entries"]),
            warn_temp_minutes: gi(n, &["warning_temp_time"]),
            crit_temp_minutes: gi(n, &["critical_comp_time"]),
            throttle_light_count: gi(n, &["thermal_temp1_transition_count"]),
            throttle_heavy_count: gi(n, &["thermal_temp2_transition_count"]),
            throttle_light_secs: gi(n, &["thermal_temp1_total_time"]),
            throttle_heavy_secs: gi(n, &["thermal_temp2_total_time"]),
        };
        if r.temperature.is_none() {
            r.temperature = log.temperature;
        }
        if r.power_on_hours.is_none() {
            r.power_on_hours = log.power_on_hours;
        }
        if r.power_cycles.is_none() {
            r.power_cycles = log.power_cycles;
        }
        r.nvme = Some(log);
    }
    Ok(r)
}

fn fmt_gb(gb: f64) -> String {
    if gb >= 1000.0 { format!("{:.1} TB", gb / 1000.0) } else { format!("{} GB", group(gb as i64)) }
}

/// The NVMe health log as explained rows (same rules and wording as the original).
pub fn nvme_rows(r: &SmartReport) -> Vec<NvmeRow> {
    let mut rows = Vec::new();
    let Some(n) = &r.nvme else { return rows };
    let mut add = |id: u8, name: &str, raw: String, desc: String, light: Light| rows.push(NvmeRow { id, name: name.into(), raw, desc, light });
    use Light::*;
    if let Some(cw) = n.critical_warning {
        let mut bits = Vec::new();
        for (b, t) in [
            (0x01, "spare capacity below threshold"),
            (0x02, "temperature over/under threshold"),
            (0x04, "reliability degraded"),
            (0x08, "media in read-only mode"),
            (0x10, "volatile memory backup failed"),
            (0x20, "persistent memory region unreliable"),
        ] {
            if cw & b != 0 {
                bits.push(t);
            }
        }
        add(
            0x01,
            "Critical Warning",
            format!("0x{cw:02X}"),
            if cw == 0 { "No critical warning — OK".into() } else { format!("⚠ The drive reports: {}", if bits.is_empty() { format!("flags 0x{cw:02X}") } else { bits.join("; ") }) },
            if cw == 0 { Green } else { Red },
        );
    }
    if let Some(t) = n.temperature {
        add(0x02, "Composite Temperature", format!("{t:.0} °C"), format!("{t:.0} °C — {}", if t < 70.0 { "normal" } else if t < 80.0 { "warm" } else { "⚠ hot" }), if t >= 80.0 { Red } else if t >= 70.0 { Amber } else { Green });
    }
    if let Some(spare) = n.available_spare {
        let below = n.spare_threshold.map(|t| spare <= t).unwrap_or(false);
        add(
            0x03,
            "Available Spare",
            format!("{spare}%"),
            if below { format!("⚠ Spare blocks at {spare}% — at or below the drive's own threshold ({}%)", n.spare_threshold.unwrap_or(0)) } else { format!("{spare}% of spare blocks remaining (100% = new)") },
            if below { Red } else if spare < 50 { Amber } else { Green },
        );
    }
    if let Some(thr) = n.spare_threshold {
        add(0x04, "Available Spare Threshold", format!("{thr}%"), "Spare level below which the drive raises a critical warning".into(), Green);
    }
    if let Some(p) = n.percentage_used {
        add(
            0x05,
            "Percentage Used",
            format!("{p}%"),
            if p >= 100 { format!("{p}% — the manufacturer's endurance rating has been reached (the drive can keep working, but plan a backup and replacement)") } else { format!("{p}% of the rated endurance used (estimate from the drive; 0% = new)") },
            if p >= 100 { Red } else if p >= 80 { Amber } else { Green },
        );
    }
    if let Some(g) = n.data_read_gb {
        add(0x06, "Data Units Read", fmt_gb(g), format!("{} read over the drive's lifetime", fmt_gb(g)), Green);
    }
    if let Some(g) = n.data_written_gb {
        add(0x07, "Data Units Written", fmt_gb(g), format!("{} written over the drive's lifetime", fmt_gb(g)), Green);
    }
    if let Some(v) = n.host_reads {
        add(0x08, "Host Read Commands", group(v), "Read commands completed over the drive's lifetime".into(), Green);
    }
    if let Some(v) = n.host_writes {
        add(0x09, "Host Write Commands", group(v), "Write commands completed over the drive's lifetime".into(), Green);
    }
    if let Some(m) = n.busy_minutes {
        add(0x0A, "Controller Busy Time", format!("{} min", group(m)), format!("{} minutes ({} h) the controller spent processing I/O", group(m), group(m / 60)), Green);
    }
    if let Some(v) = n.power_cycles {
        add(0x0B, "Power Cycles", group(v), format!("{} power cycles (on/off)", group(v)), Green);
    }
    if let Some(v) = n.power_on_hours {
        add(0x0C, "Power-On Hours", format!("{} h", group(v)), format!("{} hours powered on ({} days)", group(v), group(v / 24)), Green);
    }
    if let Some(v) = n.unsafe_shutdowns {
        add(0x0D, "Unsafe Shutdowns", group(v), "Power lost without a clean shutdown (common on laptops; a very high count on a desktop deserves a look at the PSU)".into(), Green);
    }
    if let Some(e) = n.media_errors {
        add(
            0x0E,
            "Media and Data Integrity Errors",
            group(e),
            if e == 0 { "No media or data integrity errors — OK".into() } else { format!("⚠ {} unrecovered media/data integrity error(s) — back up and check the drive", group(e)) },
            if e == 0 { Green } else { Red },
        );
    }
    if let Some(v) = n.err_log_entries {
        add(0x0F, "Error Information Log Entries", group(v), "Entries in the drive's error log — often harmless (e.g. invalid commands from the OS); the media-error counter is the reliable signal".into(), Green);
    }
    if let Some(w) = n.warn_temp_minutes {
        add(
            0x10,
            "Warning Composite Temperature Time",
            format!("{} min", group(w)),
            if w == 0 { "The drive never exceeded its warning temperature — OK".into() } else { format!("⚠ {} minutes spent above the warning temperature — check cooling", group(w)) },
            if w == 0 { Green } else { Amber },
        );
    }
    if let Some(c) = n.crit_temp_minutes {
        add(
            0x11,
            "Critical Composite Temperature Time",
            format!("{} min", group(c)),
            if c == 0 { "The drive never reached its critical temperature — OK".into() } else { format!("⚠ {} minutes spent above the critical temperature", group(c)) },
            if c == 0 { Green } else { Red },
        );
    }
    if n.throttle_light_count.is_some() || n.throttle_heavy_count.is_some() {
        let l = n.throttle_light_count.unwrap_or(0);
        let h = n.throttle_heavy_count.unwrap_or(0);
        let secs = n.throttle_light_secs.unwrap_or(0) + n.throttle_heavy_secs.unwrap_or(0);
        let time = if secs >= 3600 { format!("{:.1} h", secs as f64 / 3600.0) } else if secs >= 60 { format!("{} min", secs / 60) } else { format!("{secs} s") };
        add(
            0x12,
            "Thermal Throttling",
            format!("{}×", group(l + h)),
            if l + h == 0 {
                "The drive never slowed down because of heat — OK".into()
            } else if h > 0 {
                format!("⚠ Slowed down by heat {} times ({} heavily), {time} in all — needs better cooling (heatsink / airflow)", group(l + h), group(h))
            } else {
                format!("Slowed down lightly by heat {} times, {time} in all — normal under long heavy use; often means it runs warm", group(l))
            },
            if l + h == 0 { Green } else if h > 0 { Red } else { Amber },
        );
    }
    rows
}

/// The SMART health score (0–100) of an ATA drive from its attributes, starting from `initial` (100 when nothing else
/// is known). Returns the score and a short explanation. NVMe drives have no attributes and keep `initial`.
pub fn health_score(attrs: &[SmartAttr], initial: i32) -> (i32, String) {
    if attrs.is_empty() {
        return (initial, String::new());
    }
    let wear = attrs.iter().find(|a| matches!(a.id, 0xE9 | 0xE7 | 0xE8) && a.current > 0 && a.current <= 100 && a.threshold > 0);
    let mut notes: Vec<String> = Vec::new();
    let mut score: i32;
    if let Some(w) = wear {
        score = w.current as i32;
        notes.push(format!("wear attribute 0x{:02X} = {}%", w.id, w.current));
    } else {
        score = 100;
        for a in attrs.iter().filter(|a| a.critical && a.threshold > 0) {
            let margin = a.current as i32 - a.threshold as i32;
            if margin <= 0 {
                score -= 40;
                notes.push(format!("0x{:02X} failed (value {} ≤ threshold {})", a.id, a.current, a.threshold));
            } else if margin <= 5 {
                score -= 20;
                notes.push(format!("0x{:02X} close to its threshold", a.id));
            } else if margin <= 15 {
                score -= 8;
                notes.push(format!("0x{:02X} small margin to its threshold", a.id));
            }
        }
        let poh = attrs.iter().find(|a| a.id == 0x09).map(|a| a.raw).unwrap_or(0);
        for a in attrs.iter().filter(|a| matches!(a.id, 0x05 | 0xBB | 0xBC | 0xC5 | 0xC6) && a.raw > 0 && a.threshold == 0) {
            let penalty = if a.id == 0xBC && poh > 0 {
                let rate = a.raw as f64 / poh as f64 * 1000.0;
                if rate <= 1.0 {
                    2
                } else if rate <= 5.0 {
                    4
                } else if rate <= 20.0 {
                    7
                } else if rate <= 100.0 {
                    12
                } else {
                    18
                }
            } else {
                raw_penalty(a.raw)
            };
            score -= penalty;
            notes.push(format!("0x{:02X} raw {} (−{penalty})", a.id, a.raw));
        }
    }
    // bad blocks and lost data count even when the normalized value is still far from its threshold
    for a in attrs {
        let bad_kind = matches!(a.id, 0x05 | 0xC5 | 0xC6 | 0xBB) || a.is_runtime_bad_block();
        if !bad_kind || a.raw <= 0 {
            continue;
        }
        let already = wear.is_none() && a.threshold == 0 && matches!(a.id, 0x05 | 0xBB | 0xC5 | 0xC6);
        if already {
            continue;
        }
        if a.is_runtime_bad_block() && attrs.iter().any(|x| x.id == 0x05 && x.raw == a.raw) {
            continue;
        }
        let p = raw_penalty(a.raw);
        score -= p;
        notes.push(format!("0x{:02X} raw {} (−{p})", a.id, a.raw));
    }
    let lost_data = attrs.iter().any(|a| matches!(a.id, 0xBB | 0xC6) && a.raw > 0);
    if lost_data && score > 79 {
        score = 79;
        notes.push("uncorrectable errors → at most 79 %".into());
    }
    let score = score.clamp(0, 100).min(initial.max(0));
    (score, notes.join("; "))
}

fn raw_penalty(raw: i64) -> i32 {
    if raw <= 5 {
        2
    } else if raw <= 20 {
        4
    } else if raw <= 100 {
        7
    } else if raw <= 500 {
        12
    } else {
        18
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Level {
    Unknown,
    Good,
    Watch,
    Failing,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Level::Good => "Healthy",
            Level::Watch => "Warning",
            Level::Failing => "Critical",
            Level::Unknown => "No health data",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Verdict {
    pub has_data: bool,
    pub percent: i32,
    pub is_life_left: bool,
    pub life_left: Option<i32>,
    pub score: i32,
    pub level: Level,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

impl Verdict {
    pub fn unknown() -> Self {
        Verdict { has_data: false, percent: 0, is_life_left: false, life_left: None, score: 0, level: Level::Unknown, problems: vec![], notes: vec![] }
    }
    pub fn percent_text(&self) -> String {
        if self.has_data && self.percent > 0 { format!("{}%", self.percent) } else { "—".into() }
    }
}

/// Everything the verdict needs about one drive.
pub struct DriveInput<'a> {
    pub is_hdd: bool,
    /// 0 = not worked out
    pub health_percent: i32,
    pub attrs: &'a [SmartAttr],
    pub nvme_rows: &'a [NvmeRow],
    pub predicts_failure: bool,
}

const HEAT_ROWS: [&str; 4] = ["Composite Temperature", "Warning Composite Temperature Time", "Critical Composite Temperature Time", "Thermal Throttling"];
const CRITICAL_NVME_ROWS: [&str; 3] = ["Critical Warning", "Available Spare", "Media and Data Integrity Errors"];

/// The one health verdict of a drive (ported rules of DriveVerdict.Of).
pub fn verdict_of(d: &DriveInput) -> Verdict {
    let has_data = !d.attrs.is_empty() || !d.nvme_rows.is_empty();
    if !has_data {
        return Verdict::unknown();
    }
    let mut red: Vec<String> = Vec::new();
    let mut amber: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for a in d.attrs {
        let c = a.light();
        if c == Light::Green {
            continue;
        }
        if a.id == 0xC2 || a.id == 0xBE {
            notes.push(a.name.clone());
            continue;
        }
        let critical = c == Light::Red && (a.id == 0xC6 || a.id == 0xBB || a.is_runtime_bad_block() || (a.threshold > 0 && a.current <= a.threshold));
        if critical { red.push(a.name.clone()) } else { amber.push(a.name.clone()) }
    }
    for r in d.nvme_rows {
        if r.light == Light::Green {
            continue;
        }
        if HEAT_ROWS.iter().any(|h| r.name.eq_ignore_ascii_case(h)) {
            notes.push(r.name.clone());
            continue;
        }
        if r.name.eq_ignore_ascii_case("Percentage Used") {
            continue;
        }
        if r.light == Light::Red && CRITICAL_NVME_ROWS.iter().any(|h| r.name.eq_ignore_ascii_case(h)) {
            red.push(r.name.clone())
        } else {
            amber.push(r.name.clone())
        }
    }
    if d.predicts_failure {
        red.insert(0, "SMART failure prediction".into());
    }
    let score = if d.health_percent > 0 { d.health_percent.clamp(0, 100) } else if !red.is_empty() { 0 } else { 100 };
    let life = life_left_of(d);
    let mut percent = match life {
        Some(l) => score.min(l),
        None => score,
    };
    let is_life = matches!(life, Some(l) if l <= score);
    let level = if !red.is_empty() || score < 60 || matches!(life, Some(l) if l <= 10) {
        Level::Failing
    } else if !amber.is_empty() || score < 90 || matches!(life, Some(l) if l <= 30) {
        Level::Watch
    } else {
        Level::Good
    };
    if level == Level::Watch {
        percent = percent.min(80);
    } else if level == Level::Failing {
        percent = percent.min(40);
    }
    let mut problems = red;
    for a in amber {
        if !problems.contains(&a) {
            problems.push(a);
        }
    }
    notes.dedup();
    Verdict { has_data: true, percent, is_life_left: is_life, life_left: life, score, level, problems, notes }
}

/// The life left an SSD reports: the normalized wear attribute, or 100 − NVMe "Percentage Used". HDD: none.
pub fn life_left_of(d: &DriveInput) -> Option<i32> {
    if d.is_hdd {
        return None;
    }
    let wear = [0xE7u8, 0xE9, 0xB1, 0xAD].iter().find_map(|id| d.attrs.iter().find(|a| a.id == *id));
    if let Some(w) = wear {
        if w.current > 0 && w.current <= 100 && (w.id == 0xB1 || w.id == 0xAD || w.name_says_life()) {
            return Some(w.current as i32);
        }
    }
    let used = d.nvme_rows.iter().find(|r| r.name.eq_ignore_ascii_case("Percentage Used"))?;
    let digits: String = used.raw.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
    let u: i32 = digits.parse().ok()?;
    (0..=100).contains(&u).then_some(100 - u)
}

/// Convenience: verdict straight from a smartctl report.
#[allow(dead_code)]
pub fn verdict_for_report(r: &SmartReport) -> Verdict {
    let rows = nvme_rows(r);
    let (score, _) = health_score(&r.attrs, 100);
    verdict_of(&DriveInput { is_hdd: r.is_hdd(), health_percent: score, attrs: &r.attrs, nvme_rows: &rows, predicts_failure: r.passed == Some(false) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, raw: &str, light: Light) -> NvmeRow {
        NvmeRow { id: 0, name: name.into(), raw: raw.into(), desc: String::new(), light }
    }

    fn attr(id: u8, name: &str, cur: u8, raw: i64) -> SmartAttr {
        SmartAttr { id, name: name.into(), current: cur, raw, ..Default::default() }
    }

    #[test]
    fn nvme_life_left_is_the_figure_heat_history_does_not_make_it_watch() {
        let rows = vec![row("Critical Warning", "0x00", Light::Green), row("Percentage Used", "7%", Light::Green), row("Warning Composite Temperature Time", "12 min", Light::Amber)];
        let v = verdict_of(&DriveInput { is_hdd: false, health_percent: 100, attrs: &[], nvme_rows: &rows, predicts_failure: false });
        assert!(v.has_data);
        assert_eq!(v.percent, 93);
        assert!(v.is_life_left);
        assert_eq!(v.level, Level::Good);
        assert!(v.notes.contains(&"Warning Composite Temperature Time".to_string()));
    }

    #[test]
    fn no_smart_data_is_unknown_not_zero_percent() {
        let v = verdict_of(&DriveInput { is_hdd: false, health_percent: 0, attrs: &[], nvme_rows: &[], predicts_failure: false });
        assert!(!v.has_data);
        assert_eq!(v.level, Level::Unknown);
        assert_eq!(v.percent_text(), "—");
    }

    #[test]
    fn pending_sectors_are_a_warning_and_the_figure_follows_the_word() {
        let attrs = vec![attr(0xC5, "Current Pending Sector Count", 100, 8)];
        let v = verdict_of(&DriveInput { is_hdd: true, health_percent: 96, attrs: &attrs, nvme_rows: &[], predicts_failure: false });
        assert_eq!(v.level, Level::Watch);
        assert!(!v.is_life_left);
        assert_eq!(v.percent, 80);
    }

    #[test]
    fn unreadable_sectors_are_critical_and_at_most_40_percent() {
        let attrs = vec![attr(0xC6, "Offline Uncorrectable", 100, 3)];
        let v = verdict_of(&DriveInput { is_hdd: true, health_percent: 96, attrs: &attrs, nvme_rows: &[], predicts_failure: false });
        assert_eq!(v.level, Level::Failing);
        assert_eq!(v.percent, 40);
    }

    #[test]
    fn worn_ssd_needs_attention_only_when_little_life_is_left() {
        let rows = vec![row("Percentage Used", "25%", Light::Green)];
        assert_eq!(verdict_of(&DriveInput { is_hdd: false, health_percent: 100, attrs: &[], nvme_rows: &rows, predicts_failure: false }).level, Level::Good);
        let rows = vec![row("Percentage Used", "75%", Light::Green)];
        assert_eq!(verdict_of(&DriveInput { is_hdd: false, health_percent: 100, attrs: &[], nvme_rows: &rows, predicts_failure: false }).level, Level::Watch);
    }

    #[test]
    fn traffic_lights() {
        assert_eq!(attr(0x05, "Reallocated Sector Ct", 100, 0).light(), Light::Green);
        assert_eq!(attr(0x05, "Reallocated Sector Ct", 100, 1).light(), Light::Red);
        assert_eq!(attr(0xBC, "Command Timeout", 100, 3).light(), Light::Green);
        assert_eq!(attr(0xBC, "Command Timeout", 100, 6).light(), Light::Amber);
        assert_eq!(attr(0xC2, "Temperature Celsius", 100, 52).light(), Light::Amber);
        let mut a = attr(0x01, "Raw Read Error Rate", 5, 0);
        a.threshold = 6;
        assert_eq!(a.light(), Light::Red);
    }

    #[test]
    fn health_score_penalizes_bad_sectors_and_caps_lost_data() {
        let attrs = vec![attr(0x09, "Power On Hours", 100, 10_000), attr(0xC6, "Offline Uncorrectable", 100, 3)];
        let (s, _) = health_score(&attrs, 100);
        assert!(s <= 79);
        let clean = vec![attr(0x09, "Power On Hours", 100, 10_000)];
        assert_eq!(health_score(&clean, 100).0, 100);
    }

    #[test]
    fn parses_smartctl_nvme_json() {
        let json = r#"{"smartctl":{"exit_status":0},"device":{"name":"/dev/sda","type":"nvme"},"model_name":"Lexar SSD NM620 1TB",
            "serial_number":"X1","firmware_version":"V1","user_capacity":{"bytes":1024209543168},"smart_status":{"passed":true},
            "nvme_smart_health_information_log":{"critical_warning":0,"temperature":38,"available_spare":100,"available_spare_threshold":10,
            "percentage_used":7,"data_units_read":2000000,"data_units_written":3000000,"power_cycles":500,"power_on_hours":1200,
            "unsafe_shutdowns":20,"media_errors":0,"num_err_log_entries":5,"warning_temp_time":12,"critical_comp_time":0}}"#;
        let r = parse_smartctl_json(json).unwrap();
        assert!(r.is_nvme());
        assert_eq!(r.temperature, Some(38.0));
        let v = verdict_for_report(&r);
        assert_eq!(v.level, Level::Good);
        assert_eq!(v.percent, 93);
    }

    #[test]
    fn parses_smartctl_ata_json() {
        let json = r#"{"device":{"name":"/dev/sdb","type":"sat"},"model_name":"WDC WD10EZEX","rotation_rate":7200,
            "smart_status":{"passed":true},"temperature":{"current":35},
            "ata_smart_attributes":{"table":[
              {"id":5,"name":"Reallocated_Sector_Ct","value":200,"worst":200,"thresh":140,"flags":{"prefailure":true},"raw":{"value":0,"string":"0"}},
              {"id":197,"name":"Current_Pending_Sector","value":200,"worst":200,"thresh":0,"flags":{"prefailure":false},"raw":{"value":2,"string":"2"}}]}}"#;
        let r = parse_smartctl_json(json).unwrap();
        assert!(r.is_hdd());
        assert_eq!(r.attrs.len(), 2);
        assert_eq!(r.attrs[0].name, "Reallocated Sector Ct");
        let v = verdict_for_report(&r);
        assert_eq!(v.level, Level::Watch);
    }
}
