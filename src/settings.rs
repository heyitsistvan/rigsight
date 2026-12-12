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
    /// Follows the system's app theme (Windows: Settings › Personalisation › Colours).
    System,
}

/// The accent colour, as the original's colour dots: the system's accent colour, then six fixed colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Accent {
    System,
    #[default]
    Blue,
    Purple,
    Teal,
    Green,
    Orange,
    Red,
}

impl Accent {
    pub const ALL: [Accent; 7] = [Accent::System, Accent::Blue, Accent::Purple, Accent::Teal, Accent::Green, Accent::Orange, Accent::Red];

    pub fn name(self) -> &'static str {
        match self {
            Accent::System => "System accent colour",
            Accent::Blue => "Blue",
            Accent::Purple => "Purple",
            Accent::Teal => "Teal",
            Accent::Green => "Green",
            Accent::Orange => "Orange",
            Accent::Red => "Red",
        }
    }

    /// The colour; the preset values are the original's (ThemeManager.AccentHex). The system colour falls back to
    /// Windows' default blue when it cannot be read.
    pub fn color(self) -> egui::Color32 {
        use egui::Color32 as C;
        match self {
            Accent::System => crate::util::system_accent().unwrap_or(C::from_rgb(0x00, 0x78, 0xd4)),
            Accent::Blue => C::from_rgb(0x1d, 0x6f, 0xe8),
            Accent::Purple => C::from_rgb(0x7c, 0x5c, 0xe6),
            Accent::Teal => C::from_rgb(0x0e, 0x95, 0xa3),
            Accent::Green => C::from_rgb(0x22, 0xa8, 0x5f),
            Accent::Orange => C::from_rgb(0xe0, 0x7c, 0x28),
            Accent::Red => C::from_rgb(0xdc, 0x26, 0x26),
        }
    }
}

/// The dashboard's layout: its cards on a 12-column grid. The cards are kept by name (`pages::dashboard` knows them),
/// so a name this version does not know is skipped instead of making the whole file unreadable.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashboardLayout {
    /// None = the default layout; an empty list = every card removed.
    pub cards: Option<Vec<DashCard>>,
}

/// A card's place and size in grid cells (columns across, rows down). A card without a size (0) is placed where it
/// fits, at its default size.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashCard {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub accent: Accent,
    pub fahrenheit: bool,
    /// Path to smartctl.exe; empty = search PATH and the usual install folders.
    pub smartctl_path: String,
    /// Workshop / company name printed on reports (optional).
    pub workshop_name: String,
    /// CPU temperature that counts as "hot" (°C).
    pub cpu_temp_warn: f32,
    pub cpu_temp_crit: f32,
    pub sidebar_compact: bool,
    pub dashboard: DashboardLayout,
    /// The size of text and controls relative to the system's display scaling: 1.0 = as the system scales them.
    pub zoom: f32,
}

/// The zoom range offered (Settings, Ctrl + and Ctrl −).
pub const ZOOM_MIN: f32 = 0.5;
pub const ZOOM_MAX: f32 = 2.0;

/// A zoom in the range offered; 1.0 for a value that is not a number.
pub fn clamp_zoom(z: f32) -> f32 {
    if z.is_finite() { z.clamp(ZOOM_MIN, ZOOM_MAX) } else { 1.0 }
}

/// One 10 % step up or down, rounded to a whole step as Ctrl + and Ctrl − do.
pub fn step_zoom(z: f32, up: bool) -> f32 {
    clamp_zoom(((z + if up { 0.1 } else { -0.1 }) * 10.0).round() / 10.0)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            accent: Accent::Blue,
            fahrenheit: false,
            smartctl_path: String::new(),
            workshop_name: String::new(),
            cpu_temp_warn: 85.0,
            cpu_temp_crit: 95.0,
            sidebar_compact: false,
            dashboard: DashboardLayout::default(),
            zoom: 1.0,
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
        let mut s: Settings = std::fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        s.zoom = clamp_zoom(s.zoom);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_is_kept_in_range_and_moves_in_whole_steps() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.zoom, 1.0);
        assert_eq!(clamp_zoom(f32::NAN), 1.0);
        assert_eq!(clamp_zoom(0.1), ZOOM_MIN);
        assert_eq!(clamp_zoom(9.0), ZOOM_MAX);
        assert_eq!(step_zoom(1.0, false), 0.9);
        assert_eq!(step_zoom(0.9, true), 1.0);
        // a value between steps (from settings.json) moves to a whole step
        assert_eq!(step_zoom(0.67, false), 0.6);
        assert_eq!(step_zoom(ZOOM_MIN, false), ZOOM_MIN);
        assert_eq!(step_zoom(ZOOM_MAX, true), ZOOM_MAX);
    }
}
