// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Benchmark kernels and the result file. Processor: Mandelbrot (Mpix/s) and a 4096-point FFT (FFT/s), on one thread and
//! on all threads, combined as the geometric mean of value / reference (80 Mpix/s, 14 000 FFT/s ≈ one i5-4570 core).
//! Memory: read bandwidth over a 256 MB buffer (GB/s) and latency of a random pointer chase (ns). Disk: see `diskbench`.
//! The kernels were tuned so a known processor lands near its known relative speed; the marks are estimates.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const REF_MPIX: f64 = 80.0;
pub const REF_FFT: f64 = 14_000.0;

const MANDEL_W: usize = 320;
const MANDEL_H: usize = 240;
const MANDEL_ITER: u32 = 28;
const LANES: usize = 8;
pub const FFT_N: usize = 4096;

// ───────────────────────────── kernels ─────────────────────────────

/// Renders rows `y0..y1` of the test image (8 pixels at a time, f32). Returns the iteration total as a checksum.
pub fn mandel_rows(y0: usize, y1: usize) -> u64 {
    let (w, h) = (MANDEL_W, MANDEL_H);
    let (x0, xs, yh) = (-3.0f32, 5.0f32, 2.0f32);
    let mut sum = 0u64;
    for py in y0..y1 {
        let ci = -yh + 2.0 * yh * (py as f32 + 0.5) / h as f32;
        let mut px = 0;
        while px < w {
            let mut cr = [0f32; LANES];
            for (l, c) in cr.iter_mut().enumerate() {
                *c = x0 + xs * ((px + l) as f32 + 0.5) / w as f32;
            }
            let mut zr = [0f32; LANES];
            let mut zi = [0f32; LANES];
            let mut cnt = [0u32; LANES];
            for _ in 0..MANDEL_ITER {
                let mut any = false;
                for l in 0..LANES {
                    let zr2 = zr[l] * zr[l];
                    let zi2 = zi[l] * zi[l];
                    let inside = zr2 + zi2 <= 4.0;
                    let nzi = 2.0 * zr[l] * zi[l] + ci;
                    let nzr = zr2 - zi2 + cr[l];
                    zr[l] = if inside { nzr } else { zr[l] };
                    zi[l] = if inside { nzi } else { zi[l] };
                    cnt[l] += inside as u32;
                    any |= inside;
                }
                if !any {
                    break;
                }
            }
            sum += cnt.iter().map(|&c| c as u64).sum::<u64>();
            px += LANES;
        }
    }
    sum
}

/// Iterative radix-2 complex FFT with per-stage twiddle tables.
pub struct Fft {
    n: usize,
    stages: Vec<Vec<(f64, f64)>>,
    rev: Vec<usize>,
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two() && n >= 2);
        let bits = n.trailing_zeros();
        let rev = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        let mut stages = Vec::new();
        let mut len = 2;
        while len <= n {
            stages.push(
                (0..len / 2)
                    .map(|k| {
                        let a = -2.0 * std::f64::consts::PI * k as f64 / len as f64;
                        (a.cos(), a.sin())
                    })
                    .collect(),
            );
            len <<= 1;
        }
        Fft { n, stages, rev }
    }

    pub fn run(&self, re: &mut [f64], im: &mut [f64]) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i];
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        for tw in &self.stages {
            let half = tw.len();
            let len = half * 2;
            for start in (0..n).step_by(len) {
                let (ra, rb) = re[start..start + len].split_at_mut(half);
                let (ia, ib) = im[start..start + len].split_at_mut(half);
                for k in 0..half {
                    let (wr, wi) = tw[k];
                    let tr = rb[k] * wr - ib[k] * wi;
                    let ti = rb[k] * wi + ib[k] * wr;
                    rb[k] = ra[k] - tr;
                    ib[k] = ia[k] - ti;
                    ra[k] += tr;
                    ia[k] += ti;
                }
            }
        }
    }
}

/// Runs `work` (which returns units done) repeatedly for `dur` on `threads` threads; returns units per second.
fn rate(threads: usize, dur: Duration, cancel: &(dyn Fn() -> bool + Sync), work: &(dyn Fn() -> f64 + Sync)) -> Option<f64> {
    let t0 = Instant::now();
    let total: f64 = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads.max(1))
            .map(|_| {
                s.spawn(|| {
                    // at least one unit: on a busy PC a thread can start after `dur` has already passed
                    let mut units = 0.0;
                    loop {
                        units += work();
                        if t0.elapsed() >= dur || cancel() {
                            break units;
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap_or(0.0)).sum()
    });
    let secs = t0.elapsed().as_secs_f64();
    if cancel() || secs <= 0.0 || total <= 0.0 { None } else { Some(total / secs) }
}

/// Mandelbrot speed in megapixels per second.
pub fn mandel_rate(threads: usize, dur: Duration, cancel: &(dyn Fn() -> bool + Sync)) -> Option<f64> {
    rate(threads, dur, cancel, &|| {
        // a quarter frame per call keeps the cancel check frequent
        let mut px = 0.0;
        for q in 0..4 {
            black_box(mandel_rows(q * MANDEL_H / 4, (q + 1) * MANDEL_H / 4));
            px += (MANDEL_W * MANDEL_H / 4) as f64;
        }
        px / 1e6
    })
}

/// FFT speed in transforms per second.
pub fn fft_rate(threads: usize, dur: Duration, cancel: &(dyn Fn() -> bool + Sync)) -> Option<f64> {
    let fft = Fft::new(FFT_N);
    rate(threads, dur, cancel, &|| {
        let mut re: Vec<f64> = (0..FFT_N).map(|i| (i as f64 * 0.37).sin()).collect();
        let mut im = vec![0.0f64; FFT_N];
        let scale = 1.0 / (FFT_N as f64).sqrt();
        for _ in 0..16 {
            fft.run(&mut re, &mut im);
            re.iter_mut().for_each(|v| *v *= scale);
            im.iter_mut().for_each(|v| *v *= scale);
        }
        black_box(re[1] + im[2]);
        16.0
    })
}

/// Read bandwidth in GB/s over a buffer of `bytes`, read by `threads` threads at once.
pub fn ram_bandwidth(bytes: usize, threads: usize, dur: Duration, cancel: &(dyn Fn() -> bool + Sync)) -> Option<f64> {
    let words = (bytes / 8).max(1024);
    let mut buf: Vec<u64> = Vec::new();
    buf.try_reserve_exact(words).ok()?;
    buf.extend((0..words as u64).map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    let threads = threads.max(1);
    let part = words / threads;
    let t0 = Instant::now();
    let total: f64 = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                let slice = &buf[t * part..(t + 1) * part];
                s.spawn(move || {
                    // at least one pass: on a busy PC a thread can start after `dur` has already passed
                    let mut bytes_read = 0.0;
                    loop {
                        let (mut a, mut b, mut c, mut d) = (0u64, 0u64, 0u64, 0u64);
                        for ch in slice.chunks_exact(4) {
                            a = a.wrapping_add(ch[0]);
                            b = b.wrapping_add(ch[1]);
                            c = c.wrapping_add(ch[2]);
                            d = d.wrapping_add(ch[3]);
                        }
                        black_box(a ^ b ^ c ^ d);
                        bytes_read += (slice.len() * 8) as f64;
                        if t0.elapsed() >= dur || cancel() {
                            break bytes_read;
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap_or(0.0)).sum()
    });
    let secs = t0.elapsed().as_secs_f64();
    if cancel() || total <= 0.0 { None } else { Some(total / secs / 1e9) }
}

/// Average latency of a dependent random read (pointer chase) over `bytes`, in nanoseconds.
pub fn ram_latency(bytes: usize, dur: Duration, cancel: &(dyn Fn() -> bool + Sync)) -> Option<f64> {
    let n = (bytes / 8).max(1024);
    let mut next: Vec<usize> = Vec::new();
    next.try_reserve_exact(n).ok()?;
    next.extend(0..n);
    // Sattolo's algorithm: one single cycle through every slot
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for i in (1..n).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x % i as u64) as usize;
        next.swap(i, j);
        if i % (1 << 20) == 0 && cancel() {
            return None;
        }
    }
    let mut p = 0usize;
    for _ in 0..n.min(1 << 20) {
        p = next[p]; // warm-up
    }
    let t0 = Instant::now();
    let mut steps = 0u64;
    // at least one block: the thread can be paused past `dur` before its first check on a busy PC
    loop {
        for _ in 0..100_000 {
            p = next[p];
        }
        steps += 100_000;
        if t0.elapsed() >= dur || cancel() {
            break;
        }
    }
    black_box(p);
    let secs = t0.elapsed().as_secs_f64();
    if cancel() || steps == 0 { None } else { Some(secs * 1e9 / steps as f64) }
}

/// Geometric mean of value / reference for the two processor tests (× one i5-4570 core).
pub fn cpu_index(mpix: Option<f64>, fft: Option<f64>) -> Option<f64> {
    match (mpix, fft) {
        (Some(m), Some(f)) if m > 0.0 && f > 0.0 => Some(((m / REF_MPIX) * (f / REF_FFT)).sqrt()),
        _ => None,
    }
}

// ───────────────────────────── the whole run ─────────────────────────────

/// Durations and sizes of one benchmark run.
#[derive(Clone, Debug)]
pub struct RunPlan {
    pub warmup: Duration,
    /// duration of each processor / memory step
    pub step: Duration,
    pub ram_bw_bytes: usize,
    pub ram_lat_bytes: usize,
    /// None = skip the disk test
    pub disk: Option<crate::collect::diskbench::Plan>,
}

impl RunPlan {
    /// About a minute: 1 s warm-up, 3 s per step, 256 MB / 128 MB memory buffers, 512 MB disk file in %TEMP%.
    pub fn standard() -> RunPlan {
        RunPlan {
            warmup: Duration::from_secs(1),
            step: Duration::from_secs(3),
            ram_bw_bytes: 256 << 20,
            ram_lat_bytes: 128 << 20,
            disk: Some(crate::collect::diskbench::Plan::standard(std::env::temp_dir())),
        }
    }
}

/// Runs every step in order. `progress(frac, step)`; `cancel()` is checked inside every step.
pub fn run(plan: &RunPlan, threads: usize, cancel: &(dyn Fn() -> bool + Sync), progress: &dyn Fn(f32, String)) -> BenchResult {
    let t0 = Instant::now();
    let threads = threads.max(1);
    let mut r = BenchResult { threads, ..Default::default() };
    let d = plan.step;
    let step = |f: f32, s: &str| progress(f, s.to_string());
    step(0.00, "Warming up the processor");
    let _ = mandel_rate(threads, plan.warmup, cancel);
    step(0.04, "Processor · one thread · Mandelbrot");
    r.single_mpix = mandel_rate(1, d, cancel);
    step(0.13, "Processor · one thread · FFT");
    r.single_fft = fft_rate(1, d, cancel);
    step(0.22, "Processor · all threads · Mandelbrot");
    r.multi_mpix = mandel_rate(threads, d, cancel);
    step(0.31, "Processor · all threads · FFT");
    r.multi_fft = fft_rate(threads, d, cancel);
    step(0.40, "Memory · bandwidth");
    r.ram_gbps = ram_bandwidth(plan.ram_bw_bytes, threads.min(8), d, cancel);
    step(0.49, "Memory · latency");
    r.ram_latency_ns = ram_latency(plan.ram_lat_bytes, d, cancel);
    if let Some(dp) = plan.disk.as_ref().filter(|_| !cancel()) {
        step(0.60, "Disk · sequential write");
        let dr = crate::collect::diskbench::run(dp, &|| cancel(), &|f, s| progress(0.60 + 0.40 * f, format!("Disk · {}", s.to_lowercase())));
        r.disk_write_mbps = dr.write_mbps;
        r.disk_read_mbps = dr.read_mbps;
        r.disk_4k_mbps = dr.rand4k_mbps;
        r.disk_error = dr.error;
    }
    r.cancelled = cancel();
    r.duration_secs = t0.elapsed().as_secs_f64();
    r.when = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
    progress(1.0, "Done".into());
    r
}

// ───────────────────────────── results ─────────────────────────────

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BenchResult {
    /// local time, "2026-12-07 14:03"
    pub when: String,
    pub duration_secs: f64,
    pub cpu_name: String,
    pub threads: usize,
    pub single_mpix: Option<f64>,
    pub single_fft: Option<f64>,
    pub multi_mpix: Option<f64>,
    pub multi_fft: Option<f64>,
    pub ram_gbps: Option<f64>,
    pub ram_latency_ns: Option<f64>,
    pub disk_label: String,
    pub disk_read_mbps: Option<f64>,
    pub disk_write_mbps: Option<f64>,
    pub disk_4k_mbps: Option<f64>,
    pub disk_error: Option<String>,
    pub cancelled: bool,
    /// conditions found by the pre-checks (on battery, processor busy…)
    pub notes: Vec<String>,
}

pub struct Marks {
    pub single: Option<f64>,
    pub multi: Option<f64>,
    pub processor: Option<f64>,
    pub bandwidth: Option<f64>,
    pub latency: Option<f64>,
    pub memory: Option<f64>,
    pub seq_read: Option<f64>,
    pub seq_write: Option<f64>,
    pub rand_4k: Option<f64>,
    pub storage: Option<f64>,
    pub general: Option<f64>,
}

impl BenchResult {
    pub fn cpu_single(&self) -> Option<f64> {
        cpu_index(self.single_mpix, self.single_fft)
    }
    pub fn cpu_multi(&self) -> Option<f64> {
        cpu_index(self.multi_mpix, self.multi_fft)
    }

    pub fn marks(&self) -> Marks {
        use crate::logic::bench_score::{self as bs, mark, mean};
        let m = |v: Option<f64>, sc| v.and_then(|x| mark(x, sc));
        let single = m(self.cpu_single(), bs::CPU_SINGLE);
        let multi = m(self.cpu_multi(), bs::CPU_MULTI);
        let bandwidth = m(self.ram_gbps, bs::RAM_BANDWIDTH);
        let latency = m(self.ram_latency_ns, bs::RAM_LATENCY);
        let seq_read = m(self.disk_read_mbps, bs::DISK_SEQ);
        let seq_write = m(self.disk_write_mbps, bs::DISK_WRITE);
        let rand_4k = m(self.disk_4k_mbps, bs::DISK_4K);
        let processor = mean(&[single, multi]);
        let memory = mean(&[bandwidth, latency]);
        let storage = mean(&[seq_read, seq_write, rand_4k]);
        let general = mean(&[processor, memory, storage]);
        Marks { single, multi, processor, bandwidth, latency, memory, seq_read, seq_write, rand_4k, storage, general }
    }

    pub fn save(&self) -> std::io::Result<PathBuf> {
        let dir = crate::util::data_subdir("Benchmark");
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let path = dir.join(format!("benchmark-{stamp}.json"));
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&path, text)?;
        Ok(path)
    }
}

/// Saved runs, newest first.
pub fn load_saved() -> Vec<BenchResult> {
    let dir = crate::util::data_subdir("Benchmark");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json"))).collect())
        .unwrap_or_default();
    files.sort();
    files.reverse();
    files.iter().take(20).filter_map(|p| std::fs::read_to_string(p).ok()).filter_map(|t| serde_json::from_str::<BenchResult>(&t).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO: &(dyn Fn() -> bool + Sync) = &|| false;

    #[test]
    fn fft_of_impulse_is_flat() {
        let f = Fft::new(16);
        let mut re = vec![0.0; 16];
        let mut im = vec![0.0; 16];
        re[0] = 1.0;
        f.run(&mut re, &mut im);
        assert!(re.iter().all(|v| (v - 1.0).abs() < 1e-12) && im.iter().all(|v| v.abs() < 1e-12));
        // a single cosine lands in bins k and n-k
        let mut re: Vec<f64> = (0..16).map(|i| (2.0 * std::f64::consts::PI * 3.0 * i as f64 / 16.0).cos()).collect();
        let mut im = vec![0.0; 16];
        f.run(&mut re, &mut im);
        assert!((re[3] - 8.0).abs() < 1e-9 && (re[13] - 8.0).abs() < 1e-9 && re[5].abs() < 1e-9);
    }

    #[test]
    fn mandel_is_deterministic() {
        assert_eq!(mandel_rows(0, 8), mandel_rows(0, 8));
        assert!(mandel_rows(0, MANDEL_H) > 0);
    }

    #[test]
    fn tiny_runs_give_rates() {
        let d = Duration::from_millis(60);
        assert!(mandel_rate(1, d, NO).is_some_and(|v| v > 0.0));
        assert!(fft_rate(2, d, NO).is_some_and(|v| v > 0.0));
        assert!(ram_bandwidth(1 << 20, 2, d, NO).is_some_and(|v| v > 0.0));
        assert!(ram_latency(1 << 18, d, NO).is_some_and(|v| v > 0.0));
        assert_eq!(mandel_rate(1, d, &|| true), None);
    }

    fn tiny_plan(dir: &std::path::Path) -> RunPlan {
        RunPlan {
            warmup: Duration::from_millis(10),
            step: Duration::from_millis(40),
            ram_bw_bytes: 1 << 20,
            ram_lat_bytes: 1 << 18,
            disk: Some(crate::collect::diskbench::Plan { dir: dir.to_path_buf(), file_bytes: 4 << 20, chunk: 1 << 20, random_for: Duration::from_millis(40) }),
        }
    }

    #[test]
    fn tiny_full_run_fills_every_value() {
        let dir = std::env::temp_dir().join(format!("rigsight-bench-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let steps = parking_lot::Mutex::new(Vec::new());
        let r = run(&tiny_plan(&dir), 2, NO, &|f, s| steps.lock().push((f, s)));
        let left = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(left, 0, "the disk test file must be gone");
        assert!(!r.cancelled && r.disk_error.is_none(), "{:?}", r.disk_error);
        for v in [r.single_mpix, r.single_fft, r.multi_mpix, r.multi_fft, r.ram_gbps, r.ram_latency_ns, r.disk_read_mbps, r.disk_write_mbps, r.disk_4k_mbps] {
            assert!(v.is_some_and(|x| x > 0.0));
        }
        assert!(r.marks().general.is_some());
        let st = steps.lock();
        assert!(st.len() >= 8 && st.last().unwrap().0 == 1.0);
    }

    #[test]
    fn cancelled_run_measures_nothing() {
        let dir = std::env::temp_dir().join(format!("rigsight-bench-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let r = run(&tiny_plan(&dir), 2, &|| true, &|_, _| {});
        let _ = std::fs::remove_dir(&dir);
        assert!(r.cancelled);
        assert!(r.single_mpix.is_none() && r.ram_gbps.is_none() && r.disk_read_mbps.is_none());
    }

    #[test]
    fn marks_and_index() {
        assert!((cpu_index(Some(80.0), Some(14_000.0)).unwrap() - 1.0).abs() < 1e-9);
        let r = BenchResult { single_mpix: Some(80.0), single_fft: Some(14_000.0), disk_read_mbps: Some(650.0), ..Default::default() };
        let m = r.marks();
        assert_eq!(m.seq_read, Some(6.0));
        assert!(m.single.is_some() && m.memory.is_none() && m.general.is_some());
        let back: BenchResult = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back.single_mpix, Some(80.0));
    }
}
