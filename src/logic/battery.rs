// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (BatteryCondition.cs) © Paul Chirilă — unofficial Rust port.
//
//! What the battery is doing now, in one word. The case it exists for: a battery at 0 % while plugged in and not
//! charging, whose counter still reports "health 100 %" — that health figure means nothing then.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Charging,
    Full,
    PluggedIdle,
    NotCharging,
    OnBattery,
    OnBatteryLow,
}

impl Verdict {
    pub fn text(self) -> &'static str {
        match self {
            Verdict::Charging => "Charging",
            Verdict::Full => "Full",
            Verdict::PluggedIdle => "Plugged in, not charging",
            Verdict::NotCharging => "Plugged in but NOT charging",
            Verdict::OnBattery => "On battery",
            Verdict::OnBatteryLow => "On battery — low",
        }
    }
}

/// severity: 0 = fine, 1 = attention, 2 = problem
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Assessment {
    pub verdict: Verdict,
    pub severity: u8,
    pub voltage_low: bool,
    pub health_trusted: bool,
}

pub const STUCK_BELOW_PERCENT: i32 = 5;
pub const FULL_FROM_PERCENT: i32 = 95;

/// Abnormally low voltage: below three quarters of nominal.
pub fn is_voltage_low(voltage_v: f64, design_voltage_v: f64) -> bool {
    design_voltage_v > 3.0 && design_voltage_v < 30.0 && voltage_v > 0.5 && voltage_v < design_voltage_v * 0.75
}

/// `confirmed`: the same state was seen in at least two readings in a row.
pub fn assess(percent: i32, on_ac: bool, charging: bool, full: bool, voltage_v: f64, design_voltage_v: f64, confirmed: bool) -> Assessment {
    let voltage_low = is_voltage_low(voltage_v, design_voltage_v);
    let a = |verdict, severity, health_trusted| Assessment { verdict, severity, voltage_low, health_trusted };
    if charging {
        return a(Verdict::Charging, 0, !voltage_low);
    }
    if !on_ac {
        if percent <= 10 {
            return a(Verdict::OnBatteryLow, if percent <= STUCK_BELOW_PERCENT { 2 } else { 1 }, true);
        }
        return a(Verdict::OnBattery, 0, true);
    }
    if percent <= STUCK_BELOW_PERCENT && !full {
        if confirmed || voltage_low {
            return a(Verdict::NotCharging, 2, false);
        }
        return a(Verdict::PluggedIdle, 0, true);
    }
    if full || percent >= FULL_FROM_PERCENT {
        return a(Verdict::Full, 0, !voltage_low);
    }
    a(Verdict::PluggedIdle, 0, !voltage_low)
}

/// Wear level text for a health percentage (full-charge vs. design capacity).
pub fn wear_status(health_pct: f64) -> (&'static str, u8) {
    if health_pct >= 80.0 {
        ("Good", 0)
    } else if health_pct >= 60.0 {
        ("Worn", 1)
    } else {
        ("Replace soon", 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_is_fine() {
        let r = assess(40, true, true, false, 11.4, 11.4, true);
        assert_eq!(r.verdict, Verdict::Charging);
        assert_eq!(r.severity, 0);
    }

    #[test]
    fn empty_plugged_not_charging_confirmed_is_problem() {
        let r = assess(0, true, false, false, 11.0, 11.4, true);
        assert_eq!(r.verdict, Verdict::NotCharging);
        assert_eq!(r.severity, 2);
        assert!(!r.health_trusted);
    }

    #[test]
    fn empty_plugged_unconfirmed_waits() {
        let r = assess(0, true, false, false, 11.0, 11.4, false);
        assert_eq!(r.verdict, Verdict::PluggedIdle);
    }

    #[test]
    fn low_voltage_stands_in_for_second_reading() {
        let r = assess(2, true, false, false, 7.0, 11.4, false);
        assert_eq!(r.verdict, Verdict::NotCharging);
        assert!(r.voltage_low);
    }

    #[test]
    fn on_battery_low() {
        assert_eq!(assess(8, false, false, false, 0.0, 0.0, true).severity, 1);
        assert_eq!(assess(4, false, false, false, 0.0, 0.0, true).severity, 2);
        assert_eq!(assess(50, false, false, false, 0.0, 0.0, true).verdict, Verdict::OnBattery);
    }

    #[test]
    fn full_and_charge_limit() {
        assert_eq!(assess(100, true, false, true, 12.0, 11.4, true).verdict, Verdict::Full);
        assert_eq!(assess(80, true, false, false, 12.0, 11.4, true).verdict, Verdict::PluggedIdle);
    }

    #[test]
    fn voltage_unknown_nominal_says_nothing() {
        assert!(!is_voltage_low(5.0, 0.0));
        assert!(!is_voltage_low(5.0, 50.0));
    }
}
