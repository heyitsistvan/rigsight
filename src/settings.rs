// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! User settings, saved as JSON in the portable Data folder.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub fahrenheit: bool,
    /// Path to smartctl.exe; empty = search PATH and the usual install folders.
    pub smartctl_path: String,
    /// Workshop / company name printed on reports (optional).
    pub workshop_name: String,
    /// CPU temperature that counts as "hot" (°C).
    pub cpu_temp_warn: f32,
    pub cpu_temp_crit: f32,
    pub sidebar_compact: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            fahrenheit: false,
            smartctl_path: String::new(),
            workshop_name: String::new(),
            cpu_temp_warn: 85.0,
            cpu_temp_crit: 95.0,
            sidebar_compact: false,
        }
    }
}

static FAHRENHEIT: AtomicBool = AtomicBool::new(false);
static SMARTCTL: parking_lot::RwLock<String> = parking_lot::RwLock::new(String::new());

impl Settings {
    fn path() -> std::path::PathBuf {
        crate::util::data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let s: Settings = std::fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        s.publish();
        s
    }

    pub fn save(&self) {
        self.publish();
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), t);
        }
    }

    /// Makes the values that helpers need globally visible.
    pub fn publish(&self) {
        FAHRENHEIT.store(self.fahrenheit, Ordering::Relaxed);
        *SMARTCTL.write() = self.smartctl_path.clone();
    }
}

pub fn smartctl_override() -> String {
    SMARTCTL.read().clone()
}

/// A temperature in the chosen unit: "67 °C" / "153 °F"; "—" when missing.
pub fn fmt_temp(c: Option<f32>) -> String {
    match c {
        Some(c) if c.is_finite() => {
            if FAHRENHEIT.load(Ordering::Relaxed) {
                format!("{:.0} °F", c * 9.0 / 5.0 + 32.0)
            } else {
                format!("{c:.0} °C")
            }
        }
        _ => "—".into(),
    }
}

/// Just the number in the chosen unit (for gauges).
pub fn temp_value(c: f32) -> f32 {
    if FAHRENHEIT.load(Ordering::Relaxed) { c * 9.0 / 5.0 + 32.0 } else { c }
}

pub fn temp_unit() -> &'static str {
    if FAHRENHEIT.load(Ordering::Relaxed) { "°F" } else { "°C" }
}
