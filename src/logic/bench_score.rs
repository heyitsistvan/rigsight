// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (BenchmarkScore.cs) © Paul Chirilă — unofficial Rust port.
//
//! The 0–10 benchmark marks: `mark = 6 + log(value / reference) / log(step)`, clamped to 1–10.
//! The reference is a decent desktop of a few years ago (= 6). The references were calibrated for the original's .NET
//! workloads; the Rust kernels differ, so these marks are estimates.

#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub reference: f64,
    pub step: f64,
    pub lower_is_better: bool,
}

const fn s(reference: f64, step: f64) -> Scale {
    Scale { reference, step, lower_is_better: false }
}

pub const MIN: f64 = 1.0;
pub const MAX: f64 = 10.0;

/// one thread [× one i5-4570 core]
pub const CPU_SINGLE: Scale = s(1.6, 1.32);
/// all threads [× one i5-4570 core]
pub const CPU_MULTI: Scale = s(7.9, 1.5);
/// compression, all threads [MB/s] (scale of the original; that test is not ported)
#[allow(dead_code)]
pub const CPU_COMPRESS: Scale = s(150.0, 1.5);
/// read [GB/s]
pub const RAM_BANDWIDTH: Scale = s(20.0, 1.36);
/// random access [ns]
pub const RAM_LATENCY: Scale = Scale { reference: 95.0, step: 1.3, lower_is_better: true };
/// sequential read [MB/s]
pub const DISK_SEQ: Scale = s(650.0, 1.67);
/// sequential write [MB/s]
pub const DISK_WRITE: Scale = s(500.0, 1.67);
/// 4K random read QD1 [MB/s]
pub const DISK_4K: Scale = s(80.0, 2.0);
/// FP32 [GFLOPS] (scale of the original; the GPU test is not ported)
#[allow(dead_code)]
pub const GPU_COMPUTE: Scale = s(4000.0, 2.2);

/// The mark of one measured value (1–10); None when the value is missing or invalid.
pub fn mark(value: f64, sc: Scale) -> Option<f64> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let ratio = if sc.lower_is_better { sc.reference / value } else { value / sc.reference };
    let m = 6.0 + ratio.ln() / sc.step.ln();
    Some(round1(m.clamp(MIN, MAX)))
}

fn round1(v: f64) -> f64 {
    // away-from-zero rounding to one decimal, like .NET Math.Round(x, 1) on these values
    (v * 10.0).round() / 10.0
}

/// Mean of the marks that exist (one decimal); None when none exist.
pub fn mean(marks: &[Option<f64>]) -> Option<f64> {
    let ok: Vec<f64> = marks.iter().flatten().copied().collect();
    if ok.is_empty() { None } else { Some(round_half_even1(ok.iter().sum::<f64>() / ok.len() as f64)) }
}

/// .NET Math.Round default is banker's rounding.
fn round_half_even1(v: f64) -> f64 {
    let x = v * 10.0;
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && (r as i64) % 2 != 0 { (r - x.signum()) / 10.0 } else { r / 10.0 }
}

#[derive(Clone, Copy, Debug)]
pub struct Tier {
    pub index: usize,
    pub name: &'static str,
    pub good_for: &'static str,
    pub from: f64,
    pub to: f64,
}

pub const TIERS: [Tier; 6] = [
    Tier { index: 0, name: "Insufficient", good_for: "below today's needs", from: 0.0, to: 2.0 },
    Tier { index: 1, name: "Entry level", good_for: "web, e-mail, documents", from: 2.0, to: 4.0 },
    Tier { index: 2, name: "Standard", good_for: "office work, video calls", from: 4.0, to: 5.5 },
    Tier { index: 3, name: "Advanced", good_for: "multitasking, photo editing", from: 5.5, to: 7.0 },
    Tier { index: 4, name: "High performance", good_for: "video editing, CAD, games", from: 7.0, to: 8.5 },
    Tier { index: 5, name: "Workstation", good_for: "3D rendering, AI, top games", from: 8.5, to: 10.0 },
];

pub fn tier_of(m: f64) -> Tier {
    TIERS.iter().copied().find(|t| m < t.to).unwrap_or(TIERS[5])
}

/// Where the mark sits on the tier bar (0–1); each tier takes the same width.
pub fn tier_position(m: f64) -> f64 {
    let t = tier_of(m);
    let inside = ((m - t.from) / (t.to - t.from)).clamp(0.0, 1.0);
    (t.index as f64 + inside) / TIERS.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_is_six() {
        assert_eq!(mark(GPU_COMPUTE.reference, GPU_COMPUTE), Some(6.0));
    }

    #[test]
    fn one_step_faster_is_one_more() {
        assert_eq!(mark(4000.0 * 2.2, GPU_COMPUTE), Some(7.0));
    }

    #[test]
    fn lower_latency_is_better() {
        assert!(mark(60.0, RAM_LATENCY) > mark(120.0, RAM_LATENCY));
    }

    #[test]
    fn marks_are_clamped_and_invalid_is_none() {
        assert_eq!(mark(1e9, DISK_SEQ), Some(10.0));
        assert_eq!(mark(0.001, DISK_SEQ), Some(1.0));
        assert_eq!(mark(0.0, DISK_SEQ), None);
        assert_eq!(mark(f64::NAN, DISK_SEQ), None);
    }

    #[test]
    fn mean_skips_missing() {
        assert_eq!(mean(&[Some(6.8), Some(6.1), None, Some(3.3)]), Some(5.4));
    }

    #[test]
    fn tiers() {
        assert_eq!(tier_of(1.5).name, "Insufficient");
        assert_eq!(tier_of(5.4).name, "Standard");
        assert_eq!(tier_of(5.5).name, "Advanced");
        assert_eq!(tier_of(10.0).name, "Workstation");
    }
}
