// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Blue screens: the headers of the kernel dump files (Minidump folder and MEMORY.DMP) plus the crash records in the
//! System log (WER-SystemErrorReporting 1001 and Kernel-Power 41 with a bug check code), merged into one list.

use super::evt;
use super::startup::expand_env;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct CrashEntry {
    pub time: DateTime<Local>,
    pub bugcheck_code: Option<u32>,
    /// STOP code name (e.g. MEMORY_MANAGEMENT); "Unknown" when the code is not known.
    pub bugcheck_name: String,
    /// Suspected driver file (not found by this version: needs a stack walk of the dump).
    pub culprit: Option<String>,
    /// Where the record came from ("Minidump", "Memory dump", "Event log (WER)", "Kernel-Power 41").
    pub source: String,
    pub file: Option<PathBuf>,
    /// The four bug check parameters, when known.
    pub params: Option<[u64; 4]>,
    /// Dump type ("Minidump (triage)", "Kernel dump", …) for dump files.
    pub dump_kind: Option<String>,
}

impl CrashEntry {
    pub fn code_hex(&self) -> String {
        self.bugcheck_code.map(|c| format!("0x{c:08X}")).unwrap_or_else(|| "—".into())
    }
}

// ───────────────────────────── dump header ─────────────────────────────

const SIG_PAGE: u32 = 0x4547_4150; // "PAGE"
const SIG_DU64: u32 = 0x3436_5544; // "DU64"
const SIG_DUMP: u32 = 0x504D_5544; // "DUMP" (32-bit)

#[derive(Clone, Debug, PartialEq)]
pub struct DumpHeader {
    pub bugcheck: u32,
    pub params: [u64; 4],
    pub time: Option<DateTime<Utc>>,
    pub kind: String,
    pub arch: String,
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    let s = b.get(o..o + 8)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

/// FILETIME (UTC) → time, only when it is a believable date (2001 … tomorrow).
fn filetime_utc(ft: u64) -> Option<DateTime<Utc>> {
    if ft == 0 {
        return None;
    }
    let secs = (ft / 10_000_000) as i64 - 11_644_473_600;
    let nanos = ((ft % 10_000_000) * 100) as u32;
    let d = Utc.timestamp_opt(secs, nanos).single()?;
    (d.year() >= 2001 && d <= Utc::now() + chrono::Duration::days(1)).then_some(d)
}

fn dump_type_name(t: u32) -> String {
    match t {
        1 => "Full dump".into(),
        2 => "Kernel dump".into(),
        4 => "Minidump (triage)".into(),
        5 => "Bitmap dump".into(),
        6 => "Live kernel bitmap".into(),
        8 => "Kernel memory dump".into(),
        9 => "Kernel + user memory dump".into(),
        0xA => "Complete memory dump".into(),
        _ => format!("type {t}"),
    }
}

fn machine_name(m: u32) -> String {
    match m {
        0x8664 => "x64".into(),
        0xAA64 => "ARM64".into(),
        0x014C => "x86".into(),
        _ => format!("0x{m:X}"),
    }
}

/// Reads the bug check code, its parameters, the crash time and the dump type from the first 4 KB of a kernel dump.
pub fn parse_dump_header(b: &[u8]) -> Option<DumpHeader> {
    if u32_at(b, 0)? != SIG_PAGE {
        return None;
    }
    match u32_at(b, 4)? {
        SIG_DU64 => Some(DumpHeader {
            arch: machine_name(u32_at(b, 0x30)?),
            bugcheck: u32_at(b, 0x38)?,
            params: [u64_at(b, 0x40)?, u64_at(b, 0x48)?, u64_at(b, 0x50)?, u64_at(b, 0x58)?],
            kind: dump_type_name(u32_at(b, 0xF98)?),
            time: filetime_utc(u64_at(b, 0xFA8)?),
        }),
        SIG_DUMP => Some(DumpHeader {
            arch: machine_name(u32_at(b, 0x20)?),
            bugcheck: u32_at(b, 0x28)?,
            params: [u32_at(b, 0x2C)? as u64, u32_at(b, 0x30)? as u64, u32_at(b, 0x34)? as u64, u32_at(b, 0x38)? as u64],
            kind: dump_type_name(u32_at(b, 0xF88)?),
            time: filetime_utc(u64_at(b, 0xFC0)?),
        }),
        _ => None,
    }
}

// ───────────────────────────── settings ─────────────────────────────

/// Where Windows writes crash dumps and what kind it writes.
#[derive(Clone, Debug, Default)]
pub struct DumpSettings {
    /// CrashDumpEnabled: 0 none, 1 complete, 2 kernel, 3 small, 7 automatic.
    pub enabled: Option<u32>,
    pub minidump_dir: PathBuf,
    pub dump_file: PathBuf,
    pub auto_reboot: Option<bool>,
}

impl DumpSettings {
    pub fn kind_label(&self) -> &'static str {
        match self.enabled {
            Some(0) => "Off — no dump is written",
            Some(1) => "Complete memory dump",
            Some(2) => "Kernel memory dump",
            Some(3) => "Small memory dump (minidump)",
            Some(7) => "Automatic memory dump",
            Some(_) => "Other",
            None => "—",
        }
    }
}

pub fn dump_settings() -> DumpSettings {
    use winreg::HKLM;
    let windir = crate::util::windows_dir();
    let mut s = DumpSettings { minidump_dir: windir.join("Minidump"), dump_file: windir.join("MEMORY.DMP"), ..Default::default() };
    if let Ok(k) = HKLM.open_subkey(r"SYSTEM\CurrentControlSet\Control\CrashControl") {
        s.enabled = k.get_value::<u32, _>("CrashDumpEnabled").ok();
        s.auto_reboot = k.get_value::<u32, _>("AutoReboot").ok().map(|v| v != 0);
        if let Ok(d) = k.get_value::<String, _>("MinidumpDir") {
            if !d.trim().is_empty() {
                s.minidump_dir = PathBuf::from(expand_env(d.trim()));
            }
        }
        if let Ok(f) = k.get_value::<String, _>("DumpFile") {
            if !f.trim().is_empty() {
                s.dump_file = PathBuf::from(expand_env(f.trim()));
            }
        }
    }
    s
}

// ───────────────────────────── collection ─────────────────────────────

fn name_of(code: Option<u32>) -> String {
    match code {
        Some(c) => crate::logic::bsod::describe_bugcheck(c).0,
        None => "Unknown".into(),
    }
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 0x1000];
    let mut got = 0;
    while got < buf.len() {
        let n = f.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    buf.truncate(got);
    Ok(buf)
}

fn dump_entry(path: &Path, source: &str, denied: &mut bool) -> Option<CrashEntry> {
    let head = match read_head(path) {
        Ok(h) => h,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                *denied = true;
            }
            return None;
        }
    };
    let h = parse_dump_header(&head)?;
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok().map(DateTime::<Local>::from);
    let time = h.time.map(|t| t.with_timezone(&Local)).or(modified)?;
    Some(CrashEntry {
        time,
        bugcheck_code: Some(h.bugcheck),
        bugcheck_name: name_of(Some(h.bugcheck)),
        culprit: None,
        source: source.into(),
        file: Some(path.to_path_buf()),
        params: Some(h.params),
        dump_kind: Some(format!("{} · {}", h.kind, h.arch)),
    })
}

fn parse_hex(s: &str) -> Option<u64> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u64::from_str_radix(t, 16).ok()
}

/// WER 1001 param1: "0x00000139 (0x0000000000000003, 0x…, 0x…, 0x…)".
pub fn parse_wer_param1(s: &str) -> Option<(u32, Option<[u64; 4]>)> {
    let s = s.trim();
    let code_end = s.find(|c: char| c == ' ' || c == '(').unwrap_or(s.len());
    let code = parse_hex(&s[..code_end])? as u32;
    let params = s.find('(').and_then(|o| {
        let inner = &s[o + 1..s.rfind(')')?];
        let v: Vec<u64> = inner.split(',').filter_map(parse_hex).collect();
        (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
    });
    Some((code, params))
}

fn wer_entries() -> Result<Vec<CrashEntry>, String> {
    let xpath = "*[System[Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting'] and EventID=1001]]";
    let raws = evt::query("System", xpath, 500, false, &|| false)?;
    Ok(raws
        .iter()
        .filter_map(|r| {
            let time = evt::time_created(&r.xml)?;
            let (code, params) = evt::data(&r.xml, "param1").and_then(|p| parse_wer_param1(&p)).map_or((None, None), |(c, p)| (Some(c), p));
            let file = evt::data(&r.xml, "param2").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).map(PathBuf::from);
            Some(CrashEntry { time, bugcheck_code: code, bugcheck_name: name_of(code), culprit: None, source: "Event log (WER)".into(), file, params, dump_kind: None })
        })
        .collect())
}

fn kernel_power_entries() -> Result<Vec<CrashEntry>, String> {
    let xpath = "*[System[Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41]]";
    let raws = evt::query("System", xpath, 500, false, &|| false)?;
    Ok(raws
        .iter()
        .filter_map(|r| {
            let code: u32 = evt::data(&r.xml, "BugcheckCode")?.trim().parse().ok()?;
            if code == 0 {
                return None; // power loss / hard reset, not a blue screen
            }
            let time = evt::time_created(&r.xml)?;
            let p: Vec<u64> = (1..=4).filter_map(|i| evt::data(&r.xml, &format!("BugcheckParameter{i}")).and_then(|v| parse_hex(&v))).collect();
            let params = (p.len() == 4).then(|| [p[0], p[1], p[2], p[3]]);
            Some(CrashEntry { time, bugcheck_code: Some(code), bugcheck_name: name_of(Some(code)), culprit: None, source: "Kernel-Power 41".into(), file: None, params, dump_kind: None })
        })
        .collect())
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Folds event records into the list: an event describes an existing entry when it names the same dump file
/// (minidump names are unique), or has the same code and was written between 30 minutes before and 7 days after
/// it (events are written at the next boot). Otherwise it becomes an entry of its own.
pub fn merge(mut entries: Vec<CrashEntry>, events: Vec<CrashEntry>) -> Vec<CrashEntry> {
    // Sources already folded into each entry: an entry takes at most one record of each kind.
    let mut absorbed: Vec<Vec<String>> = entries.iter().map(|e| vec![e.source.clone()]).collect();
    let mut events = events;
    events.sort_by_key(|e| e.time);
    for ev in events {
        let by_file = ev.file.as_ref().and_then(|f| {
            let unique = !f.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("MEMORY.DMP"));
            if !unique {
                return None;
            }
            entries.iter().position(|e| e.file.as_ref().is_some_and(|ef| same_file(ef, f)))
        });
        let by_time = || {
            entries
                .iter()
                .enumerate()
                .filter(|(i, _)| !absorbed[*i].contains(&ev.source))
                .filter(|(_, e)| e.bugcheck_code.is_none() || ev.bugcheck_code.is_none() || e.bugcheck_code == ev.bugcheck_code)
                .map(|(i, e)| (i, (ev.time - e.time).num_minutes()))
                .filter(|(_, d)| (-30..=7 * 24 * 60).contains(d))
                .min_by_key(|(_, d)| d.abs())
                .map(|(i, _)| i)
        };
        match by_file.or_else(by_time) {
            Some(i) => {
                absorbed[i].push(ev.source.clone());
                let e = &mut entries[i];
                if e.bugcheck_code.is_none() {
                    e.bugcheck_code = ev.bugcheck_code;
                    e.bugcheck_name = ev.bugcheck_name.clone();
                }
                if e.params.is_none() {
                    e.params = ev.params;
                }
                if e.file.is_none() {
                    e.file = ev.file.clone();
                }
                e.source = format!("{} + {}", e.source, ev.source);
            }
            None => {
                absorbed.push(vec![ev.source.clone()]);
                entries.push(ev);
            }
        }
    }
    entries.sort_by(|a, b| b.time.cmp(&a.time));
    entries
}

#[derive(Clone, Debug, Default)]
pub struct CrashScan {
    pub entries: Vec<CrashEntry>,
    /// Things the user should know (dump folder needs administrator, log unreadable…).
    pub notes: Vec<String>,
    pub settings: DumpSettings,
    pub dumps_read: usize,
}

/// Reads everything; never fails (problems end up in `notes`).
pub fn scan() -> CrashScan {
    let settings = dump_settings();
    let mut notes = Vec::new();
    let mut denied = false;
    let mut dumps = Vec::new();
    match std::fs::read_dir(&settings.minidump_dir) {
        Ok(rd) => {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dmp")) {
                    if let Some(c) = dump_entry(&p, "Minidump", &mut denied) {
                        dumps.push(c);
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => denied = true,
        Err(_) => {}
    }
    if settings.dump_file.exists() {
        if let Some(c) = dump_entry(&settings.dump_file, "Memory dump", &mut denied) {
            dumps.push(c);
        }
    }
    if denied {
        notes.push("The dump files need administrator rights to read; without them only the event log records are listed.".into());
    }
    let dumps_read = dumps.len();
    let mut events = Vec::new();
    for r in [wer_entries(), kernel_power_entries()] {
        match r {
            Ok(v) => events.extend(v),
            Err(e) => notes.push(format!("Could not read the System log: {e}")),
        }
    }
    CrashScan { entries: merge(dumps, events), notes, settings, dumps_read }
}

/// Blue screens found on this PC, newest first, de-duplicated across dump files and event records.
pub fn list() -> Result<Vec<CrashEntry>, String> {
    let s = scan();
    if s.entries.is_empty() && s.dumps_read == 0 && s.notes.iter().any(|n| n.starts_with("Could not read")) {
        return Err(s.notes.join(" "));
    }
    Ok(s.entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header64() -> Vec<u8> {
        let mut b = vec![0u8; 0x1000];
        b[0..4].copy_from_slice(b"PAGE");
        b[4..8].copy_from_slice(b"DU64");
        b[0x30..0x34].copy_from_slice(&0x8664u32.to_le_bytes());
        b[0x38..0x3C].copy_from_slice(&0x9Fu32.to_le_bytes());
        for i in 0..4u64 {
            let o = 0x40 + i as usize * 8;
            b[o..o + 8].copy_from_slice(&(0x1000 + i).to_le_bytes());
        }
        b[0xF98..0xF9C].copy_from_slice(&4u32.to_le_bytes());
        // 2024-01-02 03:04:05 UTC as FILETIME
        let unix = Utc.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap().timestamp() as u64;
        let ft = (unix + 11_644_473_600) * 10_000_000;
        b[0xFA8..0xFB0].copy_from_slice(&ft.to_le_bytes());
        b
    }

    #[test]
    fn parses_64bit_header() {
        let h = parse_dump_header(&header64()).expect("header");
        assert_eq!(h.bugcheck, 0x9F);
        assert_eq!(h.params, [0x1000, 0x1001, 0x1002, 0x1003]);
        assert_eq!(h.kind, "Minidump (triage)");
        assert_eq!(h.arch, "x64");
        assert_eq!(h.time.unwrap().format("%Y-%m-%d %H:%M:%S").to_string(), "2024-01-02 03:04:05");
    }

    #[test]
    fn rejects_bad_signature_and_implausible_time() {
        let mut b = header64();
        b[0xFA8..0xFB0].copy_from_slice(&u64::MAX.wrapping_div(2).to_le_bytes());
        assert_eq!(parse_dump_header(&b).unwrap().time, None);
        b[0..4].copy_from_slice(b"MDMP");
        assert!(parse_dump_header(&b).is_none());
        assert!(parse_dump_header(&[0u8; 16]).is_none());
    }

    #[test]
    fn parses_32bit_header() {
        let mut b = vec![0u8; 0x1000];
        b[0..4].copy_from_slice(b"PAGE");
        b[4..8].copy_from_slice(b"DUMP");
        b[0x20..0x24].copy_from_slice(&0x14Cu32.to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&0x0Au32.to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&7u32.to_le_bytes());
        let h = parse_dump_header(&b).expect("header");
        assert_eq!((h.bugcheck, h.params[0], h.arch.as_str()), (0x0A, 7, "x86"));
        assert_eq!(h.time, None);
    }

    #[test]
    fn parses_wer_param1() {
        let (c, p) = parse_wer_param1("0x00000139 (0x0000000000000003, 0xfffff80000000000, 0x0000000000000000, 0x0000000000000001)").unwrap();
        assert_eq!(c, 0x139);
        assert_eq!(p, Some([3, 0xfffff80000000000, 0, 1]));
        assert_eq!(parse_wer_param1("0x0000009f").unwrap(), (0x9F, None));
    }

    fn entry(mins: i64, code: u32, source: &str, file: Option<&str>) -> CrashEntry {
        let base = Local.with_ymd_and_hms(2026, 11, 24, 14, 0, 0).unwrap();
        CrashEntry {
            time: base + chrono::Duration::minutes(mins),
            bugcheck_code: Some(code),
            bugcheck_name: name_of(Some(code)),
            culprit: None,
            source: source.into(),
            file: file.map(PathBuf::from),
            params: None,
            dump_kind: None,
        }
    }

    #[test]
    fn merges_events_into_dumps() {
        let dumps = vec![entry(0, 0x139, "Memory dump", Some(r"C:\Windows\MEMORY.DMP")), entry(-5000, 0x9F, "Minidump", Some(r"C:\Windows\Minidump\a.dmp"))];
        let events = vec![
            entry(1, 0x139, "Event log (WER)", Some(r"C:\Windows\MEMORY.DMP")),
            entry(0, 0x139, "Kernel-Power 41", None),
            entry(-3000, 0x9F, "Event log (WER)", Some(r"c:\windows\minidump\A.dmp")), // same file, far in time
            entry(-20000, 0x50, "Kernel-Power 41", None),                               // a crash with no dump left
        ];
        let m = merge(dumps, events);
        assert_eq!(m.len(), 3, "{m:#?}");
        assert_eq!(m[0].source, "Memory dump + Kernel-Power 41 + Event log (WER)");
        assert_eq!(m[2].bugcheck_code, Some(0x50));
    }
}
