// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Memory test inside Windows: each thread takes a share of the chosen size and runs the patterns — walking ones,
//! checkerboard (and inverted), address-in-address (and inverted), random — writing the whole share, then reading it
//! back and counting words that differ. It can only test memory Windows gives to this program; Windows Memory
//! Diagnostic (at boot) tests more.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    WalkingOnes,
    Checkerboard,
    AddressInAddress,
    Random,
}

pub const PATTERNS: [Pattern; 4] = [Pattern::WalkingOnes, Pattern::Checkerboard, Pattern::AddressInAddress, Pattern::Random];

impl Pattern {
    pub fn name(self) -> &'static str {
        match self {
            Pattern::WalkingOnes => "Walking ones",
            Pattern::Checkerboard => "Checkerboard",
            Pattern::AddressInAddress => "Address in address",
            Pattern::Random => "Random",
        }
    }
    /// Sweeps (write + verify) per pass.
    fn sweeps(self) -> u32 {
        match self {
            Pattern::Checkerboard | Pattern::AddressInAddress => 2,
            _ => 1,
        }
    }
}

const STEPS_PER_PASS: u32 = 6;
const BLOCK: usize = 1 << 15;

#[derive(Clone, Debug)]
pub struct Config {
    pub bytes: usize,
    pub threads: usize,
    pub passes: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RamTestResult {
    pub bytes_tested: u64,
    pub passes_done: u32,
    pub errors: u64,
    /// errors per pattern, in `PATTERNS` order
    pub per_pattern: [u64; 4],
    pub first_errors: Vec<String>,
    pub cancelled: bool,
    pub error: Option<String>,
    pub secs: f64,
}

/// Expected value of word `i` (its address is `addr`) for a pattern, pass and sweep.
#[inline]
fn expected(p: Pattern, pass: u32, sweep: u32, i: u64, addr: u64) -> u64 {
    match p {
        Pattern::WalkingOnes => 1u64.rotate_left(((i + pass as u64) % 64) as u32),
        Pattern::Checkerboard => {
            let a = if i & 1 == 0 { 0xAAAA_AAAA_AAAA_AAAA } else { 0x5555_5555_5555_5555 };
            if sweep == 0 { a } else { !a }
        }
        Pattern::AddressInAddress => {
            if sweep == 0 { addr } else { !addr }
        }
        Pattern::Random => crate::collect::stress::pattern(0xA076_1D64_78BD_642F ^ (pass as u64).wrapping_mul(0xE703_7ED1_A0B4_28DB), i),
    }
}

/// Counts words of `buf` that differ from the expected value; returns (count, index of the first bad word).
fn verify(buf: &[u64], p: Pattern, pass: u32, sweep: u32, base: u64) -> (u64, Option<usize>) {
    let mut bad = 0u64;
    let mut first = None;
    let start = buf.as_ptr() as u64;
    for (j, v) in buf.iter().enumerate() {
        let i = base + j as u64;
        if *v != expected(p, pass, sweep, i, start + j as u64 * 8) {
            bad += 1;
            first.get_or_insert(j);
        }
    }
    (bad, first)
}

struct Shared<'a> {
    done: AtomicU64,
    errors: [AtomicU64; 4],
    /// (pass, pattern index) of thread 0, for the progress text
    stage: AtomicUsize,
    first: parking_lot::Mutex<Vec<String>>,
    cancel: &'a (dyn Fn() -> bool + Sync),
}

fn worker(words: usize, cfg: &Config, sh: &Shared, report_stage: bool) -> Result<u32, String> {
    let mut buf: Vec<u64> = Vec::new();
    buf.try_reserve_exact(words).map_err(|_| format!("Could not reserve {} MB.", (words * 8) >> 20))?;
    buf.resize(words, 0);
    let mut passes = 0;
    for pass in 0..cfg.passes {
        for (pi, &p) in PATTERNS.iter().enumerate() {
            if report_stage {
                sh.stage.store(pass as usize * 8 + pi, Ordering::Relaxed);
            }
            for sweep in 0..p.sweeps() {
                let start = buf.as_ptr() as u64;
                for (b, block) in buf.chunks_mut(BLOCK).enumerate() {
                    if (sh.cancel)() {
                        return Ok(passes);
                    }
                    let base = (b * BLOCK) as u64;
                    for (j, v) in block.iter_mut().enumerate() {
                        let i = base + j as u64;
                        *v = expected(p, pass, sweep, i, start + i * 8);
                    }
                    sh.done.fetch_add((block.len() * 8) as u64, Ordering::Relaxed);
                }
                black_box(buf.as_mut_ptr());
                for (b, block) in buf.chunks(BLOCK).enumerate() {
                    if (sh.cancel)() {
                        return Ok(passes);
                    }
                    let base = (b * BLOCK) as u64;
                    let (bad, first) = verify(block, p, pass, sweep, base);
                    if bad > 0 {
                        sh.errors[pi].fetch_add(bad, Ordering::Relaxed);
                        let mut f = sh.first.lock();
                        if f.len() < 10 {
                            if let Some(j) = first {
                                f.push(format!("{} (pass {}): {bad} wrong word(s) near offset {:#x}", p.name(), pass + 1, (b * BLOCK + j) * 8));
                            }
                        }
                    }
                    sh.done.fetch_add((block.len() * 8) as u64, Ordering::Relaxed);
                }
            }
        }
        passes += 1;
    }
    Ok(passes)
}

/// Runs the test. `progress(frac, text)` is called from this thread about 10 times a second.
pub fn run(cfg: &Config, cancel: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(f32, String) + Sync)) -> RamTestResult {
    let t0 = Instant::now();
    let threads = cfg.threads.max(1);
    let words_per = (cfg.bytes / 8 / threads).max(BLOCK);
    let total_work = (words_per * 8 * threads) as f64 * cfg.passes.max(1) as f64 * STEPS_PER_PASS as f64 * 2.0;
    let sh = Shared {
        done: AtomicU64::new(0),
        errors: Default::default(),
        stage: AtomicUsize::new(0),
        first: parking_lot::Mutex::new(Vec::new()),
        cancel,
    };
    let results: Vec<Result<u32, String>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|t| {
            let sh = &sh;
            s.spawn(move || worker(words_per, cfg, sh, t == 0))
        }).collect();
        while !hs.iter().all(|h| h.is_finished()) {
            let st = sh.stage.load(Ordering::Relaxed);
            let frac = (sh.done.load(Ordering::Relaxed) as f64 / total_work) as f32;
            progress(frac, format!("Pass {} of {} · {}", st / 8 + 1, cfg.passes.max(1), PATTERNS[(st % 8).min(3)].name()));
            std::thread::sleep(Duration::from_millis(100));
        }
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("A test thread failed.".into()))).collect()
    });
    let mut r = RamTestResult { secs: t0.elapsed().as_secs_f64(), cancelled: cancel(), ..Default::default() };
    for (i, e) in sh.errors.iter().enumerate() {
        r.per_pattern[i] = e.load(Ordering::Relaxed);
    }
    r.errors = r.per_pattern.iter().sum();
    r.first_errors = sh.first.into_inner();
    let mut ok_threads = 0u64;
    r.passes_done = u32::MAX;
    for res in &results {
        match res {
            Ok(p) => {
                ok_threads += 1;
                r.passes_done = r.passes_done.min(*p);
            }
            Err(e) => r.error = Some(e.clone()),
        }
    }
    if ok_threads == 0 {
        r.passes_done = 0;
    }
    r.bytes_tested = ok_threads * (words_per * 8) as u64;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_test_finds_no_errors() {
        let cfg = Config { bytes: 2 << 20, threads: 2, passes: 2 };
        let r = run(&cfg, &|| false, &|_, _| {});
        assert!(r.error.is_none());
        assert_eq!(r.errors, 0);
        assert_eq!(r.passes_done, 2);
        assert_eq!(r.bytes_tested, 2 << 20);
    }

    #[test]
    fn verify_catches_a_flipped_bit() {
        for &p in &PATTERNS {
            let mut buf = vec![0u64; 1000];
            let start = buf.as_ptr() as u64;
            for (j, v) in buf.iter_mut().enumerate() {
                *v = expected(p, 1, 0, j as u64, start + j as u64 * 8);
            }
            assert_eq!(verify(&buf, p, 1, 0, 0).0, 0, "{}", p.name());
            buf[123] ^= 1 << 7;
            assert_eq!(verify(&buf, p, 1, 0, 0), (1, Some(123)), "{}", p.name());
        }
    }

    #[test]
    fn cancel_returns_quickly() {
        let cfg = Config { bytes: 2 << 20, threads: 1, passes: 50 };
        let r = run(&cfg, &|| true, &|_, _| {});
        assert!(r.cancelled);
        assert_eq!(r.passes_done, 0);
    }
}
