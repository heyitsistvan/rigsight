// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Programs that start with Windows: the Run keys (this user, all users, 32-bit) and the two Startup folders, with the
//! enabled / disabled flag Task Manager keeps under Explorer\StartupApproved. Toggling writes that same flag, so it
//! is reversible and shows up identically in Task Manager.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use winreg::enums::REG_BINARY;
use winreg::{HKCU, HKLM, RegKey, RegValue};

/// Expands %VAR% references from the environment (unknown names are left as they are).
pub fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        let after = &rest[a + 1..];
        let Some(b) = after.find('%') else { break };
        let name = &after[..b];
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => {
                out.push_str(&rest[..a]);
                out.push_str(&v);
            }
            _ => out.push_str(&rest[..a + 1 + b + 1]),
        }
        rest = &after[b + 1..];
    }
    out.push_str(rest);
    out
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

/// Where the enabled flag of an item lives: HKCU or HKLM, StartupApproved\<subkey>, value name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedRef {
    pub machine: bool,
    pub subkey: &'static str,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub name: String,
    pub command: String,
    /// The program that runs (shortcut target or the command's executable).
    pub target: String,
    pub publisher: String,
    pub location: &'static str,
    pub enabled: bool,
    pub target_exists: bool,
    /// Registry key or shortcut file the item comes from.
    pub source: String,
    pub approved: ApprovedRef,
}

/// StartupApproved data: the first byte is even when enabled and odd when disabled.
pub fn flag_is_disabled(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| b & 1 == 1)
}

/// What Task Manager writes: enabled = 02 + 11 zero bytes; disabled = 03 00 00 00 + FILETIME of the change.
pub fn flag_bytes(enable: bool, filetime: u64) -> Vec<u8> {
    let mut v = vec![0u8; 12];
    if enable {
        v[0] = 2;
    } else {
        v[0] = 3;
        v[4..12].copy_from_slice(&filetime.to_le_bytes());
    }
    v
}

fn now_filetime() -> u64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() + 11_644_473_600) * 10_000_000 + d.subsec_nanos() as u64 / 100
}

fn root(machine: bool) -> &'static RegKey {
    if machine { HKLM } else { HKCU }
}

fn is_enabled(r: &ApprovedRef) -> bool {
    root(r.machine)
        .open_subkey(format!(r"{APPROVED}\{}", r.subkey))
        .and_then(|k| k.get_raw_value(&r.value))
        .map(|v| !flag_is_disabled(&v.bytes))
        .unwrap_or(true)
}

/// Turns an item on or off the way Task Manager does. All-users items need administrator rights.
pub fn set_enabled(r: &ApprovedRef, enable: bool) -> Result<(), String> {
    let (key, _) = root(r.machine).create_subkey(format!(r"{APPROVED}\{}", r.subkey)).map_err(|e| denied_text(e, r.machine))?;
    let value = RegValue { bytes: Cow::Owned(flag_bytes(enable, now_filetime())), vtype: REG_BINARY };
    key.set_raw_value(&r.value, &value).map_err(|e| denied_text(e, r.machine))
}

fn denied_text(e: std::io::Error, machine: bool) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied && machine {
        "Access denied — items for all users can only be changed when Rigsight runs as administrator.".into()
    } else {
        e.to_string()
    }
}

/// The program part of a command line, with environment variables expanded.
pub fn exe_path(command: &str) -> String {
    crate::collect::apps::split_command(&expand_env(command)).0
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Target and arguments of a shortcut (.lnk).
fn resolve_lnk(path: &Path) -> Option<(String, String)> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    unsafe {
        // This runs on a job thread of its own; a second initialisation in another mode is harmless.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        let mut target = [0u16; 1024];
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let mut args = [0u16; 1024];
        let _ = link.GetArguments(&mut args);
        Some((from_wide(&target), from_wide(&args)))
    }
}

/// CompanyName from a file's version resource.
pub fn file_company(path: &str) -> Option<String> {
    use std::ffi::c_void;
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows::core::HSTRING;
    if path.is_empty() {
        return None;
    }
    let file = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, buf.as_mut_ptr().cast()).ok()?;
        let block = buf.as_ptr() as *const c_void;
        let mut langs: Vec<(u16, u16)> = Vec::new();
        let (mut p, mut n) = (std::ptr::null_mut::<c_void>(), 0u32);
        if VerQueryValueW(block, &HSTRING::from(r"\VarFileInfo\Translation"), &mut p, &mut n).as_bool() && !p.is_null() && n >= 4 {
            let pairs = std::slice::from_raw_parts(p as *const u16, (n as usize / 4) * 2);
            langs.extend(pairs.chunks_exact(2).map(|c| (c[0], c[1])));
        }
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
        for (lang, cp) in langs {
            let sub = HSTRING::from(format!(r"\StringFileInfo\{lang:04x}{cp:04x}\CompanyName"));
            let (mut p, mut n) = (std::ptr::null_mut::<c_void>(), 0u32);
            if VerQueryValueW(block, &sub, &mut p, &mut n).as_bool() && !p.is_null() && n > 0 {
                let s = from_wide(std::slice::from_raw_parts(p as *const u16, n as usize)).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// Finds a bare program name ("rundll32.exe") on the usual folders.
fn locate(exe: &str) -> PathBuf {
    let p = PathBuf::from(exe);
    if p.is_absolute() || p.components().count() > 1 {
        return p;
    }
    let windir = crate::util::windows_dir();
    for dir in [windir.join("System32"), windir.clone()] {
        let c = dir.join(&p);
        if c.exists() {
            return c;
        }
        let c = dir.join(format!("{exe}.exe"));
        if c.exists() {
            return c;
        }
    }
    p
}

fn make_item(name: String, command: String, target: String, location: &'static str, source: String, approved: ApprovedRef) -> StartupItem {
    let path = locate(&target);
    let target_exists = path.exists();
    let target = path.display().to_string();
    let publisher = if target_exists { file_company(&target).unwrap_or_default() } else { String::new() };
    StartupItem { enabled: is_enabled(&approved), name, command, target, publisher, location, target_exists, source, approved }
}

fn read_run(machine: bool, path: &str, subkey: &'static str, location: &'static str, out: &mut Vec<StartupItem>) {
    let Ok(key) = root(machine).open_subkey(path) else {
        return;
    };
    let hive = if machine { "HKLM" } else { "HKCU" };
    for (name, _) in key.enum_values().flatten() {
        let Ok(command) = key.get_value::<String, _>(&name) else {
            continue;
        };
        if command.trim().is_empty() {
            continue;
        }
        let target = exe_path(&command);
        let approved = ApprovedRef { machine, subkey, value: name.clone() };
        out.push(make_item(name, command, target, location, format!(r"{hive}\{path}"), approved));
    }
}

fn read_folder(dir: &Path, machine: bool, location: &'static str, out: &mut Vec<StartupItem>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let file_name = e.file_name().to_string_lossy().to_string();
        if !p.is_file() || file_name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| file_name.clone());
        let is_lnk = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
        let (target, command) = match is_lnk.then(|| resolve_lnk(&p)).flatten() {
            Some((t, a)) if !t.is_empty() => {
                let cmd = if a.trim().is_empty() { format!("\"{t}\"") } else { format!("\"{t}\" {a}") };
                (t, cmd)
            }
            _ => (p.display().to_string(), p.display().to_string()),
        };
        let approved = ApprovedRef { machine, subkey: "StartupFolder", value: file_name };
        out.push(make_item(name, command, target, location, p.display().to_string(), approved));
    }
}

/// Every startup item from the Run keys and Startup folders, enabled ones first, then by name.
pub fn items() -> Result<Vec<StartupItem>, String> {
    let mut out = Vec::new();
    read_run(false, RUN, "Run", "Registry — this user", &mut out);
    read_run(true, RUN, "Run", "Registry — all users", &mut out);
    read_run(true, RUN_32, "Run32", "Registry — all users (32-bit)", &mut out);
    if let Ok(appdata) = std::env::var("APPDATA") {
        read_folder(&Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup"), false, "Startup folder — this user", &mut out);
    }
    if let Ok(pd) = std::env::var("ProgramData") {
        read_folder(&Path::new(&pd).join(r"Microsoft\Windows\Start Menu\Programs\StartUp"), true, "Startup folder — all users", &mut out);
    }
    out.sort_by(|a, b| b.enabled.cmp(&a.enabled).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_flag_round_trip() {
        assert!(!flag_is_disabled(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(flag_is_disabled(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]));
        assert!(!flag_is_disabled(&[6, 0, 0, 0]));
        assert!(flag_is_disabled(&[7]));
        assert!(!flag_is_disabled(&[]));
        let off = flag_bytes(false, 0x0102_0304_0506_0708);
        assert_eq!(off.len(), 12);
        assert!(flag_is_disabled(&off));
        assert_eq!(&off[4..], &0x0102_0304_0506_0708u64.to_le_bytes());
        let on = flag_bytes(true, 123);
        assert_eq!(on, [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn expands_env_and_finds_exe() {
        let windir = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand_env("%SystemRoot%\\x"), format!("{windir}\\x"));
        assert_eq!(expand_env("100% sure %NO_SUCH_VAR_123%"), "100% sure %NO_SUCH_VAR_123%");
        assert_eq!(exe_path(r#""%SystemRoot%\System32\cmd.exe" /c echo"#), format!(r"{windir}\System32\cmd.exe"));
    }
}
