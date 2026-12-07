// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Stress test engine: one worker per logical processor runs a mixed floating-point + integer kernel whose checksum is
//! compared with a reference computed at the start (a mismatch means the processor computed wrongly = an error);
//! memory workers fill a share of the free RAM with patterns and read them back. A coordinator thread samples the
//! sensors once a second (for the throttling verdict), stops everything after the chosen time and joins every worker,
//! so no thread outlives the test. Workers run at below-normal priority so the window stays responsive.

use crate::logic::throttle::Sample;
use crate::sampler::Shared;
use parking_lot::Mutex;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Cpu,
    Memory,
    Both,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Cpu => "CPU",
            Mode::Memory => "Memory",
            Mode::Both => "CPU + Memory",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// None = until stopped
    pub duration: Option<Duration>,
    /// logical processors to load
    pub threads: usize,
    /// total memory to test in Memory / Both mode
    pub mem_bytes: usize,
}

/// What the page shows; copied out of the engine.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub running: bool,
    pub elapsed: Duration,
    pub cpu_workers: usize,
    pub mem_workers: usize,
    pub cpu_rounds: u64,
    pub mem_checked: u64,
    pub mem_allocated: u64,
    pub errors: u64,
    pub stopped_by_user: bool,
    pub notes: Vec<String>,
    pub samples: Vec<Sample>,
}

#[derive(Default)]
struct Info {
    samples: Vec<Sample>,
    notes: Vec<String>,
    ended: Option<Instant>,
    stopped_by_user: bool,
}

struct State {
    stop: AtomicBool,
    running: AtomicBool,
    cpu_rounds: AtomicU64,
    mem_checked: AtomicU64,
    mem_allocated: AtomicU64,
    errors: AtomicU64,
    info: Mutex<Info>,
}

pub struct Stress {
    pub config: Config,
    started: Instant,
    cpu_workers: usize,
    mem_workers: usize,
    state: Arc<State>,
    handle: Option<JoinHandle<()>>,
}

/// Iterations of one kernel call (~5–20 ms) — the stop flag is checked between calls.
const KERNEL_ITERS: u32 = 120_000;
const SEEDS: usize = 4;
/// Memory is written / verified in blocks of this many words, checking the stop flag between blocks.
const BLOCK_WORDS: usize = 1 << 16;

/// The mixed kernel: an xorshift / multiply integer chain and four floating-point chains (multiply-add, divide,
/// square root — all exactly rounded by IEEE 754, so the result is identical on every run of a healthy processor).
pub fn kernel(seed: u64) -> u64 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut acc = seed;
    let mut f = [1.0f64 + (seed % 7) as f64 * 0.125, 1.5, 2.25, 0.75];
    for i in 0..KERNEL_ITERS {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        acc = acc.rotate_left(5) ^ x.wrapping_mul(0x2545_F491_4F6C_DD1D).wrapping_add(i as u64);
        f[0] = f[0] * 1.000_000_7 + 0.000_013;
        f[1] = (f[1] * f[0] + 1.0).sqrt();
        f[2] = f[2] / (1.0 + f[1] * 1e-3) + 0.5;
        f[3] = (f[3] * 0.999_9 + f[2] * 1e-4).abs();
        if f[0] > 1e3 {
            f[0] *= 1e-3;
        }
        if i & 1023 == 0 {
            acc ^= f[0].to_bits() ^ f[1].to_bits().rotate_left(11) ^ f[2].to_bits().rotate_left(23) ^ f[3].to_bits().rotate_left(37);
        }
    }
    acc ^ f.iter().fold(0u64, |a, v| a.rotate_left(13) ^ v.to_bits())
}

/// The value written at word `i` in a memory pass.
#[inline]
pub fn pattern(salt: u64, i: u64) -> u64 {
    let z = (i ^ salt).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z ^ (z >> 29)
}

fn lower_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

impl Stress {
    /// Starts the test. `live` is sampled once a second for the throttling verdict (None in tests).
    pub fn start(config: Config, live: Option<Shared>, repaint: Option<egui::Context>) -> Stress {
        let threads = config.threads.max(1);
        let (cpu_workers, mem_workers) = match config.mode {
            Mode::Cpu => (threads, 0),
            Mode::Memory => (0, threads.clamp(1, 4)),
            Mode::Both => {
                let m = (threads / 4).clamp(1, 2);
                ((threads - m).max(1), m)
            }
        };
        let state = Arc::new(State {
            stop: AtomicBool::new(false),
            running: AtomicBool::new(true),
            cpu_rounds: AtomicU64::new(0),
            mem_checked: AtomicU64::new(0),
            mem_allocated: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            info: Mutex::new(Info::default()),
        });
        let started = Instant::now();
        let st = state.clone();
        let cfg = config.clone();
        let handle = std::thread::Builder::new()
            .name("stress".into())
            .spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| coordinator(&cfg, cpu_workers, mem_workers, &st, live, repaint.as_ref(), started)));
                st.stop.store(true, Ordering::Relaxed);
                {
                    let mut info = st.info.lock();
                    if r.is_err() {
                        info.notes.push("The test stopped because of an internal error.".into());
                    }
                    info.ended = Some(Instant::now());
                }
                st.running.store(false, Ordering::Release);
                if let Some(c) = &repaint {
                    c.request_repaint();
                }
            })
            .ok();
        if handle.is_none() {
            state.running.store(false, Ordering::Release);
            state.info.lock().notes.push("Could not start the test thread.".into());
        }
        Stress { config, started, cpu_workers, mem_workers, state, handle }
    }

    /// Asks every worker to stop (returns at once; the threads finish within ~50 ms).
    pub fn stop(&self) {
        if self.is_running() {
            self.state.info.lock().stopped_by_user = true;
        }
        self.state.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_running(&self) -> bool {
        self.state.running.load(Ordering::Acquire)
    }

    /// Waits for the coordinator (and so every worker) to finish.
    pub fn join(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let info = self.state.info.lock();
        let end = info.ended.unwrap_or_else(Instant::now);
        Snapshot {
            running: self.is_running(),
            elapsed: end.saturating_duration_since(self.started),
            cpu_workers: self.cpu_workers,
            mem_workers: self.mem_workers,
            cpu_rounds: self.state.cpu_rounds.load(Ordering::Relaxed),
            mem_checked: self.state.mem_checked.load(Ordering::Relaxed),
            mem_allocated: self.state.mem_allocated.load(Ordering::Relaxed),
            errors: self.state.errors.load(Ordering::Relaxed),
            stopped_by_user: info.stopped_by_user,
            notes: info.notes.clone(),
            samples: info.samples.clone(),
        }
    }
}

impl Drop for Stress {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
        self.join();
    }
}

fn coordinator(cfg: &Config, cpu_workers: usize, mem_workers: usize, st: &State, live: Option<Shared>, repaint: Option<&egui::Context>, started: Instant) {
    // reference checksums, computed once with the same kernel
    let refs: Vec<u64> = (0..SEEDS as u64).map(|s| kernel(black_box(s))).collect();
    let mem_words = if mem_workers > 0 { (cfg.mem_bytes / 8 / mem_workers).max(BLOCK_WORDS) } else { 0 };
    std::thread::scope(|s| {
        for w in 0..cpu_workers {
            let refs = &refs;
            let _ = std::thread::Builder::new().name(format!("stress-cpu-{w}")).spawn_scoped(s, move || {
                lower_priority();
                cpu_worker(w, refs, st);
            });
        }
        for w in 0..mem_workers {
            let _ = std::thread::Builder::new().name(format!("stress-mem-{w}")).spawn_scoped(s, move || {
                lower_priority();
                mem_worker(w, mem_words, st);
            });
        }
        let mut next_sample = Instant::now() + Duration::from_millis(500);
        loop {
            if st.stop.load(Ordering::Relaxed) {
                break;
            }
            if cfg.duration.is_some_and(|d| started.elapsed() >= d) {
                break;
            }
            if Instant::now() >= next_sample {
                next_sample += Duration::from_secs(1);
                if let Some(l) = &live {
                    let sample = {
                        let g = l.read();
                        Sample { mhz: g.cpu_mhz.map(|m| m as f32), load: g.cpu_load, temp: g.cpu_temp }
                    };
                    st.info.lock().samples.push(sample);
                }
                if let Some(c) = repaint {
                    c.request_repaint();
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        st.stop.store(true, Ordering::Relaxed);
    });
}

fn cpu_worker(w: usize, refs: &[u64], st: &State) {
    let mut seed = w % SEEDS;
    // at least one checked round: on a busy PC a worker can start after a short run has already ended
    loop {
        let got = kernel(black_box(seed as u64));
        if got != refs[seed] {
            st.errors.fetch_add(1, Ordering::Relaxed);
        }
        st.cpu_rounds.fetch_add(1, Ordering::Relaxed);
        seed = (seed + 1) % SEEDS;
        if st.stop.load(Ordering::Relaxed) {
            break;
        }
    }
}

fn mem_worker(w: usize, words: usize, st: &State) {
    let mut buf: Vec<u64> = Vec::new();
    if buf.try_reserve_exact(words).is_err() {
        st.info.lock().notes.push(format!("Could not reserve {} MB of memory for worker {w}.", words * 8 >> 20));
        return;
    }
    buf.resize(words, 0);
    st.mem_allocated.fetch_add((words * 8) as u64, Ordering::Relaxed);
    let mut pass = 0u64;
    'outer: loop {
        let salt = ((w as u64) << 56) ^ pass.wrapping_mul(0xD1B5_4A32_D192_ED03);
        for (b, block) in buf.chunks_mut(BLOCK_WORDS).enumerate() {
            if st.stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            let base = (b * BLOCK_WORDS) as u64;
            for (j, v) in block.iter_mut().enumerate() {
                *v = pattern(salt, base + j as u64);
            }
        }
        black_box(buf.as_mut_ptr());
        for (b, block) in buf.chunks(BLOCK_WORDS).enumerate() {
            if st.stop.load(Ordering::Relaxed) {
                break 'outer;
            }
            let base = (b * BLOCK_WORDS) as u64;
            let bad = block.iter().enumerate().filter(|(j, v)| **v != pattern(salt, base + *j as u64)).count();
            if bad > 0 {
                st.errors.fetch_add(bad as u64, Ordering::Relaxed);
            }
            st.mem_checked.fetch_add((block.len() * 8) as u64, Ordering::Relaxed);
        }
        pass = pass.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(s: &mut Stress) {
        let t = Instant::now();
        while s.is_running() && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.join();
    }

    #[test]
    fn kernel_is_deterministic() {
        assert_eq!(kernel(black_box(2)), kernel(black_box(2)));
        assert_ne!(kernel(1), kernel(2));
    }

    #[test]
    fn short_cpu_run_has_no_errors_and_stops_by_itself() {
        let cfg = Config { mode: Mode::Cpu, duration: Some(Duration::from_millis(300)), threads: 2, mem_bytes: 0 };
        let mut s = Stress::start(cfg, None, None);
        wait(&mut s);
        let snap = s.snapshot();
        assert!(!snap.running);
        assert!(!snap.stopped_by_user);
        assert_eq!(snap.cpu_workers, 2);
        assert!(snap.cpu_rounds > 0);
        assert_eq!(snap.errors, 0);
    }

    #[test]
    fn short_memory_run_verifies_patterns() {
        let cfg = Config { mode: Mode::Memory, duration: Some(Duration::from_millis(300)), threads: 2, mem_bytes: 4 << 20 };
        let mut s = Stress::start(cfg, None, None);
        wait(&mut s);
        let snap = s.snapshot();
        assert_eq!(snap.mem_workers, 2);
        assert_eq!(snap.mem_allocated, 4 << 20);
        assert!(snap.mem_checked > 0);
        assert_eq!(snap.errors, 0);
    }

    #[test]
    fn stop_cancels_an_endless_run() {
        let cfg = Config { mode: Mode::Both, duration: None, threads: 2, mem_bytes: 1 << 20 };
        let mut s = Stress::start(cfg, None, None);
        std::thread::sleep(Duration::from_millis(100));
        s.stop();
        wait(&mut s);
        let snap = s.snapshot();
        assert!(!snap.running);
        assert!(snap.stopped_by_user);
    }
}
