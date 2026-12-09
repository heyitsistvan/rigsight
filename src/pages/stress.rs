// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Temp & Stress, laid out like the original's page: the test bar (what to test, when to stop, start / stop, the chart
//! window), the processor and graphics cards (a temperature dial, three live charts and a strip of facts each) and, at
//! the right, every sensor in a table above the busiest processes. The processor / memory stress test ends with a
//! result card and a throttling verdict. The test runs on its own threads (see `collect::stress`), so it keeps going —
//! and stops on time — while another page is open.

use super::{Cx, Page as PageTrait};
use crate::collect::cpusensor::SensorDriver;
use crate::collect::stress::{Config, Mode, Snapshot, Stress};
use crate::inventory::Inventory;
use crate::logic::throttle::{self, Reason, Sample};
use crate::sampler::{GpuLive, Live, ProcLive, Sensor, SensorKind, sensor_key};
use crate::settings::{fmt_temp, temp_unit, temp_value};
use crate::theme::{self, mix, p};
use crate::util::fmt_mhz;
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::epaint::PathShape;
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::sync::Arc;
use std::time::Duration;

/// The chart windows of the range menu (seconds, label); the sampler keeps ten minutes of history.
const RANGES: [(usize, &str); 3] = [(60, "1 min"), (300, "5 min"), (600, "10 min")];
/// Seconds of history behind the live throttling verdict, whatever window the charts show.
const VERDICT_SECS: usize = 120;
const GAP: f32 = 12.0;
/// Width of the right column (sensors, processes), as in the original.
const SIDE_W: f32 = 440.0;
const PAD: f32 = 18.0;
/// The same rounding as `widgets::card`.
const RADIUS: u8 = 10;
const HEAD_H: f32 = 46.0;
const FOOT_H: f32 = 50.0;
/// Below this page width the cards stack in one column.
const WIDE_MIN: f32 = 1000.0;
/// The lowest height of the card area (the original's); smaller windows scroll the page.
const BODY_MIN_H: f32 = 640.0;
/// Room under the card area for the spacing egui and the page frame add, so a page that fits does not scroll.
const BOTTOM_ROOM: f32 = 20.0;
/// Card heights of the one-column layout.
const NARROW_CARD_H: f32 = 420.0;
const NARROW_SENSORS_MAX_H: f32 = 600.0;
const PROC_ROWS: usize = 8;
const PROC_ROW_H: f32 = 27.0;
const COL_HEAD_H: f32 = 28.0;
const BAND_H: f32 = 34.0;
const ROW_H: f32 = 30.0;
const ROW_SUB_H: f32 = 38.0;
const NOW_W: f32 = 80.0;
const MINMAX_W: f32 = 68.0;
const SENSOR_CHART_H: f32 = 90.0;
/// The selected sensor's title row, its chart and the space under it.
const SENSOR_CHART_BLOCK_H: f32 = 30.0 + SENSOR_CHART_H + 10.0;
/// What the graphics card shows when the GPU itself has no reading.
const NOT_REPORTED: &str = "Not reported by this GPU";
const GPU_ONLY_MONITORED: &str = "The graphics card is only monitored here — a GPU stress test is not part of Rigsight.";
const THROTTLE_HINT: &str = "Throttling is judged under full load — run the CPU test to see it.";
/// Shown in place of the "no reading" messages until the sampler's first round has arrived.
const WAITING: &str = "Reading the sensors…";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StopAfter {
    M3,
    M10,
    M30,
    M60,
    Never,
}

impl StopAfter {
    const ALL: [StopAfter; 5] = [StopAfter::M3, StopAfter::M10, StopAfter::M30, StopAfter::M60, StopAfter::Never];

    fn minutes(self) -> Option<u64> {
        match self {
            StopAfter::M3 => Some(3),
            StopAfter::M10 => Some(10),
            StopAfter::M30 => Some(30),
            StopAfter::M60 => Some(60),
            StopAfter::Never => None,
        }
    }

    fn duration(self) -> Option<Duration> {
        self.minutes().map(|m| Duration::from_secs(m * 60))
    }

    /// The original's segment labels ("3m" … "∞").
    fn label(self) -> &'static str {
        match self {
            StopAfter::M3 => "3m",
            StopAfter::M10 => "10m",
            StopAfter::M30 => "30m",
            StopAfter::M60 => "60m",
            StopAfter::Never => "∞",
        }
    }
}

pub struct Page {
    mode: Mode,
    stop_after: StopAfter,
    engine: Option<Stress>,
    summary_dismissed: bool,
    selected_sensor: Option<String>,
    /// Seconds the charts show (one of `RANGES`).
    window: usize,
}

impl Default for Page {
    fn default() -> Self {
        Page { mode: Mode::Cpu, stop_after: StopAfter::M10, engine: None, summary_dismissed: false, selected_sensor: None, window: 300 }
    }
}

// ───────────────────────────── helpers shared with the other hardware pages ─────────────────────────────

/// "m:ss" or "h:mm:ss".
pub(super) fn clock_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

// ───────────────────────────── pure logic ─────────────────────────────

/// Samples built from the sampler history (last `n` seconds) for the live throttling verdict.
fn history_samples(live: &Live, n: usize) -> Vec<Sample> {
    let h = &live.history;
    let (load, mhz, temp) = (h.cpu_load.last_n(n), h.cpu_mhz.last_n(n), h.cpu_temp.last_n(n));
    let k = load.len().min(mhz.len()).min(temp.len());
    (0..k)
        .map(|i| {
            let (a, b, c) = (load[load.len() - k + i], mhz[mhz.len() - k + i], temp[temp.len() - k + i]);
            Sample { load: a, mhz: b.is_finite().then_some(b), temp: c.is_finite().then_some(c) }
        })
        .collect()
}

/// What the chosen test does and when it stops, under the test bar.
fn plan_sentence(mode: Mode, stop: StopAfter) -> String {
    let what = match mode {
        Mode::Cpu => "Loads every logical processor with floating-point and integer math and checks each result against a reference.",
        Mode::Memory => "Fills half of the free memory with patterns and reads them back, on several threads.",
        Mode::Both => "Processor math on most threads and memory patterns on the rest, at the same time.",
    };
    let when = match stop.minutes() {
        Some(m) => format!("Stops by itself after {m} min."),
        None => "Runs until stopped.".to_string(),
    };
    format!("{what} {when} Errors mean the PC is unstable (overclock, voltage, heat or a faulty part).")
}

/// The red button while a test runs: "Stop · 4:12 / 10:00", or "Stop · 4:12" without a stop time.
fn stop_label(elapsed: Duration, total: Option<Duration>) -> String {
    match total {
        Some(t) => format!("■  Stop · {} / {}", clock_text(elapsed), clock_text(t)),
        None => format!("■  Stop · {}", clock_text(elapsed)),
    }
}

/// Under the processor dial while a test runs: how far it is to the stop time (None without one) and the time left.
fn run_progress(elapsed: Duration, total: Option<Duration>) -> (Option<f32>, String) {
    match total {
        Some(t) if !t.is_zero() => {
            let left = t.saturating_sub(elapsed);
            ((elapsed.as_secs_f32() / t.as_secs_f32()).clamp(0.0, 1.0).into(), format!("{} left", clock_text(left)))
        }
        _ => (None, format!("running · {}", clock_text(elapsed))),
    }
}

/// The result card's heading, in order of importance.
fn result_heading(errors: u64, throttled: bool, stopped_by_user: bool, elapsed: Duration) -> (Status, &'static str) {
    if errors > 0 {
        (Status::Crit, "Errors found — the PC is not stable")
    } else if throttled {
        (Status::Warn, "Passed, but the processor slowed down")
    } else if stopped_by_user && elapsed < Duration::from_secs(60) {
        (Status::Info, "Stopped early — no errors so far")
    } else {
        (Status::Ok, "Passed — no errors")
    }
}

/// The lowest and highest clock while the processor was busy (load ≥ 80 %), once there are at least three such
/// seconds: the clearest sign of a slowdown. `load` and `mhz` are aligned at their ends.
fn under_load_range(load: &[f32], mhz: &[f32]) -> Option<(f32, f32)> {
    let k = load.len().min(mhz.len());
    let busy: Vec<f32> = (0..k).map(|i| (load[load.len() - k + i], mhz[mhz.len() - k + i])).filter(|(l, m)| *l >= 80.0 && m.is_finite() && *m > 0.0).map(|(_, m)| m).collect();
    if busy.len() < 3 {
        return None;
    }
    Some((busy.iter().copied().fold(f32::INFINITY, f32::min), busy.iter().copied().fold(0.0, f32::max)))
}

/// Top of a clock chart: the peak rounded up to the next half GHz (as the original), at least 1 GHz.
fn clock_top(peak_mhz: f32) -> f32 {
    ((peak_mhz.max(0.0) / 500.0).ceil() * 500.0).max(1000.0)
}

/// "4 GHz", "4.5 GHz".
fn ghz_label(mhz: f32) -> String {
    let g = mhz / 1000.0;
    if (g - g.round()).abs() < 0.01 { format!("{g:.0} GHz") } else { format!("{g:.1} GHz") }
}

/// The chart window in a note ("highest 74 °C · 5 min").
fn window_label(secs: usize) -> &'static str {
    RANGES.iter().find(|r| r.0 == secs).map(|r| r.1).unwrap_or("5 min")
}

/// The hottest core and its label from (sensor name, value) pairs named like "CPU Core #3".
fn hottest_core<'a>(cores: impl Iterator<Item = (&'a str, f32)>) -> Option<(String, f32)> {
    cores
        .filter(|(_, v)| v.is_finite())
        .map(|(n, v)| (n.rsplit_once('#').map(|(_, k)| format!("#{}", k.trim())).unwrap_or_else(|| n.to_string()), v))
        .reduce(|a, b| if b.1 > a.1 { b } else { a })
}

/// A sensor value in the table and on its chart.
fn sensor_value(kind: SensorKind, v: f32) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    match kind {
        SensorKind::Temperature => fmt_temp(Some(v)),
        SensorKind::Load => format!("{v:.0}%"),
        SensorKind::Clock => fmt_mhz(v as f64),
        SensorKind::Power => format!("{v:.1} W"),
        SensorKind::Voltage => format!("{v:.3} V"),
        SensorKind::Fan => format!("{v:.0} RPM"),
        SensorKind::Data => format!("{v:.1} GB"),
        SensorKind::Other => format!("{v:.1}"),
    }
}

/// The driver version as the maker writes it. NVIDIA: the last five digits of Windows' version ("31.0.15.3623" →
/// "536.23"); others: Windows' version as it is. (The same rule as System Info.)
fn driver_text(gpu: &str, version: &str) -> String {
    let v = version.trim();
    if !gpu.to_ascii_lowercase().contains("nvidia") {
        return v.to_string();
    }
    let digits: String = v.chars().filter(|c| *c != '.').collect();
    if digits.len() < 5 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return v.to_string();
    }
    let last = &digits[digits.len() - 5..];
    format!("{}.{}", &last[..3], &last[3..])
}

/// A run of sensors of one group and one piece of hardware: one tinted band in the table.
#[derive(Debug, PartialEq)]
struct Band {
    group: String,
    hardware: String,
    rows: Vec<usize>,
}

/// The table's bands: groups in the order they first appear, and inside a group a new band whenever the hardware
/// changes. `rows` index into `sensors`.
fn bands(sensors: &[Sensor]) -> Vec<Band> {
    let mut groups: Vec<&str> = Vec::new();
    for s in sensors {
        if !groups.contains(&s.group.as_str()) {
            groups.push(&s.group);
        }
    }
    let mut out: Vec<Band> = Vec::new();
    for g in groups {
        let mut current: Option<Band> = None;
        for (i, s) in sensors.iter().enumerate().filter(|(_, s)| s.group == g) {
            match &mut current {
                Some(b) if b.hardware == s.hardware => b.rows.push(i),
                _ => {
                    out.extend(current.take());
                    current = Some(Band { group: g.to_string(), hardware: s.hardware.clone(), rows: vec![i] });
                }
            }
        }
        out.extend(current);
    }
    out
}

/// The card rectangles of the two-column layout.
#[derive(Debug)]
struct Grid {
    cpu: Rect,
    gpu: Rect,
    sensors: Rect,
    procs: Rect,
}

/// Left: processor and graphics share the height. Right: the sensors fill what the processes leave.
fn grid(area: Rect, procs_h: f32) -> Grid {
    let side = SIDE_W.min(area.width() * 0.4).floor();
    let left_w = area.width() - GAP - side;
    let card_h = ((area.height() - GAP) / 2.0).floor();
    let cpu = Rect::from_min_size(area.min, vec2(left_w, card_h));
    let gpu = Rect::from_min_max(pos2(area.left(), cpu.bottom() + GAP), pos2(area.left() + left_w, area.bottom()));
    let sx = area.right() - side;
    let procs_h = procs_h.min(area.height() * 0.45);
    let procs = Rect::from_min_max(pos2(sx, area.bottom() - procs_h), area.max);
    let sensors = Rect::from_min_max(pos2(sx, area.top()), pos2(area.right(), procs.top() - GAP));
    Grid { cpu, gpu, sensors, procs }
}

// ───────────────────────────── drawing helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w` (`Galley::elided` says whether it was).
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

fn text_width(ui: &Ui, s: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), font, Color32::WHITE).size().x
}

fn hover(ui: &Ui, rect: Rect, key: impl std::hash::Hash + std::fmt::Debug, tip: &str) {
    ui.interact(rect, ui.make_persistent_id(key), Sense::hover()).on_hover_text(tip);
}

/// A child Ui confined to `r`, for real widgets inside a painted card.
fn child_ui(ui: &mut Ui, r: Rect, salt: impl std::hash::Hash + std::fmt::Debug) -> Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(salt).max_rect(r).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(r.intersect(ui.clip_rect()));
    child
}

fn paint_box(ui: &Ui, rect: Rect) {
    let pal = p();
    ui.painter().rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
}

/// The soft tint of the table bands and the facts strip.
fn tint() -> Color32 {
    let pal = p();
    mix(pal.card, pal.text_dim, if pal.dark { 0.08 } else { 0.05 })
}

/// A card's title row: icon, title (cut with its full text on hover), and a status dot with its word at the right.
/// `extra` is dim text after the title; `right` is dim text at the right edge when there is no status.
fn paint_head(ui: &Ui, r: Rect, icon: &str, title: &str, extra: &str, right: Option<&str>, status: Option<(Status, &str)>, key: &str) {
    let pal = p();
    let painter = ui.painter();
    let cy = r.top() + HEAD_H / 2.0 + 1.0;
    crate::icons::paint(ui, Rect::from_center_size(pos2(r.left() + PAD + 10.0, cy), vec2(20.0, 20.0)), icon, pal.accent);
    let mut limit = r.right() - PAD;
    if let Some((st, word)) = status {
        let g = text(ui, word, theme::bold(13.5), st.color(), 160.0);
        painter.galley(pos2(limit - g.size().x, cy - g.size().y / 2.0), g.clone(), st.color());
        limit -= g.size().x + 8.0;
        painter.circle_filled(pos2(limit - 4.0, cy), 4.0, st.color());
        limit -= 8.0 + 14.0;
    }
    if let Some(s) = right {
        let g = text(ui, s, theme::regular(12.5), pal.text_dim, 220.0);
        painter.galley(pos2(limit - g.size().x, cy - g.size().y / 2.0), g.clone(), pal.text_dim);
        limit -= g.size().x + 14.0;
    }
    let tx = r.left() + PAD + 31.0;
    let tg = text(ui, title, theme::bold(16.0), pal.text, limit - tx);
    let title_rect = Rect::from_min_size(pos2(tx, cy - tg.size().y / 2.0), tg.size());
    if tg.elided {
        hover(ui, title_rect, (key, "title"), title);
    }
    painter.galley(title_rect.min, tg, pal.text);
    if !extra.is_empty() {
        let g = text(ui, extra, theme::regular(13.0), pal.text_dim, (limit - title_rect.right() - 8.0).max(8.0));
        painter.galley(pos2(title_rect.right() + 8.0, cy - g.size().y / 2.0), g, pal.text_dim);
    }
}

/// One fact of a card's bottom strip.
struct Foot {
    key: &'static str,
    value: String,
    color: Option<Color32>,
    tip: Option<String>,
}

impl Foot {
    fn new(key: &'static str, value: impl Into<String>) -> Foot {
        Foot { key, value: value.into(), color: None, tip: None }
    }

    fn color(mut self, c: Color32) -> Foot {
        self.color = Some(c);
        self
    }

    fn tip(mut self, t: impl Into<String>) -> Foot {
        self.tip = Some(t.into());
        self
    }
}

/// The strip of facts along a card's bottom edge, on a tinted band with thin dividers (the original's footer band).
fn paint_foot(ui: &Ui, band: Rect, cells: &[Foot], key: &str) {
    let pal = p();
    let painter = ui.painter();
    let inner = Rect::from_min_max(pos2(band.left() + 1.0, band.top()), pos2(band.right() - 1.0, band.bottom() - 1.0));
    let r = RADIUS - 1;
    painter.rect_filled(inner, CornerRadius { nw: 0, ne: 0, sw: r, se: r }, tint());
    painter.hline(band.x_range(), band.top(), Stroke::new(1.0, pal.border));
    if cells.is_empty() {
        return;
    }
    let cw = band.width() / cells.len() as f32;
    for (i, c) in cells.iter().enumerate() {
        let x = band.left() + i as f32 * cw;
        if i > 0 {
            painter.vline(x, (band.top() + 9.0)..=(band.bottom() - 9.0), Stroke::new(1.0, pal.border));
        }
        let tx = x + if i == 0 { PAD } else { 14.0 };
        let w = cw - (tx - x) - 8.0;
        painter.galley(pos2(tx, band.top() + 7.0), text(ui, c.key, theme::regular(12.5), pal.text_dim, w), pal.text_dim);
        let color = c.color.unwrap_or(pal.text);
        let vg = text(ui, &c.value, theme::bold(14.0), color, w);
        let elided = vg.elided;
        painter.galley(pos2(tx, band.top() + 25.0), vg, color);
        let tip = c.tip.clone().or_else(|| elided.then(|| c.value.clone()));
        if let Some(t) = tip {
            hover(ui, Rect::from_min_size(pos2(x, band.top()), vec2(cw, band.height())), (key, "foot", i), &t);
        }
    }
}

/// A tinted box with an icon and wrapped text, painted at the top of `area`; returns its height.
fn paint_note(ui: &Ui, area: Rect, st: Status, msg: &str) -> f32 {
    let pal = p();
    let c = st.color();
    let g = ui.painter().layout(msg.to_owned(), theme::regular(12.5), pal.text, (area.width() - 44.0).max(40.0));
    let h = g.size().y + 14.0;
    let r = Rect::from_min_size(area.min, vec2(area.width(), h));
    ui.painter().rect(r, CornerRadius::same(8), mix(pal.card, c, 0.10), Stroke::new(1.0, mix(pal.card, c, 0.35)), StrokeKind::Inside);
    let icon = if matches!(st, Status::Warn | Status::Crit) { "warning" } else { "info" };
    crate::icons::paint(ui, Rect::from_center_size(pos2(r.left() + 18.0, r.top() + 7.0 + 9.0), vec2(15.0, 15.0)), icon, c);
    ui.painter().galley(pos2(r.left() + 34.0, r.top() + 7.0), g, pal.text);
    h
}

/// Height `paint_note` will use for `msg` at `width`.
fn note_height(ui: &Ui, width: f32, msg: &str) -> f32 {
    ui.painter().layout(msg.to_owned(), theme::regular(12.5), p().text, (width - 44.0).max(40.0)).size().y + 14.0
}

/// "▼ 60°   ▲ 77°" centred under a dial, the triangles drawn as shapes.
fn paint_range(ui: &Ui, top_center: Pos2, lo: &str, hi: &str) -> Rect {
    let pal = p();
    let font = theme::bold(13.0);
    let (lw, hw) = (text_width(ui, lo, font.clone()), text_width(ui, hi, font.clone()));
    let tri = 8.0;
    let total = tri + 4.0 + lw + 16.0 + tri + 4.0 + hw;
    let mut x = top_center.x - total / 2.0;
    let cy = top_center.y + 9.0;
    let painter = ui.painter();
    painter.add(PathShape::convex_polygon(vec![pos2(x, cy - 3.5), pos2(x + tri, cy - 3.5), pos2(x + tri / 2.0, cy + 3.5)], pal.accent, Stroke::NONE));
    x += tri + 4.0;
    painter.text(pos2(x, cy), Align2::LEFT_CENTER, lo, font.clone(), pal.text);
    x += lw + 16.0;
    painter.add(PathShape::convex_polygon(vec![pos2(x, cy + 3.5), pos2(x + tri, cy + 3.5), pos2(x + tri / 2.0, cy - 3.5)], pal.warn, Stroke::NONE));
    x += tri + 4.0;
    painter.text(pos2(x, cy), Align2::LEFT_CENTER, hi, font, pal.text);
    Rect::from_min_size(pos2(top_center.x - total / 2.0, top_center.y), vec2(total, 18.0))
}

// ───────────────────────────── processor / graphics cards ─────────────────────────────

struct Dial {
    frac: Option<f32>,
    value: String,
    unit: &'static str,
    caption: String,
    warn_from: f32,
    /// Lowest / highest of the reading, from its row in the sensor table.
    range: Option<(String, String)>,
}

/// What sits at the bottom of the dial column.
enum BelowDial {
    /// A test runs: progress to the stop time (None without one) and the time left.
    Run(Option<f32>, String),
    /// A short dim line, with its explanation on hover.
    Line(&'static str, String),
}

struct ChartCell {
    label: &'static str,
    note: String,
    value: String,
    data: Vec<f32>,
    opts: ChartOpts,
    /// Shown instead of the chart while there is no reading at all.
    empty: Option<String>,
    /// The top of the scale, written at the chart's top left.
    scale: Option<String>,
}

/// A processor or graphics card: header, dial, three charts (temperature over the full width, load and clock under
/// it), an optional note and the facts strip.
struct Comp {
    key: &'static str,
    icon: &'static str,
    title: String,
    status: (Status, &'static str),
    dial: Dial,
    charts: [ChartCell; 3],
    below: Option<BelowDial>,
    note: Option<(Status, String)>,
    foot: Vec<Foot>,
    /// The sensor driver's state, when a button under the empty temperature chart would make it readable.
    action: Option<SensorDriver>,
}

fn has_data(d: &[f32]) -> bool {
    d.iter().any(|v| v.is_finite())
}

/// A chart's "no reading" message, or `WAITING` before the sampler's first round (when nothing is known yet).
fn missing(live: &Live, msg: impl Into<String>) -> Option<String> {
    Some(if live.tick == 0 { WAITING.to_string() } else { msg.into() })
}

fn comp_card(ui: &mut Ui, r: Rect, c: &Comp) {
    paint_box(ui, r);
    paint_head(ui, r, c.icon, &c.title, "", None, Some(c.status), c.key);
    let foot = Rect::from_min_max(pos2(r.left(), r.bottom() - FOOT_H), r.max);
    paint_foot(ui, foot, &c.foot, c.key);
    let (left, right) = (r.left() + PAD, r.right() - PAD);
    let note_h = c.note.as_ref().map(|(_, m)| note_height(ui, right - left, m) + 8.0).unwrap_or(0.0);
    let body = Rect::from_min_max(pos2(left, r.top() + HEAD_H), pos2(right, foot.top() - 10.0 - note_h));
    if let Some((st, msg)) = &c.note {
        paint_note(ui, Rect::from_min_max(pos2(left, body.bottom() + 4.0), pos2(right, foot.top())), *st, msg);
    }
    // the original's 0.8 : 2.4 split between the dial and the charts
    let dial_col = Rect::from_min_size(body.min, vec2((body.width() * 0.25).floor(), body.height()));
    paint_dial(ui, dial_col, &c.dial, c.below.as_ref(), c.key);
    let charts = Rect::from_min_max(pos2(dial_col.right() + 8.0, body.top()), body.max);
    let top_h = ((charts.height() - 6.0) * 1.2 / 2.2).floor();
    let half = ((charts.width() - 14.0) / 2.0).floor();
    let top = Rect::from_min_size(charts.min, vec2(charts.width(), top_h));
    let low_y = top.bottom() + 6.0;
    let empty_box = chart_cell(ui, top, &c.charts[0], (c.key, 0));
    if let (Some(b), Some(driver)) = (empty_box, &c.action) {
        let r = Rect::from_center_size(pos2(b.center().x, b.bottom() + 23.0), vec2(260.0, 30.0));
        child_ui(ui, r, (c.key, "action")).with_layout(Layout::top_down(Align::Center), |ui| crate::sensor_setup::button(ui, driver));
    }
    chart_cell(ui, Rect::from_min_max(pos2(charts.left(), low_y), pos2(charts.left() + half, charts.bottom())), &c.charts[1], (c.key, 1));
    chart_cell(ui, Rect::from_min_max(pos2(charts.right() - half, low_y), charts.max), &c.charts[2], (c.key, 2));
}

fn paint_dial(ui: &Ui, col: Rect, d: &Dial, below: Option<&BelowDial>, key: &str) {
    let pal = p();
    // the ring reaches 0.46 of its size above the centre; the range line ends 0.37 + 18 px below it
    let reserve = if below.is_some() { 34.0 } else { 0.0 };
    let avail = col.height() - reserve;
    let size = (col.width() - 16.0).min((avail - 18.0) / 0.83).clamp(60.0, 160.0);
    let block = size * 0.83 + 18.0;
    let cy = col.top() + ((avail - block) / 2.0).max(0.0) + size * 0.46;
    let ring = Rect::from_center_size(pos2(col.center().x, cy), vec2(size, size));
    widgets::paint_ring(ui, ring, d.frac, &d.value, d.unit, &d.caption, d.warn_from);
    if let Some((lo, hi)) = &d.range {
        let rr = paint_range(ui, pos2(col.center().x, cy + size * 0.37), lo, hi);
        hover(ui, rr, (key, "range"), "Lowest and highest reading so far, as in the sensor table.");
    }
    match below {
        Some(BelowDial::Run(frac, msg)) => {
            let w = (col.width() - 24.0).min(132.0);
            let y = col.bottom() - 26.0;
            if let Some(f) = frac {
                let track = Rect::from_min_size(pos2(col.center().x - w / 2.0, y), vec2(w, 4.0));
                ui.painter().rect_filled(track, CornerRadius::same(2), pal.gauge_track);
                ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(w * f, 4.0)), CornerRadius::same(2), pal.accent);
            }
            ui.painter().text(pos2(col.center().x, y + 10.0), Align2::CENTER_TOP, msg, theme::regular(11.5), pal.text_dim);
        }
        Some(BelowDial::Line(msg, tip)) => {
            let g = text(ui, msg, theme::regular(11.5), pal.text_faint, col.width() - 8.0);
            let r = Rect::from_min_size(pos2(col.center().x - g.size().x / 2.0, col.bottom() - 18.0), g.size());
            ui.painter().galley(r.min, g, pal.text_faint);
            hover(ui, r, (key, "below"), tip.as_str());
        }
        None => {}
    }
}

/// A chart with its header: the label and a short note at the left, the current value at the right. Returns the
/// message box when the chart is empty.
fn chart_cell(ui: &mut Ui, r: Rect, c: &ChartCell, key: (&str, usize)) -> Option<Rect> {
    let pal = p();
    let head_bottom = r.top() + 24.0;
    let vg = text(ui, &c.value, theme::bold(18.0), pal.text, r.width() * 0.5);
    let value_left = r.right() - vg.size().x;
    ui.painter().galley(pos2(value_left, head_bottom - vg.size().y + 2.0), vg, pal.text);
    let lg = text(ui, c.label, theme::regular(12.5), pal.text_dim, r.width() * 0.4);
    let label_right = r.left() + 2.0 + lg.size().x;
    ui.painter().galley(pos2(r.left() + 2.0, head_bottom - lg.size().y), lg, pal.text_dim);
    if !c.note.is_empty() {
        let ng = text(ui, &c.note, theme::regular(11.5), pal.text_faint, value_left - label_right - 18.0);
        let nr = Rect::from_min_size(pos2(label_right + 8.0, head_bottom - ng.size().y - 1.0), ng.size());
        if ng.elided {
            hover(ui, nr, (key.0, "note", key.1), &c.note);
        }
        ui.painter().galley(nr.min, ng, pal.text_faint);
    }
    let area = Rect::from_min_max(pos2(r.left(), r.top() + 30.0), r.max);
    match c.empty.as_deref().filter(|_| !has_data(&c.data)) {
        Some(msg) => return Some(paint_empty_chart(ui, area, msg)),
        None => {
            let mut cu = child_ui(ui, area, (key.0, "chart", key.1));
            widgets::chart(&mut cu, area.size(), &[Series { data: &c.data, color: pal.chart_line, fill: true }], &c.opts);
            if let Some(s) = &c.scale {
                // the same tag `widgets::chart` writes its own scale with
                let g = ui.painter().layout_no_wrap(s.clone(), theme::regular(10.0), pal.text_faint);
                let at = pos2(area.left() + 2.0, area.top() + 6.0);
                ui.painter().rect_filled(Rect::from_min_size(at, g.size()).expand2(vec2(2.0, 0.0)), 2.0, pal.card.gamma_multiply(0.85));
                ui.painter().galley(at, g, pal.text_faint);
            }
        }
    }
    None
}

/// The chart's grid with a centred message: the honest state of a reading this PC does not give. Returns the
/// message's box.
fn paint_empty_chart(ui: &Ui, area: Rect, msg: &str) -> Rect {
    let pal = p();
    let plot = area.shrink2(vec2(0.0, 6.0));
    for k in 0..=3 {
        ui.painter().hline(plot.x_range(), plot.top() + plot.height() * k as f32 / 3.0, Stroke::new(1.0, pal.chart_grid));
    }
    let g = ui.painter().layout(msg.to_owned(), theme::regular(12.5), pal.text_dim, (area.width() - 40.0).clamp(60.0, 420.0));
    let r = Rect::from_center_size(plot.center(), g.size() + vec2(24.0, 14.0));
    ui.painter().rect(r, CornerRadius::same(6), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    ui.painter().galley(r.min + vec2(12.0, 7.0), g, pal.text_dim);
    r
}

/// The processor temperature's row in the sensor table: the one the sampler reads `cpu_temp` from.
fn cpu_temp_sensor(live: &Live) -> Option<&Sensor> {
    if live.cpu_temp_source.contains("ACPI") {
        return live.sensors.iter().find(|s| s.group == "System" && s.kind == SensorKind::Temperature);
    }
    let temps = || live.sensors.iter().filter(|s| s.group == "CPU" && s.kind == SensorKind::Temperature);
    temps()
        .find(|s| {
            let n = s.name.to_ascii_lowercase();
            n.contains("package") || n.contains("tctl") || n.contains("tdie")
        })
        .or_else(|| temps().filter(|s| s.value.is_finite()).reduce(|a, b| if b.value > a.value { b } else { a }))
}

/// Under the dial value: what the processor temperature is.
fn cpu_temp_caption(s: Option<&Sensor>) -> &'static str {
    let n = s.map(|s| s.name.to_ascii_lowercase()).unwrap_or_default();
    if n.contains("thermal zone") {
        "thermal zone"
    } else if n.contains("package") {
        "package"
    } else if n.contains("tctl") {
        "Tctl"
    } else if n.contains("tdie") {
        "Tdie"
    } else {
        "temperature"
    }
}

/// The graphics card's row of `kind` in the sensor table (the first, as the sampler picks it).
fn gpu_sensor<'a>(live: &'a Live, g: &GpuLive, kind: SensorKind) -> Option<&'a Sensor> {
    live.sensors.iter().find(|s| s.group == "GPU" && s.kind == kind && (s.hardware.is_empty() || g.name.contains(&s.hardware) || s.hardware.contains(&g.name)))
}

fn deg(v: f32) -> String {
    format!("{:.0}°", temp_value(v))
}

fn range_of(s: Option<&Sensor>, f: fn(f32) -> String) -> Option<(String, String)> {
    s.filter(|s| s.min.is_finite() && s.max.is_finite()).map(|s| (f(s.min), f(s.max)))
}

fn pct(v: f32) -> String {
    format!("{v:.0}%")
}

impl Page {
    fn cpu_comp(&self, cx: &Cx, live: &Live, snap: Option<&Snapshot>) -> Comp {
        let name = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_else(|| "Processor".into());
        let (crit, warn) = (cx.settings.cpu_temp_crit, cx.settings.cpu_temp_warn);
        let running = snap.is_some_and(|s| s.running);
        let status = match live.cpu_temp {
            Some(t) if t >= crit => (Status::Crit, "Hot"),
            Some(t) if t >= warn => (Status::Warn, "Warm"),
            _ if running => (Status::Info, "Under test"),
            _ => (Status::Ok, "OK"),
        };
        let samples = match snap {
            Some(s) if s.running => s.samples.clone(),
            _ => history_samples(live, VERDICT_SECS),
        };
        let on_battery = live.battery.present && live.battery.on_ac == Some(false);
        let verdict = throttle::assess(&samples, live.cpu_base_mhz.map(|v| v as f32), on_battery, crit);
        let (h, win, wl) = (&live.history, self.window, window_label(self.window));
        let temp_row = cpu_temp_sensor(live);
        let dial = match live.cpu_temp {
            Some(t) => Dial {
                frac: Some((t / crit.max(1.0)).clamp(0.0, 1.0)),
                value: format!("{:.0}", temp_value(t)),
                unit: temp_unit(),
                caption: cpu_temp_caption(temp_row).into(),
                warn_from: warn / crit.max(1.0),
                range: range_of(temp_row, deg),
            },
            None => Dial {
                frac: Some(live.cpu_util / 100.0),
                value: format!("{:.0}", live.cpu_util),
                unit: "%",
                caption: "load".into(),
                warn_from: 0.85,
                range: range_of(live.sensors.iter().find(|s| s.group == "CPU" && s.kind == SensorKind::Load && (s.name == "Load" || s.name == "CPU Total")), pct),
            },
        };
        let below = match (snap.filter(|s| s.running), live.cpu_temp) {
            (Some(s), _) => {
                let (frac, msg) = run_progress(s.elapsed, self.engine.as_ref().and_then(|e| e.config.duration));
                Some(BelowDial::Run(frac, msg))
            }
            (None, None) if live.tick > 0 => Some(BelowDial::Line("no temperature sensor", live.cpu_temp_hint())),
            (None, _) => None,
        };

        let temp = ChartCell {
            label: "Temperature",
            note: h.cpu_temp.max_last(win).map(|m| format!("highest {} · {wl}", fmt_temp(Some(m)))).unwrap_or_default(),
            value: fmt_temp(live.cpu_temp),
            data: h.cpu_temp.last_n(win).into_iter().map(temp_value).collect(),
            opts: ChartOpts {
                capacity: win,
                min: Some(temp_value(20.0)),
                max: Some(temp_value(crit + 10.0)),
                limit: Some((temp_value(crit), format!("{} limit", fmt_temp(Some(crit))))),
                y_labels: false,
                fmt: |v| format!("{v:.0}°"),
                ..Default::default()
            },
            empty: missing(live, crate::sensor_setup::short_hint(&live.cpu_sensor.driver).map(str::to_string).unwrap_or_else(|| live.cpu_temp_hint())),
            scale: None,
        };
        let load = ChartCell {
            label: "Load",
            note: h.cpu_util.max_last(win).map(|m| format!("highest {m:.0}% · {wl}")).unwrap_or_default(),
            value: pct(live.cpu_util),
            data: h.cpu_util.last_n(win),
            opts: ChartOpts { capacity: win, min: Some(0.0), max: Some(100.0), y_labels: false, fmt: |v| format!("{v:.0}%"), ..Default::default() },
            empty: None,
            scale: None,
        };
        let mhz = h.cpu_mhz.last_n(win);
        let peak = h.cpu_mhz.max_last(win);
        let top = clock_top(peak.unwrap_or(0.0).max(live.cpu_base_mhz.unwrap_or(0.0) as f32));
        let clock = ChartCell {
            label: "Clock",
            note: match under_load_range(&h.cpu_load.last_n(win), &mhz) {
                Some((a, b)) => format!("under load {:.2}–{:.2} GHz", a / 1000.0, b / 1000.0),
                None => peak.map(|m| format!("highest {} · {wl}", fmt_mhz(m as f64))).unwrap_or_default(),
            },
            value: live.cpu_mhz.map(fmt_mhz).unwrap_or_else(|| "—".into()),
            data: mhz,
            opts: ChartOpts {
                capacity: win,
                min: Some(0.0),
                max: Some(top),
                limit: live.cpu_base_mhz.map(|b| (b as f32, format!("base {}", fmt_mhz(b)))),
                y_labels: false,
                fmt: |v| format!("{:.2} GHz", v / 1000.0),
                ..Default::default()
            },
            empty: missing(live, "Windows gives no processor clock."),
            scale: Some(ghz_label(top)),
        };

        let core_temps = live.sensors.iter().filter(|s| s.group == "CPU" && s.kind == SensorKind::Temperature && s.name.starts_with("CPU Core #")).map(|s| (s.name.as_str(), s.value));
        let threads = cx.inv.map(|i| i.cpu.threads as usize).filter(|t| *t > 0).unwrap_or(live.cpu_per_core.len());
        let mut foot = vec![
            // without a power sensor the base clock fills the cell, so the strip is not a row of dashes
            match (live.cpu_power_w, live.cpu_base_mhz) {
                (Some(w), _) => Foot::new("Power", format!("{w:.1} W")),
                (None, Some(b)) => Foot::new("Base clock", fmt_mhz(b)).tip("No power sensor is readable; this is the clock Windows reports as the base speed."),
                (None, None) => Foot::new("Power", "—"),
            },
            match live.cpu_vcore {
                Some(v) => Foot::new("VCore", format!("{v:.3} V")),
                None => {
                    let src = live.sources.iter().find(|s| s.contains("HardwareMonitor")).cloned().unwrap_or_else(|| if live.cpu_temp_source.is_empty() { "Windows counters".into() } else { live.cpu_temp_source.clone() });
                    Foot::new("Sensor source", src).tip("Where the processor readings come from. The sensor driver (Settings → Sensors) gives temperatures; voltages and power need LibreHardwareMonitor running.")
                }
            },
            match hottest_core(core_temps) {
                Some((core, t)) => Foot::new("Hottest core", format!("{} · {core}", fmt_temp(Some(t)))),
                None => {
                    let cores = cx.inv.map(|i| i.cpu.cores).filter(|c| *c > 0);
                    Foot::new("Cores", match (cores, threads) {
                        (_, 0) => "—".to_string(),
                        (Some(c), t) => format!("{c} cores · {t} threads"),
                        (None, t) => format!("{t} threads"),
                    })
                }
            },
        ];
        foot.push(if verdict.reason == Reason::NotEnoughData {
            Foot::new("Throttling", "needs full load").color(p().text_dim).tip(THROTTLE_HINT)
        } else {
            let f = Foot::new("Throttling", verdict.label.clone()).tip(verdict.detail.clone());
            if verdict.throttled { f.color(p().warn) } else { f }
        });
        Comp {
            key: "st-cpu",
            icon: "developer_board",
            title: name,
            status,
            dial,
            charts: [temp, load, clock],
            below,
            note: verdict.throttled.then(|| (Status::Warn, verdict.detail.clone())),
            foot,
            // before the first sample the driver state is only the default: no button yet
            action: crate::sensor_setup::short_hint(&live.cpu_sensor.driver).filter(|_| live.tick > 0).map(|_| live.cpu_sensor.driver.clone()),
        }
    }

    fn gpu_comp(&self, inv: Option<&Inventory>, live: &Live, g: &GpuLive) -> Comp {
        let (h, win, wl) = (&live.history, self.window, window_label(self.window));
        let status = match g.temp {
            Some(t) if t >= 90.0 => (Status::Crit, "Hot"),
            Some(t) if t >= 80.0 => (Status::Warn, "Warm"),
            Some(_) => (Status::Ok, "OK"),
            None => (Status::Idle, "monitor only"),
        };
        let temp_row = gpu_sensor(live, g, SensorKind::Temperature);
        let dial = match (g.temp, g.load) {
            (Some(t), _) => Dial {
                frac: Some((t / 100.0).clamp(0.0, 1.0)),
                value: format!("{:.0}", temp_value(t)),
                unit: temp_unit(),
                // nvidia-smi's temperature and LibreHardwareMonitor's "GPU Core" are the core temperature
                caption: if temp_row.is_some_and(|s| s.source == "nvidia-smi" || s.name.to_ascii_lowercase().contains("core")) { "core".into() } else { "temperature".into() },
                warn_from: 0.85,
                range: range_of(temp_row, deg),
            },
            (None, l) => Dial {
                frac: l.map(|v| v / 100.0),
                value: l.map(|v| format!("{v:.0}")).unwrap_or_else(|| "—".into()),
                unit: "%",
                caption: "load".into(),
                warn_from: 0.9,
                range: range_of(gpu_sensor(live, g, SensorKind::Load), pct),
            },
        };
        let temp = ChartCell {
            label: "Temperature",
            note: h.gpu_temp.max_last(win).map(|m| format!("highest {} · {wl}", fmt_temp(Some(m)))).unwrap_or_default(),
            value: fmt_temp(g.temp),
            data: h.gpu_temp.last_n(win).into_iter().map(temp_value).collect(),
            opts: ChartOpts {
                capacity: win,
                min: Some(temp_value(20.0)),
                max: Some(temp_value(105.0)),
                limit: Some((temp_value(90.0), format!("{} limit", fmt_temp(Some(90.0))))),
                y_labels: false,
                fmt: |v| format!("{v:.0}°"),
                ..Default::default()
            },
            empty: missing(live, "No temperature reading for this graphics card."),
            scale: None,
        };
        let load = ChartCell {
            label: "Load",
            note: if g.load.is_some() { h.gpu_load.max_last(win).map(|m| format!("highest {m:.0}% · {wl}")).unwrap_or_default() } else { NOT_REPORTED.into() },
            value: g.load.map(pct).unwrap_or_else(|| "—".into()),
            data: h.gpu_load.last_n(win),
            opts: ChartOpts { capacity: win, min: Some(0.0), max: Some(100.0), y_labels: false, fmt: |v| format!("{v:.0}%"), ..Default::default() },
            empty: missing(live, NOT_REPORTED),
            scale: None,
        };
        let peak = h.gpu_clock.max_last(win);
        let top = clock_top(peak.unwrap_or(0.0));
        let clock = ChartCell {
            label: "Clock",
            note: match (g.clock_mhz, peak) {
                (Some(_), Some(m)) => format!("highest {} · {wl}", fmt_mhz(m as f64)),
                (None, _) => NOT_REPORTED.into(),
                _ => String::new(),
            },
            value: g.clock_mhz.map(|m| fmt_mhz(m as f64)).unwrap_or_else(|| "—".into()),
            data: h.gpu_clock.last_n(win),
            opts: ChartOpts { capacity: win, min: Some(0.0), max: Some(top), y_labels: false, fmt: |v| format!("{:.2} GHz", v / 1000.0), ..Default::default() },
            empty: missing(live, NOT_REPORTED),
            scale: Some(ghz_label(top)),
        };
        let vram = match (g.vram_used, g.vram_total) {
            (Some(u), Some(t)) => format!("{} / {}", crate::util::fmt_bytes(u), crate::util::fmt_bytes(t)),
            (Some(u), None) => crate::util::fmt_bytes(u),
            (None, Some(t)) => crate::util::fmt_bytes(t),
            _ => "—".into(),
        };
        let driver = inv
            .and_then(|i| i.gpus.iter().find(|x| x.name.eq_ignore_ascii_case(&g.name) || x.name.contains(&g.name) || g.name.contains(&x.name)))
            .filter(|x| !x.driver_version.trim().is_empty())
            .map(|x| driver_text(&x.name, &x.driver_version));
        let foot = vec![
            Foot::new(if g.vram_used.is_some() { "VRAM used" } else { "Memory" }, vram),
            Foot::new("Memory clock", g.mem_clock_mhz.map(|m| format!("{m:.0} MHz")).unwrap_or_else(|| "—".into())),
            // as in the original: the driver takes the power cell when the card reports no power
            match (g.power_w, driver) {
                (Some(w), _) => Foot::new("Power", format!("{w:.0} W")),
                (None, Some(d)) => Foot::new("Driver", d),
                (None, None) => Foot::new("Power", "—"),
            },
            match (g.fan_pct, h.gpu_load.max_last(win)) {
                (Some(f), _) => Foot::new("Fan", format!("{f:.0} %")),
                (None, Some(m)) if g.load.is_some() => Foot::new("Max load", format!("{m:.0}%")).tip(format!("Highest graphics load of the last {wl}; the card reports no fan speed.")),
                _ => Foot::new("Fan", "—"),
            },
        ];
        Comp {
            key: "st-gpu",
            icon: "gpu",
            title: if g.name.is_empty() { "Graphics".into() } else { g.name.clone() },
            status,
            dial,
            charts: [temp, load, clock],
            below: Some(BelowDial::Line("monitored only", GPU_ONLY_MONITORED.into())),
            note: None,
            foot,
            action: None,
        }
    }
}

/// The graphics card when the sampler sees none.
fn no_gpu_card(ui: &Ui, r: Rect, live: &Live) {
    let pal = p();
    paint_box(ui, r);
    paint_head(ui, r, "gpu", "Graphics", "", None, Some((Status::Idle, "monitor only")), "st-gpu");
    let c = r.center();
    let msg = if live.tick == 0 { WAITING } else { "No graphics data from the sampler." };
    ui.painter().text(pos2(c.x, c.y - 10.0), Align2::CENTER_CENTER, msg, theme::regular(13.5), pal.text_dim);
    ui.painter().text(pos2(c.x, c.y + 12.0), Align2::CENTER_CENTER, GPU_ONLY_MONITORED, theme::regular(12.0), pal.text_faint);
}

// ───────────────────────────── sensors and processes ─────────────────────────────

/// A second line under a sensor's name where it adds a fact the table has no column for.
fn sensor_sub(s: &Sensor, live: &Live) -> Option<String> {
    (s.group == "System" && s.name == "RAM used" && live.mem_total > 0).then(|| format!("{} / {}", crate::util::fmt_bytes(live.mem_used), crate::util::fmt_bytes(live.mem_total)))
}

/// Colour of a temperature that needs attention (the cards' thresholds); None = the normal colour.
fn temp_color(s: &Sensor, v: f32, warn: f32, crit: f32) -> Option<Color32> {
    if s.kind != SensorKind::Temperature || !v.is_finite() {
        return None;
    }
    let (w, c) = match s.group.as_str() {
        "CPU" => (warn, crit),
        "GPU" => (80.0, 90.0),
        _ => return None,
    };
    if v >= c {
        Some(p().crit)
    } else if v >= w {
        Some(p().warn)
    } else {
        None
    }
}

/// Height of the sensor table's rows and bands (without its header).
fn rows_height(live: &Live) -> f32 {
    let b = bands(&live.sensors);
    b.len() as f32 * BAND_H + b.iter().flat_map(|b| b.rows.iter()).map(|&i| if sensor_sub(&live.sensors[i], live).is_some() { ROW_SUB_H } else { ROW_H }).sum::<f32>()
}

impl Page {
    fn sensors_card(&mut self, ui: &mut Ui, r: Rect, live: &Live, cx: &Cx) {
        let pal = p();
        paint_box(ui, r);
        paint_head(ui, r, "text_align_left", "All sensors", &live.sensors.len().to_string(), (!live.sensors.is_empty()).then_some("Click a sensor to chart it"), None, "st-sensors");
        let inner = Rect::from_min_max(pos2(r.left() + 10.0, r.top() + HEAD_H), pos2(r.right() - 10.0, r.bottom() - 8.0));
        let mut ui = child_ui(ui, inner, "st-sensors-body");
        let ui = &mut ui;
        if let Some(key) = self.selected_sensor.clone() {
            let sensor = live.sensors.iter().find(|s| sensor_key(s) == key);
            match (sensor, live.history.sensors.get(&key)) {
                (Some(s), Some(ring)) => {
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        let title = if s.hardware.is_empty() { s.name.clone() } else { format!("{} · {}", s.hardware, s.name) };
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("✕").on_hover_text("Close the chart").clicked() {
                                self.selected_sensor = None;
                            }
                            ui.label(widgets::big(sensor_value(s.kind, s.value), 15.0));
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(title).color(pal.text).size(12.5)).truncate());
                            });
                        });
                    });
                    let mut data = ring.last_n(self.window);
                    if s.kind == SensorKind::Temperature {
                        data.iter_mut().for_each(|v| *v = temp_value(*v));
                    }
                    widgets::chart(ui, vec2(ui.available_width(), SENSOR_CHART_H), &[Series { data: &data, color: pal.chart_line, fill: true }], &ChartOpts { capacity: self.window, ..Default::default() });
                    ui.add_space(6.0);
                }
                _ => self.selected_sensor = None,
            }
        }
        if live.sensors.is_empty() {
            ui.add_space(6.0);
            if live.tick == 0 {
                widgets::loading(ui, WAITING);
                return;
            }
            ui.label(widgets::dim("—"));
            ui.add(egui::Label::new(widgets::faint(format!("No sensors yet. {} Fans and voltages need LibreHardwareMonitor running.", live.cpu_temp_hint()))).wrap());
            return;
        }
        let w = ui.available_width();
        let (head, _) = ui.allocate_exact_size(vec2(w, COL_HEAD_H), Sense::hover());
        ui.painter().rect_filled(head, CornerRadius::same(6), tint());
        let cols = |right: f32| [right - MINMAX_W * 2.0, right - MINMAX_W, right];
        let [now_r, min_r, max_r] = cols(head.right() - 10.0);
        let th = |x: f32, align: Align2, s: &str| {
            ui.painter().text(pos2(x, head.center().y), align, s, theme::bold(12.0), pal.text_dim);
        };
        th(head.left() + 10.0, Align2::LEFT_CENTER, "Sensor");
        th(now_r, Align2::RIGHT_CENTER, "Now");
        th(min_r, Align2::RIGHT_CENTER, "Min");
        th(max_r, Align2::RIGHT_CENTER, "Max");
        let (warn, crit) = (cx.settings.cpu_temp_warn, cx.settings.cpu_temp_crit);
        let cpu_name = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_default();
        egui::ScrollArea::vertical().id_salt("stress-sensors").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let w = ui.available_width();
            for band in bands(&live.sensors) {
                let (br, _) = ui.allocate_exact_size(vec2(w, BAND_H), Sense::hover());
                let fill = br.shrink2(vec2(0.0, 3.0));
                ui.painter().rect_filled(Rect::from_min_max(pos2(fill.left(), fill.top() + 2.0), fill.max), CornerRadius::same(6), tint());
                let pill_g = ui.painter().layout_no_wrap(band.group.to_uppercase(), theme::bold(11.0), pal.accent);
                let pill = Rect::from_min_size(pos2(fill.left() + 8.0, fill.center().y + 1.0 - (pill_g.size().y + 6.0) / 2.0), pill_g.size() + vec2(16.0, 6.0));
                ui.painter().rect_filled(pill, CornerRadius::same(4), mix(pal.card, pal.accent, if pal.dark { 0.22 } else { 0.12 }));
                ui.painter().galley(pill.min + vec2(8.0, 3.0), pill_g, pal.accent);
                let hw = if !band.hardware.is_empty() && band.hardware != band.group { band.hardware.as_str() } else if band.group == "CPU" { cpu_name.as_str() } else { "" };
                if !hw.is_empty() {
                    let g = text(ui, hw, theme::bold(13.0), pal.text_dim, fill.right() - pill.right() - 18.0);
                    ui.painter().galley(pos2(pill.right() + 8.0, pill.center().y - g.size().y / 2.0), g, pal.text_dim);
                }
                for &i in &band.rows {
                    let s = &live.sensors[i];
                    let sub = sensor_sub(s, live);
                    let key = sensor_key(s);
                    let sel = self.selected_sensor.as_deref() == Some(key.as_str());
                    // The whole row is one click target, laid out from this frame's sizes (no egui::Grid), so a row
                    // never overlaps the next one and its highlight is painted before its text.
                    let (rr, resp) = ui.allocate_exact_size(vec2(w, if sub.is_some() { ROW_SUB_H } else { ROW_H }), Sense::click());
                    if sel || resp.hovered() {
                        let fill = if sel { mix(pal.card, pal.accent, 0.22) } else { mix(pal.card, pal.accent, if pal.dark { 0.12 } else { 0.07 }) };
                        ui.painter().rect_filled(rr.shrink2(vec2(2.0, 1.0)), CornerRadius::same(5), fill);
                    }
                    let [now_r, min_r, max_r] = cols(rr.right() - 10.0);
                    let name_w = now_r - NOW_W - rr.left() - 12.0;
                    let name = text(ui, &s.name, theme::bold(13.0), pal.text, name_w);
                    match &sub {
                        Some(sub) => {
                            let sg = text(ui, sub, theme::regular(11.5), pal.text_dim, name_w);
                            ui.painter().galley(pos2(rr.left() + 10.0, rr.center().y - name.size().y + 1.0), name, pal.text);
                            ui.painter().galley(pos2(rr.left() + 10.0, rr.center().y + 1.0), sg, pal.text_dim);
                        }
                        None => {
                            ui.painter().galley(pos2(rr.left() + 10.0, rr.center().y - name.size().y / 2.0), name, pal.text);
                        }
                    }
                    let cy = rr.center().y;
                    let now_c = temp_color(s, s.value, warn, crit).unwrap_or(pal.text);
                    ui.painter().text(pos2(now_r, cy), Align2::RIGHT_CENTER, sensor_value(s.kind, s.value), theme::bold(14.0), now_c);
                    ui.painter().text(pos2(min_r, cy), Align2::RIGHT_CENTER, sensor_value(s.kind, s.min), theme::regular(12.5), pal.text_dim);
                    ui.painter().text(pos2(max_r, cy), Align2::RIGHT_CENTER, sensor_value(s.kind, s.max), theme::regular(12.5), temp_color(s, s.max, warn, crit).unwrap_or(pal.text));
                    if resp.on_hover_text(format!("{} · {} — source: {}", s.hardware, s.name, s.source)).on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        self.selected_sensor = if sel { None } else { Some(key) };
                    }
                }
            }
        });
    }

    /// Height the sensors card needs for everything without scrolling.
    fn sensors_height(&self, live: &Live) -> f32 {
        let chart = if self.selected_sensor.is_some() { SENSOR_CHART_BLOCK_H } else { 0.0 };
        HEAD_H + chart + if live.sensors.is_empty() { 70.0 } else { COL_HEAD_H + rows_height(live) } + 12.0
    }
}

fn procs_height() -> f32 {
    HEAD_H + PROC_ROWS as f32 * PROC_ROW_H + 10.0
}

/// The busiest processes: name, a bar of twelve blocks and the share of the processor (as the original's card).
fn procs_card(ui: &Ui, r: Rect, live: &Live) {
    let pal = p();
    paint_box(ui, r);
    paint_head(ui, r, "pulse", "Top processes", "", Some("by processor"), None, "st-procs");
    let procs: Vec<&ProcLive> = live.top_cpu.iter().take(PROC_ROWS).collect();
    if procs.is_empty() {
        ui.painter().text(pos2(r.left() + PAD, r.top() + HEAD_H + 10.0), Align2::LEFT_CENTER, "—", theme::regular(14.0), pal.text_dim);
        return;
    }
    const BLOCKS: usize = 12;
    const BAR_W: f32 = 96.0;
    const VALUE_W: f32 = 52.0;
    let bar_x = r.right() - PAD - VALUE_W - BAR_W;
    for (i, pr) in procs.iter().enumerate() {
        let cy = r.top() + HEAD_H + 4.0 + (i as f32 + 0.5) * PROC_ROW_H;
        let name = if pr.count > 1 { format!("{} · {}", pr.name, pr.count) } else { pr.name.clone() };
        let ng = text(ui, &name, theme::regular(13.5), pal.text, bar_x - r.left() - PAD - 12.0);
        let nr = Rect::from_min_size(pos2(r.left() + PAD, cy - ng.size().y / 2.0), ng.size());
        if ng.elided {
            hover(ui, nr, ("st-proc", i), &name);
        }
        ui.painter().galley(nr.min, ng, pal.text);
        let v = pr.cpu.clamp(0.0, 100.0);
        let lit = if v <= 0.5 { 0 } else { ((v / 100.0 * BLOCKS as f32).round() as usize).clamp(1, BLOCKS) };
        let bw = (BAR_W - 2.0 * (BLOCKS - 1) as f32) / BLOCKS as f32;
        for b in 0..BLOCKS {
            let br = Rect::from_min_size(pos2(bar_x + b as f32 * (bw + 2.0), cy - 3.5), vec2(bw, 7.0));
            ui.painter().rect_filled(br, CornerRadius::same(1), if b < lit { pal.accent } else { pal.gauge_track.gamma_multiply(0.7) });
        }
        let value = if v < 9.95 { format!("{v:.1}%") } else { format!("{v:.0}%") };
        ui.painter().text(pos2(r.right() - PAD, cy), Align2::RIGHT_CENTER, value, theme::bold(14.0), pal.text);
    }
}

// ───────────────────────────── the page ─────────────────────────────

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let shared = cx.live.clone();
        let live = shared.read();
        let snap = self.engine.as_ref().map(|e| e.snapshot());
        let running = snap.as_ref().is_some_and(|s| s.running);
        if running {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }

        self.toolbar(ui, cx, &live, snap.as_ref());
        ui.add_space(8.0);
        if let Some(s) = &snap {
            if !s.running && !self.summary_dismissed {
                self.summary(ui, cx, &live, s);
                ui.add_space(6.0);
            }
        }
        let width = ui.available_width();
        if width > WIDE_MIN {
            // like the original, the cards fill the window height (the page scrolls only below the minimum)
            let height = (ui.available_height() - BOTTOM_ROOM).max(BODY_MIN_H);
            let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let g = grid(area, procs_height());
            self.cards(ui, cx, &live, snap.as_ref(), g.cpu, g.gpu);
            self.sensors_card(ui, g.sensors, &live, cx);
            procs_card(ui, g.procs, &live);
        } else {
            let (cpu, _) = ui.allocate_exact_size(vec2(width, NARROW_CARD_H), Sense::hover());
            let (gpu, _) = ui.allocate_exact_size(vec2(width, NARROW_CARD_H), Sense::hover());
            self.cards(ui, cx, &live, snap.as_ref(), cpu, gpu);
            let (sensors, _) = ui.allocate_exact_size(vec2(width, self.sensors_height(&live).min(NARROW_SENSORS_MAX_H)), Sense::hover());
            self.sensors_card(ui, sensors, &live, cx);
            let (procs, _) = ui.allocate_exact_size(vec2(width, procs_height()), Sense::hover());
            procs_card(ui, procs, &live);
        }
    }
}

impl Page {
    fn cards(&self, ui: &mut Ui, cx: &Cx, live: &Live, snap: Option<&Snapshot>, cpu: Rect, gpu: Rect) {
        comp_card(ui, cpu, &self.cpu_comp(cx, live, snap));
        match live.primary_gpu() {
            Some(g) => comp_card(ui, gpu, &self.gpu_comp(cx.inv, live, g)),
            None => no_gpu_card(ui, gpu, live),
        }
    }

    /// The test bar on the page background, as in the original: what to test, when to stop, start / stop, and the chart
    /// window at the right; under it what the test does.
    fn toolbar(&mut self, ui: &mut Ui, cx: &mut Cx, live: &Live, snap: Option<&Snapshot>) {
        let running = snap.is_some_and(|s| s.running);
        let wide = ui.available_width() > WIDE_MIN;
        let bar = |ui: &mut Ui, page: &mut Page, cx: &mut Cx| {
            ui.label(widgets::dim("Test:"));
            ui.add_enabled_ui(!running, |ui| {
                widgets::segmented(ui, &mut page.mode, &[(Mode::Cpu, "CPU"), (Mode::Memory, "Memory"), (Mode::Both, "CPU + Memory")]);
            });
            ui.add_space(10.0);
            ui.label(widgets::dim("Stop after:"));
            ui.add_enabled_ui(!running, |ui| {
                let options: Vec<(StopAfter, &str)> = StopAfter::ALL.iter().map(|s| (*s, s.label())).collect();
                widgets::segmented(ui, &mut page.stop_after, &options);
            });
            ui.add_space(10.0);
            ui.scope(|ui| {
                // the original's start button is wider than its text
                ui.spacing_mut().button_padding.x = 18.0;
                match snap.filter(|s| s.running) {
                    Some(s) => {
                        let total = page.engine.as_ref().and_then(|e| e.config.duration);
                        if widgets::danger_button(ui, &stop_label(s.elapsed, total)).clicked() {
                            if let Some(e) = &page.engine {
                                e.stop();
                            }
                        }
                        widgets::spinner(ui);
                        let err = if s.errors == 0 { Status::Ok } else { Status::Crit };
                        widgets::status_text(ui, err, &format!("{} error(s)", s.errors));
                    }
                    None => {
                        if widgets::primary_button(ui, "▶  Start test").clicked() {
                            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
                            let avail = live.mem_total.saturating_sub(live.mem_used) as usize;
                            let mem_bytes = (avail / 2).clamp(256 << 20, 8 << 30);
                            let cfg = Config { mode: page.mode, duration: page.stop_after.duration(), threads, mem_bytes };
                            // dropping the old engine joins its (already finished) threads
                            page.engine = Some(Stress::start(cfg, Some(cx.live.clone()), Some(ui.ctx().clone())));
                            page.summary_dismissed = false;
                            cx.toast(Status::Info, format!("{} stress test started", page.mode.label()));
                        }
                    }
                }
            });
        };
        if wide {
            ui.horizontal(|ui| {
                bar(ui, self, cx);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.range_menu(ui));
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                bar(ui, self, cx);
                self.range_menu(ui);
            });
        }
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(plan_sentence(self.mode, self.stop_after)).size(12.5).color(p().text_dim)).wrap());
        if let Some(s) = snap.filter(|s| s.running) {
            let mut parts = Vec::new();
            if s.cpu_workers > 0 {
                parts.push(format!("{} processor threads, {} results checked", s.cpu_workers, s.cpu_rounds));
            }
            if s.mem_workers > 0 {
                parts.push(format!("{} of memory in use by the test, {} verified", crate::util::fmt_bytes(s.mem_allocated), crate::util::fmt_bytes(s.mem_checked)));
            }
            ui.label(widgets::faint(format!("Running: {}.", parts.join(" · "))));
        }
    }

    /// The chart window as the original's menu button: a clock, "5 min" and a chevron.
    fn range_menu(&mut self, ui: &mut Ui) {
        let pal = p();
        let label = RichText::new(window_label(self.window)).size(13.5).color(pal.text);
        let button = match (crate::icons::image("clock", 14.0, pal.text), crate::icons::image("chevron_down", 11.0, pal.text_dim)) {
            (Some(clock), Some(chevron)) => egui::Button::new((clock, label, chevron)),
            _ => egui::Button::new(label),
        };
        let button = button.corner_radius(CornerRadius::same(6)).min_size(vec2(0.0, 28.0));
        let (resp, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            widgets::soft_selection(ui);
            for (secs, name) in RANGES {
                if ui.selectable_label(self.window == secs, name).clicked() {
                    self.window = secs;
                    ui.close();
                }
            }
        });
        resp.on_hover_text("How much history the charts show");
    }

    fn summary(&mut self, ui: &mut Ui, cx: &mut Cx, live: &Live, s: &Snapshot) {
        let on_battery = live.battery.present && live.battery.on_ac == Some(false);
        let base = live.cpu_base_mhz.map(|v| v as f32);
        let v = throttle::assess(&s.samples, base, on_battery, cx.settings.cpu_temp_crit);
        let loaded: Vec<f32> = s.samples.iter().filter(|x| x.load >= throttle::LOAD_MIN).filter_map(|x| x.mhz).collect();
        let max_temp = s.samples.iter().filter_map(|x| x.temp).reduce(f32::max);
        let clock_range = match (loaded.iter().copied().reduce(f32::min), loaded.iter().copied().reduce(f32::max)) {
            (Some(a), Some(b)) => format!("{} – {}", fmt_mhz(a as f64), fmt_mhz(b as f64)),
            _ => "—".into(),
        };
        let (st, head) = result_heading(s.errors, v.throttled, s.stopped_by_user, s.elapsed);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                let icon = match st {
                    Status::Ok => "checkmark_circle_filled",
                    Status::Info | Status::Idle => "info_filled",
                    Status::Warn | Status::Crit => "error_circle_filled",
                };
                crate::icons::show(ui, icon, 18.0, st.color());
                ui.label(RichText::new("Test result").font(theme::bold(16.0)).color(p().text));
                ui.label(RichText::new(head).font(theme::bold(13.5)).color(st.color()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, "Dismiss").clicked() {
                        self.summary_dismissed = true;
                    }
                });
            });
            ui.add_space(4.0);
            let mode = self.engine.as_ref().map(|e| e.config.mode.label()).unwrap_or("—");
            let start = v.start_mhz.map(|m| fmt_mhz(m as f64)).unwrap_or_else(|| "—".into());
            widgets::footer_cells(
                ui,
                &[
                    ("Test", mode.to_string()),
                    ("Duration", clock_text(s.elapsed)),
                    ("Max temperature", fmt_temp(max_temp)),
                    ("Clock under load", clock_range),
                    ("Start clock", start),
                    ("Errors", s.errors.to_string()),
                    ("Throttling", v.label.clone()),
                ],
            );
            let vst = match v.reason {
                Reason::None => Status::Ok,
                Reason::NotEnoughData => Status::Idle,
                Reason::Severe => Status::Crit,
                _ => Status::Warn,
            };
            widgets::note(ui, vst, &v.detail);
            if max_temp.is_none() {
                ui.label(widgets::faint(format!("No processor temperature was readable, so the verdict leaves temperatures out. {}", live.cpu_temp_hint())));
            }
            for n in &s.notes {
                widgets::note(ui, Status::Warn, n);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensor(group: &str, hardware: &str, name: &str) -> Sensor {
        Sensor { group: group.into(), hardware: hardware.into(), name: name.into(), kind: SensorKind::Temperature, value: 50.0, min: 40.0, max: 60.0, source: "test" }
    }

    #[test]
    fn stop_choices() {
        assert_eq!(StopAfter::M10.duration(), Some(Duration::from_secs(600)));
        assert_eq!(StopAfter::Never.duration(), None);
        let labels: Vec<&str> = StopAfter::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(labels, ["3m", "10m", "30m", "60m", "∞"]);
    }

    #[test]
    fn plan_and_running_texts() {
        let s = plan_sentence(Mode::Cpu, StopAfter::M30);
        assert!(s.contains("every logical processor") && s.contains("after 30 min") && s.ends_with("a faulty part)."));
        assert!(plan_sentence(Mode::Memory, StopAfter::Never).contains("Runs until stopped."));
        assert_eq!(stop_label(Duration::from_secs(252), Some(Duration::from_secs(600))), "■  Stop · 4:12 / 10:00");
        assert_eq!(stop_label(Duration::from_secs(5), None), "■  Stop · 0:05");
        let (f, t) = run_progress(Duration::from_secs(150), Some(Duration::from_secs(600)));
        assert_eq!((f, t.as_str()), (Some(0.25), "7:30 left"));
        assert_eq!(run_progress(Duration::from_secs(700), Some(Duration::from_secs(600))), (Some(1.0), "0:00 left".to_string()));
        assert_eq!(run_progress(Duration::from_secs(61), None), (None, "running · 1:01".to_string()));
    }

    #[test]
    fn result_headings_keep_their_order() {
        let long = Duration::from_secs(600);
        assert_eq!(result_heading(3, true, true, Duration::ZERO).0, Status::Crit);
        assert_eq!(result_heading(0, true, true, Duration::ZERO).0, Status::Warn);
        assert_eq!(result_heading(0, false, true, Duration::from_secs(30)).0, Status::Info);
        assert_eq!(result_heading(0, false, true, long), (Status::Ok, "Passed — no errors"));
        assert_eq!(result_heading(0, false, false, Duration::from_secs(30)).0, Status::Ok);
    }

    #[test]
    fn clock_scale_and_load_range() {
        assert_eq!(clock_top(3580.0), 4000.0);
        assert_eq!(clock_top(4010.0), 4500.0);
        assert_eq!(clock_top(0.0), 1000.0);
        assert_eq!(ghz_label(4000.0), "4 GHz");
        assert_eq!(ghz_label(4500.0), "4.5 GHz");
        let load = [10.0, 95.0, 100.0, 90.0, 20.0];
        let mhz = [1800.0, 3500.0, 3300.0, 3400.0, f32::NAN];
        assert_eq!(under_load_range(&load, &mhz), Some((3300.0, 3500.0)));
        assert_eq!(under_load_range(&load[..3], &mhz[..3]), None);
        // aligned at the end when one history is longer
        assert_eq!(under_load_range(&[0.0, 95.0, 100.0, 90.0], &[3500.0, 3300.0, 3400.0]), Some((3300.0, 3500.0)));
    }

    #[test]
    fn hottest_core_names_the_core() {
        let cores = [("CPU Core #1", 61.0), ("CPU Core #2", 74.5), ("CPU Core #3", f32::NAN)];
        assert_eq!(hottest_core(cores.iter().map(|(n, v)| (*n, *v))), Some(("#2".to_string(), 74.5)));
        assert_eq!(hottest_core(std::iter::empty()), None);
    }

    #[test]
    fn values_and_windows() {
        assert_eq!(sensor_value(SensorKind::Load, 63.4), "63%");
        assert_eq!(sensor_value(SensorKind::Clock, 3190.0), "3.19 GHz");
        assert_eq!(sensor_value(SensorKind::Clock, 810.0), "810 MHz");
        assert_eq!(sensor_value(SensorKind::Voltage, 0.99), "0.990 V");
        assert_eq!(sensor_value(SensorKind::Power, f32::NAN), "—");
        assert_eq!(window_label(60), "1 min");
        assert_eq!(window_label(600), "10 min");
        assert!(RANGES.iter().all(|r| r.0 <= crate::sampler::HISTORY_LEN));
        assert_eq!(driver_text("NVIDIA graphics", "31.0.15.1234"), "512.34");
        assert_eq!(driver_text("Other graphics", "30.0.12345.6789"), "30.0.12345.6789");
    }

    #[test]
    fn bands_follow_groups_and_hardware() {
        let list = vec![
            sensor("GPU", "Graphics card", "Temperature"),
            sensor("CPU", "", "Load"),
            sensor("GPU", "Graphics card", "Load"),
            sensor("System", "Motherboard / ACPI", "Thermal zone"),
            sensor("System", "", "RAM used"),
            sensor("CPU", "", "Frequency"),
        ];
        let b = bands(&list);
        let got: Vec<(&str, &str, Vec<usize>)> = b.iter().map(|b| (b.group.as_str(), b.hardware.as_str(), b.rows.clone())).collect();
        assert_eq!(got, [("GPU", "Graphics card", vec![0, 2]), ("CPU", "", vec![1, 5]), ("System", "Motherboard / ACPI", vec![3]), ("System", "", vec![4])]);
        assert!(bands(&[]).is_empty());
    }

    #[test]
    fn grid_cards_do_not_overlap() {
        for (w, h) in [(1504.0, 940.0), (1004.0, 640.0), (2400.0, 1400.0)] {
            let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(w, h));
            let g = grid(area, procs_height());
            let all = [g.cpu, g.gpu, g.sensors, g.procs];
            for (i, a) in all.iter().enumerate() {
                assert!(area.expand(0.5).contains_rect(*a), "{w}x{h}: card {i} leaves the area");
                assert!(a.width() > 100.0 && a.height() > 100.0, "{w}x{h}: card {i} too small");
                for b in &all[i + 1..] {
                    assert!(!a.intersects(*b), "{w}x{h}: cards overlap");
                }
            }
            assert!((g.sensors.width() - SIDE_W.min(w * 0.4).floor()).abs() < 0.5);
            assert!((g.cpu.height() - g.gpu.height()).abs() <= 1.0);
        }
    }

    #[test]
    fn temperature_captions() {
        let mut s = sensor("CPU", "Processor", "Core (Tctl/Tdie)");
        assert_eq!(cpu_temp_caption(Some(&s)), "Tctl");
        s.name = "CPU Package".into();
        assert_eq!(cpu_temp_caption(Some(&s)), "package");
        s.name = "Thermal zone".into();
        assert_eq!(cpu_temp_caption(Some(&s)), "thermal zone");
        assert_eq!(cpu_temp_caption(None), "temperature");
    }
}
