// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (power page) © Paul Chirilă — unofficial Rust port.
//
//! Power plans (powrprof), sleep / wake history (System event log via wevtutil), fast startup and hibernate
//! state (registry), `powercfg /requests` and the battery report.

use std::path::PathBuf;

use chrono::{DateTime, Local, Utc};
use windows::core::GUID;

// ───────────────────────────── power plans ─────────────────────────────

#[derive(Clone, Debug)]
pub struct PowerPlan {
    pub guid: GUID,
    pub name: String,
    pub active: bool,
}

fn guid_text(g: &GUID) -> String {
    format!("{g:?}").to_ascii_lowercase()
}

fn friendly_name(g: &GUID) -> String {
    use windows::Win32::System::Power::PowerReadFriendlyName;
    unsafe {
        let mut size = 0u32;
        if PowerReadFriendlyName(None, Some(g), None, None, None, &mut size).0 != 0 || size < 2 {
            return guid_text(g);
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        if PowerReadFriendlyName(None, Some(g), None, None, Some(buf.as_mut_ptr() as *mut u8), &mut size).0 != 0 {
            return guid_text(g);
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        if s.trim().is_empty() { guid_text(g) } else { s }
    }
}

fn active_scheme() -> Option<GUID> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::System::Power::PowerGetActiveScheme;
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p).0 != 0 || p.is_null() {
            return None;
        }
        let g = *p;
        let _ = LocalFree(Some(HLOCAL(p as *mut _)));
        Some(g)
    }
}

/// All power schemes, with the active one marked.
pub fn plans() -> Result<Vec<PowerPlan>, String> {
    use windows::Win32::System::Power::{ACCESS_SCHEME, PowerEnumerate};
    let active = active_scheme();
    let mut out = Vec::new();
    for i in 0..64u32 {
        let mut g = GUID::zeroed();
        let mut size = std::mem::size_of::<GUID>() as u32;
        let rc = unsafe { PowerEnumerate(None, None, None, ACCESS_SCHEME, i, Some(&mut g as *mut GUID as *mut u8), &mut size) };
        if rc.0 == 259 {
            break; // ERROR_NO_MORE_ITEMS
        }
        if rc.0 != 0 {
            if out.is_empty() {
                return Err(format!("Cannot list the power plans (error {})", rc.0));
            }
            break;
        }
        out.push(PowerPlan { name: friendly_name(&g), active: Some(g) == active, guid: g });
    }
    Ok(out)
}

/// Makes a plan active. Only called after the user confirmed.
pub fn set_active(g: &GUID) -> Result<(), String> {
    use windows::Win32::System::Power::PowerSetActiveScheme;
    let rc = unsafe { PowerSetActiveScheme(None, Some(g)) };
    if rc.0 == 0 { Ok(()) } else { Err(format!("Windows refused to change the plan (error {})", rc.0)) }
}

// ───────────────────────────── sleep / wake history ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Sleep,
    Wake,
    Start,
    Shutdown,
    Unexpected,
}

impl EventKind {
    pub fn text(self) -> &'static str {
        match self {
            EventKind::Sleep => "Sleep",
            EventKind::Wake => "Wake",
            EventKind::Start => "Start",
            EventKind::Shutdown => "Shut down",
            EventKind::Unexpected => "Unexpected shutdown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PowerEvent {
    pub time: DateTime<Utc>,
    pub kind: EventKind,
    pub detail: String,
}

impl PowerEvent {
    pub fn local(&self) -> DateTime<Local> {
        self.time.with_timezone(&Local)
    }
}

const EVENT_QUERY: &str = "*[System[(Provider[@Name='Microsoft-Windows-Kernel-Power'] and (EventID=41 or EventID=42)) or (Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1) or (Provider[@Name='Microsoft-Windows-Kernel-General'] and (EventID=12 or EventID=13))]]";

/// The newest `max` sleep / wake / start / stop events from the System log.
pub fn events(max: usize) -> Result<Vec<PowerEvent>, String> {
    let q = format!("/q:{EVENT_QUERY}");
    let c = format!("/c:{max}");
    let out = crate::util::run_hidden("wevtutil", &["qe", "System", &q, "/f:xml", &c, "/rd:true"]).map_err(|e| format!("wevtutil: {e}"))?;
    let text = crate::util::decode_console(&out.stdout);
    if !out.status.success() && text.trim().is_empty() {
        return Err(crate::util::decode_console(&out.stderr).trim().to_string());
    }
    Ok(parse_events(&text))
}

/// Text between `start` and the next `end` after it.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = s.find(start)? + start.len();
    let j = s[i..].find(end)?;
    Some(&s[i..i + j])
}

/// Value of an attribute, in single or double quotes.
fn attr<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    between(s, &format!("{name}='"), "'").or_else(|| between(s, &format!("{name}=\""), "\""))
}

fn data<'a>(ev: &'a str, name: &str) -> Option<&'a str> {
    between(ev, &format!("<Data Name='{name}'>"), "</Data>").or_else(|| between(ev, &format!("<Data Name=\"{name}\">"), "</Data>"))
}

fn sleep_reason(code: &str) -> Option<&'static str> {
    Some(match code {
        "0" => "button or lid",
        "4" => "an application",
        "6" => "hibernate after sleep",
        "7" => "idle timeout",
        _ => return None,
    })
}

/// Parses wevtutil's XML output (a sequence of `<Event>` elements without a root element).
pub fn parse_events(xml: &str) -> Vec<PowerEvent> {
    let mut out = Vec::new();
    for chunk in xml.split("<Event ").skip(1) {
        let ev = chunk.split("</Event>").next().unwrap_or(chunk);
        let Some(provider) = between(ev, "<Provider ", "/>").and_then(|p| attr(p, "Name")) else { continue };
        let Some(id) = between(ev, "<EventID", "</EventID>").and_then(|s| s.rsplit('>').next()).and_then(|s| s.trim().parse::<u32>().ok()) else { continue };
        let Some(time) = between(ev, "<TimeCreated ", "/>").and_then(|t| attr(t, "SystemTime")).and_then(|t| t.parse::<DateTime<Utc>>().ok()) else { continue };
        let (kind, detail) = match (provider, id) {
            ("Microsoft-Windows-Kernel-Power", 42) => {
                let state = match data(ev, "TargetState") {
                    Some("5") => "Hibernate",
                    _ => "Sleep",
                };
                let why = data(ev, "Reason").and_then(sleep_reason).map(|r| format!(" — {r}")).unwrap_or_default();
                (EventKind::Sleep, format!("{state}{why}"))
            }
            ("Microsoft-Windows-Kernel-Power", 41) => (EventKind::Unexpected, "The PC restarted without shutting down cleanly".into()),
            ("Microsoft-Windows-Power-Troubleshooter", 1) => {
                let src = data(ev, "WakeSourceText").map(str::trim).filter(|s| !s.is_empty());
                let slept = match (data(ev, "SleepTime").and_then(|t| t.parse::<DateTime<Utc>>().ok()), data(ev, "WakeTime").and_then(|t| t.parse::<DateTime<Utc>>().ok())) {
                    (Some(a), Some(b)) if b > a => Some(crate::util::fmt_duration((b - a).num_seconds().max(0) as u64)),
                    _ => None,
                };
                let mut d = String::new();
                if let Some(s) = slept {
                    d.push_str(&format!("after {s} asleep"));
                }
                if let Some(s) = src {
                    if !d.is_empty() {
                        d.push_str(" — ");
                    }
                    d.push_str(&format!("woken by {s}"));
                }
                (EventKind::Wake, d)
            }
            ("Microsoft-Windows-Kernel-General", 12) => (EventKind::Start, "Windows started".into()),
            ("Microsoft-Windows-Kernel-General", 13) => (EventKind::Shutdown, "Windows shut down".into()),
            _ => continue,
        };
        out.push(PowerEvent { time, kind, detail });
    }
    out.sort_by(|a, b| b.time.cmp(&a.time));
    out
}

// ───────────────────────────── settings ─────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct PowerSettings {
    pub fast_startup: Option<bool>,
    pub hibernate: Option<bool>,
}

/// Fast startup (HiberbootEnabled) and hibernate state, read from the registry.
pub fn settings() -> PowerSettings {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let read = |path: &str, name: &str| -> Option<u32> { hklm.open_subkey(path).ok()?.get_value::<u32, _>(name).ok() };
    let fast = read(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power", "HiberbootEnabled").map(|v| v != 0);
    let hib = read(r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled")
        .or_else(|| read(r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabledDefault"))
        .map(|v| v != 0);
    // fast startup needs hibernation; without it the flag has no effect
    PowerSettings { fast_startup: fast.map(|f| f && hib != Some(false)), hibernate: hib }
}

/// Raw `powercfg /requests` output. Only call when elevated (it fails otherwise).
pub fn requests() -> Result<String, String> {
    let out = crate::util::run_hidden("powercfg", &["/requests"]).map_err(|e| e.to_string())?;
    let text = crate::util::decode_console(&out.stdout);
    if out.status.success() { Ok(text.trim_end().to_string()) } else { Err(format!("{}{}", text.trim(), crate::util::decode_console(&out.stderr).trim())) }
}

/// Writes the Windows battery report into the data folder and returns its path.
pub fn battery_report() -> Result<PathBuf, String> {
    let path = crate::util::data_dir().join("battery-report.html");
    let p = path.to_string_lossy().to_string();
    let out = crate::util::run_hidden("powercfg", &["/batteryreport", "/output", &p]).map_err(|e| e.to_string())?;
    if path.exists() {
        Ok(path)
    } else {
        let msg = crate::util::decode_console(&out.stdout);
        Err(if msg.trim().is_empty() { "powercfg did not write the report".into() } else { msg.trim().to_string() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Kernel-General' Guid='{a68ca8b7-004f-d7b6-a698-07e2de0f1f5d}'/><EventID>12</EventID><Version>0</Version><Level>4</Level><TimeCreated SystemTime='2026-12-03T12:36:19.8424496Z'/><Channel>System</Channel><Computer>PC</Computer></System><EventData><Data Name='StartTime'>2026-12-03T12:36:19.5000000Z</Data></EventData></Event>\r\n\
<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Kernel-General' Guid='{a68ca8b7-004f-d7b6-a698-07e2de0f1f5d}'/><EventID>13</EventID><TimeCreated SystemTime='2026-12-03T12:36:12.2820053Z'/><Computer>PC</Computer></System><EventData><Data Name='StopTime'>2026-12-03T12:36:12.2820042Z</Data></EventData></Event>\r\n\
<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Power-Troubleshooter' Guid='{cdc05e28-c449-49c6-b9d2-88cf761644df}'/><EventID>1</EventID><Version>3</Version><TimeCreated SystemTime='2026-12-02T12:49:22.8418197Z'/><Computer>PC</Computer></System><EventData><Data Name='SleepTime'>2026-12-02T12:11:29.3680978Z</Data><Data Name='WakeTime'>2026-12-02T12:49:21.9079715Z</Data><Data Name='WakeSourceType'>1</Data><Data Name='WakeSourceText'>Power Button</Data></EventData></Event>\r\n\
<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Kernel-Power' Guid='{331c3b3a-2005-44c2-ac5e-77220c37d6b4}'/><EventID>42</EventID><Version>3</Version><TimeCreated SystemTime='2026-12-02T12:11:51.9369185Z'/><Computer>PC</Computer></System><EventData><Data Name='TargetState'>4</Data><Data Name='EffectiveState'>4</Data><Data Name='Reason'>7</Data></EventData></Event>\r\n\
<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Kernel-Power' Guid='{331c3b3a-2005-44c2-ac5e-77220c37d6b4}'/><EventID Qualifiers='0'>41</EventID><TimeCreated SystemTime='2026-11-30T08:00:00.0000000Z'/></System></Event>\r\n";

    #[test]
    fn parses_wevtutil_xml() {
        let ev = parse_events(SAMPLE);
        assert_eq!(ev.len(), 5);
        assert_eq!(ev[0].kind, EventKind::Start);
        assert_eq!(ev[1].kind, EventKind::Shutdown);
        assert_eq!(ev[2].kind, EventKind::Wake);
        assert_eq!(ev[2].detail, "after 37 min 52 s asleep — woken by Power Button");
        assert_eq!(ev[3].kind, EventKind::Sleep);
        assert_eq!(ev[3].detail, "Sleep — idle timeout");
        assert_eq!(ev[4].kind, EventKind::Unexpected);
        assert_eq!(ev[0].time.to_rfc3339(), "2026-12-03T12:36:19.842449600+00:00");
    }

    #[test]
    fn ignores_garbage() {
        assert!(parse_events("").is_empty());
        assert!(parse_events("<Event xmlns='x'><System><EventID>42</EventID></System></Event>").is_empty());
        let double = "<Event xmlns=\"x\"><System><Provider Name=\"Microsoft-Windows-Kernel-Power\"/><EventID>42</EventID><TimeCreated SystemTime=\"2026-01-01T00:00:00Z\"/></System><EventData><Data Name=\"TargetState\">5</Data></EventData></Event>";
        let ev = parse_events(double);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].detail, "Hibernate");
    }
}
