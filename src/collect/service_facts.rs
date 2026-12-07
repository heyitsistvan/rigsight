// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Read-only facts the Services page shows around the service list: the maker of each service's program, the services
//! that crashed or did not start lately (System event log), what a service depends on and what needs it (Service
//! Control Manager), and the update settings behind the original's quick switches (registry). Nothing here changes
//! anything, and none of it needs administrator rights.

use super::evt;
use super::services::ServiceInfo;
use chrono::{DateTime, Local, Utc};
use std::collections::HashMap;
use windows::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUSW, EnumDependentServicesW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_ENUMERATE_DEPENDENTS, SERVICE_QUERY_CONFIG, SERVICE_STATE_ALL,
};
use windows::core::{HSTRING, PCWSTR};

// ───────────────────────────── makers ─────────────────────────────

/// The maker of each service's program (service name → CompanyName of its version resource). Many services share
/// one program (svchost.exe), so each file is read once.
pub fn publishers(list: &[ServiceInfo]) -> HashMap<String, String> {
    let mut by_file: HashMap<String, Option<String>> = HashMap::new();
    let mut out = HashMap::new();
    for s in list {
        let exe = program_of(&s.path);
        if exe.is_empty() {
            continue;
        }
        let company = by_file.entry(exe.to_lowercase()).or_insert_with(|| super::startup::file_company(&exe));
        if let Some(c) = company {
            out.insert(s.name.clone(), c.clone());
        }
    }
    out
}

/// The program file of a service's command line, without quotes and arguments. Some services carry the NT path
/// prefix ("\??\C:\…"), which the file APIs do not accept.
pub fn program_of(path_name: &str) -> String {
    let exe = super::startup::exe_path(path_name);
    match exe.strip_prefix(r"\??\") {
        Some(rest) => rest.to_string(),
        None => exe,
    }
}

/// True when a service is not part of Windows: its program is outside System32 / SysWOW64 and its maker is not
/// Microsoft (what msconfig's "Hide all Microsoft services" leaves). Without a program path it counts as Windows', so
/// the list is not filled with entries nobody can place.
pub fn is_third_party(path: &str, publisher: &str) -> bool {
    if path.trim().is_empty() {
        return false;
    }
    let p = path.to_lowercase();
    let in_windows = p.contains(r"\system32\") || p.contains(r"\syswow64\");
    !(in_windows || publisher.to_lowercase().contains("microsoft"))
}

// ───────────────────────────── recent problems ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProblemKind {
    /// 7031 / 7034: terminated unexpectedly.
    Crashed,
    /// 7000 / 7009 / 7011 / 7022: failed to start, timed out or hung while starting.
    NotStarted,
    /// 7023 / 7024: terminated with an error.
    StoppedWithError,
}

/// One service and kind of problem, with how often it happened in the period and when it last did.
#[derive(Clone, Debug)]
pub struct Problem {
    /// The name the Service Control Manager wrote: the display name.
    pub service: String,
    pub kind: ProblemKind,
    pub last: DateTime<Local>,
    pub count: usize,
}

const PROBLEM_IDS: [u32; 8] = [7000, 7009, 7011, 7022, 7023, 7024, 7031, 7034];

pub fn kind_of(id: u32) -> Option<ProblemKind> {
    match id {
        7031 | 7034 => Some(ProblemKind::Crashed),
        7000 | 7009 | 7011 | 7022 => Some(ProblemKind::NotStarted),
        7023 | 7024 => Some(ProblemKind::StoppedWithError),
        _ => None,
    }
}

/// The service an SCM event is about. It is the first insert, except in the two timeout events, which start with the
/// timeout in milliseconds.
fn service_of(id: u32, items: &[(Option<String>, String)]) -> Option<String> {
    let i = if matches!(id, 7009 | 7011) { 1 } else { 0 };
    items.get(i).map(|(_, v)| v.trim().to_string()).filter(|s| !s.is_empty())
}

/// Services that crashed, did not start or stopped with an error in the last `days` days, newest first.
pub fn recent_problems(days: u32) -> Result<Vec<Problem>, String> {
    let ids = PROBLEM_IDS.iter().map(|i| format!("EventID={i}")).collect::<Vec<_>>().join(" or ");
    let xpath = format!("*[System[Provider[@Name='Service Control Manager'] and ({ids}) and {}]]", evt::within_days(days));
    let events = evt::query("System", &xpath, 400, false, &|| false)?;
    Ok(group(events.iter().filter_map(|e| {
        let id = evt::event_id(&e.xml)?;
        let kind = kind_of(id)?;
        Some((service_of(id, &evt::data_items(&e.xml))?, kind, evt::time_created(&e.xml)?))
    })))
}

/// One entry per service and kind (names compared without case), newest first.
pub fn group(found: impl IntoIterator<Item = (String, ProblemKind, DateTime<Local>)>) -> Vec<Problem> {
    let mut by_key: HashMap<(String, ProblemKind), Problem> = HashMap::new();
    for (service, kind, when) in found {
        let e = by_key.entry((service.to_lowercase(), kind)).or_insert_with(|| Problem { service, kind, last: when, count: 0 });
        e.count += 1;
        if when > e.last {
            e.last = when;
        }
    }
    let mut out: Vec<Problem> = by_key.into_values().collect();
    out.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.service.cmp(&b.service)));
    out
}

// ───────────────────────────── dependencies ─────────────────────────────

/// Each side is read on its own: Windows lets ordinary users query the configuration of a service while it may still
/// refuse them the list of its dependents (core services such as the COM launcher do).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependencies {
    /// Service names, and load-order groups as "+Group".
    pub depends_on: Result<Vec<String>, String>,
    /// Service names of the services that need this one.
    pub needed_by: Result<Vec<String>, String>,
}

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

/// The strings of a double-NUL-terminated list ("a\0b\0\0").
fn split_multi(wide: &[u16]) -> Vec<String> {
    wide.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// What a service needs and what needs it, asked with query rights only.
pub fn dependencies(name: &str) -> Result<Dependencies, String> {
    let scm = Sc(unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }.map_err(|e| e.message())?);
    Ok(Dependencies { depends_on: depends_on(&scm, name), needed_by: needed_by(&scm, name) })
}

fn depends_on(scm: &Sc, name: &str) -> Result<Vec<String>, String> {
    let svc = Sc(unsafe { OpenServiceW(scm.0, &HSTRING::from(name), SERVICE_QUERY_CONFIG) }.map_err(|e| e.message())?);
    // The first call only asks for the size; u64 storage keeps the structure's pointers aligned.
    let mut need = 0u32;
    let _ = unsafe { QueryServiceConfigW(svc.0, None, 0, &mut need) };
    if need == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    let size = (buf.len() * 8) as u32;
    unsafe { QueryServiceConfigW(svc.0, Some(buf.as_mut_ptr().cast()), size, &mut need) }.map_err(|e| e.message())?;
    let cfg = unsafe { &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
    // The strings live inside `buf`. Without dependencies the list may be a single empty string rather than a
    // double NUL, so it is read up to the end of the buffer and split_multi stops at the first empty string.
    let list = cfg.lpDependencies.0;
    let (start, end, at) = (buf.as_ptr() as usize, buf.as_ptr() as usize + buf.len() * 8, list as usize);
    if list.is_null() || !(start..end).contains(&at) {
        return Ok(Vec::new());
    }
    Ok(split_multi(unsafe { std::slice::from_raw_parts(list, (end - at) / 2) }))
}

fn needed_by(scm: &Sc, name: &str) -> Result<Vec<String>, String> {
    let svc = Sc(unsafe { OpenServiceW(scm.0, &HSTRING::from(name), SERVICE_ENUMERATE_DEPENDENTS) }.map_err(|e| e.message())?);
    let (mut need, mut count) = (0u32, 0u32);
    let _ = unsafe { EnumDependentServicesW(svc.0, SERVICE_STATE_ALL, None, 0, &mut need, &mut count) };
    if need == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    let size = (buf.len() * 8) as u32;
    unsafe { EnumDependentServicesW(svc.0, SERVICE_STATE_ALL, Some(buf.as_mut_ptr().cast()), size, &mut need, &mut count) }.map_err(|e| e.message())?;
    let items = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUSW, count as usize) };
    Ok(items.iter().filter_map(|i| unsafe { i.lpServiceName.to_string() }.ok()).collect())
}

// ───────────────────────────── update settings ─────────────────────────────

/// The registry settings behind the original's Updates and "Block Win version" switches.
#[derive(Clone, Debug, Default)]
pub struct UpdateSettings {
    /// Windows Update is paused until then (Settings › Windows Update › Pause).
    pub paused_until: Option<DateTime<Utc>>,
    /// The feature update Windows is held at by policy (TargetReleaseVersion), e.g. "23H2".
    pub held_at: Option<String>,
}

/// "2026-12-14T09:00:00Z" as Windows writes the pause end.
pub fn parse_pause(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| chrono::NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S").ok().map(|d| d.and_utc()))
}

pub fn update_settings() -> UpdateSettings {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let paused_until = hklm
        .open_subkey(r"SOFTWARE\Microsoft\WindowsUpdate\UX\Settings")
        .and_then(|k| k.get_value::<String, _>("PauseUpdatesExpiryTime"))
        .ok()
        .and_then(|s| parse_pause(&s));
    let held_at = hklm.open_subkey(r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate").ok().and_then(|k| {
        let on = k.get_value::<u32, _>("TargetReleaseVersion").ok() == Some(1);
        let version = k.get_value::<String, _>("TargetReleaseVersionInfo").unwrap_or_default();
        (on && !version.trim().is_empty()).then(|| version.trim().to_string())
    });
    UpdateSettings { paused_until, held_at }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn program_paths() {
        assert_eq!(program_of(r#""C:\Program Files\Maker Co\agent.exe" --service"#), r"C:\Program Files\Maker Co\agent.exe");
        assert_eq!(program_of(r"C:\Tools\daemon.exe -k group"), r"C:\Tools\daemon.exe");
        assert_eq!(program_of(r"\??\C:\Tools\filter.exe"), r"C:\Tools\filter.exe");
        assert_eq!(program_of(""), "");
    }

    #[test]
    fn third_party_rule() {
        assert!(is_third_party(r"C:\Program Files\Maker Co\agent.exe", "Maker Co"));
        assert!(is_third_party(r"C:\Program Files\Maker Co\agent.exe", ""));
        assert!(!is_third_party(r"C:\WINDOWS\System32\svchost.exe -k group", ""));
        assert!(!is_third_party(r"C:\Windows\SysWOW64\thing.exe", "Maker Co"));
        assert!(!is_third_party(r"C:\Program Files\Some Suite\host.exe", "Microsoft Corporation"));
        assert!(!is_third_party("", "Maker Co"));
    }

    #[test]
    fn event_kinds_and_names() {
        assert_eq!(kind_of(7034), Some(ProblemKind::Crashed));
        assert_eq!(kind_of(7009), Some(ProblemKind::NotStarted));
        assert_eq!(kind_of(7023), Some(ProblemKind::StoppedWithError));
        assert_eq!(kind_of(7036), None);
        let items = vec![(Some("param1".to_string()), "30000".to_string()), (Some("param2".to_string()), "Sample Service".to_string())];
        assert_eq!(service_of(7009, &items).as_deref(), Some("Sample Service"));
        assert_eq!(service_of(7000, &items).as_deref(), Some("30000"));
        assert_eq!(service_of(7031, &[]), None);
    }

    #[test]
    fn problems_grouped_newest_first() {
        let t = |h: u32| Local.with_ymd_and_hms(2026, 1, 10, h, 0, 0).unwrap();
        let g = group([
            ("Alpha Service".to_string(), ProblemKind::Crashed, t(8)),
            ("alpha service".to_string(), ProblemKind::Crashed, t(12)),
            ("Alpha Service".to_string(), ProblemKind::NotStarted, t(9)),
            ("Beta Service".to_string(), ProblemKind::NotStarted, t(10)),
        ]);
        assert_eq!(g.len(), 3);
        assert_eq!((g[0].service.as_str(), g[0].kind, g[0].count, g[0].last), ("Alpha Service", ProblemKind::Crashed, 2, t(12)));
        assert_eq!(g[1].service, "Beta Service");
        assert_eq!((g[2].kind, g[2].count), (ProblemKind::NotStarted, 1));
    }

    #[test]
    fn multi_strings() {
        let w: Vec<u16> = "first\0+Group\0\0".encode_utf16().collect();
        assert_eq!(split_multi(&w), vec!["first".to_string(), "+Group".to_string()]);
        assert!(split_multi(&[0, 0]).is_empty());
    }

    #[test]
    fn pause_dates() {
        assert_eq!(parse_pause("2026-12-14T09:00:00Z"), Some(Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap()));
        assert_eq!(parse_pause("2027-01-02T03:04:05"), Some(Utc.with_ymd_and_hms(2027, 1, 2, 3, 4, 5).unwrap()));
        assert_eq!(parse_pause("soon"), None);
    }
}
