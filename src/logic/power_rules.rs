// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (MainWindow.PowerRedesign.cs, MainWindow.PowerSimple.cs, PowerDiagnosticsService.cs)
// © Paul Chirilă — unofficial Rust port.
//
//! The plain rules behind the Power page: which Windows plan is active and where it sits between saving and speed,
//! the processor step a plan's limits amount to, the wording of timers and button actions, the time labels of the
//! event list, and reading `powercfg /requests`.

use chrono::{NaiveDate, NaiveDateTime};

pub const PLAN_SAVER: u128 = 0xa1841308_3541_4fab_bc81_f71556f20b4a;
pub const PLAN_BALANCED: u128 = 0x381b4222_f694_41f0_9685_ff5bb260df2e;
pub const PLAN_HIGH: u128 = 0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c;

/// Segments of the plan dial (Saver … Max).
pub const DIAL_SEGMENTS: u8 = 15;

/// Lit segments of the plan dial for the three Windows plans. Any other plan has no known place on that scale, so it
/// gets none rather than a guess.
pub fn plan_level(scheme: u128) -> Option<u8> {
    match scheme {
        PLAN_SAVER => Some(4),
        PLAN_BALANCED => Some(7),
        PLAN_HIGH => Some(10),
        _ => None,
    }
}

/// One line about what the plan does.
pub fn plan_about(scheme: u128) -> &'static str {
    match scheme {
        PLAN_SAVER => "Slower, but the longest battery life and the least heat",
        PLAN_BALANCED => "Fast when needed, saves energy when idle",
        PLAN_HIGH => "Always ready for speed; uses more energy",
        _ => "A plan made on this PC",
    }
}

/// The processor in three steps, as the original offers it; `Custom` when the limits match none of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuMode {
    Cool,
    Normal,
    Full,
    Custom,
}

impl CpuMode {
    pub fn title(self) -> &'static str {
        match self {
            CpuMode::Cool => "Cool & quiet",
            CpuMode::Normal => "Normal",
            CpuMode::Full => "Full speed",
            CpuMode::Custom => "Custom",
        }
    }

    pub fn sub(self) -> &'static str {
        match self {
            CpuMode::Cool => "no Turbo",
            CpuMode::Normal => "Turbo when needed",
            CpuMode::Full => "always fast",
            CpuMode::Custom => "own limits",
        }
    }

    pub fn explain(self) -> &'static str {
        match self {
            CpuMode::Cool => "Never goes above its base speed. Cooler and quieter, a bit slower in games and heavy work.",
            CpuMode::Normal => "Speeds up for heavy work and slows down when idle. The usual choice.",
            CpuMode::Full => "Always at full speed, even when idle. More heat and fan noise.",
            CpuMode::Custom => "The plan's own processor limits, shown below.",
        }
    }
}

/// The step that boost mode and the minimum / maximum processor state (percent) amount to; None while unknown.
pub fn cpu_mode(boost: Option<u32>, min: Option<u32>, max: Option<u32>) -> Option<CpuMode> {
    if boost == Some(0) {
        return Some(CpuMode::Cool);
    }
    match (min, max) {
        (Some(lo), _) if lo >= 100 => Some(CpuMode::Full),
        (Some(_), Some(100)) => Some(CpuMode::Normal),
        (Some(_), Some(_)) => Some(CpuMode::Custom),
        _ => None,
    }
}

/// The processor boost mode setting, by its index.
pub fn boost_text(v: u32) -> &'static str {
    match v {
        0 => "Disabled",
        1 => "Enabled",
        2 => "Aggressive",
        3 => "Efficient Enabled",
        4 => "Efficient Aggressive",
        5 => "Aggressive at Guaranteed",
        6 => "Efficient Aggressive at Guaranteed",
        _ => "Other",
    }
}

/// A power timer: "Never", "45 s", "20 min", "2 h", "2 h 30 min".
pub fn idle_text(secs: u32) -> String {
    match secs {
        0 => "Never".into(),
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// What the power button or the lid does, by the setting's index.
pub fn action_text(v: u32) -> &'static str {
    match v {
        0 => "Nothing",
        1 => "Sleep",
        2 => "Hibernate",
        3 => "Shut down",
        4 => "Screen off",
        _ => "Other",
    }
}

/// The icon that goes with `action_text`.
pub fn action_icon(v: u32) -> &'static str {
    match v {
        0 => "dismiss_circle",
        1 => "weather_moon",
        2 => "document",
        3 => "power",
        4 => "desktop",
        _ => "question_circle",
    }
}

/// The idle timers in one sentence; None when the screen timer is unknown.
pub fn idle_sentence(screen: Option<u32>, sleep: Option<u32>, can_sleep: bool) -> Option<String> {
    let screen = match screen? {
        0 => "The screen never turns off on its own".to_string(),
        s => format!("The screen turns off after {}", idle_text(s)),
    };
    Some(match (can_sleep, sleep) {
        (false, _) => format!("{screen}. This PC has no sleep state."),
        (true, Some(0)) => format!("{screen}; the PC never sleeps on its own."),
        (true, Some(s)) => format!("{screen} and the PC sleeps after {} without use.", idle_text(s)),
        (true, None) => format!("{screen}."),
    })
}

/// When an event happened, as the list shows it: "today 13:38", "yesterday 13:38", "03 Dec 15:42".
pub fn when_text(t: NaiveDateTime, today: NaiveDate) -> String {
    let d = t.date();
    if d == today {
        t.format("today %H:%M").to_string()
    } else if today.pred_opt() == Some(d) {
        t.format("yesterday %H:%M").to_string()
    } else {
        t.format("%d %b %H:%M").to_string()
    }
}

// ───────────────────────────── powercfg /requests ─────────────────────────────

/// One entry of `powercfg /requests`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The section it is listed under: DISPLAY, SYSTEM, AWAYMODE, EXECUTION, PERFBOOST, ACTIVELOCKSCREEN.
    pub category: String,
    /// PROCESS, SERVICE, DRIVER, CALLER…
    pub kind: String,
    pub name: String,
    /// The reason the requester gave; empty when it gave none.
    pub reason: String,
}

impl Request {
    /// Stops the PC from sleeping or the screen from turning off; the other sections only keep a task running while
    /// the PC is awake anyway.
    pub fn blocks_sleep(&self) -> bool {
        matches!(self.category.as_str(), "SYSTEM" | "DISPLAY")
    }

    pub fn what(&self) -> &str {
        match self.category.as_str() {
            "DISPLAY" => "Keeps the screen on",
            "SYSTEM" => "Blocks sleep",
            "AWAYMODE" => "Away mode",
            "EXECUTION" => "Keeps running",
            other => other,
        }
    }
}

/// Section headers ("SYSTEM:") are not translated, unlike the rest of the output.
fn is_header(line: &str) -> bool {
    line.strip_suffix(':').is_some_and(|w| w.len() >= 3 && w.bytes().all(|b| b.is_ascii_uppercase()))
}

/// "[DRIVER] name" → ("DRIVER", "name"); the bracketed markers are not translated either.
fn tagged(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let kind = &rest[..end];
    let name = rest[end + 1..].trim();
    (!kind.is_empty() && kind.bytes().all(|b| b.is_ascii_uppercase()) && !name.is_empty()).then_some((kind, name))
}

/// A program's file name instead of its whole device path: "\Device\HarddiskVolume3\…\app.exe (x)" → "app.exe (x)".
fn short_name(raw: &str) -> &str {
    let s = raw.trim();
    match s.to_ascii_lowercase().find(".exe") {
        Some(exe) => s[..exe].rfind('\\').map_or(s, |slash| &s[slash + 1..]),
        None => s,
    }
}

/// Drops a bracketed device path from a driver's name: "Audio (HDAUDIO\FUNC_01&…)" → "Audio".
fn without_device_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(open) = rest.find('(') {
        let after = &rest[open + 1..];
        match after.find([')', '(']) {
            Some(close) if after.as_bytes()[close] == b')' && after[..close].contains('\\') => {
                out.push_str(rest[..open].trim_end());
                rest = &after[close + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    let s = out.trim();
    if s.is_empty() { name.trim().to_string() } else { s.to_string() }
}

/// Parses `powercfg /requests`. Only the untranslated markers are relied on, so it reads any Windows language.
pub fn parse_requests(text: &str) -> Vec<Request> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut out = Vec::new();
    let mut category = "";
    for (i, line) in lines.iter().enumerate() {
        if is_header(line) {
            category = line.trim_end_matches(':');
            continue;
        }
        let Some((kind, raw)) = tagged(line) else { continue };
        let reason = lines.get(i + 1).filter(|n| !n.is_empty() && !n.starts_with('[') && !is_header(n)).map_or("", |n| n);
        out.push(Request { category: category.to_string(), kind: kind.to_string(), name: without_device_path(short_name(raw)), reason: reason.to_string() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_plans_have_a_place_on_the_dial() {
        assert_eq!(plan_level(PLAN_SAVER), Some(4));
        assert_eq!(plan_level(PLAN_BALANCED), Some(7));
        assert_eq!(plan_level(PLAN_HIGH), Some(10));
        assert_eq!(plan_level(0x1234), None);
        assert!(plan_level(PLAN_HIGH).unwrap() <= DIAL_SEGMENTS);
        assert_eq!(plan_about(0x1234), "A plan made on this PC");
    }

    #[test]
    fn processor_steps() {
        assert_eq!(cpu_mode(Some(0), Some(100), Some(100)), Some(CpuMode::Cool));
        assert_eq!(cpu_mode(Some(2), Some(100), Some(100)), Some(CpuMode::Full));
        assert_eq!(cpu_mode(Some(1), Some(5), Some(100)), Some(CpuMode::Normal));
        assert_eq!(cpu_mode(Some(1), Some(5), Some(80)), Some(CpuMode::Custom));
        assert_eq!(cpu_mode(None, None, Some(100)), None);
        assert_eq!(cpu_mode(None, Some(5), None), None);
    }

    #[test]
    fn timers_and_actions() {
        assert_eq!(idle_text(0), "Never");
        assert_eq!(idle_text(45), "45 s");
        assert_eq!(idle_text(1200), "20 min");
        assert_eq!(idle_text(7200), "2 h");
        assert_eq!(idle_text(9000), "2 h 30 min");
        assert_eq!(action_text(3), "Shut down");
        assert_eq!(action_text(9), "Other");
        assert!(crate::icons::has(action_icon(0)) && crate::icons::has(action_icon(4)) && crate::icons::has(action_icon(9)));
        assert_eq!(boost_text(2), "Aggressive");
    }

    #[test]
    fn idle_sentences() {
        assert_eq!(idle_sentence(Some(1200), Some(0), true).unwrap(), "The screen turns off after 20 min; the PC never sleeps on its own.");
        assert_eq!(idle_sentence(Some(600), Some(1800), true).unwrap(), "The screen turns off after 10 min and the PC sleeps after 30 min without use.");
        assert_eq!(idle_sentence(Some(0), Some(0), false).unwrap(), "The screen never turns off on its own. This PC has no sleep state.");
        assert_eq!(idle_sentence(Some(300), None, true).unwrap(), "The screen turns off after 5 min.");
        assert!(idle_sentence(None, Some(60), true).is_none());
    }

    #[test]
    fn event_times() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        let at = |d: NaiveDate| d.and_hms_opt(13, 38, 0).unwrap();
        assert_eq!(when_text(at(today), today), "today 13:38");
        assert_eq!(when_text(at(NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()), today), "yesterday 13:38");
        assert_eq!(when_text(at(NaiveDate::from_ymd_opt(2026, 2, 3).unwrap()), today), "03 Feb 13:38");
    }

    const REQUESTS: &str = "DISPLAY:\r\nNone.\r\n\r\nSYSTEM:\r\n[DRIVER] Example Audio Device (HDAUDIO\\FUNC_01&VEN_0000&DEV_0000\\1&2&0&0001)\r\nAn audio stream is currently in use.\r\n\r\nAWAYMODE:\r\nNone.\r\n\r\nEXECUTION:\r\n[PROCESS] \\Device\\HarddiskVolume3\\Program Files\\Example\\player.exe\r\nPlaying audio\r\n[SERVICE] \\Device\\HarddiskVolume3\\Windows\\System32\\svchost.exe (exampleservice)\r\n\r\nPERFBOOST:\r\nNone.\r\n\r\nACTIVELOCKSCREEN:\r\nNone.\r\n";

    #[test]
    fn reads_requests() {
        let r = parse_requests(REQUESTS);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0], Request { category: "SYSTEM".into(), kind: "DRIVER".into(), name: "Example Audio Device".into(), reason: "An audio stream is currently in use.".into() });
        assert!(r[0].blocks_sleep());
        assert_eq!(r[0].what(), "Blocks sleep");
        assert_eq!((r[1].category.as_str(), r[1].name.as_str(), r[1].reason.as_str()), ("EXECUTION", "player.exe", "Playing audio"));
        assert!(!r[1].blocks_sleep());
        assert_eq!((r[2].kind.as_str(), r[2].name.as_str(), r[2].reason.as_str()), ("SERVICE", "svchost.exe (exampleservice)", ""));
    }

    #[test]
    fn requests_in_another_language_or_empty() {
        let none = "DISPLAY:\nNiciuna.\n\nSYSTEM:\nNiciuna.\n\nEXECUTION:\nNiciuna.\n";
        assert!(parse_requests(none).is_empty());
        assert!(parse_requests("").is_empty());
        let odd = "DISPLAY:\n[CALLER] Remote (desktop)\n[lower] not a tag\n[] empty\n";
        let r = parse_requests(odd);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].name.as_str(), r[0].reason.as_str()), ("Remote (desktop)", ""));
        assert_eq!(r[0].what(), "Keeps the screen on");
    }
}
