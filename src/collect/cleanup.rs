// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (temporary files clean-up) © Paul Chirilă — unofficial Rust port.
//
//! Temporary-file clean-up: size the user TEMP, Windows\Temp and the Windows Update download cache, then delete
//! only files older than 24 hours. Locked or protected files are skipped. Links and junctions are never followed.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Files younger than this are left alone (installers and running programs may still need them).
pub const MIN_AGE: Duration = Duration::from_secs(24 * 3600);

const MAX_DEPTH: usize = 40;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Debug)]
pub struct Target {
    pub label: &'static str,
    pub path: PathBuf,
    /// needs administrator rights to delete most files
    pub admin: bool,
}

pub fn targets() -> Vec<Target> {
    let win = crate::util::windows_dir();
    vec![
        Target { label: "Your temporary files", path: std::env::temp_dir(), admin: false },
        Target { label: "Windows temporary files", path: win.join("Temp"), admin: true },
        Target { label: "Windows Update downloads", path: win.join("SoftwareDistribution").join("Download"), admin: true },
    ]
}

#[derive(Clone, Debug, Default)]
pub struct DirScan {
    pub label: &'static str,
    pub path: PathBuf,
    pub admin: bool,
    pub files: u64,
    pub bytes: u64,
    /// files older than MIN_AGE — what "Clean" would try to delete
    pub old_files: u64,
    pub old_bytes: u64,
    /// entries that could not be read
    pub unreadable: u64,
    pub error: Option<String>,
}

/// A file is old when both its last change and its creation are at least `min_age` ago.
pub fn is_old(modified: Option<SystemTime>, created: Option<SystemTime>, now: SystemTime, min_age: Duration) -> bool {
    let newest = match (modified, created) {
        (Some(m), Some(c)) => m.max(c),
        (Some(t), None) | (None, Some(t)) => t,
        (None, None) => return false,
    };
    now.duration_since(newest).map(|age| age >= min_age).unwrap_or(false)
}

fn is_link(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_type().is_symlink() || md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Calls `f` for every regular file under `dir` (not following links or junctions).
fn walk(dir: &Path, depth: usize, unreadable: &mut u64, stop: &dyn Fn() -> bool, f: &mut dyn FnMut(&Path, &std::fs::Metadata)) {
    if depth > MAX_DEPTH || stop() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        *unreadable += 1;
        return;
    };
    for entry in rd {
        let Ok(entry) = entry else {
            *unreadable += 1;
            continue;
        };
        let path = entry.path();
        let Ok(md) = std::fs::symlink_metadata(&path) else {
            *unreadable += 1;
            continue;
        };
        if is_link(&md) {
            continue;
        }
        if md.is_dir() {
            walk(&path, depth + 1, unreadable, stop, f);
        } else if md.is_file() {
            f(&path, &md);
        }
    }
}

/// Sizes each target. `stop` lets the caller cancel.
pub fn scan(targets: &[Target], stop: &dyn Fn() -> bool) -> Vec<DirScan> {
    let now = SystemTime::now();
    targets
        .iter()
        .map(|t| {
            let mut s = DirScan { label: t.label, path: t.path.clone(), admin: t.admin, ..Default::default() };
            match std::fs::symlink_metadata(&t.path) {
                Ok(md) if md.is_dir() && !is_link(&md) => {
                    let mut unreadable = 0;
                    walk(&t.path, 0, &mut unreadable, stop, &mut |_, md| {
                        s.files += 1;
                        s.bytes += md.len();
                        if is_old(md.modified().ok(), md.created().ok(), now, MIN_AGE) {
                            s.old_files += 1;
                            s.old_bytes += md.len();
                        }
                    });
                    s.unreadable = unreadable;
                }
                Ok(_) => s.error = Some("not a folder".into()),
                Err(e) => s.error = Some(e.to_string()),
            }
            s
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct CleanResult {
    pub deleted: u64,
    pub freed: u64,
    /// old files that could not be deleted (in use, protected, read-only)
    pub skipped: u64,
}

/// Deletes files older than `min_age` under each folder. Only called after the user confirmed.
pub fn clean(folders: &[PathBuf], min_age: Duration, stop: &dyn Fn() -> bool, progress: &dyn Fn(u64, u64)) -> CleanResult {
    let now = SystemTime::now();
    let mut r = CleanResult::default();
    for dir in folders {
        match std::fs::symlink_metadata(dir) {
            Ok(md) if md.is_dir() && !is_link(&md) => {}
            _ => continue,
        }
        let mut unreadable = 0;
        walk(dir, 0, &mut unreadable, stop, &mut |path, md| {
            if stop() || !is_old(md.modified().ok(), md.created().ok(), now, min_age) {
                return;
            }
            match std::fs::remove_file(path) {
                Ok(()) => {
                    r.deleted += 1;
                    r.freed += md.len();
                    if r.deleted % 200 == 0 {
                        progress(r.deleted, r.freed);
                    }
                }
                Err(_) => r.skipped += 1,
            }
        });
    }
    progress(r.deleted, r.freed);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_rule() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let h = |n: u64| Some(now - Duration::from_secs(n * 3600));
        assert!(is_old(h(25), h(30), now, MIN_AGE));
        assert!(is_old(h(24), None, now, MIN_AGE));
        // recently created copy of an old file: keep it
        assert!(!is_old(h(500), h(2), now, MIN_AGE));
        assert!(!is_old(h(1), h(100), now, MIN_AGE));
        assert!(!is_old(None, None, now, MIN_AGE));
        // timestamps in the future are not old
        assert!(!is_old(Some(now + Duration::from_secs(60)), None, now, MIN_AGE));
    }

    #[test]
    fn targets_are_fixed_folders() {
        let t = targets();
        assert_eq!(t.len(), 3);
        assert!(t[1].path.ends_with("Temp"));
        assert!(t[2].path.ends_with(Path::new("SoftwareDistribution").join("Download")));
    }
}
