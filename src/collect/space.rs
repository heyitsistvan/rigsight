// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! "What takes the space": the size of every top-level folder of a volume. Read-only. Folders that cannot be read are
//! skipped and counted; reparse points (junctions, symbolic links, OneDrive placeholders) are not followed, so nothing
//! is counted twice.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Debug, Default)]
pub struct FolderSize {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
    /// folders that could not be read
    pub skipped: u64,
    /// The folder's own subfolders, biggest first; filled for the top-level folders of a scan only.
    pub children: Vec<FolderSize>,
}

#[derive(Clone, Debug, Default)]
pub struct SpaceScan {
    pub root: PathBuf,
    /// biggest first
    pub folders: Vec<FolderSize>,
    /// files directly in the root
    pub root_files_bytes: u64,
    pub skipped: u64,
    pub total: Option<u64>,
    pub free: Option<u64>,
    pub cancelled: bool,
    pub secs: f64,
}

impl SpaceScan {
    pub fn counted(&self) -> u64 {
        self.root_files_bytes + self.folders.iter().map(|f| f.bytes).sum::<u64>()
    }
}

/// (total, free) bytes of the volume holding `path`.
pub fn volume_space(path: &Path) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let w: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let (mut total, mut free) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut total), Some(&mut free)).ok()? };
    Some((total, free))
}

fn is_reparse(md: &std::fs::Metadata) -> bool {
    md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Size of a folder tree without following reparse points. Returns (bytes, files, skipped folders, cancelled).
fn tree_size(dir: &Path, cancel: &dyn Fn() -> bool) -> (u64, u64, u64, bool) {
    let (mut bytes, mut files, mut skipped) = (0u64, 0u64, 0u64);
    let mut stack = vec![dir.to_path_buf()];
    let mut n = 0u32;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            skipped += 1;
            continue;
        };
        for e in rd.flatten() {
            n = n.wrapping_add(1);
            if n % 4096 == 0 && cancel() {
                return (bytes, files, skipped, true);
            }
            // DirEntry::metadata does not follow links on Windows and comes from the directory listing (cheap)
            let Ok(md) = e.metadata() else {
                continue;
            };
            if is_reparse(&md) {
                continue;
            }
            if md.is_dir() {
                stack.push(e.path());
            } else {
                bytes += md.len();
                files += 1;
            }
        }
    }
    (bytes, files, skipped, false)
}

/// A folder's size like `tree_size`, with the size of each subfolder kept, so the map can show what is inside it.
fn with_children(name: String, path: PathBuf, cancel: &dyn Fn() -> bool) -> (FolderSize, bool) {
    let mut f = FolderSize { name, path, ..Default::default() };
    let Ok(rd) = std::fs::read_dir(&f.path) else {
        f.skipped = 1;
        return (f, false);
    };
    let mut cancelled = false;
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if is_reparse(&md) {
            continue;
        }
        if md.is_dir() {
            let child = e.path();
            let (bytes, files, skipped, stop) = tree_size(&child, cancel);
            f.bytes += bytes;
            f.files += files;
            f.skipped += skipped;
            f.children.push(FolderSize { name: e.file_name().to_string_lossy().to_string(), path: child, bytes, files, skipped, children: Vec::new() });
            if stop || cancel() {
                cancelled = true;
                break;
            }
        } else {
            f.bytes += md.len();
            f.files += 1;
        }
    }
    f.children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    (f, cancelled)
}

/// Scans the top-level folders of `root` ("C:\"). `progress(frac, folder)` after each folder.
pub fn scan(root: &Path, cancel: &dyn Fn() -> bool, progress: &dyn Fn(f32, &str)) -> SpaceScan {
    let t0 = Instant::now();
    let mut out = SpaceScan { root: root.to_path_buf(), ..Default::default() };
    if let Some((t, f)) = volume_space(root) {
        out.total = Some(t);
        out.free = Some(f);
    }
    let mut dirs = Vec::new();
    match std::fs::read_dir(root) {
        Ok(rd) => {
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                if is_reparse(&md) {
                    continue;
                }
                if md.is_dir() {
                    dirs.push((e.file_name().to_string_lossy().to_string(), e.path()));
                } else {
                    out.root_files_bytes += md.len();
                }
            }
        }
        Err(_) => {
            out.skipped += 1;
        }
    }
    dirs.sort_by_key(|d| d.0.to_lowercase());
    let n = dirs.len().max(1);
    for (i, (name, path)) in dirs.into_iter().enumerate() {
        if cancel() {
            out.cancelled = true;
            break;
        }
        progress(i as f32 / n as f32, &name);
        let (folder, cancelled) = with_children(name, path, cancel);
        out.skipped += folder.skipped;
        out.folders.push(folder);
        if cancelled {
            out.cancelled = true;
            break;
        }
    }
    out.folders.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    out.secs = t0.elapsed().as_secs_f64();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_of_a_small_tree() {
        let root = std::env::temp_dir().join(format!("rigsight-space-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("a").join("x"), vec![1u8; 100]).unwrap();
        std::fs::write(root.join("a").join("b").join("y"), vec![1u8; 200]).unwrap();
        std::fs::write(root.join("c").join("z"), vec![1u8; 50]).unwrap();
        std::fs::write(root.join("r"), vec![1u8; 10]).unwrap();
        let s = scan(&root, &|| false, &|_, _| {});
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(s.folders.len(), 2);
        assert_eq!((s.folders[0].name.as_str(), s.folders[0].bytes, s.folders[0].files), ("a", 300, 2));
        let inner: Vec<(&str, u64, u64)> = s.folders[0].children.iter().map(|c| (c.name.as_str(), c.bytes, c.files)).collect();
        assert_eq!(inner, vec![("b", 200, 1)]);
        assert!(s.folders[1].children.is_empty());
        assert_eq!(s.folders[1].bytes, 50);
        assert_eq!(s.root_files_bytes, 10);
        assert_eq!(s.counted(), 360);
        assert!(s.total.is_some() && !s.cancelled);
    }

    #[test]
    fn missing_root_is_skipped_not_fatal() {
        let s = scan(Path::new(r"Q:\definitely\not\here"), &|| false, &|_, _| {});
        assert!(s.folders.is_empty());
        assert_eq!(s.skipped, 1);
    }
}
