// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! What an installed program takes on the disk now and whether it is running, for the Applications page's detail card,
//! as the original reads them for the chosen program, and which folders count as a program's own. Read-only: the
//! folder is only listed, the processes only looked at and Explorer's folder locations only read; no administrator
//! rights are needed.

use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// A huge folder is counted for this long at most; its size is then at least what was counted (as in the original).
const DISK_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct Insight {
    /// Bytes in the program folder, and whether counting stopped at the time limit; None when it could not be listed.
    pub disk: Option<(u64, bool)>,
    /// File names of the program's processes running now, sorted, without duplicates.
    pub running: Vec<String>,
    /// How many of its processes run (one program often runs several copies of the same file).
    pub processes: usize,
}

/// A folder as compared here: without quotes or a trailing backslash, with backslashes, in lower case.
pub fn norm_dir(s: &str) -> String {
    s.trim().trim_matches('"').replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Folders many programs share, as the original lists them: Program Files, Windows and System32, ProgramData, the
/// user's profile and AppData, the Desktop and Documents (normalised with `norm_dir`).
pub fn shared_folders() -> Vec<String> {
    let mut out: Vec<String> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles", "CommonProgramFiles(x86)", "ProgramData", "SystemRoot", "APPDATA", "LOCALAPPDATA", "USERPROFILE"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .collect();
    out.push(crate::util::windows_dir().join("System32").to_string_lossy().into_owned());
    // the Desktop and Documents may have been moved (into OneDrive, say): Explorer keeps where they are now
    let shell = winreg::HKCU.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders").ok();
    for name in ["Desktop", "Personal"] {
        if let Some(path) = shell.as_ref().and_then(|k| k.get_value::<String, _>(name).ok()) {
            out.push(path);
        }
    }
    out.iter().map(|s| norm_dir(s)).filter(|s| !s.is_empty()).collect()
}

/// Whether a program's folder is its own, as the original decides: not a drive root, and neither a shared folder nor
/// a parent of one. Otherwise its size, processes and startup entries would be those of every program in it.
pub fn is_own_folder(folder: &str, shared: &[String]) -> bool {
    let f = norm_dir(folder);
    f.len() > 3 && !shared.iter().any(|s| *s == f || s.starts_with(&format!("{f}\\")))
}

/// Reads both for a program's own folder (see `is_own_folder`).
pub fn read(folder: &Path, cancel: &dyn Fn() -> bool) -> Insight {
    let disk = folder_size(folder, DISK_BUDGET, cancel);
    let (running, processes) = if cancel() { (Vec::new(), 0) } else { running_from(folder) };
    Insight { disk, running, processes }
}

/// Sum of the file sizes under `folder`, without following junctions or links (nothing is counted twice).
pub fn folder_size(folder: &Path, budget: Duration, cancel: &dyn Fn() -> bool) -> Option<(u64, bool)> {
    let start = Instant::now();
    let mut stack = vec![std::fs::read_dir(folder).ok()?];
    let mut total = 0u64;
    let mut n = 0u32;
    while let Some(rd) = stack.pop() {
        for e in rd.flatten() {
            n = n.wrapping_add(1);
            if n % 256 == 0 && (cancel() || start.elapsed() > budget) {
                return Some((total, true));
            }
            // DirEntry::metadata does not follow links on Windows and comes from the directory listing (cheap)
            let Ok(md) = e.metadata() else {
                continue;
            };
            if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
            if md.is_dir() {
                if let Ok(sub) = std::fs::read_dir(e.path()) {
                    stack.push(sub);
                }
            } else {
                total += md.len();
            }
        }
    }
    Some((total, false))
}

/// Whether `path` lies inside `folder` (case-insensitive, as Windows paths are).
fn is_inside(path: &str, folder: &str) -> bool {
    let folder = norm_dir(folder);
    !folder.is_empty() && norm_dir(path).starts_with(&format!("{folder}\\"))
}

/// The processes started from inside `folder`: their file names and their number.
fn running_from(folder: &Path) -> (Vec<String>, usize) {
    let Ok(mut sys) = System::new_with_specifics(RefreshKind::nothing()) else {
        return (Vec::new(), 0);
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_exe(UpdateKind::Always));
    let folder = folder.to_string_lossy();
    let exes: Vec<&Path> = sys.processes().values().filter_map(|p| p.exe()).filter(|e| is_inside(&e.to_string_lossy(), &folder)).collect();
    let mut names: Vec<String> = exes.iter().filter_map(|e| e.file_name()).map(|n| n.to_string_lossy().to_string()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    (names, exes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_a_folder_and_stops_at_the_budget() {
        let root = std::env::temp_dir().join(format!("rigsight-appinsight-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("x"), vec![1u8; 100]).unwrap();
        std::fs::write(root.join("a").join("b").join("y"), vec![1u8; 200]).unwrap();
        std::fs::write(root.join("r"), vec![1u8; 10]).unwrap();
        for i in 0..300 {
            std::fs::write(root.join(format!("f{i}")), [1u8]).unwrap();
        }
        let full = folder_size(&root, Duration::from_secs(60), &|| false);
        let cut = folder_size(&root, Duration::from_secs(60), &|| true);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(full, Some((610, false)));
        assert!(matches!(cut, Some((b, true)) if b < 610));
        assert_eq!(folder_size(Path::new(r"Q:\definitely\not\here"), Duration::from_secs(1), &|| false), None);
    }

    #[test]
    fn own_folders_follow_the_original() {
        let shared: Vec<String> = [r"C:\Program Files", r"C:\Users\someone", r"C:\Users\someone\Desktop", r"C:\Windows\System32"].iter().map(|s| norm_dir(s)).collect();
        assert!(is_own_folder(r"C:\Program Files\Contoso\", &shared));
        assert!(is_own_folder(r#""D:\Tools/Fabrikam\""#, &shared));
        assert!(is_own_folder(r"C:\Users\someone\Desktop\Game", &shared));
        // a shared folder, a parent of one, a drive root or nothing at all
        assert!(!is_own_folder(r"c:\program files", &shared));
        assert!(!is_own_folder(r"C:\Users", &shared));
        assert!(!is_own_folder(r"C:\Windows", &shared));
        assert!(!is_own_folder(r"C:\Users\someone\Desktop\", &shared));
        assert!(!is_own_folder(r"D:\", &shared));
        assert!(!is_own_folder("", &shared));
        assert_eq!(norm_dir(r#" "C:/Apps/X\" "#), r"c:\apps\x");
    }

    #[test]
    fn inside_a_folder() {
        assert!(is_inside(r"C:\Apps\Contoso\bin\run.exe", r"c:\apps\contoso"));
        assert!(is_inside(r"C:\Apps\Contoso\run.exe", r"C:\Apps\Contoso\"));
        assert!(!is_inside(r"C:\Apps\Contoso Two\run.exe", r"C:\Apps\Contoso"));
        assert!(!is_inside(r"C:\Apps\Contoso", r"C:\Apps\Contoso"));
        assert!(!is_inside(r"C:\x.exe", ""));
    }

    #[test]
    fn finds_this_test_running_from_its_folder() {
        // Only looks: the test binary runs from its own folder, so that folder has at least one process.
        let exe = std::env::current_exe().unwrap();
        let (names, count) = running_from(exe.parent().unwrap());
        assert!(count >= 1, "{names:?}");
        assert!(names.iter().any(|n| exe.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n))), "{names:?}");
    }
}
