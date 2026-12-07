// SPDX-License-Identifier: GPL-3.0-or-later
// Rules inspired by SMD Win (ThrottleDetector.cs) © Paul Chirilă — unofficial Rust port, simplified.
//
//! Throttling verdict for a stress test: the clock under sustained load is compared with the highest clock seen under
//! load (the calibrated maximum) and with the base clock, together with the temperature and the power source.
//! A slowdown counts only when it lasts (at least `SUSTAINED_SAMPLES` loaded samples).

/// One reading taken during the test (one per second).
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub mhz: Option<f32>,
    pub load: f32,
    pub temp: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Not enough data under load to judge
    NotEnoughData,
    /// The clock holds under load
    None,
    /// Temperature at the limit and the clock dropped
    Thermal,
    /// The clock dropped with a normal temperature — power limit (PL1/PL2, laptop power profile)
    PowerLimit,
    /// On battery: Windows / firmware limits the processor
    Battery,
    /// Clock stuck near 0.4 GHz under load — the EC / charger signals over-current (BD PROCHOT pattern)
    Severe,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub reason: Reason,
    pub throttled: bool,
    /// recent loaded clock / peak loaded clock
    pub ratio: f32,
    /// clock at the start of the load (median of the first loaded samples)
    pub start_mhz: Option<f32>,
    pub peak_mhz: Option<f32>,
    pub recent_mhz: Option<f32>,
    pub label: String,
    pub detail: String,
}

/// Load above which a sample counts as "under load".
pub const LOAD_MIN: f32 = 85.0;
/// How many loaded samples a slowdown must last.
pub const SUSTAINED_SAMPLES: usize = 8;
/// Below this share of the calibrated maximum the clock counts as throttled.
pub const RATIO_CEILING: f32 = 0.75;

fn median(mut v: Vec<f32>) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(v[v.len() / 2])
}

/// `temp_limit`: the temperature that counts as "hot" (°C).
pub fn assess(samples: &[Sample], base_mhz: Option<f32>, on_battery: bool, temp_limit: f32) -> Verdict {
    let loaded: Vec<&Sample> = samples.iter().filter(|s| s.load >= LOAD_MIN && s.mhz.is_some_and(|m| m > 0.0)).collect();
    let max_temp = samples.iter().filter_map(|s| s.temp).fold(f32::NAN, f32::max);
    if loaded.len() < SUSTAINED_SAMPLES {
        return Verdict {
            reason: Reason::NotEnoughData,
            throttled: false,
            ratio: 1.0,
            start_mhz: None,
            peak_mhz: None,
            recent_mhz: None,
            label: "Not enough data".into(),
            detail: format!("Throttling is judged after at least {SUSTAINED_SAMPLES} seconds at full load."),
        };
    }
    let clocks: Vec<f32> = loaded.iter().filter_map(|s| s.mhz).collect();
    let peak = clocks.iter().copied().fold(0.0f32, f32::max);
    let recent = median(clocks[clocks.len() - SUSTAINED_SAMPLES..].to_vec()).unwrap_or(peak);
    let start = median(clocks[..clocks.len().min(5)].to_vec()).unwrap_or(peak);
    let ratio = if peak > 0.0 { recent / peak } else { 1.0 };
    let recent_temps: Vec<f32> = loaded[loaded.len() - SUSTAINED_SAMPLES..].iter().filter_map(|s| s.temp).collect();
    let hot = recent_temps.iter().any(|t| *t >= temp_limit - 3.0) || (max_temp.is_finite() && max_temp >= temp_limit);
    let base = base_mhz.filter(|b| *b > 0.0);
    let pct = |r: f32| (r * 100.0).round() as i32;

    let severe = recent < 700.0 || base.is_some_and(|b| recent < b * 0.25);
    let mk = |reason, throttled, label: &str, detail: String| Verdict {
        reason,
        throttled,
        ratio,
        start_mhz: Some(start),
        peak_mhz: Some(peak),
        recent_mhz: Some(recent),
        label: label.into(),
        detail,
    };
    if severe {
        return mk(
            Reason::Severe,
            true,
            "Severe slowdown",
            format!(
                "Under full load the processor runs at only {recent:.0} MHz. This pattern (BD PROCHOT) usually means the charger, \
                 the battery or the board's power circuit limits the processor — try the original charger and check the battery."
            ),
        );
    }
    if ratio < RATIO_CEILING || base.is_some_and(|b| recent < b * 0.85) {
        if hot {
            return mk(
                Reason::Thermal,
                true,
                "Thermal throttling",
                format!(
                    "The processor reached its temperature limit and slowed down to {}% of its top speed. Clean the fans and heatsink, \
                     renew the thermal paste, keep the vents free.",
                    pct(ratio)
                ),
            );
        }
        if on_battery {
            return mk(
                Reason::Battery,
                true,
                "Limited on battery",
                format!("On battery the processor keeps {}% of its speed — Windows or the firmware limits it to save power. Test again on the charger.", pct(ratio)),
            );
        }
        return mk(
            Reason::PowerLimit,
            true,
            "Power limit",
            format!(
                "The clock dropped to {}% of its top speed while the temperature stayed normal — a power limit (laptop power profile, \
                 BIOS power limits or the Windows power plan).",
                pct(ratio)
            ),
        );
    }
    mk(Reason::None, false, "None", format!("No thermal slowdown — under load it keeps {}% of its speed.", pct(ratio).min(100)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(clocks: &[f32], temp: f32) -> Vec<Sample> {
        clocks.iter().map(|&m| Sample { mhz: Some(m), load: 100.0, temp: Some(temp) }).collect()
    }

    #[test]
    fn steady_clock_is_not_throttling() {
        let s = run(&[4200.0; 20], 75.0);
        let v = assess(&s, Some(3300.0), false, 95.0);
        assert_eq!(v.reason, Reason::None);
        assert!(!v.throttled);
    }

    #[test]
    fn too_few_loaded_samples() {
        let s = run(&[4200.0; 3], 75.0);
        assert_eq!(assess(&s, None, false, 95.0).reason, Reason::NotEnoughData);
        let idle: Vec<Sample> = (0..30).map(|_| Sample { mhz: Some(1400.0), load: 5.0, temp: Some(40.0) }).collect();
        assert_eq!(assess(&idle, None, false, 95.0).reason, Reason::NotEnoughData);
    }

    #[test]
    fn hot_and_slow_is_thermal() {
        let mut c = vec![4200.0; 10];
        c.extend([2600.0; 10]);
        let v = assess(&run(&c, 96.0), Some(3300.0), false, 95.0);
        assert_eq!(v.reason, Reason::Thermal);
        assert!(v.throttled);
    }

    #[test]
    fn cool_and_slow_is_power_limit() {
        let mut c = vec![4200.0; 10];
        c.extend([2500.0; 10]);
        assert_eq!(assess(&run(&c, 70.0), Some(3300.0), false, 95.0).reason, Reason::PowerLimit);
    }

    #[test]
    fn slow_on_battery() {
        let mut c = vec![4200.0; 10];
        c.extend([2500.0; 10]);
        assert_eq!(assess(&run(&c, 70.0), Some(3300.0), true, 95.0).reason, Reason::Battery);
    }

    #[test]
    fn stuck_near_400_mhz_is_severe() {
        let mut c = vec![3000.0; 5];
        c.extend([400.0; 12]);
        assert_eq!(assess(&run(&c, 60.0), Some(3000.0), false, 95.0).reason, Reason::Severe);
    }

    #[test]
    fn short_dip_does_not_count() {
        // a dip of 3 s in the middle, then back to full speed for the last 8 samples
        let mut c = vec![4200.0; 10];
        c.extend([2000.0; 3]);
        c.extend([4150.0; 8]);
        assert_eq!(assess(&run(&c, 80.0), Some(3300.0), false, 95.0).reason, Reason::None);
    }
}
