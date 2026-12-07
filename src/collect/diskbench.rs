// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Disk speed test on a temporary file: sequential write, sequential read and 4K random read at queue depth 1.
//! The file is opened with FILE_FLAG_NO_BUFFERING (the Windows cache is bypassed, so buffers, lengths and offsets are
//! multiples of 4096) and FILE_FLAG_DELETE_ON_CLOSE, so Windows deletes it when the handle closes — even if the program
//! is killed in the middle of the test. Random data is written so compressing controllers cannot cheat.

use std::alloc::{Layout, alloc, dealloc};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
const ALIGN: usize = 4096;

#[derive(Clone, Debug)]
pub struct Plan {
    /// folder for the temporary file
    pub dir: PathBuf,
    /// size of the test file (multiple of `chunk`)
    pub file_bytes: u64,
    /// block size for the sequential passes
    pub chunk: usize,
    /// duration of the 4K random-read pass
    pub random_for: Duration,
}

impl Plan {
    /// The standard plan: 512 MB file, 4 MB blocks, 4 s of random reads.
    pub fn standard(dir: PathBuf) -> Plan {
        Plan { dir, file_bytes: 512 << 20, chunk: 4 << 20, random_for: Duration::from_secs(4) }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiskResult {
    /// MB/s (decimal megabytes)
    pub write_mbps: Option<f64>,
    pub read_mbps: Option<f64>,
    pub rand4k_mbps: Option<f64>,
    pub rand4k_iops: Option<f64>,
    pub error: Option<String>,
    pub cancelled: bool,
}

/// A heap buffer aligned to 4096 bytes.
struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl AlignedBuf {
    fn new(len: usize) -> Option<AlignedBuf> {
        let layout = Layout::from_size_align(len.max(ALIGN), ALIGN).ok()?;
        let ptr = unsafe { alloc(layout) };
        if ptr.is_null() { None } else { Some(AlignedBuf { ptr, layout }) }
    }
    fn as_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
    fn as_ref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// Free bytes available to this user on the volume holding `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let w: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None).ok()? };
    Some(free)
}

/// Folder used for the test file on a volume: the user's temp folder on the system drive, the root elsewhere.
pub fn test_dir_for(letter: &str) -> PathBuf {
    let temp = std::env::temp_dir();
    let l = letter.trim_end_matches(['\\', ':']).to_ascii_uppercase();
    let temp_letter = temp.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default();
    if l.is_empty() || l == temp_letter { temp } else { PathBuf::from(format!("{l}:\\")) }
}

fn fill_random(buf: &mut [u8], seed: u64) {
    let mut x = seed | 1;
    for ch in buf.chunks_exact_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        ch.copy_from_slice(&x.to_le_bytes());
    }
}

/// Runs the three passes. `progress(frac, step)`; `cancel()` is checked between blocks.
pub fn run(plan: &Plan, cancel: &dyn Fn() -> bool, progress: &dyn Fn(f32, &str)) -> DiskResult {
    let mut res = DiskResult::default();
    let chunk = (plan.chunk / ALIGN).max(1) * ALIGN;
    let blocks = (plan.file_bytes / chunk as u64).max(1);
    let file_bytes = blocks * chunk as u64;
    let need = file_bytes + (256 << 20);
    if let Some(free) = free_space(&plan.dir) {
        if free < need {
            res.error = Some(format!("Not enough free space for the test file ({} free, {} needed).", crate::util::fmt_bytes(free), crate::util::fmt_bytes(need)));
            return res;
        }
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path = plan.dir.join(format!("rigsight-speedtest-{}-{stamp}.tmp", std::process::id()));
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_DELETE_ON_CLOSE)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            res.error = Some(format!("Could not create the test file in {}: {e}", plan.dir.display()));
            return res;
        }
    };
    let Some(mut buf) = AlignedBuf::new(chunk) else {
        res.error = Some("Out of memory for the test buffer.".into());
        return res;
    };
    fill_random(buf.as_mut(), 0x5DEE_CE66_D1CE_4E5B ^ stamp as u64);

    // 1. sequential write
    let t0 = Instant::now();
    for b in 0..blocks {
        if cancel() {
            res.cancelled = true;
            break;
        }
        // change the first bytes of every block so no two blocks are identical
        buf.as_mut()[..8].copy_from_slice(&b.to_le_bytes());
        if let Err(e) = file.seek_write(buf.as_ref(), b * chunk as u64) {
            res.error = Some(format!("Write failed: {e}"));
            break;
        }
        progress(0.40 * (b + 1) as f32 / blocks as f32, "Sequential write");
    }
    if res.error.is_none() && !res.cancelled {
        let _ = file.sync_all();
        res.write_mbps = Some(file_bytes as f64 / t0.elapsed().as_secs_f64() / 1e6);

        // 2. sequential read
        let t0 = Instant::now();
        for b in 0..blocks {
            if cancel() {
                res.cancelled = true;
                break;
            }
            if let Err(e) = file.seek_read(buf.as_mut(), b * chunk as u64) {
                res.error = Some(format!("Read failed: {e}"));
                break;
            }
            progress(0.40 + 0.30 * (b + 1) as f32 / blocks as f32, "Sequential read");
        }
        if res.error.is_none() && !res.cancelled {
            res.read_mbps = Some(file_bytes as f64 / t0.elapsed().as_secs_f64() / 1e6);

            // 3. random 4K reads, one at a time
            let pages = file_bytes / ALIGN as u64;
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ stamp as u64;
            let mut small = AlignedBuf::new(ALIGN).expect("4 KB buffer");
            let t0 = Instant::now();
            let mut n = 0u64;
            while t0.elapsed() < plan.random_for {
                if cancel() {
                    res.cancelled = true;
                    break;
                }
                for _ in 0..64 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let off = (x % pages) * ALIGN as u64;
                    if let Err(e) = file.seek_read(small.as_mut(), off) {
                        res.error = Some(format!("Random read failed: {e}"));
                        break;
                    }
                    n += 1;
                }
                if res.error.is_some() {
                    break;
                }
                let f = t0.elapsed().as_secs_f32() / plan.random_for.as_secs_f32().max(0.001);
                progress(0.70 + 0.30 * f.min(1.0), "4K random read");
            }
            if res.error.is_none() && !res.cancelled && n > 0 {
                let secs = t0.elapsed().as_secs_f64();
                res.rand4k_iops = Some(n as f64 / secs);
                res.rand4k_mbps = Some(n as f64 * ALIGN as f64 / secs / 1e6);
            }
        }
    }
    drop(file); // DELETE_ON_CLOSE removes it here
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_run_measures_and_deletes_its_file() {
        let dir = std::env::temp_dir().join(format!("rigsight-diskbench-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = Plan { dir: dir.clone(), file_bytes: 4 << 20, chunk: 1 << 20, random_for: Duration::from_millis(80) };
        let r = run(&plan, &|| false, &|_, _| {});
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(r.write_mbps.is_some() && r.read_mbps.is_some() && r.rand4k_mbps.is_some());
        let left = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(left, 0, "the test file must be gone");
    }

    #[test]
    fn cancel_stops_and_deletes() {
        let dir = std::env::temp_dir().join(format!("rigsight-diskbench-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = Plan { dir: dir.clone(), file_bytes: 4 << 20, chunk: 1 << 20, random_for: Duration::from_millis(50) };
        let r = run(&plan, &|| true, &|_, _| {});
        assert!(r.cancelled && r.write_mbps.is_none());
        let left = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(left, 0);
    }

    #[test]
    fn test_dir_choice() {
        assert!(free_space(&std::env::temp_dir()).is_some());
        let t = std::env::temp_dir();
        let l = t.to_string_lossy().chars().next().unwrap().to_string();
        assert_eq!(test_dir_for(&format!("{l}:")), t);
        assert_eq!(test_dir_for("Q:"), PathBuf::from("Q:\\"));
    }
}
