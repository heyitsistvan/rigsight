// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Installed desktop applications, read from the Uninstall keys of the registry (machine, 32-bit and per-user),
//! like Programs and Features: system components and updates are left out.

use chrono::NaiveDate;
use winreg::{HKCU, HKLM, RegKey};

#[derive(Clone, Debug, Default)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub install_date: Option<NaiveDate>,
    pub size_bytes: Option<u64>,
    pub uninstall: String,
    pub install_location: String,
    /// "HKLM" or "HKCU"
    pub hive: &'static str,
    /// Full registry path of the entry, e.g. HKLM\SOFTWARE\…\Uninstall\{GUID}
    pub key_path: String,
    /// "64-bit", "32-bit" or "This user"
    pub scope: &'static str,
}

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

fn get_s(k: &RegKey, name: &str) -> String {
    k.get_value::<String, _>(name).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn get_u(k: &RegKey, name: &str) -> Option<u32> {
    k.get_value::<u32, _>(name).ok().or_else(|| k.get_value::<String, _>(name).ok().and_then(|s| s.trim().parse().ok()))
}

/// "20230815" → date.
pub fn parse_install_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    if s.len() < 8 || !s[..8].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::from_ymd_opt(s[0..4].parse().ok()?, s[4..6].parse().ok()?, s[6..8].parse().ok()?)
}

/// Driver packages write "06/01/2011 4.0.0.32" as the version: returns (date, version).
fn split_driver_version(v: &str) -> Option<(NaiveDate, String)> {
    let (date, rest) = v.trim().split_once(' ')?;
    let mut parts = date.split('/');
    let (m, d, y) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    if parts.next().is_some() {
        return None;
    }
    Some((NaiveDate::from_ymd_opt(y, m, d)?, rest.trim().to_string()))
}

/// Splits a command line into program and parameters: a quoted program, else everything up to ".exe", else the
/// first word. E.g. `"C:\Program Files\X\unins000.exe" /SILENT` or `MsiExec.exe /X{GUID}`.
pub fn split_command(cmd: &str) -> (String, String) {
    let c = cmd.trim();
    if let Some(rest) = c.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
        return (rest.to_string(), String::new());
    }
    let lower = c.to_ascii_lowercase();
    if let Some(i) = lower.find(".exe") {
        let end = i + 4;
        if end == c.len() || c.as_bytes()[end] == b' ' {
            return (c[..end].to_string(), c[end..].trim().to_string());
        }
    }
    match c.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (c.to_string(), String::new()),
    }
}

fn read_root(root: &RegKey, hive: &'static str, path: &str, scope: &'static str, out: &mut Vec<AppInfo>) {
    let Ok(key) = root.open_subkey(path) else {
        return;
    };
    for sub in key.enum_keys().flatten() {
        let Ok(k) = key.open_subkey(&sub) else {
            continue;
        };
        let name = get_s(&k, "DisplayName");
        if name.is_empty() || get_u(&k, "SystemComponent") == Some(1) || !get_s(&k, "ParentKeyName").is_empty() {
            continue;
        }
        let release = get_s(&k, "ReleaseType");
        if release.contains("Update") || release.contains("Hotfix") {
            continue;
        }
        let mut version = get_s(&k, "DisplayVersion");
        let mut install_date = parse_install_date(&get_s(&k, "InstallDate"));
        if let Some((d, v)) = split_driver_version(&version) {
            version = v;
            install_date = install_date.or(Some(d));
        }
        let install_location = get_s(&k, "InstallLocation").trim_matches('"').to_string();
        if install_date.is_none() && !install_location.is_empty() {
            // The program folder's creation time (filters placeholder dates).
            install_date = std::fs::metadata(&install_location)
                .and_then(|m| m.created())
                .ok()
                .map(|t| chrono::DateTime::<chrono::Local>::from(t).date_naive())
                .filter(|d| chrono::Datelike::year(d) > 1980);
        }
        out.push(AppInfo {
            name,
            version,
            publisher: get_s(&k, "Publisher"),
            install_date,
            size_bytes: get_u(&k, "EstimatedSize").filter(|&kb| kb > 0).map(|kb| kb as u64 * 1024),
            uninstall: get_s(&k, "UninstallString"),
            install_location,
            hive,
            key_path: format!(r"{hive}\{path}\{sub}"),
            scope,
        });
    }
}

/// Installed applications, sorted by name; the same name listed in several places counts once.
pub fn installed() -> Result<Vec<AppInfo>, String> {
    let mut all = Vec::new();
    read_root(HKLM, "HKLM", UNINSTALL, "64-bit", &mut all);
    read_root(HKLM, "HKLM", UNINSTALL_32, "32-bit", &mut all);
    read_root(HKCU, "HKCU", UNINSTALL, "This user", &mut all);
    read_root(HKCU, "HKCU", UNINSTALL_32, "This user", &mut all);
    if all.is_empty() {
        return Err("No installed applications could be read from the registry.".into());
    }
    let mut seen = std::collections::HashSet::new();
    all.retain(|a| seen.insert(a.name.to_lowercase()));
    all.sort_by_key(|a| a.name.to_lowercase());
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_commands() {
        assert_eq!(split_command(r#""C:\Program Files\X\unins000.exe" /SILENT"#), (r"C:\Program Files\X\unins000.exe".into(), "/SILENT".into()));
        assert_eq!(split_command("MsiExec.exe /X{1234}"), ("MsiExec.exe".into(), "/X{1234}".into()));
        assert_eq!(split_command(r"C:\Program Files\Y App\uninstall.exe --remove"), (r"C:\Program Files\Y App\uninstall.exe".into(), "--remove".into()));
        assert_eq!(split_command(r"C:\Tools\un.exe"), (r"C:\Tools\un.exe".into(), String::new()));
        assert_eq!(split_command("rundll32 setupapi,InstallHinfSection"), ("rundll32".into(), "setupapi,InstallHinfSection".into()));
    }

    #[test]
    fn parses_dates() {
        assert_eq!(parse_install_date("20230815"), NaiveDate::from_ymd_opt(2023, 8, 15));
        assert_eq!(parse_install_date("2023-08-15"), None);
        assert_eq!(split_driver_version("06/01/2011 4.0.0.32"), Some((NaiveDate::from_ymd_opt(2011, 6, 1).unwrap(), "4.0.0.32".into())));
        assert_eq!(split_driver_version("4.0.0.32"), None);
    }
}
