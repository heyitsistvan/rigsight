// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Storage, laid out like the original's page. Overview: one card per drive (picture, partitions, live activity and a
//! health strip), then TRIM and free space. SMART: the activity of all drives, the verdict with its tiles and the full
//! attribute table. Benchmark: the speed test. Space usage: a folder map and the list of the biggest folders. The speed
//! test and the folder scan only run when their button is pressed.

use super::{Cx, Page as PageTrait, PageId};
use crate::collect::diskbench::{self, DiskResult};
use crate::collect::smart::{DriveSmart, SmartScan, WinReliability};
use crate::collect::space::{self, FolderSize, SpaceScan};
use crate::collect::trim::{self, DeleteNotify, TrimState};
use crate::inventory::{DiskInfo, Inventory, PartitionInfo};
use crate::logic::bench_score::{self as bs, mark};
use crate::logic::smart::{Level, Light, SmartAttr, Verdict};
use crate::sampler::{Live, Ring};
use crate::settings::fmt_temp;
use crate::theme::{self, mix, p};
use crate::util::{Job, Loadable, fmt_bytes, fmt_rate, fmt_size_dec, or_dash};
use crate::widgets::{self, ChartOpts, Series, Status, mark_color};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Seconds of activity on each drive card, as the original's default window.
const WINDOW: usize = 60;
const GIB: f64 = 1_073_741_824.0;
const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const RADIUS: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Smart,
    Speed,
    Space,
}

/// Value, label, icon and the name `RIGSIGHT_STORAGE_TAB` takes.
const TABS: [(Tab, &str, &str, &str); 4] = [
    (Tab::Overview, "Overview", "storage", "overview"),
    (Tab::Smart, "SMART", "shield_checkmark", "smart"),
    (Tab::Speed, "Benchmark", "flash", "speed"),
    (Tab::Space, "Space usage", "folder", "space"),
];

#[derive(Default)]
struct Activity {
    read: Ring,
    write: Ring,
    busy: Ring,
}

pub struct Page {
    /// The drive the SMART and Benchmark tabs show.
    selected: Option<u32>,
    tab: Tab,
    activity: HashMap<u32, Activity>,
    last_tick: u64,
    /// Seconds shown by the all-drives chart on SMART.
    all_window: usize,
    speed_job: Option<(u32, Job<DiskResult>)>,
    speed: HashMap<u32, DiskResult>,
    space_volume: String,
    space_job: Option<Job<SpaceScan>>,
    space: Option<SpaceScan>,
    trim: Loadable<DeleteNotify>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_STORAGE_TAB=overview|smart|speed|space opens that tab first (used for screenshots of the other tabs).
        let tab = std::env::var("RIGSIGHT_STORAGE_TAB")
            .ok()
            .and_then(|t| TABS.iter().find(|x| x.3.eq_ignore_ascii_case(t.trim())).map(|x| x.0))
            .unwrap_or(Tab::Overview);
        Self {
            selected: None,
            tab,
            activity: HashMap::new(),
            last_tick: 0,
            all_window: 60,
            speed_job: None,
            speed: HashMap::new(),
            space_volume: String::new(),
            space_job: None,
            space: None,
            trim: Loadable::default(),
        }
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.poll_jobs(&ctx, cx);
        self.trim.ensure(&ctx, || Ok(trim::query()));
        let shared = cx.live.clone();
        let live = shared.read();
        if live.tick != self.last_tick {
            self.last_tick = live.tick;
            for d in &live.disks {
                if let Some(i) = d.index {
                    let a = self.activity.entry(i).or_default();
                    a.read.push(d.read_bps as f32);
                    a.write.push(d.write_bps as f32);
                    a.busy.push(d.active_pct);
                }
            }
        }
        let Some(inv) = cx.inv else {
            widgets::card(ui, |ui| widgets::loading(ui, "Reading the drives…"));
            return;
        };
        let disks = inv.disks.clone();
        if disks.is_empty() {
            widgets::card(ui, |ui| {
                ui.label(widgets::dim("No drives were found."));
            });
            return;
        }
        if self.selected.is_none_or(|s| !disks.iter().any(|d| d.index == s)) {
            self.selected = Some(disks[0].index);
        }
        let smart = cx.smart.get().cloned();

        self.top_row(ui, cx);
        ui.add_space(10.0);
        match self.tab {
            Tab::Overview => self.overview(ui, cx, inv, &disks, smart.as_ref(), &live),
            Tab::Smart => self.smart_tab(ui, cx, &disks, smart.as_ref(), &live),
            Tab::Speed => self.speed_tab(ui, &disks),
            Tab::Space => self.space_tab(ui, inv),
        }
    }
}

// ───────────────────────────── drawing helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w` (`Galley::elided` says whether it was).
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

/// Text wrapped at `max_w`.
fn wrapped(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    ui.painter().layout(s.to_owned(), font, color, max_w.max(8.0))
}

/// One line whose parts have their own font and colour ("C:  Local Disk   NTFS · 476 GB").
fn spans(ui: &Ui, parts: &[(&str, FontId, Color32)], max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for (s, font, color) in parts {
        job.append(s, 0.0, TextFormat::simple(font.clone(), *color));
    }
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

fn text_width(ui: &Ui, s: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), font, Color32::WHITE).size().x
}

fn hover(ui: &Ui, rect: Rect, key: impl std::hash::Hash + std::fmt::Debug, tip: &str) {
    ui.interact(rect, ui.make_persistent_id(key), Sense::hover()).on_hover_text(tip);
}

fn paint_box(ui: &Ui, rect: Rect) {
    let pal = p();
    ui.painter().rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
}

/// The Windows-style mark: a tick, "!" or "i" in a filled circle.
fn paint_mark(ui: &Ui, center: Pos2, size: f32, st: Status) {
    let name = match st {
        Status::Ok => "checkmark_circle_filled",
        Status::Info | Status::Idle => "info_filled",
        Status::Warn | Status::Crit => "error_circle_filled",
    };
    crate::icons::paint(ui, Rect::from_center_size(center, vec2(size, size)), name, st.color());
}

/// Accent text that reacts like a link; returns true when it was clicked.
fn paint_link(ui: &Ui, pos: Pos2, s: &str, key: impl std::hash::Hash + std::fmt::Debug) -> bool {
    let pal = p();
    let g = text(ui, s, theme::regular(12.5), pal.accent, 400.0);
    let r = Rect::from_min_size(pos, g.size());
    let resp = ui.interact(r, ui.make_persistent_id(key), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.0, pal.accent));
    }
    ui.painter().galley(r.min, g, pal.accent);
    resp.clicked()
}

/// A thin bar with rounded ends, filled `frac` of the way.
fn paint_bar(ui: &Ui, r: Rect, frac: f32, color: Color32) {
    let pal = p();
    let radius = CornerRadius::same((r.height() / 2.0) as u8);
    ui.painter().rect_filled(r, radius, mix(pal.card, pal.text_dim, 0.22));
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2((r.width() * f).max(r.height()), r.height())), radius, color);
    }
}

/// A child Ui confined to `r`, for real widgets inside a painted card.
fn child_ui(ui: &mut Ui, r: Rect, layout: Layout) -> Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(layout));
    child.set_clip_rect(r.intersect(ui.clip_rect()));
    child
}

fn level_status(l: Level) -> Status {
    match l {
        Level::Good => Status::Ok,
        Level::Watch => Status::Warn,
        Level::Failing => Status::Crit,
        Level::Unknown => Status::Idle,
    }
}

fn light_status(l: Light) -> Status {
    match l {
        Light::Green => Status::Ok,
        Light::Amber => Status::Warn,
        Light::Red => Status::Crit,
        Light::Gray => Status::Idle,
    }
}

/// Fill colour of a volume's bar: accent, amber from 85 % used, red from 95 % (as on System Info).
fn used_color(used: Option<f32>) -> Color32 {
    let pal = p();
    match used {
        Some(u) if u >= 0.95 => pal.crit,
        Some(u) if u >= 0.85 => pal.warn,
        _ => pal.accent,
    }
}

// ───────────────────────────── formatting ─────────────────────────────

/// 4321 → "4,321".
fn num(v: i64) -> String {
    let s = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if v < 0 { format!("-{out}") } else { out }
}

/// Free / total space in the units Explorer and the other pages use (1 GB = 1024³ bytes), in the original's
/// short form: "3.4 GB", "72 GB", "1.2 TB". A drive's rated capacity uses `util::fmt_size_dec` instead.
fn gb_text(bytes: u64) -> String {
    let gb = bytes as f64 / 1_073_741_824.0;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

/// The power-on time as in the original: hours, then days, or years after two years.
fn powered_on_text(hours: i64) -> String {
    if hours < 48 {
        format!("{} h", num(hours))
    } else if hours >= 24 * 730 {
        format!("{} h · {:.1} years", num(hours), hours as f64 / (24.0 * 365.0))
    } else {
        format!("{} h · {} days", num(hours), num(hours / 24))
    }
}

/// "180 days powered on": the time with the drive running, not its age.
fn age_text(hours: i64) -> String {
    let days = hours as f64 / 24.0;
    if days < 730.0 { format!("{} days powered on", num(days.round() as i64)) } else { format!("{} years powered on", one_decimal(days / 365.0)) }
}

/// 2.0 → "2", 2.45 → "2.5" (the original's "0.#").
fn one_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// Bytes behind the raw value of the lifetime written / read attributes (0xF1 / 0xF2). Ported from the original's
/// LifetimeData.Bytes: the unit comes from smartctl's attribute name when it says one, otherwise 512-byte sectors, and
/// small values that cannot be sectors are GiB (some drives count in GiB). None when unknown.
fn lifetime_bytes(raw: i64, name: &str) -> Option<f64> {
    if raw <= 0 {
        return None;
    }
    let r = raw as f64;
    // smartctl writes the unit after an underscore, which the parser turned into a space
    let n = name.to_ascii_lowercase().replace(' ', "_");
    let named = !n.is_empty() && !n.starts_with("unknown");
    if named {
        for (unit, factor) in [("32mib", 32.0 * 1_048_576.0), ("tib", 1_099_511_627_776.0), ("gib", 1_073_741_824.0), ("mib", 1_048_576.0), ("_tb", 1e12), ("_gb", 1e9), ("_mb", 1e6)] {
            if n.contains(unit) {
                return Some(r * factor);
            }
        }
        if n.contains("lba") || n.contains("sector") {
            return Some(r * 512.0);
        }
    }
    let bytes = r * 512.0;
    Some(if bytes < 1e9 && raw < 200_000 { r * 1_073_741_824.0 } else { bytes })
}

/// "23.6 TB", "850 GB", "12 MB" (the original's LifetimeData.Format).
fn fmt_lifetime(bytes: f64) -> String {
    if bytes >= 1e12 {
        format!("{:.1} TB", bytes / 1e12)
    } else if bytes >= 1e11 {
        format!("{:.0} GB", bytes / 1e9)
    } else if bytes >= 1e9 {
        format!("{} GB", one_decimal(bytes / 1e9))
    } else {
        format!("{:.0} MB", (bytes / 1e6).max(1.0))
    }
}

fn response_text(ms: Option<f64>) -> String {
    match ms {
        None => "—".into(),
        // no transfers, no response time: the counter reads 0
        Some(v) if v <= 0.0 => "idle".into(),
        Some(v) if v < 1.0 => "<1 ms".into(),
        Some(v) => format!("{v:.1} ms"),
    }
}

fn kind_label(d: &DiskInfo) -> String {
    let kind = if d.kind.is_empty() || d.kind == "Unknown" { or_dash(&d.bus) } else { d.kind.clone() };
    match d.rpm {
        Some(r) => format!("{kind} · {} rpm", num(r as i64)),
        None => kind,
    }
}

fn model_of(d: &DiskInfo) -> String {
    if d.model.trim().is_empty() { format!("Disk {}", d.index) } else { d.model.trim().to_string() }
}

fn is_system(inv: &Inventory, d: &DiskInfo) -> bool {
    let sys = inv.os.system_drive.trim().trim_end_matches('\\');
    !sys.is_empty() && d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(sys))
}

fn label_or_default(part: &PartitionInfo) -> String {
    if part.label.trim().is_empty() { "Local Disk".into() } else { part.label.trim().to_string() }
}

/// Used share of a volume, when Windows reported its free space.
fn used_frac(part: &PartitionInfo) -> Option<f32> {
    let free = part.free?;
    (part.size > 0).then(|| (1.0 - free as f64 / part.size as f64).clamp(0.0, 1.0) as f32)
}

/// Where a drive card sits in the list, and the width its key/value column needs to line up with the others.
#[derive(Clone, Copy)]
struct Slot {
    number: usize,
    total: usize,
    meta_w: f32,
}

/// The key/value column at the right of a drive card.
fn meta_rows(d: &DiskInfo) -> [(&'static str, String); 4] {
    let interface = match d.rpm {
        Some(r) => format!("{} · {} RPM", or_dash(&d.bus), r),
        None => or_dash(&d.bus),
    };
    [("Interface", interface), ("Firmware", or_dash(&d.firmware)), ("Serial", or_dash(&d.serial)), ("Capacity", fmt_size_dec(d.size))]
}

/// Windows' own verdict for a drive without SMART data.
fn windows_status(d: &DiskInfo) -> (Status, String) {
    match d.health_status.as_str() {
        "Healthy" => (Status::Ok, "Windows: Healthy".into()),
        "" => (Status::Idle, "No health data".into()),
        other => (Status::Warn, format!("Windows: {other}")),
    }
}

// ───────────────────────────── the facts of a drive ─────────────────────────────

/// Where a drive's figures came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Smart,
    /// Windows' reliability counters (no SMART table)
    Windows,
}

/// The figures of a drive, gathered once from SMART or from Windows' counters; None = not reported.
#[derive(Clone, Debug, PartialEq)]
struct Facts {
    source: Source,
    /// SMART values the drive reported
    count: usize,
    temp: Option<f64>,
    temp_max: Option<f64>,
    read_errors: Option<i64>,
    write_errors: Option<i64>,
    replaced: Option<i64>,
    spare_left: Option<String>,
    pending: Option<i64>,
    unsafe_shutdowns: Option<i64>,
    hours: Option<i64>,
    cycles: Option<i64>,
    written: Option<String>,
    read: Option<String>,
    /// share of the rated life used, in %
    wear: Option<i64>,
    is_hdd: bool,
}

fn attr<'a>(attrs: &'a [SmartAttr], ids: &[u8]) -> Option<&'a SmartAttr> {
    attrs.iter().find(|a| ids.contains(&a.id))
}

fn facts_from_smart(ds: &DriveSmart, disk_is_hdd: bool) -> Facts {
    let r = &ds.report;
    let a = |ids: &[u8]| attr(&r.attrs, ids);
    let nv = r.nvme.as_ref();
    let lifetime = |id: u8, gb: Option<f64>| match a(&[id]).and_then(|x| lifetime_bytes(x.raw, &x.name)) {
        Some(b) => Some(fmt_lifetime(b)),
        None => gb.map(|g| fmt_lifetime(g * 1e9)),
    };
    let replaced = a(&[0x05]).map(|x| x.raw);
    Facts {
        source: Source::Smart,
        count: r.attrs.len() + ds.nvme_rows.len(),
        temp: r.temperature.or_else(|| a(&[0xC2, 0xBE]).map(|x| (x.raw & 0xFF) as f64)).filter(|t| *t > 0.0 && *t < 130.0),
        temp_max: None,
        read_errors: a(&[0xBB, 0xC6]).map(|x| x.raw).or(nv.and_then(|n| n.media_errors)),
        write_errors: None,
        replaced,
        spare_left: if replaced.is_none() { nv.and_then(|n| n.available_spare).map(|s| format!("{s}%")) } else { None },
        pending: a(&[0xC5]).map(|x| x.raw),
        unsafe_shutdowns: a(&[0xC0, 0xAE]).map(|x| x.raw).or(nv.and_then(|n| n.unsafe_shutdowns)),
        hours: r.power_on_hours.or(a(&[0x09]).map(|x| x.raw)),
        cycles: r.power_cycles.or(a(&[0x0C]).map(|x| x.raw)),
        written: lifetime(0xF1, nv.and_then(|n| n.data_written_gb)),
        read: lifetime(0xF2, nv.and_then(|n| n.data_read_gb)),
        wear: ds.verdict.life_left.map(|l| (100 - l) as i64),
        is_hdd: r.is_hdd() || disk_is_hdd,
    }
}

fn facts_from_windows(w: &WinReliability, is_hdd: bool) -> Facts {
    let i = |v: Option<u64>| v.map(|x| x as i64);
    Facts {
        source: Source::Windows,
        count: 0,
        temp: w.temperature.map(|t| t as f64),
        temp_max: w.temperature_max.map(|t| t as f64),
        read_errors: i(w.read_errors_uncorrected),
        write_errors: i(w.write_errors_uncorrected),
        replaced: None,
        spare_left: None,
        pending: None,
        unsafe_shutdowns: None,
        hours: i(w.power_on_hours),
        cycles: i(w.start_stop_cycles),
        written: None,
        read: None,
        wear: i(w.wear),
        is_hdd,
    }
}

/// Temperature zones of the original: SSD normal below 55 °C and too hot from 70 °C; HDD 46 / 55 °C. The third value
/// is the end of the bar's scale.
fn temp_zone(is_hdd: bool) -> (f64, f64, f64) {
    if is_hdd { (46.0, 55.0, 70.0) } else { (55.0, 70.0, 85.0) }
}

// ───────────────────────────── SMART tab model ─────────────────────────────

/// A tile of the SMART verdict card: a label, a large value, an optional small line, the explanation on hover.
#[derive(Clone, Debug, PartialEq)]
struct Tile {
    label: String,
    value: String,
    sub: String,
    tip: String,
    /// coloured only when there is a problem
    status: Option<Status>,
    /// dropped when it would leave the last row half empty
    optional: bool,
}

impl Tile {
    fn new(label: &str, value: String, sub: &str) -> Tile {
        Tile { label: label.into(), value, sub: sub.into(), tip: String::new(), status: None, optional: false }
    }
}

/// The figures that matter (at most four), then the drive's life, as the original's verdict card has them.
fn smart_tiles(ds: &DriveSmart, disk: &DiskInfo) -> Vec<Tile> {
    let r = &ds.report;
    let a = |ids: &[u8]| attr(&r.attrs, ids);
    let row = |name: &str| {
        let l = name.to_ascii_lowercase();
        ds.nvme_rows.iter().find(|x| x.name.to_ascii_lowercase().starts_with(&l)).or_else(|| ds.nvme_rows.iter().find(|x| x.name.to_ascii_lowercase().contains(&l)))
    };
    // on NVMe the readings have other names and another meaning, hence the second label
    let wanted: [(&[u8], &str, &str, &str, &str); 6] = [
        (&[0xBB, 0xC6], "Media and Data Integrity", "Uncorrectable errors", "Media errors", "Data the drive could not read back"),
        (&[0x05], "Available Spare", "Reallocated sectors", "Spare left", "Damaged areas replaced by spare ones (NVMe: spare blocks still available)"),
        (&[0xC5], "Critical Warning", "Pending sectors", "Critical warning", "Areas waiting to be checked (NVMe: warning flags set by the drive, 0x00 = none)"),
        (&[0xAD, 0xB1, 0xE7, 0xE9, 0xCA], "Percentage Used", "Wear", "Wear", "How much of the drive's rated life is used"),
        (&[0xC7, 0xA8], "Error Information", "Link errors", "Error log entries", "Cable or port problems"),
        (&[0xC0, 0xAE], "Unsafe Shutdown", "Unsafe shutdowns", "Unsafe shutdowns", "Power lost while the drive was running"),
    ];
    let mut tiles = Vec::new();
    for (ids, nvme, ata_name, nvme_name, note) in wanted {
        if tiles.len() >= 4 {
            break;
        }
        let (mut value, light, name) = match (a(ids), row(nvme)) {
            (Some(x), _) => (x.raw_str.clone(), x.light(), ata_name),
            (None, Some(x)) => (x.raw.clone(), x.light, nvme_name),
            (None, None) => continue,
        };
        // the share of the rated life used, from the same figure as the dial, not one attribute's raw counter
        if ata_name == "Wear" && ds.verdict.is_life_left {
            if let Some(l) = ds.verdict.life_left {
                value = format!("{} %", 100 - l);
            }
        }
        let mut t = Tile::new(name, value, "");
        t.tip = note.into();
        t.status = matches!(light, Light::Amber | Light::Red).then(|| light_status(light));
        tiles.push(t);
    }

    let mut life = Vec::new();
    let nv_raw = |name: &str| ds.nvme_rows.iter().find(|x| x.name.eq_ignore_ascii_case(name)).map(|x| x.raw.clone());
    if let Some(x) = a(&[0x09]) {
        life.push(Tile::new("Powered on", format!("{} h", num(x.raw)), &age_text(x.raw)));
    } else if let Some(v) = nv_raw("Power-On Hours") {
        life.push(Tile::new("Powered on", v, &r.power_on_hours.map(age_text).unwrap_or_default()));
    }
    if let Some(x) = a(&[0x0C]) {
        life.push(Tile::new("Power cycles", num(x.raw), "times turned on"));
    } else if let Some(v) = nv_raw("Power Cycles") {
        life.push(Tile::new("Power cycles", v, "times turned on"));
    }
    if let Some(t) = r.temperature.or_else(|| a(&[0xC2, 0xBE]).map(|x| (x.raw & 0xFF) as f64)) {
        life.push(Tile::new("Temperature", fmt_temp(Some(t as f32)), "right now"));
    }
    let lifetime = |id: u8, nvme: &str| match a(&[id]).and_then(|x| lifetime_bytes(x.raw, &x.name)) {
        Some(b) => Some(fmt_lifetime(b)),
        None => nv_raw(nvme),
    };
    if let Some(v) = lifetime(0xF1, "Data Units Written") {
        life.push(Tile::new("Data written", v, "over its lifetime"));
    }
    if let Some(v) = lifetime(0xF2, "Data Units Read") {
        life.push(Tile::new("Data read", v, "over its lifetime"));
    }
    if disk.size > 0 {
        let sub = match disk.rpm {
            Some(rpm) => format!("{} rpm", num(rpm as i64)),
            None => kind_label(disk),
        };
        let mut t = Tile::new("Capacity", fmt_size_dec(disk.size), &sub);
        t.optional = true;
        life.push(t);
    }
    life.truncate(6);
    tiles.extend(life);
    drop_half_row(tiles)
}

/// Windows' reliability counters as tiles, for a drive without a SMART table.
fn windows_tiles(w: &WinReliability, disk: &DiskInfo) -> Vec<Tile> {
    let mut tiles = Vec::new();
    for (label, v, tip) in [
        ("Read errors", w.read_errors_uncorrected, "Read errors the drive could not correct"),
        ("Write errors", w.write_errors_uncorrected, "Write errors the drive could not correct"),
    ] {
        if let Some(v) = v {
            let mut t = Tile::new(label, num(v as i64), "uncorrected");
            t.tip = tip.into();
            t.status = (v > 0).then_some(Status::Crit);
            tiles.push(t);
        }
    }
    if let Some(wear) = w.wear {
        let mut t = Tile::new("Wear", format!("{wear} %"), "of the rated life used");
        t.status = (wear >= 90).then_some(Status::Warn);
        tiles.push(t);
    }
    if let Some(h) = w.power_on_hours {
        tiles.push(Tile::new("Powered on", format!("{} h", num(h as i64)), &age_text(h as i64)));
    }
    if let Some(c) = w.start_stop_cycles {
        tiles.push(Tile::new("Power cycles", num(c as i64), "times turned on"));
    }
    if let Some(t) = w.temperature {
        tiles.push(Tile::new("Temperature", fmt_temp(Some(t as f32)), "right now"));
    }
    if let Some(t) = w.temperature_max {
        tiles.push(Tile::new("Highest temperature", fmt_temp(Some(t as f32)), "recorded by the drive"));
    }
    if disk.size > 0 {
        let mut t = Tile::new("Capacity", fmt_size_dec(disk.size), &kind_label(disk));
        t.optional = true;
        tiles.push(t);
    }
    drop_half_row(tiles)
}

/// With an odd number of tiles the last row would be half empty: the optional one (the capacity, already in the card
/// header) goes then.
fn drop_half_row(mut tiles: Vec<Tile>) -> Vec<Tile> {
    if tiles.len() % 2 == 1 {
        if let Some(i) = tiles.iter().rposition(|t| t.optional) {
            tiles.remove(i);
        }
    }
    tiles
}

/// The verdict in words, as the original writes it; at most three names, the full lists are in the tooltip.
fn verdict_text(count: usize, v: &Verdict, unsafe_shutdowns: Option<i64>) -> String {
    if v.level == Level::Good {
        // the original writes "Worth knowing:" once for the shutdowns and again for the notes; one clause reads better
        let mut known: Vec<String> = unsafe_shutdowns.filter(|u| *u > 0).map(|u| format!("{} unsafe shutdowns (power lost while running)", num(u))).into_iter().collect();
        known.extend(v.notes.iter().take(3).cloned());
        let mut s = format!("All {count} values are within limits.");
        if !known.is_empty() {
            s.push_str(&format!(" Worth knowing: {}.", known.join("; ")));
        }
        s
    } else if v.problems.is_empty() {
        "The drive reports reduced health. Back up important data.".into()
    } else {
        let more = if v.problems.len() > 3 { "…" } else { "" };
        format!("Values that need attention: {}{more}. Back up important data.", v.problems.iter().take(3).cloned().collect::<Vec<_>>().join(", "))
    }
}

/// One row of the attribute table.
#[derive(Clone, Debug, PartialEq)]
struct AttrRow {
    id: String,
    name: String,
    value: String,
    worst: String,
    limit: String,
    raw: String,
    light: Light,
    meaning: String,
}

/// The table rows: the ATA attributes, or the NVMe health log (which has no value / worst / limit columns).
fn attr_rows(ds: &DriveSmart) -> Vec<AttrRow> {
    if ds.report.is_nvme() && !ds.nvme_rows.is_empty() {
        return ds
            .nvme_rows
            .iter()
            .map(|r| AttrRow { id: format!("0x{:02X}", r.id), name: r.name.clone(), value: String::new(), worst: String::new(), limit: String::new(), raw: r.raw.clone(), light: r.light, meaning: r.desc.clone() })
            .collect();
    }
    ds.report
        .attrs
        .iter()
        .map(|a| AttrRow {
            id: format!("0x{:02X}", a.id),
            name: a.name.clone(),
            value: a.current.to_string(),
            worst: a.worst.to_string(),
            limit: a.threshold.to_string(),
            raw: a.raw_str.clone(),
            light: a.light(),
            meaning: a.friendly(),
        })
        .collect()
}

// ───────────────────────────── Space usage model ─────────────────────────────

/// What a folder holds, by its path (the original's SpaceClassifier.FolderKind).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Media,
    Downloads,
    Programs,
    Games,
    Windows,
    Safe,
    Other,
}

const KINDS: [Kind; 7] = [Kind::Media, Kind::Downloads, Kind::Programs, Kind::Games, Kind::Windows, Kind::Safe, Kind::Other];

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Media => "Documents & media",
            Kind::Downloads => "Downloads",
            Kind::Programs => "Programs & app data",
            Kind::Games => "Games",
            Kind::Windows => "Windows",
            Kind::Safe => "Safe to remove",
            Kind::Other => "Other",
        }
    }

    /// Block fill, block edge, inner block fill and legend swatch, from the original's map palette.
    fn colors(self, dark: bool) -> [Color32; 4] {
        let h = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
        let c = match (self, dark) {
            (Kind::Media, false) => [0xFDF0E3, 0xF0C9A0, 0xF8E0C7, 0xEE9B55],
            (Kind::Media, true) => [0x3A2A1C, 0x6E4A2B, 0x4A3523, 0xC8834A],
            (Kind::Downloads, false) => [0xE8EEFB, 0xB9C9EE, 0xD6E1F8, 0x6F8FE0],
            (Kind::Downloads, true) => [0x1F2A44, 0x3C5288, 0x283656, 0x5D7FD6],
            (Kind::Programs, false) => [0xFDF6DC, 0xECD796, 0xF6ECC4, 0xD4B44A],
            (Kind::Programs, true) => [0x33301B, 0x6A5F2C, 0x403B22, 0xBFA444],
            (Kind::Games, false) => [0xEFEAFD, 0xCDC1F5, 0xE1D8FB, 0x9A86EA],
            (Kind::Games, true) => [0x2A2444, 0x514487, 0x352D57, 0x8C7AE0],
            (Kind::Windows, false) => [0xF1F2F4, 0xD9DCE1, 0xE4E6EA, 0x9AA1AB],
            (Kind::Windows, true) => [0x24272D, 0x3A3F48, 0x2C3037, 0x6B717B],
            (Kind::Safe, false) => [0xE6F5EC, 0x8FCCA6, 0xD3ECDC, 0x46A86A],
            (Kind::Safe, true) => [0x17301F, 0x2F7A4B, 0x1E3D28, 0x46C07A],
            (Kind::Other, false) => [0xF4F5F7, 0xDDE0E5, 0xE8EAEE, 0xB9BEC7],
            (Kind::Other, true) => [0x22262C, 0x373C45, 0x2A2E35, 0x5B616B],
        };
        c.map(h)
    }
}

const GAME_MARKS: [&str; 10] = ["\\steamapps\\", "\\steam\\", "\\epic games\\", "\\xboxgames\\", "\\riot games\\", "\\games\\", "\\gog galaxy\\", "\\ubisoft\\", "\\ea games\\", "\\battle.net\\"];

fn is_safe_folder(p: &str) -> bool {
    p.contains("\\appdata\\local\\temp")
        || p.ends_with("\\windows\\temp")
        || p.contains("\\windows\\temp\\")
        || p.contains("\\softwaredistribution\\download")
        || p.ends_with("\\cache")
        || p.contains("\\cache\\cache_data")
        || p.ends_with("\\code cache")
        || p.contains("\\cache2")
        || p.contains("\\$recycle.bin")
}

fn folder_kind(path: &str) -> Kind {
    let p = format!("{}\\", path.to_lowercase());
    let t = p.trim_end_matches('\\');
    if is_safe_folder(t) {
        Kind::Safe
    } else if GAME_MARKS.iter().any(|m| p.contains(m)) {
        Kind::Games
    } else if p.contains("\\downloads\\") {
        Kind::Downloads
    } else if ["\\videos\\", "\\pictures\\", "\\music\\", "\\documents\\", "\\desktop\\", "\\onedrive", "\\dcim\\"].iter().any(|m| p.contains(m)) {
        Kind::Media
    } else if p.contains("\\program files") || p.contains("\\programdata\\") || p.contains("\\appdata\\") {
        Kind::Programs
    } else if p.len() >= 3 && p[1..].starts_with(":\\windows\\") {
        Kind::Windows
    } else {
        Kind::Other
    }
}

/// The worst width/height ratio of a row of areas laid along a side of length `side`.
fn worst_ratio(row: &[f64], side: f64) -> f64 {
    let sum: f64 = row.iter().sum();
    let max = row.iter().copied().fold(0.0, f64::max);
    let min = row.iter().copied().fold(f64::INFINITY, f64::min);
    if sum <= 0.0 || min <= 0.0 {
        return f64::INFINITY;
    }
    let (s2, w2) = (sum * sum, side * side);
    (w2 * max / s2).max(s2 / (w2 * min))
}

/// A squarified treemap: one rectangle per size (largest first works best), together filling `area`, each as close to
/// a square as the sizes allow. Sizes of zero get an empty rectangle.
fn squarify(sizes: &[f64], area: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::from_min_size(area.min, vec2(0.0, 0.0)); sizes.len()];
    let total: f64 = sizes.iter().filter(|s| **s > 0.0).sum();
    if total <= 0.0 || area.width() <= 0.0 || area.height() <= 0.0 {
        return out;
    }
    let scale = (area.width() as f64 * area.height() as f64) / total;
    let items: Vec<(usize, f64)> = sizes.iter().enumerate().filter(|(_, s)| **s > 0.0).map(|(i, s)| (i, s * scale)).collect();
    let mut free = area;
    let mut i = 0;
    while i < items.len() {
        let side = free.width().min(free.height()) as f64;
        let mut j = i + 1;
        let mut best = worst_ratio(&items[i..j].iter().map(|x| x.1).collect::<Vec<_>>(), side);
        while j < items.len() {
            let next = worst_ratio(&items[i..=j].iter().map(|x| x.1).collect::<Vec<_>>(), side);
            if next > best {
                break;
            }
            best = next;
            j += 1;
        }
        let row_sum: f64 = items[i..j].iter().map(|x| x.1).sum();
        // the last row takes what is left, so rounding never leaves a gap
        let last = j == items.len();
        if free.width() >= free.height() {
            let w = if last { free.width() } else { (row_sum / free.height() as f64) as f32 };
            let mut y = free.top();
            for (k, (idx, a)) in items[i..j].iter().enumerate() {
                let h = if k + 1 == j - i { free.bottom() - y } else { (*a / w as f64) as f32 };
                out[*idx] = Rect::from_min_size(pos2(free.left(), y), vec2(w, h));
                y += h;
            }
            free = Rect::from_min_max(pos2(free.left() + w, free.top()), free.max);
        } else {
            let h = if last { free.height() } else { (row_sum / free.width() as f64) as f32 };
            let mut x = free.left();
            for (k, (idx, a)) in items[i..j].iter().enumerate() {
                let w = if k + 1 == j - i { free.right() - x } else { (*a / h as f64) as f32 };
                out[*idx] = Rect::from_min_size(pos2(x, free.top()), vec2(w, h));
                x += w;
            }
            free = Rect::from_min_max(pos2(free.left(), free.top() + h), free.max);
        }
        i = j;
    }
    out
}

// ───────────────────────────── the page ─────────────────────────────

impl Page {
    fn poll_jobs(&mut self, ctx: &egui::Context, cx: &mut Cx) {
        if let Some((idx, j)) = &self.speed_job {
            if let Some(r) = j.take() {
                if let Some(e) = &r.error {
                    cx.toast(Status::Warn, e.clone());
                } else if !r.cancelled {
                    cx.toast(Status::Ok, "Speed test finished");
                }
                self.speed.insert(*idx, r);
                self.speed_job = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if let Some(j) = &self.space_job {
            if let Some(r) = j.take() {
                self.space = Some(r);
                self.space_job = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    /// The tabs on the left, the Windows disk tools on the right (in the original's header).
    fn top_row(&mut self, ui: &mut Ui, cx: &mut Cx) {
        ui.horizontal(|ui| {
            tab_strip(ui, &mut self.tab);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, "Disk Management").on_hover_text("Create, delete and resize partitions (Windows' own tool)").clicked() && !crate::util::launch("diskmgmt.msc", "") {
                    cx.toast(Status::Warn, "Disk Management could not be opened.");
                }
                if widgets::button(ui, "🗑 Clean up").on_hover_text("Opens Tools, where the temporary files are cleaned up").clicked() {
                    *cx.nav = Some(PageId::Tools);
                }
            });
        });
    }

    // ───────────────────────────── Overview ─────────────────────────────

    fn overview(&mut self, ui: &mut Ui, cx: &mut Cx, inv: &Inventory, disks: &[DiskInfo], smart: Option<&SmartScan>, live: &Live) {
        let missing = disks.iter().any(|d| smart.and_then(|s| s.for_disk(d.index)).is_none_or(|x| !x.report.has_data()));
        if missing {
            widgets::card(ui, |ui| {
                widgets::card_header(ui, "shield_checkmark", "Drive health (SMART)", None);
                smart_missing(ui, cx, smart);
            });
            ui.add_space(GAP);
        }
        // the widest value of all cards, so their columns line up
        let meta_w = disks.iter().flat_map(|d| meta_rows(d).map(|(_, v)| text_width(ui, &v, theme::bold(12.5)))).fold(0.0, f32::max).min(280.0);
        for (i, d) in disks.iter().enumerate() {
            let slot = Slot { number: i + 1, total: disks.len(), meta_w };
            ui.push_id(("drive", d.index), |ui| self.drive_card(ui, cx, d, slot, smart, live));
            ui.add_space(GAP);
        }
        self.maintenance_row(ui, cx, inv, disks);
    }

    fn drive_card(&mut self, ui: &mut Ui, cx: &Cx, d: &DiskInfo, Slot { number, total, meta_w: val_w }: Slot, smart: Option<&SmartScan>, live: &Live) {
        let pal = p();
        // one drive gets a taller chart, as the original lets it grow into the free height
        let chart_h: f32 = if total == 1 { 220.0 } else { 96.0 };
        let ds = smart.and_then(|s| s.for_disk(d.index)).filter(|x| x.report.has_data());
        let win = smart.and_then(|s| s.windows_for(d.index));
        let is_hdd = d.kind == "HDD" || d.rpm.is_some();
        let facts = ds.map(|x| facts_from_smart(x, is_hdd)).or_else(|| win.map(|w| facts_from_windows(w, is_hdd)));
        let parts: Vec<&PartitionInfo> = d.partitions.iter().filter(|x| x.size > 0).collect();
        let shown_parts = parts.len().min(4);

        const HEAD_H: f32 = 40.0;
        const PART_H: f32 = 50.0;
        const PIC_W: f32 = 188.0;
        const SIDE_W: f32 = 210.0;
        let body_h = (shown_parts as f32 * PART_H + if parts.len() > 4 { 18.0 } else { 0.0 }).max(128.0);
        let side_h = 128.0;
        let act_h = (18.0 + chart_h).max(side_h);
        let band_h = match &facts {
            Some(f) => band_height(f),
            None => 22.0,
        };
        let height = HEAD_H + 14.0 + body_h + 14.0 + act_h + 16.0 + band_h + 16.0;
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        paint_box(ui, rect);
        let painter = ui.painter().clone();
        let left = rect.left() + PAD;
        let right = rect.right() - PAD;

        // ── the title band: which drive, and the letters on it ──
        let head = Rect::from_min_size(rect.min, vec2(width, HEAD_H));
        painter.rect_filled(head.shrink(1.0), CornerRadius { nw: RADIUS - 1, ne: RADIUS - 1, sw: 0, se: 0 }, mix(pal.card, pal.text_dim, if pal.dark { 0.07 } else { 0.05 }));
        painter.hline(head.x_range(), head.bottom(), Stroke::new(1.0, pal.border));
        let badge = Rect::from_min_size(pos2(left, head.center().y - 11.0), vec2(22.0, 22.0));
        painter.rect_filled(badge, CornerRadius::same(5), pal.accent);
        painter.text(badge.center(), Align2::CENTER_CENTER, number.to_string(), theme::bold(12.5), Color32::WHITE);
        let mut chip_x = right;
        let letters: Vec<&PartitionInfo> = parts.iter().copied().filter(|x| !x.letter.is_empty()).take(6).collect();
        for part in letters.iter().rev() {
            let g = spans(ui, &[(part.letter.as_str(), theme::bold(12.5), pal.text), (&format!("  {}", label_or_default(part)), theme::regular(12.5), pal.text_dim)], 220.0);
            let r = Rect::from_min_max(pos2(chip_x - g.size().x - 16.0, head.center().y - 11.0), pos2(chip_x, head.center().y + 11.0));
            if r.left() < left + 300.0 {
                break;
            }
            painter.rect_filled(r, CornerRadius::same(5), mix(pal.card, pal.text_dim, if pal.dark { 0.14 } else { 0.10 }));
            painter.galley(pos2(r.left() + 8.0, r.center().y - g.size().y / 2.0), g, pal.text);
            chip_x = r.left() - 6.0;
        }
        let model = model_of(d);
        let title_w = chip_x - (badge.right() + 10.0) - 12.0;
        let title = if total > 1 {
            spans(ui, &[(&format!("Drive {number} of {total}"), theme::bold(14.0), pal.text), (&format!("   {model}"), theme::regular(14.0), pal.text_dim)], title_w)
        } else {
            text(ui, &model, theme::bold(14.0), pal.text, title_w)
        };
        painter.galley(pos2(badge.right() + 10.0, head.center().y - title.size().y / 2.0), title, pal.text);

        // ── body: picture · name and state · partitions · interface, serial, capacity ──
        let body = Rect::from_min_size(pos2(left, head.bottom() + 14.0), vec2(right - left, body_h));
        let pic = Rect::from_center_size(pos2(body.left() + PIC_W / 2.0 - 6.0, body.center().y), vec2(176.0, 122.0));
        paint_drive_art(ui, pic, d);

        let meta = meta_rows(d);
        let key_w = meta.iter().map(|(k, _)| text_width(ui, k, theme::regular(12.5))).fold(0.0, f32::max) + 12.0;
        let meta_w = key_w + val_w;
        let meta_x = right - meta_w;
        let flex_l = body.left() + PIC_W;
        let flex_w = (meta_x - 20.0 - flex_l).max(200.0);
        let info_w = flex_w * 1.4 / 3.4 - 16.0;
        let parts_x = flex_l + flex_w * 1.4 / 3.4 + 18.0;
        let parts_w = flex_w * 2.0 / 3.4 - 18.0;

        // name, size and state
        let info_x = flex_l + 16.0;
        let info_h = 16.0 + 2.0 + 28.0 + 20.0 + 10.0 + 18.0;
        let mut y = body.center().y - info_h / 2.0;
        let caption = if cx.inv.is_some_and(|inv| is_system(inv, d)) { format!("{} · SYSTEM", kind_label(d)) } else { kind_label(d) };
        painter.galley(pos2(info_x, y), text(ui, &caption, theme::bold(12.0), pal.text_dim, info_w), pal.text_dim);
        y += 18.0;
        let name = text(ui, &model, theme::bold(20.0), pal.text, info_w);
        let name_rect = Rect::from_min_size(pos2(info_x, y), name.size());
        if name.elided {
            hover(ui, name_rect, "st-name", &model);
        }
        painter.galley(name_rect.min, name, pal.text);
        y += 28.0;
        let size_line = if parts.is_empty() { format!("{} · no volumes", fmt_size_dec(d.size)) } else { fmt_size_dec(d.size) };
        painter.galley(pos2(info_x, y), text(ui, &size_line, theme::regular(13.5), pal.text_dim, info_w), pal.text_dim);
        y += 30.0;
        let (st, word) = match ds.map(|x| &x.verdict).filter(|v| v.has_data) {
            Some(v) => (level_status(v.level), v.level.word().to_string()),
            None => windows_status(d),
        };
        paint_mark(ui, pos2(info_x + 7.0, y + 9.0), 14.0, st);
        let word_color = if st == Status::Ok { pal.text } else { st.color() };
        let wg = text(ui, &word, theme::bold(13.5), word_color, info_w - 22.0);
        let word_rect = Rect::from_min_size(pos2(info_x + 20.0, y + 9.0 - wg.size().y / 2.0), wg.size());
        painter.galley(word_rect.min, wg, word_color);
        if !d.health_status.is_empty() {
            hover(ui, word_rect.union(Rect::from_center_size(pos2(info_x + 7.0, y + 9.0), vec2(14.0, 14.0))), "st-word", &format!("Windows status: {}", d.health_status));
        }

        // partitions
        if parts.is_empty() {
            painter.galley(pos2(parts_x, body.center().y - 8.0), text(ui, "No volumes Windows can read (unformatted or other file system).", theme::regular(12.5), pal.text_dim, parts_w), pal.text_dim);
        }
        let parts_h = shown_parts as f32 * PART_H + if parts.len() > 4 { 18.0 } else { 0.0 };
        let mut py = body.center().y - parts_h / 2.0 + 4.0;
        for (j, part) in parts.iter().take(4).enumerate() {
            let used = used_frac(part).filter(|_| part.size as f64 >= 0.5 * GIB);
            let color = used_color(used);
            let hot = used.is_some_and(|u| u >= 0.85);
            let free = match part.free {
                Some(f) => format!("{} free", gb_text(f)),
                None => gb_text(part.size),
            };
            let free_color = if hot { color } else { pal.text };
            let fg = text(ui, &free, theme::bold(15.0), free_color, 160.0);
            let fs = if part.fs.is_empty() { gb_text(part.size) } else { format!("{} · {}", part.fs, gb_text(part.size)) };
            let letter = if part.letter.is_empty() { "—" } else { part.letter.as_str() };
            let line = spans(
                ui,
                &[(letter, theme::bold(17.0), pal.text), (&format!("  {}", label_or_default(part)), theme::regular(15.0), pal.text), (&format!("   {fs}"), theme::regular(13.0), pal.text_dim)],
                parts_w - fg.size().x - 12.0,
            );
            let base = py + 20.0;
            painter.galley(pos2(parts_x, base - line.size().y + 3.0), line, pal.text);
            painter.galley(pos2(parts_x + parts_w - fg.size().x, base - fg.size().y + 2.0), fg, free_color);
            let bar = Rect::from_min_size(pos2(parts_x, py + 28.0), vec2(parts_w, 6.0));
            paint_bar(ui, bar, used.unwrap_or(0.0), color);
            let tip = match (part.free, used) {
                (Some(f), Some(u)) => format!("{letter} {} · {:.0}% full · {} free of {}", label_or_default(part), u * 100.0, fmt_bytes(f), fmt_bytes(part.size)),
                _ => format!("{letter} {} · {}", label_or_default(part), fmt_bytes(part.size)),
            };
            hover(ui, Rect::from_min_max(pos2(parts_x, py), pos2(parts_x + parts_w, bar.bottom() + 2.0)), ("st-part", j), &tip);
            py += PART_H;
        }
        if parts.len() > 4 {
            painter.text(pos2(parts_x, py - 6.0), Align2::LEFT_TOP, format!("+{} more", parts.len() - 4), theme::regular(12.5), pal.text_dim);
        }

        // interface · firmware · serial · capacity
        let meta_h = meta.len() as f32 * 19.0;
        let mut my = body.center().y - meta_h / 2.0;
        for (k, v) in &meta {
            painter.text(pos2(meta_x, my), Align2::LEFT_TOP, *k, theme::regular(12.5), pal.text_dim);
            let g = text(ui, v, theme::bold(12.5), pal.text, val_w);
            let vr = Rect::from_min_size(pos2(meta_x + key_w, my), g.size());
            let tip = if *k == "Capacity" { format!("{} ({})", fmt_size_dec(d.size), fmt_bytes(d.size)) } else { v.clone() };
            if g.elided || *k == "Capacity" {
                hover(ui, vr, ("st-meta", *k), &tip);
            }
            painter.galley(vr.min, g, pal.text);
            my += 19.0;
        }

        // ── activity: this drive's read / write chart, and the values beside it ──
        let act = Rect::from_min_size(pos2(left, body.bottom() + 14.0), vec2(right - left, act_h));
        let chart_w = act.width() - SIDE_W - 16.0;
        painter.text(act.min, Align2::LEFT_TOP, format!("Activity · last {WINDOW} s"), theme::regular(12.5), pal.text_dim);
        let a = self.activity.get(&d.index);
        let (read, write, busy_hist) = match a {
            Some(a) => (a.read.last_n(WINDOW), a.write.last_n(WINDOW), a.busy.last_n(WINDOW)),
            None => (vec![], vec![], vec![]),
        };
        let chart_rect = Rect::from_min_size(pos2(act.left(), act.top() + 18.0), vec2(chart_w, act_h - 18.0));
        {
            let mut cu = child_ui(ui, chart_rect, Layout::top_down(Align::Min));
            widgets::chart(
                &mut cu,
                chart_rect.size(),
                &[Series { data: &read, color: pal.accent, fill: true }, Series { data: &write, color: pal.text_dim, fill: false }],
                &ChartOpts { capacity: WINDOW, min: Some(0.0), fmt: |v| fmt_rate(v as f64), ..Default::default() },
            );
        }
        if read.len() < 3 {
            painter.text(chart_rect.center(), Align2::CENTER_CENTER, "The chart fills while this page is open.", theme::regular(12.0), pal.text_faint);
        }
        let sx = act.right() - SIDE_W;
        painter.vline(sx, act.top()..=act.bottom(), Stroke::new(1.0, pal.border));
        let dl = live.disks.iter().find(|x| x.index == Some(d.index));
        let peak = read.iter().chain(write.iter()).copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
        let busy = dl.map(|x| x.active_pct);
        let rows: [(&str, String, f32, Color32); 5] = [
            ("Read", dl.map(|x| fmt_rate(x.read_bps)).unwrap_or_else(|| "—".into()), 17.0, pal.accent),
            ("Write", dl.map(|x| fmt_rate(x.write_bps)).unwrap_or_else(|| "—".into()), 17.0, pal.text),
            ("Response time", response_text(dl.and_then(|x| x.response_ms)), 14.0, pal.text),
            ("Busy", busy.map(|b| format!("{b:.0} %")).unwrap_or_else(|| "—".into()), 14.0, pal.text),
            ("Peak", if read.is_empty() { "—".into() } else { fmt_rate(peak as f64) }, 13.0, pal.text),
        ];
        let mut ry = act.center().y - side_h / 2.0;
        for (k, v, size, color) in rows {
            let h = size + 9.0;
            painter.text(pos2(sx + 16.0, ry + h - 4.0), Align2::LEFT_BOTTOM, k, theme::regular(12.5), pal.text_dim);
            painter.text(pos2(act.right(), ry + h - 3.0), Align2::RIGHT_BOTTOM, v, theme::bold(size), color);
            ry += h;
            if k == "Busy" {
                paint_bar(ui, Rect::from_min_size(pos2(sx + 16.0, ry + 1.0), vec2(SIDE_W - 16.0, 6.0)), busy.unwrap_or(0.0) / 100.0, pal.accent);
                ry += 12.0;
            }
        }
        if busy_hist.is_empty() && dl.is_none() {
            hover(ui, Rect::from_min_max(pos2(sx, act.top()), act.max), "st-noact", "Windows has no activity counter for this drive.");
        }

        // ── the health strip ──
        let band = Rect::from_min_size(pos2(left, act.bottom() + 16.0), vec2(right - left, band_h));
        let open_smart = match &facts {
            Some(f) => paint_band(ui, band, d, f, ds.map(|x| &x.verdict)),
            None => {
                let reason = no_data_line(cx, smart, d);
                paint_mark(ui, pos2(band.left() + 7.0, band.top() + 10.0), 14.0, Status::Info);
                let g = text(ui, &reason, theme::regular(13.0), pal.text_dim, band.width() - 120.0);
                let gw = g.size().x;
                painter.galley(pos2(band.left() + 22.0, band.top() + 10.0 - g.size().y / 2.0), g, pal.text_dim);
                paint_link(ui, pos2(band.left() + 22.0 + gw + 12.0, band.top() + 2.0), "SMART tab ›", "st-smartlink")
            }
        };
        if open_smart {
            self.selected = Some(d.index);
            self.tab = Tab::Smart;
        }
    }

    /// TRIM and free space, under the drive cards (the original's maintenance row; its file system check is left out).
    fn maintenance_row(&mut self, ui: &mut Ui, cx: &mut Cx, inv: &Inventory, disks: &[DiskInfo]) {
        let pal = p();
        // TRIM lines: the volumes of fixed drives (USB sticks are removable and have no TRIM setting)
        let trim_parts: Vec<(&DiskInfo, &PartitionInfo)> = disks.iter().filter(|d| d.kind != "USB stick").flat_map(|d| d.partitions.iter().filter(|x| !x.letter.is_empty()).map(move |x| (d, x))).collect();
        let full = almost_full(disks);
        // tall enough for the three lines of the free-space card, so both cards end on one line
        let height = (52.0 + trim_parts.len().max(1) as f32 * 21.0).max(140.0);
        let sys = inv.os.system_drive.trim().trim_end_matches('\\').to_string();
        ui.columns(2, |cols| {
            widgets::card_h(&mut cols[0], height, |ui| {
                widgets::card_header(ui, "filter", "TRIM", None);
                ui.add_space(4.0);
                match self.trim.get() {
                    None if self.trim.is_loading() => widgets::loading(ui, "Reading the TRIM setting…"),
                    None => {
                        ui.label(widgets::dim(format!("Cannot query TRIM{}", self.trim.error().map(|e| format!(": {e}")).unwrap_or_default())));
                    }
                    Some(dn) => {
                        for (d, part) in &trim_parts {
                            let (state, line) = trim::describe(&part.fs, d.kind == "HDD" || d.rpm.is_some(), dn);
                            ui.horizontal(|ui| {
                                let c = match state {
                                    TrimState::On => pal.ok,
                                    TrimState::Off => pal.warn,
                                    TrimState::NotApplicable | TrimState::Unknown => pal.text_faint,
                                };
                                let (r, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
                                ui.painter().circle_filled(r.center(), 3.0, c);
                                ui.label(RichText::new(&part.letter).font(theme::bold(12.5)).color(pal.text));
                                ui.label(RichText::new(line).size(12.5).color(pal.text_dim));
                                if state == TrimState::On {
                                    crate::icons::show(ui, "checkmark", 13.0, pal.text_dim);
                                }
                            });
                        }
                        if trim_parts.is_empty() {
                            ui.label(widgets::dim("No volume with a letter."));
                        }
                    }
                }
            });
            widgets::card_h(&mut cols[1], height, |ui| {
                widgets::card_header(ui, "delete", "Free up space", None);
                ui.add_space(4.0);
                let (hint, color, tip) = match full.as_slice() {
                    [] => {
                        let sys_part = disks.iter().flat_map(|d| d.partitions.iter()).find(|x| !sys.is_empty() && x.letter.eq_ignore_ascii_case(&sys));
                        let text = match sys_part.and_then(|x| x.free) {
                            Some(f) => format!("{sys} (Windows) has {} free. Nothing to do right now.", gb_text(f)),
                            None => "No drive is close to full. Nothing to do right now.".into(),
                        };
                        (text, pal.text_dim, String::new())
                    }
                    list => {
                        let text = if list.len() == 1 { format!("{} is almost full", list[0].0) } else { format!("{} drives are almost full", list.len()) };
                        let worst = list[0].1;
                        let tip = list.iter().take(5).map(|(l, u, f)| format!("{l} {:.0}% full · {} free", u * 100.0, gb_text(*f))).collect::<Vec<_>>().join("\n") + "\nWindows slows down when the system drive is almost full.";
                        (text, if worst >= 0.95 { pal.crit } else { pal.warn }, tip)
                    }
                };
                let r = ui.add(egui::Label::new(RichText::new(hint).size(13.5).color(color)).wrap());
                if !tip.is_empty() {
                    r.on_hover_text(tip);
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::button(ui, "Space usage").on_hover_text("Which folders use the most space").clicked() {
                        if let Some((l, _, _)) = full.first() {
                            self.space_volume = l.clone();
                        }
                        self.tab = Tab::Space;
                    }
                    if widgets::button(ui, "Disk Cleanup").on_hover_text("Windows' own clean-up tool").clicked() && !crate::util::launch("cleanmgr.exe", "") {
                        cx.toast(Status::Warn, "Disk Cleanup could not be opened.");
                    }
                    if widgets::button(ui, "Storage settings").on_hover_text("Windows Settings › Storage").clicked() && !crate::util::open("ms-settings:storagesense") {
                        cx.toast(Status::Warn, "Storage settings could not be opened.");
                    }
                });
            });
        });
    }

    // ───────────────────────────── SMART ─────────────────────────────

    fn smart_tab(&mut self, ui: &mut Ui, cx: &mut Cx, disks: &[DiskInfo], smart: Option<&SmartScan>, live: &Live) {
        self.all_drives_card(ui, live);
        ui.add_space(GAP);
        let Some(d) = disks.iter().find(|x| Some(x.index) == self.selected).cloned() else { return };
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Drive:").size(14.0).color(p().text_dim));
                drive_picker(ui, "st-smart-drive", disks, &mut self.selected);
                if cx.smart.is_loading() {
                    widgets::spinner(ui);
                } else if widgets::icon_button(ui, "arrow_sync", "Refresh", p().text).on_hover_text("Read SMART again (e.g. after plugging in a drive)").clicked() {
                    cx.reload_smart(ui.ctx());
                }
                ui.add_space(14.0);
                let id_line = [d.serial.trim().to_string(), d.device_path.trim().to_string()].into_iter().filter(|s| !s.is_empty() && s != "—").collect::<Vec<_>>().join("  ·  ");
                if !id_line.is_empty() && ui.add(egui::Label::new(RichText::new(&id_line).size(13.5).color(p().text_dim)).truncate().sense(Sense::click())).on_hover_text("Click to copy").clicked() {
                    ui.ctx().copy_text(id_line.clone());
                    cx.toast(Status::Ok, "Copied to the clipboard.");
                }
            });
        });
        ui.add_space(GAP);
        let ds = smart.and_then(|s| s.for_disk(d.index)).filter(|x| x.report.has_data());
        let win = smart.and_then(|s| s.windows_for(d.index));
        let width = ui.available_width();
        let left_w = (width / 3.4).clamp(290.0, 560.0);
        let right_w = width - left_w - GAP;
        ui.horizontal_top(|ui| {
            // the gap between the columns is exactly GAP; the cards inside keep the normal spacing
            let spacing = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(vec2(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                ui.set_width(left_w);
                verdict_card(ui, cx, &d, ds, win, smart);
            });
            ui.add_space(GAP);
            ui.allocate_ui_with_layout(vec2(right_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                ui.set_width(right_w);
                attributes_card(ui, cx, ds, win, smart);
            });
        });
    }

    /// The original's "Disk activity · All drives" card at the top of SMART.
    fn all_drives_card(&mut self, ui: &mut Ui, live: &Live) {
        let pal = p();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                crate::icons::show(ui, "pulse", 18.0, pal.accent);
                ui.label(RichText::new("Disk activity").font(theme::bold(16.0)).color(pal.text));
                ui.label(RichText::new("All drives").size(13.0).color(pal.text_dim));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    widgets::segmented(ui, &mut self.all_window, &[(60, "60s"), (300, "5m")]);
                    ui.add_space(10.0);
                    for (label, color) in [("write", pal.text_dim), ("read", pal.accent)] {
                        ui.label(RichText::new(label).size(12.5).color(pal.text_dim));
                        let (r, _) = ui.allocate_exact_size(vec2(14.0, 10.0), Sense::hover());
                        ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(14.0, 3.0)), CornerRadius::same(1), color);
                        ui.add_space(6.0);
                    }
                });
            });
            ui.add_space(6.0);
            let w = ui.available_width();
            let (rect, _) = ui.allocate_exact_size(vec2(w, 78.0), Sense::hover());
            let side = 250.0;
            let chart_rect = Rect::from_min_max(rect.min, pos2(rect.right() - side - 16.0, rect.bottom()));
            let read = live.history.disk_read.last_n(self.all_window);
            let write = live.history.disk_write.last_n(self.all_window);
            {
                let mut cu = child_ui(ui, chart_rect, Layout::top_down(Align::Min));
                widgets::chart(
                    &mut cu,
                    chart_rect.size(),
                    &[Series { data: &read, color: pal.accent, fill: true }, Series { data: &write, color: pal.text_dim, fill: false }],
                    &ChartOpts { capacity: self.all_window, min: Some(0.0), fmt: |v| fmt_rate(v as f64), ..Default::default() },
                );
            }
            let sx = rect.right() - side;
            let painter = ui.painter();
            painter.vline(sx, rect.y_range(), Stroke::new(1.0, pal.border));
            let rows: [(&str, String, f32, Color32); 3] = [
                ("Read", fmt_rate(live.disk_read_bps), 20.0, pal.accent),
                ("Write", fmt_rate(live.disk_write_bps), 20.0, pal.text),
                ("Response time", response_text(live.disk_response_ms), 15.0, pal.text),
            ];
            let mut y = rect.top() + 2.0;
            for (k, v, size, color) in rows {
                let h = size + 6.0;
                let kr = painter.text(pos2(sx + 16.0, y + h - 3.0), Align2::LEFT_BOTTOM, k, theme::regular(12.5), pal.text_dim);
                painter.text(pos2(kr.right() + 8.0, y + h - 1.0), Align2::LEFT_BOTTOM, v, theme::bold(size), color);
                y += h;
            }
        });
    }

    // ───────────────────────────── Benchmark ─────────────────────────────

    fn speed_tab(&mut self, ui: &mut Ui, disks: &[DiskInfo]) {
        let pal = p();
        let Some(d) = disks.iter().find(|x| Some(x.index) == self.selected).cloned() else { return };
        let letter = d.partitions.iter().map(|x| x.letter.clone()).find(|l| !l.is_empty());
        let dir: Option<PathBuf> = letter.as_deref().map(diskbench::test_dir_for);
        let free = dir.as_deref().and_then(diskbench::free_space);
        let enough = free.is_none_or(|f| f > (768u64 << 20));
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Drive:").size(14.0).color(pal.text_dim));
                drive_picker(ui, "st-bench-drive", disks, &mut self.selected);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some((_, j)) = &self.speed_job {
                        if widgets::primary_button(ui, "■ Stop").clicked() {
                            j.cancel();
                        }
                    } else {
                        let can = dir.is_some() && enough;
                        let r = ui.add_enabled_ui(can, |ui| widgets::primary_button(ui, "▶ Start Benchmark")).inner;
                        let r = if dir.is_none() {
                            r.on_disabled_hover_text("This drive has no partition with a letter — there is nowhere to put the test file.")
                        } else if !enough {
                            r.on_disabled_hover_text("Not enough free space for the 512 MB test file.")
                        } else {
                            r
                        };
                        if r.clicked() {
                            if let Some(dir) = dir.clone() {
                                let plan = diskbench::Plan::standard(dir);
                                self.speed_job = Some((d.index, Job::spawn(ui.ctx(), move |jc| diskbench::run(&plan, &|| jc.cancelled(), &|f, s| jc.progress(f, s)))));
                            }
                        }
                    }
                    if let Some(f) = free {
                        ui.add_space(10.0);
                        ui.label(widgets::faint(format!("{} free on {}", fmt_bytes(f), letter.as_deref().unwrap_or(""))));
                    }
                });
            });
        });
        ui.add_space(GAP);
        let about = match &dir {
            Some(dir) => format!("Writes a 512 MB temporary file in {} (deleted at the end), reads it back, then reads 4 KB blocks at random for 4 s.", dir.display()),
            None => "This drive has no partition with a letter — there is nowhere to put the test file.".into(),
        };
        if let Some((idx, j)) = &self.speed_job {
            let (frac, msg) = j.progress();
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::spinner(ui);
                    ui.label(RichText::new(if *idx == d.index { "Testing this drive" } else { "Testing another drive" }).font(theme::bold(15.0)).color(pal.text));
                });
                ui.add_space(6.0);
                widgets::progress(ui, frac, &msg);
                ui.add_space(4.0);
                ui.label(widgets::faint(&about));
            });
            ui.add_space(GAP);
        }
        match self.speed.get(&d.index) {
            Some(r) => speed_results(ui, r, &about),
            None if self.speed_job.is_none() => {
                widgets::card(ui, |ui| {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        crate::icons::show(ui, "flash", 34.0, mix(pal.card, pal.text_dim, 0.5));
                        ui.add_space(10.0);
                        ui.label(RichText::new("No benchmark results yet").font(theme::bold(17.0)).color(pal.text));
                        ui.add_space(4.0);
                        ui.label(RichText::new("Run a full benchmark to see sequential read/write speed for this drive.").size(12.5).color(pal.text_dim));
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(RichText::new(&about).size(12.0).color(pal.text_faint)).wrap());
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            let w = 16.0 + 6.0 + text_width(ui, "Use the Start Benchmark button above", theme::bold(12.5));
                            ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                            crate::icons::show(ui, "chevron_up", 14.0, pal.text_dim);
                            ui.label(RichText::new("Use the Start Benchmark button above").font(theme::bold(12.5)).color(pal.text_dim));
                        });
                    });
                    ui.add_space(40.0);
                });
            }
            None => {}
        }
    }

    // ───────────────────────────── Space usage ─────────────────────────────

    fn space_tab(&mut self, ui: &mut Ui, inv: &Inventory) {
        let pal = p();
        let mut parts: Vec<PartitionInfo> = inv.disks.iter().flat_map(|d| d.partitions.iter()).filter(|x| !x.letter.is_empty()).cloned().collect();
        parts.sort_by(|a, b| a.letter.cmp(&b.letter));
        if parts.is_empty() {
            widgets::card(ui, |ui| {
                ui.label(widgets::dim("No partition with a letter was found."));
            });
            return;
        }
        if !parts.iter().any(|x| x.letter == self.space_volume) {
            self.space_volume = parts[0].letter.clone();
        }
        let busy = self.space_job.is_some();
        let scan = self.space.as_ref().filter(|s| s.root.to_string_lossy().to_ascii_uppercase().starts_with(&self.space_volume.to_ascii_uppercase()));
        let progress = self.space_job.as_ref().map(|j| j.progress());

        // ── the partitions, the state, Scan / Stop ──
        let mut start = false;
        let mut stop = false;
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Partition:").size(14.0).color(pal.text_dim));
                ui.add_space(4.0);
                for part in &parts {
                    if partition_chip(ui, part, part.letter == self.space_volume, !busy) {
                        self.space_volume = part.letter.clone();
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if busy {
                        stop = widgets::primary_button(ui, "■ Stop").clicked();
                    } else {
                        start = widgets::primary_button(ui, "Scan").on_hover_text("Reads folder sizes only — nothing is changed").clicked();
                    }
                    ui.add_space(10.0);
                    let status = match (&progress, scan) {
                        (Some((frac, msg)), _) => scan_status(*frac, msg),
                        (None, Some(s)) => format!(
                            "{}: {} counted in {:.0} s{}{}",
                            s.root.display(),
                            fmt_bytes(s.counted()),
                            s.secs,
                            if s.skipped > 0 { format!(" · {} folder(s) skipped (no access)", s.skipped) } else { String::new() },
                            if s.cancelled { " · cancelled, partial result" } else { "" }
                        ),
                        (None, None) => "Reads folder sizes only — nothing is changed. Folders without access and links (junctions) are skipped.".into(),
                    };
                    ui.add(egui::Label::new(RichText::new(status).size(12.5).color(pal.text_dim)).truncate());
                });
            });
        });
        if stop {
            if let Some(j) = &self.space_job {
                j.cancel();
            }
        }
        ui.add_space(GAP);

        // ── the totals ──
        let part = parts.iter().find(|x| x.letter == self.space_volume).cloned().unwrap_or_default();
        let (total, free) = match scan {
            Some(s) => (s.total.unwrap_or(part.size), s.free.or(part.free)),
            None => (part.size, part.free),
        };
        let used = free.map(|f| total.saturating_sub(f));
        let hidden = scan.filter(|s| !s.cancelled).and_then(|s| used.map(|u| u.saturating_sub(s.counted())));
        let kpis: [(&str, String, String, Option<Status>); 4] = [
            ("Free space", free.map(gb_text).unwrap_or_else(|| "—".into()), format!("of {}", gb_text(total)), None),
            ("Used", used.map(gb_text).unwrap_or_else(|| "—".into()), used.map(|u| format!("{:.0} %", u as f64 / total.max(1) as f64 * 100.0)).unwrap_or_default(), used.map(|u| u as f64 / total.max(1) as f64).filter(|u| *u >= 0.85).map(|u| if u >= 0.95 { Status::Crit } else { Status::Warn })),
            match scan {
                Some(s) => ("Scanned", gb_text(s.counted()), format!("in {:.0} s", s.secs), None),
                None => ("Scanned", "not yet".into(), used.map(|u| format!("{} used", gb_text(u))).unwrap_or_default(), None),
            },
            match hidden {
                Some(h) => ("Not in readable folders", gb_text(h), "page file, restore points, system".into(), None),
                None => ("Not in readable folders", "—".into(), "after the scan".into(), None),
            },
        ];
        kpi_card(ui, &kpis);
        ui.add_space(GAP);

        // ── the map and the list ──
        let width = ui.available_width();
        let list_w = 380.0;
        let map_w = width - list_w - GAP;
        let rows = scan.map(|s| s.folders.iter().filter(|f| f.bytes > 0).take(25).count() + usize::from(s.root_files_bytes > 0)).unwrap_or(0);
        let list_need = 70.0 + rows as f32 * 34.0 + 70.0;
        let room = ui.clip_rect().bottom() - ui.cursor().top() - 16.0;
        let height = room.max(380.0).max(list_need);
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let map_rect = Rect::from_min_size(rect.min, vec2(map_w, height));
        let list_rect = Rect::from_min_size(pos2(rect.right() - list_w, rect.top()), vec2(list_w, height));
        if self.map_card(ui, map_rect, scan, progress.as_ref(), busy) {
            start = true;
        }
        list_card(ui, list_rect, scan);

        if start && !busy {
            let root = PathBuf::from(format!("{}\\", self.space_volume.trim_end_matches('\\')));
            self.space = None;
            self.space_job = Some(Job::spawn(ui.ctx(), move |jc| space::scan(&root, &|| jc.cancelled(), &|f, s| jc.progress(f, s.to_string()))));
        }
    }

    /// The folder map: blocks sized by space, each folder's subfolders inside it. Returns true when "Scan drive" was
    /// pressed in the empty state.
    fn map_card(&self, ui: &mut Ui, rect: Rect, scan: Option<&SpaceScan>, progress: Option<&(f32, String)>, busy: bool) -> bool {
        let pal = p();
        paint_box(ui, rect);
        let painter = ui.painter().clone();
        let inner = rect.shrink2(vec2(16.0, 14.0));
        painter.text(inner.min, Align2::LEFT_TOP, "Folders", theme::bold(17.0), pal.text);
        painter.text(inner.min + vec2(0.0, 24.0), Align2::LEFT_TOP, "Sized by space used. Click a block to open it in Explorer.", theme::regular(12.5), pal.text_dim);
        let legend_h = 24.0;
        let map = Rect::from_min_max(pos2(inner.left(), inner.top() + 54.0), pos2(inner.right(), inner.bottom() - legend_h - 6.0));
        let mut clicked = false;
        if let (true, Some((frac, msg))) = (busy, progress) {
            // what is happening, large enough to see: a status line alone made the page look frozen
            let c = map.center();
            crate::icons::paint(ui, Rect::from_center_size(c - vec2(0.0, 60.0), vec2(28.0, 28.0)), "search", pal.accent);
            painter.text(c - vec2(0.0, 26.0), Align2::CENTER_CENTER, "Scanning the drive…", theme::bold(17.0), pal.text);
            let bar = Rect::from_center_size(c + vec2(0.0, 2.0), vec2(380.0_f32.min(map.width() - 20.0), 6.0));
            paint_bar(ui, bar, *frac, pal.accent);
            painter.text(c + vec2(0.0, 24.0), Align2::CENTER_CENTER, scan_status(*frac, msg), theme::regular(12.5), pal.text_dim);
            let hint = wrapped(ui, "On a large drive this can take a minute. The page keeps working; Stop ends the scan.", theme::regular(12.0), pal.text_dim, 380.0);
            painter.galley(pos2(c.x - hint.size().x / 2.0, c.y + 40.0), hint, pal.text_dim);
        } else if let Some(s) = scan {
            let kinds = paint_treemap(ui, map, s);
            let mut x = inner.left();
            let y = inner.bottom() - legend_h / 2.0;
            for k in KINDS.iter().filter(|k| kinds.contains(k)) {
                let sw = Rect::from_center_size(pos2(x + 5.0, y), vec2(10.0, 10.0));
                painter.rect_filled(sw, CornerRadius::same(3), k.colors(pal.dark)[3]);
                let r = painter.text(pos2(x + 16.0, y), Align2::LEFT_CENTER, k.name(), theme::regular(12.0), pal.text_dim);
                x = r.right() + 16.0;
            }
        } else {
            let c = map.center();
            painter.text(c - vec2(0.0, 40.0), Align2::CENTER_CENTER, "See what fills the drive", theme::bold(17.0), pal.text);
            let d = wrapped(ui, "Scan the drive to see which folders use the most space. Folders without access are skipped.", theme::regular(12.5), pal.text_dim, 380.0);
            let text_bottom = c.y - 22.0 + d.size().y;
            painter.galley(pos2(c.x - d.size().x / 2.0, c.y - 22.0), d, pal.text_dim);
            let br = Rect::from_min_size(pos2(c.x - 65.0, text_bottom + 14.0), vec2(130.0, 32.0));
            let mut cu = child_ui(ui, br, Layout::centered_and_justified(egui::Direction::LeftToRight));
            clicked = widgets::primary_button(&mut cu, "Scan drive").clicked();
        }
        clicked
    }
}

/// The tabs, with the original's icons.
fn tab_strip(ui: &mut Ui, current: &mut Tab) {
    let pal = p();
    egui::Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (tab, label, icon, _) in TABS {
                    let sel = *current == tab;
                    let color = if sel { pal.text } else { pal.text_dim };
                    let rt = if sel { RichText::new(label).font(theme::bold(13.5)).color(color) } else { RichText::new(label).size(13.5).color(color) };
                    let b = match crate::icons::image(icon, 14.0, color) {
                        Some(img) => egui::Button::image_and_text(img, rt),
                        None => egui::Button::new(rt),
                    }
                    .fill(if sel { pal.card } else { Color32::TRANSPARENT })
                    .stroke(if sel { Stroke::new(1.0, pal.border) } else { Stroke::NONE })
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(0.0, 28.0));
                    if ui.add(b).clicked() {
                        *current = tab;
                    }
                }
            });
        });
}

fn drive_picker(ui: &mut Ui, id: &str, disks: &[DiskInfo], selected: &mut Option<u32>) {
    let name = |d: &DiskInfo| {
        let letters: Vec<&str> = d.partitions.iter().map(|x| x.letter.as_str()).filter(|l| !l.is_empty()).collect();
        if letters.is_empty() { model_of(d) } else { format!("{} · {}", model_of(d), letters.join(" ")) }
    };
    let current = disks.iter().find(|d| Some(d.index) == *selected).map(name).unwrap_or_default();
    egui::ComboBox::from_id_salt(id).width(300.0).height(400.0).selected_text(RichText::new(current).size(14.0).color(p().text)).show_ui(ui, |ui| {
        widgets::soft_selection(ui);
        for d in disks {
            ui.selectable_value(selected, Some(d.index), name(d));
        }
    });
}

/// "Drive health (SMART)": why there is no SMART table, and what to do about it. Shown once per tab.
fn smart_missing(ui: &mut Ui, cx: &mut Cx, smart: Option<&SmartScan>) {
    let elevated = cx.inv.map(|i| i.elevated).unwrap_or_else(crate::util::is_elevated);
    // from the last scan (no PATH search on the UI thread); unknown until a scan exists
    let have_ctl = smart.is_none_or(|s| s.smartctl.is_some());
    if !elevated {
        ui.horizontal_wrapped(|ui| {
            widgets::status_text(ui, Status::Warn, "SMART needs administrator rights.");
            if widgets::button(ui, "🛡 Run as administrator").clicked() && crate::util::restart_elevated() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
    if !have_ctl {
        ui.horizontal_wrapped(|ui| {
            widgets::status_text(ui, Status::Info, "smartctl was not found.");
            ui.label(widgets::dim("Install smartmontools from"));
            ui.hyperlink_to("smartmontools.org", "https://www.smartmontools.org/");
            ui.label(widgets::dim("or set its path in"));
            if ui.link("Settings → smartctl path").clicked() {
                *cx.nav = Some(PageId::Settings);
            }
        });
    }
    if let Some(s) = smart {
        // the "smartctl not found" message is already explained above
        for e in s.errors.iter().filter(|e| have_ctl || !e.contains("smartctl")).take(3) {
            ui.label(widgets::faint(e));
        }
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if cx.smart.is_loading() {
            widgets::loading(ui, "Reading SMART…");
        } else if widgets::button(ui, "↻ Re-read SMART").clicked() {
            cx.reload_smart(ui.ctx());
        }
    });
}

/// One honest line on a drive card without health data: why it has none.
fn no_data_line(cx: &Cx, smart: Option<&SmartScan>, d: &DiskInfo) -> String {
    let elevated = cx.inv.map(|i| i.elevated).unwrap_or(false);
    if smart.is_none() && cx.smart.is_loading() {
        return "Reading SMART…".into();
    }
    if !elevated {
        return "No health details: SMART and Windows' reliability counters need administrator rights.".into();
    }
    match smart {
        Some(s) if s.smartctl.is_none() => "Windows has no reliability counters for this drive, and smartctl was not found.".into(),
        _ if d.kind == "USB stick" => "USB sticks and memory cards have no SMART health data.".into(),
        _ if d.bus == "USB" => "The USB adapter does not pass the drive's health data. Connected directly (SATA / M.2) or through another adapter, it would show.".into(),
        _ => "The drive does not report SMART data here (common for USB sticks and some adapters).".into(),
    }
}

/// The height of a drive card's health strip.
fn band_height(f: &Facts) -> f32 {
    let smart_rows = smart_rows(f).len() as f32;
    let usage_rows = usage_rows(f).len().max(1) as f32;
    (18.0 + 4.0 + smart_rows.max(usage_rows) * 20.0 + 26.0).max(92.0)
}

/// The SMART cell's rows: label, value, problem colour, explanation.
fn smart_rows(f: &Facts) -> Vec<(&'static str, String, Option<Status>, &'static str)> {
    let mut rows = Vec::new();
    if let Some(v) = f.read_errors {
        rows.push(("Read errors", num(v), (v > 0).then_some(Status::Crit), "Data the drive could not read back. Anything above 0 means a backup is urgent."));
    }
    if let Some(v) = f.write_errors {
        rows.push(("Write errors", num(v), (v > 0).then_some(Status::Crit), "Data the drive could not write and could not correct."));
    }
    if let Some(v) = f.replaced {
        rows.push(("Replaced sectors", num(v), (v > 0).then_some(Status::Warn), "Damaged areas the drive replaced with spare ones. A growing number is a warning sign."));
    } else if let Some(s) = &f.spare_left {
        rows.push(("Spare left", s.clone(), None, "Reserve blocks still available to replace worn ones."));
    }
    if let Some(v) = f.pending.filter(|v| *v > 0) {
        rows.push(("Unstable sectors", num(v), Some(Status::Warn), "Areas the drive could not read and will check again."));
    }
    if let Some(v) = f.unsafe_shutdowns {
        rows.push(("Unsafe shutdowns", num(v), None, "Times the power was cut while the drive was running (power loss, holding the power button). Not an error by itself."));
    }
    rows
}

fn usage_rows(f: &Facts) -> Vec<(&'static str, String, &'static str)> {
    let mut rows = Vec::new();
    if let Some(w) = &f.written {
        rows.push(("Data written", w.clone(), ""));
    }
    if let Some(r) = &f.read {
        rows.push(("Data read", r.clone(), ""));
    }
    if let Some(h) = f.hours.filter(|h| *h > 0) {
        rows.push(("Powered on", powered_on_text(h), "Total time the drive has been running, not its age."));
    }
    if let Some(c) = f.cycles {
        rows.push(("Times turned on", num(c), ""));
    }
    if f.source == Source::Windows {
        if let Some(w) = f.wear {
            rows.push(("Wear", format!("{w} %"), "Share of the rated life used, as Windows reports it."));
        }
    }
    rows
}

/// The strip under a drive's activity: health, temperature, SMART in short, usage. Returns true when its link to the
/// SMART tab was clicked.
fn paint_band(ui: &Ui, area: Rect, d: &DiskInfo, f: &Facts, verdict: Option<&Verdict>) -> bool {
    let pal = p();
    let painter = ui.painter();
    let cw = area.width() / 4.0;
    let cell = |i: usize| {
        let x = area.left() + i as f32 * cw;
        let inset = if i == 0 { 0.0 } else { 18.0 };
        Rect::from_min_max(pos2(x + inset, area.top()), pos2(x + cw - 14.0, area.bottom()))
    };
    for i in 1..4 {
        painter.vline(area.left() + i as f32 * cw, (area.top() + 2.0)..=(area.bottom() - 2.0), Stroke::new(1.0, pal.border));
    }
    let key = |r: Rect, s: &str| {
        painter.text(r.min, Align2::LEFT_TOP, s, theme::regular(12.5), pal.text_dim);
    };
    let row = |r: Rect, y: f32, label: &str, value: &str, color: Color32| {
        painter.text(pos2(r.left(), y + 10.0), Align2::LEFT_CENTER, label, theme::regular(12.5), pal.text_dim);
        painter.text(pos2(r.right(), y + 10.0), Align2::RIGHT_CENTER, value, theme::bold(13.5), color);
    };

    // 1. health: the dial and the state in one word
    let c0 = cell(0);
    let dial = Rect::from_min_size(pos2(c0.left(), c0.top() + (c0.height() - 88.0).min(4.0)), vec2(98.0, 88.0));
    let (status_key, word, st) = match verdict.filter(|v| v.has_data) {
        Some(v) => {
            widgets::paint_ring(ui, dial, (v.percent > 0).then(|| v.percent as f32 / 100.0), &if v.percent > 0 { v.percent.to_string() } else { "—".into() }, if v.percent > 0 { "%" } else { "" }, if v.is_life_left { "life left" } else { "health" }, 1.01);
            ("Status", v.level.word().to_string(), level_status(v.level))
        }
        None => {
            widgets::paint_ring(ui, dial, None, "—", "", "no data", 1.01);
            let (st, _) = windows_status(d);
            ("Windows status", if d.health_status.is_empty() { "—".into() } else { d.health_status.clone() }, st)
        }
    };
    let tx = dial.right() + 12.0;
    let tw = c0.right() - tx;
    painter.text(pos2(tx, dial.center().y - 22.0), Align2::LEFT_TOP, status_key, theme::regular(12.5), pal.text_dim);
    let word_color = match st {
        Status::Ok | Status::Warn | Status::Crit => st.color(),
        _ => pal.text,
    };
    painter.galley(pos2(tx, dial.center().y - 4.0), text(ui, &word, theme::bold(26.0), word_color, tw), word_color);
    let tip = match verdict.filter(|v| v.has_data) {
        Some(v) if v.problems.is_empty() => format!("All {} SMART values within limits", f.count),
        Some(v) => format!("{} of {} values need attention\n• {}", v.problems.len(), f.count, v.problems.join("\n• ")),
        None => "From Windows' reliability counters; there is no SMART table for this drive.".into(),
    };
    hover(ui, c0, "st-band-health", &tip);

    // 2. temperature: the value, the zone and a bar on the drive type's scale
    let c1 = cell(1);
    key(c1, "Temperature");
    match f.temp {
        Some(t) => {
            let (warn, crit, scale) = temp_zone(f.is_hdd);
            let color = if t >= crit { pal.crit } else if t >= warn { pal.warn } else { pal.text };
            painter.text(pos2(c1.left(), c1.top() + 22.0), Align2::LEFT_TOP, fmt_temp(Some(t as f32)), theme::bold(26.0), color);
            let zone = if t >= crit { "Too hot" } else if t >= warn { "Warm" } else { "Normal" };
            let zone_color = if t >= warn { color } else { pal.text_dim };
            painter.galley(pos2(c1.left(), c1.top() + 56.0), text(ui, &format!("{zone} · normal below {}", fmt_temp(Some(warn as f32))), theme::regular(12.5), zone_color, c1.width()), zone_color);
            let bar = Rect::from_min_size(pos2(c1.left(), c1.top() + 78.0), vec2(c1.width(), 5.0));
            paint_bar(ui, bar, (t / scale) as f32, if t >= warn { color } else { pal.accent });
            let mut tip = format!("Scale 0–{}", fmt_temp(Some(scale as f32)));
            if let Some(m) = f.temp_max {
                tip.push_str(&format!("\nHighest recorded by the drive: {}", fmt_temp(Some(m as f32))));
            }
            hover(ui, c1, "st-band-temp", &tip);
        }
        None => {
            painter.text(pos2(c1.left(), c1.top() + 22.0), Align2::LEFT_TOP, "—", theme::bold(26.0), pal.text);
            painter.text(pos2(c1.left(), c1.top() + 56.0), Align2::LEFT_TOP, "Not reported by the drive", theme::regular(12.5), pal.text_dim);
        }
    }

    // 3. SMART in short, with the way to the full table
    let c2 = cell(2);
    key(c2, if f.source == Source::Smart { "SMART" } else { "Windows counters" });
    let mut y = c2.top() + 20.0;
    for (j, (label, value, st, tip)) in smart_rows(f).into_iter().enumerate() {
        row(c2, y, label, &value, st.map(|s| s.color()).unwrap_or(pal.text));
        hover(ui, Rect::from_min_size(pos2(c2.left(), y), vec2(c2.width(), 20.0)), ("st-band-smart", j), tip);
        y += 20.0;
    }
    let link = if f.source == Source::Smart { format!("All {} values ›", f.count) } else { "Details ›".into() };
    let clicked = paint_link(ui, pos2(c2.left(), y + 6.0), &link, "st-band-link");

    // 4. usage: data written / read, hours, starts
    let c3 = cell(3);
    key(c3, "Usage");
    let mut y = c3.top() + 20.0;
    let rows = usage_rows(f);
    if rows.is_empty() {
        painter.text(pos2(c3.left(), y + 4.0), Align2::LEFT_TOP, "Not reported by the drive", theme::regular(12.5), pal.text_dim);
    }
    for (j, (label, value, tip)) in rows.into_iter().enumerate() {
        row(c3, y, label, &value, pal.text);
        if !tip.is_empty() {
            hover(ui, Rect::from_min_size(pos2(c3.left(), y), vec2(c3.width(), 20.0)), ("st-band-usage", j), tip);
        }
        y += 20.0;
    }
    clicked
}

/// Volumes at least 85 % full (and at least half a GiB, so small system partitions never count), fullest first:
/// letter, used share, free bytes.
fn almost_full(disks: &[DiskInfo]) -> Vec<(String, f32, u64)> {
    let mut v: Vec<(String, f32, u64)> = disks
        .iter()
        .flat_map(|d| d.partitions.iter())
        .filter(|x| !x.letter.is_empty() && x.size as f64 >= 0.5 * GIB)
        .filter_map(|x| Some((x.letter.clone(), used_frac(x)?, x.free?)))
        .filter(|(_, u, _)| *u >= 0.85)
        .collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v
}

/// A small picture of the drive by its type: an M.2 stick, a 2.5" SSD, a hard disk, a USB stick or an enclosure.
fn paint_drive_art(ui: &Ui, r: Rect, d: &DiskInfo) {
    let pal = p();
    let painter = ui.painter();
    let metal = mix(pal.card, pal.text_dim, if pal.dark { 0.42 } else { 0.30 });
    let edge = mix(pal.card, pal.text, if pal.dark { 0.55 } else { 0.45 });
    let dark = Color32::from_rgb(0x1f, 0x29, 0x37);
    match d.kind.as_str() {
        "NVMe SSD" => {
            let board = Rect::from_center_size(r.center(), vec2(r.width(), r.width() * 24.0 / 80.0));
            painter.rect(board, CornerRadius::same(4), Color32::from_rgb(0x23, 0x27, 0x2e), Stroke::new(1.0, edge), StrokeKind::Inside);
            // the gold contacts and the key notch at the left end, the screw notch at the right
            for k in 0..9 {
                let x = board.left() + 3.0 + k as f32 * 2.6;
                if k == 6 {
                    continue;
                }
                painter.rect_filled(Rect::from_min_size(pos2(x, board.top() + 6.0), vec2(1.6, board.height() - 12.0)), CornerRadius::ZERO, Color32::from_rgb(0xc9, 0xa2, 0x3f));
            }
            painter.circle_filled(pos2(board.right() - 1.0, board.center().y), 5.0, pal.card);
            let chip = |x: f32, w: f32| {
                let c = Rect::from_min_size(pos2(x, board.top() + 8.0), vec2(w, board.height() - 16.0));
                painter.rect(c, CornerRadius::same(2), Color32::from_rgb(0x11, 0x13, 0x17), Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3f, 0x48)), StrokeKind::Inside);
            };
            chip(board.left() + 34.0, 30.0);
            chip(board.left() + 70.0, 36.0);
            chip(board.left() + 112.0, 36.0);
            let label = Rect::from_min_size(pos2(board.left() + 36.0, board.top() + 13.0), vec2(108.0, board.height() - 26.0));
            painter.rect_filled(label, CornerRadius::same(2), pal.accent);
            painter.text(label.center(), Align2::CENTER_CENTER, "NVMe", theme::bold(13.0), Color32::WHITE);
        }
        "HDD" => {
            let case = Rect::from_center_size(r.center(), vec2(r.height() * 1.25, r.height() * 0.96));
            painter.rect(case, CornerRadius::same(10), metal, Stroke::new(1.5, edge), StrokeKind::Inside);
            let c = pos2(case.left() + case.width() * 0.44, case.center().y);
            let rad = case.height() * 0.38;
            painter.circle(c, rad, mix(metal, pal.text, 0.18), Stroke::new(1.0, edge));
            painter.circle_stroke(c, rad * 0.62, Stroke::new(1.0, mix(metal, pal.text, 0.30)));
            painter.circle_filled(c, rad * 0.14, edge);
            let pivot = pos2(case.right() - 16.0, case.bottom() - 18.0);
            painter.line_segment([pivot, c + vec2(rad * 0.35, rad * 0.25)], Stroke::new(4.0, edge));
            painter.circle_filled(pivot, 6.0, edge);
        }
        "USB stick" => {
            let body = Rect::from_center_size(r.center() - vec2(12.0, 0.0), vec2(r.width() * 0.62, r.height() * 0.40));
            painter.rect(body, CornerRadius::same(8), dark, Stroke::new(1.0, edge), StrokeKind::Inside);
            let plug = Rect::from_min_size(pos2(body.right() - 2.0, body.center().y - body.height() * 0.32), vec2(34.0, body.height() * 0.64));
            painter.rect(plug, CornerRadius::same(2), metal, Stroke::new(1.0, edge), StrokeKind::Inside);
            for k in 0..2 {
                painter.rect_filled(Rect::from_min_size(pos2(plug.left() + 10.0 + k as f32 * 12.0, plug.center().y - 3.0), vec2(6.0, 6.0)), CornerRadius::ZERO, dark);
            }
            painter.circle_filled(pos2(body.left() + 14.0, body.center().y), 3.0, pal.accent);
        }
        "External drive" => {
            let case = Rect::from_center_size(r.center(), vec2(r.width() * 0.62, r.height() * 0.92));
            painter.rect(case, CornerRadius::same(12), dark, Stroke::new(1.5, edge), StrokeKind::Inside);
            painter.circle_filled(pos2(case.center().x, case.bottom() - 14.0), 3.0, pal.accent);
            painter.text(case.center(), Align2::CENTER_CENTER, "USB", theme::bold(15.0), mix(dark, Color32::WHITE, 0.7));
        }
        _ => {
            // a 2.5" SSD, as the original draws it: a metal case, a dark label with the "SSD" band and a barcode
            let case = Rect::from_center_size(r.center(), vec2(r.width() * 0.86, r.height() * 0.92));
            painter.rect(case, CornerRadius::same(10), metal, Stroke::new(1.5, edge), StrokeKind::Inside);
            let label = case.shrink2(vec2(14.0, 14.0));
            painter.rect_filled(label, CornerRadius::same(5), dark);
            let band = Rect::from_min_size(label.min + vec2(8.0, 10.0), vec2(label.width() - 16.0, label.height() * 0.42));
            painter.rect_filled(band, CornerRadius::same(3), pal.accent);
            painter.text(pos2(band.left() + 8.0, band.center().y), Align2::LEFT_CENTER, "SSD", theme::bold(band.height() * 0.62), Color32::WHITE);
            let base = label.bottom() - 10.0;
            painter.hline((label.left() + 10.0)..=(label.left() + label.width() * 0.45), base - 6.0, Stroke::new(2.0, mix(dark, Color32::WHITE, 0.6)));
            for k in 0..12 {
                let x = label.right() - 12.0 - k as f32 * 3.0;
                let w = if k % 3 == 0 { 2.0 } else { 1.0 };
                painter.line_segment([pos2(x, base - 16.0), pos2(x, base)], Stroke::new(w, mix(dark, Color32::WHITE, 0.75)));
            }
        }
    }
}

/// The verdict card of the SMART tab: the dial and the verdict in words, the tiles, the serial and the connection.
fn verdict_card(ui: &mut Ui, cx: &Cx, d: &DiskInfo, ds: Option<&DriveSmart>, win: Option<&WinReliability>, smart: Option<&SmartScan>) {
    let pal = p();
    widgets::card(ui, |ui| {
        let w = ui.available_width();
        let verdict = ds.map(|x| &x.verdict).filter(|v| v.has_data);
        let (st, word) = match (verdict, win) {
            (Some(v), _) => (level_status(v.level), v.level.word().to_string()),
            (None, Some(_)) => (Status::Info, "Windows counters".to_string()),
            (None, None) => (Status::Idle, "No data".to_string()),
        };
        let tiles = match (ds, win) {
            (Some(x), _) => smart_tiles(x, d),
            (None, Some(wr)) => windows_tiles(wr, d),
            _ => Vec::new(),
        };
        let (text_s, tip) = match ds.filter(|_| verdict.is_some()) {
            Some(x) => {
                let count = x.report.attrs.len() + x.nvme_rows.len();
                let unsafe_n = attr(&x.report.attrs, &[0xC0, 0xAE]).map(|a| a.raw).or(x.report.nvme.as_ref().and_then(|n| n.unsafe_shutdowns));
                let v = &x.verdict;
                let mut tip = Vec::new();
                if !v.problems.is_empty() {
                    tip.push(format!("Needs attention:\n• {}", v.problems.join("\n• ")));
                }
                if !v.notes.is_empty() {
                    tip.push(format!("Worth knowing:\n• {}", v.notes.join("\n• ")));
                }
                if !x.score_notes.is_empty() {
                    tip.push(format!("Score: {}", x.score_notes));
                }
                (verdict_text(count, v, unsafe_n), tip.join("\n\n"))
            }
            None if win.is_some() => ("No SMART table for this drive: Windows' own reliability counters are shown instead.".to_string(), String::new()),
            None => (no_data_line(cx, smart, d), String::new()),
        };

        // heights first, so the card is laid out in one pass
        let dial_w = 112.0;
        let body_w = w - dial_w - 14.0;
        let para = wrapped(ui, &text_s, theme::regular(13.5), pal.text_dim, body_w);
        let dial_row = para.size().y.max(101.0);
        let tile_h = if tiles.iter().any(|t| !t.sub.is_empty()) { 66.0 } else { 50.0 };
        let tile_rows = tiles.len().div_ceil(2) as f32;
        let tiles_h = if tiles.is_empty() { 0.0 } else { tile_rows * (tile_h + 8.0) + 4.0 };
        let height = 30.0 + dial_row + 10.0 + tiles_h + 56.0;
        let (rect, _) = ui.allocate_exact_size(vec2(w, height), Sense::hover());
        let painter = ui.painter().clone();

        // header: the drive and its state
        let status_g = text(ui, &word, theme::bold(13.5), if st == Status::Ok { pal.text } else { st.color() }, 160.0);
        let status_x = rect.right() - status_g.size().x;
        paint_mark(ui, pos2(status_x - 12.0, rect.top() + 10.0), 14.0, st);
        painter.galley(pos2(status_x, rect.top() + 10.0 - status_g.size().y / 2.0), status_g, pal.text);
        crate::icons::paint(ui, Rect::from_min_size(rect.min + vec2(0.0, 1.0), vec2(18.0, 18.0)), "shield", pal.accent);
        let title = format!("{} · {}", model_of(d), kind_label(d));
        let tg = text(ui, &title, theme::bold(15.0), pal.text, status_x - 24.0 - rect.left() - 30.0);
        let tr = Rect::from_min_size(pos2(rect.left() + 28.0, rect.top() + 10.0 - tg.size().y / 2.0), tg.size());
        if tg.elided {
            hover(ui, tr, "st-v-title", &title);
        }
        painter.galley(tr.min, tg, pal.text);

        // the dial and the verdict in words
        let top = rect.top() + 30.0;
        let dial = Rect::from_min_size(pos2(rect.left(), top + (dial_row - 101.0) / 2.0), vec2(dial_w, 101.0));
        match verdict {
            Some(v) if v.percent > 0 => widgets::paint_ring(ui, dial, Some(v.percent as f32 / 100.0), &v.percent.to_string(), "%", if v.is_life_left { "life left" } else { "health" }, 1.01),
            _ => widgets::paint_ring(ui, dial, None, "—", "", if win.is_some() { "no SMART" } else { "no data" }, 1.01),
        }
        let pr = Rect::from_min_size(pos2(dial.right() + 14.0, top + (dial_row - para.size().y) / 2.0), para.size());
        painter.galley(pr.min, para, pal.text_dim);
        if !tip.is_empty() {
            hover(ui, pr, "st-v-text", &tip);
        }

        // the tiles, two per row
        let tw = (w - 8.0) / 2.0;
        let ty = top + dial_row + 10.0;
        for (i, t) in tiles.iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.left() + (i % 2) as f32 * (tw + 8.0), ty + (i / 2) as f32 * (tile_h + 8.0)), vec2(tw, tile_h));
            painter.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, pal.border), StrokeKind::Inside);
            painter.galley(pos2(r.left() + 11.0, r.top() + 8.0), text(ui, &t.label, theme::regular(12.5), pal.text_dim, tw - 22.0), pal.text_dim);
            let vc = t.status.map(|s| s.color()).unwrap_or(pal.text);
            let vg = text(ui, &t.value, theme::bold(18.0), vc, tw - 22.0);
            painter.galley(pos2(r.left() + 11.0, r.top() + 25.0), vg, vc);
            if !t.sub.is_empty() {
                painter.galley(pos2(r.left() + 11.0, r.top() + 47.0), text(ui, &t.sub, theme::regular(11.5), pal.text_dim, tw - 22.0), pal.text_dim);
            }
            if !t.tip.is_empty() {
                hover(ui, r, ("st-tile", i), &t.tip);
            }
        }

        // serial number and connection, in the footer band
        let fy = rect.bottom() - 48.0;
        painter.hline(rect.x_range(), fy, Stroke::new(1.0, pal.border));
        let half = w / 2.0;
        let connection = if d.bus.is_empty() { kind_label(d) } else { d.bus.clone() };
        for (k, (label, value)) in [("Serial number", or_dash(&d.serial)), ("Connection", or_dash(&connection))].iter().enumerate() {
            let x = rect.left() + k as f32 * half + if k == 0 { 0.0 } else { 14.0 };
            if k > 0 {
                painter.vline(rect.left() + half, (fy + 8.0)..=(rect.bottom() - 2.0), Stroke::new(1.0, pal.border));
            }
            painter.text(pos2(x, fy + 10.0), Align2::LEFT_TOP, *label, theme::regular(12.5), pal.text_dim);
            let g = text(ui, value, theme::bold(13.5), pal.text, half - 20.0);
            let vr = Rect::from_min_size(pos2(x, fy + 27.0), g.size());
            if g.elided {
                hover(ui, vr, ("st-v-foot", k), value);
            }
            painter.galley(vr.min, g, pal.text);
        }
    });
}

/// The full attribute table, or Windows' counters and why SMART is missing.
fn attributes_card(ui: &mut Ui, cx: &mut Cx, ds: Option<&DriveSmart>, win: Option<&WinReliability>, smart: Option<&SmartScan>) {
    let pal = p();
    widgets::card(ui, |ui| {
        let rows = ds.map(attr_rows).unwrap_or_default();
        let sub = if rows.is_empty() { "Values reported by the drive".to_string() } else { format!("{} values", rows.len()) };
        widgets::card_header_sub(ui, "list", "All attributes", &sub);
        if smart.is_none() && cx.smart.is_loading() {
            widgets::loading(ui, "Reading SMART…");
            return;
        }
        if rows.is_empty() {
            if let Some(w) = win {
                ui.add_space(4.0);
                ui.label(RichText::new("Windows' own reliability counters (no SMART table):").size(13.5).color(pal.text));
                ui.add_space(2.0);
                win_counters(ui, w);
                ui.add_space(8.0);
            }
            smart_missing(ui, cx, smart);
            return;
        }
        let nvme = rows.iter().all(|r| r.value.is_empty());
        let w = ui.available_width();
        // the original's column widths; NVMe readings have no value / worst / limit
        let fixed: Vec<(&str, f32)> = if nvme { vec![("ID", 58.0), ("Raw", 120.0), ("Status", 90.0)] } else { vec![("ID", 58.0), ("Value", 58.0), ("Worst", 58.0), ("Limit", 58.0), ("Raw", 110.0), ("Status", 90.0)] };
        let star = (w - fixed.iter().map(|c| c.1).sum::<f32>()).max(360.0);
        let attr_w = (star * 1.6 / 4.0).max(200.0);
        let mean_w = (star - attr_w).max(160.0);
        let mut cols: Vec<(&str, f32)> = Vec::new();
        for (name, cw) in &fixed {
            cols.push((name, *cw));
            if *name == "ID" {
                cols.push(("Attribute", attr_w));
            }
        }
        cols.push(("What it means", mean_w));
        let xs: Vec<f32> = cols.iter().scan(0.0, |x, c| {
            let at = *x;
            *x += c.1;
            Some(at)
        }).collect();
        let col = |name: &str| cols.iter().position(|c| c.0 == name).map(|i| (xs[i], cols[i].1));

        let (hr, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
        for (i, (name, _)) in cols.iter().enumerate() {
            ui.painter().text(pos2(hr.left() + xs[i] + 4.0, hr.center().y), Align2::LEFT_CENTER, *name, theme::bold(12.5), pal.text);
        }
        ui.painter().hline(hr.x_range(), hr.bottom(), Stroke::new(1.0, pal.border));
        ui.spacing_mut().item_spacing.y = 0.0;
        for r in &rows {
            let (ax, aw) = col("Attribute").unwrap_or((0.0, 200.0));
            let (mx, mw) = col("What it means").unwrap_or((0.0, 200.0));
            let name_g = wrapped(ui, &r.name, theme::bold(13.5), pal.text, (aw - 30.0).min(260.0));
            let mean_g = wrapped(ui, &r.meaning, theme::regular(13.0), pal.text, mw - 10.0);
            let h = name_g.size().y.max(mean_g.size().y) + 20.0;
            let (rr, _) = ui.allocate_exact_size(vec2(w, h.max(40.0)), Sense::hover());
            let painter = ui.painter();
            let tint = match r.light {
                Light::Red => Some(pal.crit),
                Light::Amber => Some(pal.warn),
                Light::Green | Light::Gray => None,
            };
            if let Some(c) = tint {
                painter.rect_filled(rr, CornerRadius::ZERO, mix(pal.card, c, 0.07));
            }
            let cy = rr.center().y;
            let st = light_status(r.light);
            let cell = |name: &str, s: &str, font: FontId, color: Color32| {
                if let Some((x, cw)) = col(name) {
                    let g = text(ui, s, font, color, cw - 8.0);
                    painter.galley(pos2(rr.left() + x + 4.0, cy - g.size().y / 2.0), g, color);
                }
            };
            cell("ID", &r.id, theme::regular(13.5), pal.text);
            paint_mark(ui, pos2(rr.left() + ax + 4.0 + 6.5, cy), 13.0, st);
            painter.galley(pos2(rr.left() + ax + 24.0, cy - name_g.size().y / 2.0), name_g, pal.text);
            cell("Value", &r.value, theme::regular(13.5), pal.text);
            cell("Worst", &r.worst, theme::regular(13.5), pal.text);
            cell("Limit", &r.limit, theme::regular(13.5), pal.text);
            cell("Raw", &r.raw, theme::regular(13.5), pal.text);
            // the original's two words; a row without a verdict (gray) gets neither
            let (word, color) = match r.light {
                Light::Green => ("OK", pal.ok),
                Light::Amber | Light::Red => ("WARNING", st.color()),
                Light::Gray => ("—", pal.text_dim),
            };
            cell("Status", word, theme::bold(13.5), color);
            painter.galley(pos2(rr.left() + mx + 4.0, cy - mean_g.size().y / 2.0), mean_g, pal.text);
            painter.hline(rr.x_range(), rr.bottom() - 0.5, Stroke::new(1.0, mix(pal.card, pal.border, 0.7)));
            if let Some((x, cw)) = col("Raw") {
                if text_width(ui, &r.raw, theme::regular(13.5)) > cw - 8.0 {
                    hover(ui, Rect::from_min_size(pos2(rr.left() + x, rr.top()), vec2(cw, rr.height())), ("st-raw", &r.id), &r.raw);
                }
            }
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(widgets::faint("Green = fine · amber = watch · red = act now."));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !cx.smart.is_loading() && widgets::button(ui, "↻ Re-read SMART").clicked() {
                    cx.reload_smart(ui.ctx());
                }
            });
        });
    });
}

fn win_counters(ui: &mut Ui, w: &WinReliability) {
    let o = |v: Option<u64>| v.map(|x| num(x as i64)).unwrap_or_else(|| "—".into());
    let rows = [
        ("Temperature", fmt_temp(w.temperature.map(|t| t as f32))),
        ("Highest temperature", fmt_temp(w.temperature_max.map(|t| t as f32))),
        ("Wear", w.wear.map(|t| format!("{t} %")).unwrap_or_else(|| "—".into())),
        ("Powered on", w.power_on_hours.map(|h| powered_on_text(h as i64)).unwrap_or_else(|| "—".into())),
        ("Read errors (uncorrected)", o(w.read_errors_uncorrected)),
        ("Write errors (uncorrected)", o(w.write_errors_uncorrected)),
        ("Start / stop cycles", o(w.start_stop_cycles)),
    ];
    widgets::kv_grid(ui, &format!("win-rel-{}", w.disk_index), &rows);
}

/// The speed test's figures, with the benchmark marks.
fn speed_results(ui: &mut Ui, r: &DiskResult, about: &str) {
    let pal = p();
    if let Some(e) = &r.error {
        widgets::note(ui, Status::Warn, e);
        ui.add_space(GAP);
    } else if r.cancelled {
        widgets::note(ui, Status::Info, "Cancelled — the test file was deleted.");
        ui.add_space(GAP);
    }
    let cells = [
        ("Sequential read", r.read_mbps, bs::DISK_SEQ, "Reads the test file from start to end"),
        ("Sequential write", r.write_mbps, bs::DISK_WRITE, "Writes the 512 MB test file"),
        ("4K random read (QD1)", r.rand4k_mbps, bs::DISK_4K, "Reads 4 KB blocks at random places, one at a time — what opening programs feels like"),
    ];
    ui.columns(3, |cols| {
        for (i, (label, v, sc, tip)) in cells.iter().enumerate() {
            widgets::card(&mut cols[i], |ui| {
                ui.label(RichText::new(*label).size(13.0).color(pal.text_dim)).on_hover_text(*tip);
                ui.horizontal(|ui| {
                    ui.label(widgets::big(v.map(|x| if x >= 100.0 { format!("{x:.0}") } else { format!("{x:.1}") }).unwrap_or_else(|| "—".into()), 30.0));
                    ui.label(widgets::dim("MB/s"));
                });
                match v.and_then(|x| mark(x, *sc)) {
                    Some(m) => {
                        ui.label(RichText::new(format!("mark {m:.1} of 10")).color(mark_color(m)).font(theme::bold(13.5)));
                    }
                    None => {
                        ui.label(widgets::faint("no mark"));
                    }
                }
            });
        }
    });
    ui.add_space(8.0);
    if let Some(iops) = r.rand4k_iops {
        ui.label(widgets::faint(format!("{iops:.0} random reads per second. The marks use the benchmark scale (6 = a decent desktop of a few years ago) and are estimates.")));
    }
    ui.label(widgets::faint(about));
}

/// A partition button: "C: Label · 476 GB", a small bar, the free space. Returns true when it was clicked.
fn partition_chip(ui: &mut Ui, part: &PartitionInfo, selected: bool, enabled: bool) -> bool {
    let pal = p();
    let name = if part.label.trim().is_empty() { part.fs.clone() } else { part.label.trim().to_string() };
    let left = format!("{} {} · {}", part.letter, name, gb_text(part.size));
    let right = part.free.map(|f| format!("{} free", gb_text(f))).unwrap_or_default();
    let lg = text(ui, &left, theme::bold(12.5), pal.text, 240.0);
    let rg = text(ui, &right, theme::regular(12.0), pal.text_dim, 120.0);
    let w = 12.0 + lg.size().x + 10.0 + 44.0 + 10.0 + rg.size().x + 12.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 34.0), if enabled { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();
    let stroke = if selected { Stroke::new(2.0, pal.accent) } else { Stroke::new(1.0, if resp.hovered() && enabled { pal.text_dim } else { pal.border }) };
    painter.rect(r, CornerRadius::same(7), if selected { mix(pal.card, pal.accent, 0.08) } else { pal.card }, stroke, StrokeKind::Inside);
    painter.galley(pos2(r.left() + 12.0, r.center().y - lg.size().y / 2.0), lg.clone(), pal.text);
    let used = used_frac(part);
    let bx = r.left() + 12.0 + lg.size().x + 10.0;
    paint_bar(ui, Rect::from_min_size(pos2(bx, r.center().y - 2.5), vec2(44.0, 5.0)), used.unwrap_or(0.0), used_color(used));
    painter.galley(pos2(bx + 54.0, r.center().y - rg.size().y / 2.0), rg, pal.text_dim);
    let resp = if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    enabled && resp.clicked()
}

/// The totals of the Space usage tab: four cells divided by thin lines.
fn kpi_card(ui: &mut Ui, cells: &[(&str, String, String, Option<Status>)]) {
    let pal = p();
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 78.0), Sense::hover());
    paint_box(ui, rect);
    let inner = rect.shrink2(vec2(PAD, 14.0));
    let cw = inner.width() / cells.len() as f32;
    let painter = ui.painter();
    for (i, (label, value, small, st)) in cells.iter().enumerate() {
        let x = inner.left() + i as f32 * cw + if i == 0 { 0.0 } else { 18.0 };
        if i > 0 {
            painter.vline(inner.left() + i as f32 * cw, inner.y_range(), Stroke::new(1.0, pal.border));
        }
        let mut lx = x;
        if let Some(s) = st {
            paint_mark(ui, pos2(x + 6.5, inner.top() + 8.0), 13.0, *s);
            lx += 19.0;
        }
        painter.text(pos2(lx, inner.top()), Align2::LEFT_TOP, *label, theme::regular(12.5), pal.text_dim);
        let color = st.map(|s| s.color()).unwrap_or(pal.text);
        let vr = painter.text(pos2(x, inner.bottom()), Align2::LEFT_BOTTOM, value, theme::bold(26.0), color);
        let sg = text(ui, small, theme::regular(12.5), pal.text_dim, (x + cw - 24.0 - vr.right() - 8.0).max(20.0));
        painter.galley(pos2(vr.right() + 8.0, inner.bottom() - sg.size().y - 4.0), sg, pal.text_dim);
    }
}

/// The folders as a treemap, each with its subfolders inside; returns the kinds that appear, for the legend.
fn paint_treemap(ui: &Ui, area: Rect, s: &SpaceScan) -> Vec<Kind> {
    let pal = p();
    let painter = ui.painter();
    let mut kinds = Vec::new();
    let folders: Vec<&FolderSize> = s.folders.iter().filter(|f| f.bytes > 0).take(40).collect();
    let mut sizes: Vec<f64> = folders.iter().map(|f| f.bytes as f64).collect();
    if s.root_files_bytes > 0 {
        sizes.push(s.root_files_bytes as f64);
    }
    if sizes.is_empty() {
        painter.text(area.center(), Align2::CENTER_CENTER, "No readable folders on this drive.", theme::regular(13.0), pal.text_dim);
        return kinds;
    }
    let rects = squarify(&sizes, area);
    for (i, r) in rects.iter().enumerate() {
        let r = r.shrink(2.0);
        if r.width() < 4.0 || r.height() < 4.0 {
            continue;
        }
        let Some(f) = folders.get(i) else {
            // the files that sit directly in the root
            let [fill, edge, _, _] = Kind::Other.colors(pal.dark);
            painter.rect(r, CornerRadius::same(6), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
            if !kinds.contains(&Kind::Other) {
                kinds.push(Kind::Other);
            }
            tile_label(ui, r, "Files in the root", s.root_files_bytes);
            hover(ui, r, "st-map-root", &format!("Files directly in {}\n{}", s.root.display(), fmt_bytes(s.root_files_bytes)));
            continue;
        };
        let path = f.path.to_string_lossy().to_string();
        let kind = folder_kind(&path);
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
        let [fill, edge, _, _] = kind.colors(pal.dark);
        painter.rect(r, CornerRadius::same(6), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
        let resp = ui.interact(r, ui.make_persistent_id(("st-map", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let tip = folder_tip(f);
        let resp = resp.on_hover_text(&tip);
        if resp.clicked() {
            crate::util::open(&path);
        }
        tile_label(ui, r, &f.name, f.bytes);
        // the subfolders inside, when the block is big enough to show them
        let inner = Rect::from_min_max(pos2(r.left() + 5.0, r.top() + 36.0), pos2(r.right() - 5.0, r.bottom() - 5.0));
        if inner.width() < 60.0 || inner.height() < 34.0 || f.children.is_empty() {
            continue;
        }
        let kids: Vec<&FolderSize> = f.children.iter().filter(|c| c.bytes as f64 >= f.bytes as f64 * 0.01).take(24).collect();
        // what the shown subfolders leave (files in the folder, small subfolders) keeps its share as empty space
        let rest = f.bytes.saturating_sub(kids.iter().map(|c| c.bytes).sum::<u64>());
        let mut ks: Vec<f64> = kids.iter().map(|c| c.bytes as f64).collect();
        ks.push(rest as f64);
        let krects = squarify(&ks, inner);
        for (k, kr) in krects.iter().enumerate().take(kids.len()) {
            let kr = kr.shrink(1.5);
            if kr.width() < 4.0 || kr.height() < 4.0 {
                continue;
            }
            let c = kids[k];
            let cpath = c.path.to_string_lossy().to_string();
            let ck = folder_kind(&cpath);
            if !kinds.contains(&ck) {
                kinds.push(ck);
            }
            let [_, _, inner_fill, _] = ck.colors(pal.dark);
            let [_, cedge, _, _] = ck.colors(pal.dark);
            painter.rect(kr, CornerRadius::same(4), inner_fill, Stroke::new(1.0, mix(inner_fill, cedge, 0.6)), StrokeKind::Inside);
            if kr.width() > 54.0 && kr.height() > 20.0 {
                let g = text(ui, &c.name, theme::regular(11.5), pal.text, kr.width() - 8.0);
                painter.galley(kr.min + vec2(5.0, 4.0), g, pal.text);
            }
            if kr.width() > 54.0 && kr.height() > 36.0 {
                painter.galley(kr.min + vec2(5.0, 19.0), text(ui, &gb_text(c.bytes), theme::regular(11.0), pal.text_dim, kr.width() - 8.0), pal.text_dim);
            }
            let cresp = ui.interact(kr, ui.make_persistent_id(("st-map", i, k)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(folder_tip(c));
            if cresp.clicked() {
                crate::util::open(&cpath);
            }
        }
    }
    kinds
}

/// "Reading Windows… 45 %"; the folder is unknown until the scan reaches the first one.
fn scan_status(frac: f32, folder: &str) -> String {
    let what = if folder.is_empty() { "the folders" } else { folder };
    format!("Reading {what}… {:.0} %", frac * 100.0)
}

fn folder_tip(f: &FolderSize) -> String {
    let mut t = format!("{}\n{} · {} files", f.path.display(), fmt_bytes(f.bytes), num(f.files as i64));
    if f.skipped > 0 {
        t.push_str(&format!("\n{} subfolder(s) could not be read", f.skipped));
    }
    t.push_str("\nClick to open in Explorer");
    t
}

/// A block's name and size at its top left, when they fit.
fn tile_label(ui: &Ui, r: Rect, name: &str, bytes: u64) {
    let pal = p();
    if r.width() < 40.0 || r.height() < 18.0 {
        return;
    }
    let g = text(ui, name, theme::bold(12.5), pal.text, r.width() - 12.0);
    ui.painter().galley(r.min + vec2(7.0, 5.0), g, pal.text);
    if r.height() >= 34.0 {
        ui.painter().galley(r.min + vec2(7.0, 20.0), text(ui, &gb_text(bytes), theme::regular(11.5), pal.text_dim, r.width() - 12.0), pal.text_dim);
    }
}

/// The biggest folders as a list beside the map: name, files, size and a bar; each opens in Explorer.
fn list_card(ui: &Ui, rect: Rect, scan: Option<&SpaceScan>) {
    let pal = p();
    paint_box(ui, rect);
    let painter = ui.painter();
    let inner = rect.shrink2(vec2(16.0, 14.0));
    painter.text(inner.min, Align2::LEFT_TOP, "Largest folders", theme::bold(17.0), pal.text);
    let Some(s) = scan else {
        painter.text(inner.min + vec2(0.0, 24.0), Align2::LEFT_TOP, "The biggest folders appear here after a scan.", theme::regular(12.5), pal.text_dim);
        return;
    };
    painter.text(inner.min + vec2(0.0, 24.0), Align2::LEFT_TOP, format!("Top-level folders of {}, biggest first.", s.root.display()), theme::regular(12.5), pal.text_dim);
    let maxb = s.folders.first().map(|f| f.bytes).unwrap_or(0).max(s.root_files_bytes).max(1);
    let mut y = inner.top() + 54.0;
    painter.hline(inner.x_range(), y - 6.0, Stroke::new(1.0, pal.border));
    let row = |y: f32, name: &str, files: &str, bytes: u64, color: Color32| {
        let size_g = text(ui, &fmt_bytes(bytes), theme::bold(13.0), pal.text, 90.0);
        let files_g = text(ui, files, theme::regular(11.5), pal.text_dim, 110.0);
        let name_w = inner.width() - size_g.size().x - files_g.size().x - 20.0;
        painter.galley(pos2(inner.left(), y), text(ui, name, theme::regular(13.0), pal.text, name_w), pal.text);
        painter.galley(pos2(inner.right() - size_g.size().x, y), size_g.clone(), pal.text);
        painter.galley(pos2(inner.right() - size_g.size().x - 10.0 - files_g.size().x, y + 1.5), files_g, pal.text_dim);
        paint_bar(ui, Rect::from_min_size(pos2(inner.left(), y + 20.0), vec2(inner.width(), 4.0)), bytes as f32 / maxb as f32, color);
    };
    for (i, f) in s.folders.iter().filter(|f| f.bytes > 0).take(25).enumerate() {
        let path = f.path.to_string_lossy().to_string();
        let swatch = folder_kind(&path).colors(pal.dark)[3];
        row(y, &f.name, &format!("{} files", num(f.files as i64)), f.bytes, swatch);
        let r = Rect::from_min_size(pos2(inner.left(), y - 4.0), vec2(inner.width(), 32.0));
        let resp = ui.interact(r, ui.make_persistent_id(("st-list", i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(folder_tip(f));
        if resp.clicked() {
            crate::util::open(&path);
        }
        y += 34.0;
    }
    if s.root_files_bytes > 0 {
        row(y, "(files in the root)", "", s.root_files_bytes, pal.text_faint);
        y += 34.0;
    }
    let mut notes = Vec::new();
    if let (Some(t), Some(f)) = (s.total, s.free) {
        let hidden = t.saturating_sub(f).saturating_sub(s.counted());
        if hidden > (1u64 << 30) && !s.cancelled {
            notes.push(format!("{} is not in any readable folder — usually the page file, hibernation file, restore points and system folders (visible as administrator).", fmt_bytes(hidden)));
        }
    }
    if s.cancelled {
        notes.push("Cancelled — the sizes are a partial result.".into());
    }
    for n in notes {
        let g = wrapped(ui, &n, theme::regular(12.0), pal.text_faint, inner.width());
        let h = g.size().y;
        if y + h > inner.bottom() {
            break;
        }
        painter.galley(pos2(inner.left(), y + 4.0), g, pal.text_faint);
        y += h + 6.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::smart::{self as ls, DriveInput};

    fn drive(json: &str) -> DriveSmart {
        let report = ls::parse_smartctl_json(json).unwrap();
        let nvme_rows = ls::nvme_rows(&report);
        let (score, score_notes) = ls::health_score(&report.attrs, 100);
        let verdict = ls::verdict_of(&DriveInput { is_hdd: report.is_hdd(), health_percent: score, attrs: &report.attrs, nvme_rows: &nvme_rows, predicts_failure: report.passed == Some(false) });
        DriveSmart { disk_index: Some(0), device: "/dev/sda".into(), report, nvme_rows, score, score_notes, verdict }
    }

    const NVME: &str = r#"{"smartctl":{"exit_status":0},"device":{"name":"/dev/sda","type":"nvme"},"model_name":"Example NVMe 1TB",
        "serial_number":"X1","firmware_version":"V1","user_capacity":{"bytes":1024209543168},"smart_status":{"passed":true},
        "nvme_smart_health_information_log":{"critical_warning":0,"temperature":38,"available_spare":100,"available_spare_threshold":10,
        "percentage_used":7,"data_units_read":2000000,"data_units_written":3000000,"power_cycles":500,"power_on_hours":1200,
        "unsafe_shutdowns":20,"media_errors":0,"num_err_log_entries":5,"warning_temp_time":12,"critical_comp_time":0}}"#;

    const ATA: &str = r#"{"device":{"name":"/dev/sdb","type":"sat"},"model_name":"Example HDD","rotation_rate":7200,
        "smart_status":{"passed":true},"temperature":{"current":35},"power_on_time":{"hours":4321},"power_cycle_count":987,
        "ata_smart_attributes":{"table":[
          {"id":5,"name":"Reallocated_Sector_Ct","value":200,"worst":200,"thresh":140,"flags":{"prefailure":true},"raw":{"value":0,"string":"0"}},
          {"id":9,"name":"Power_On_Hours","value":100,"worst":100,"thresh":0,"flags":{"prefailure":false},"raw":{"value":4321,"string":"4321"}},
          {"id":12,"name":"Power_Cycle_Count","value":100,"worst":100,"thresh":0,"flags":{"prefailure":false},"raw":{"value":987,"string":"987"}},
          {"id":192,"name":"Power-Off_Retract_Count","value":100,"worst":100,"thresh":0,"flags":{"prefailure":false},"raw":{"value":57,"string":"57"}},
          {"id":197,"name":"Current_Pending_Sector","value":200,"worst":200,"thresh":0,"flags":{"prefailure":false},"raw":{"value":2,"string":"2"}},
          {"id":241,"name":"Total_LBAs_Written","value":100,"worst":100,"thresh":0,"flags":{"prefailure":false},"raw":{"value":31250000000,"string":"31250000000"}}]}}"#;

    fn disk(kind: &str, size: u64) -> DiskInfo {
        DiskInfo { kind: kind.into(), size, bus: "NVMe".into(), ..Default::default() }
    }

    #[test]
    fn numbers_and_times() {
        assert_eq!(num(4321), "4,321");
        assert_eq!(num(-1234567), "-1,234,567");
        assert_eq!(num(12), "12");
        assert_eq!(powered_on_text(30), "30 h");
        assert_eq!(powered_on_text(4321), "4,321 h · 180 days");
        assert_eq!(powered_on_text(24 * 800), "19,200 h · 2.2 years");
        assert_eq!(age_text(4321), "180 days powered on");
        assert_eq!(age_text(24 * 365 * 3), "3 years powered on");
        assert_eq!(gb_text(3_650_722_202), "3.4 GB");
        assert_eq!(gb_text(77_309_411_328), "72 GB");
        assert_eq!(gb_text(1_319_413_953_331), "1.2 TB");
        // a 512 GB drive's partition as Explorer shows it
        assert_eq!(gb_text(511_420_000_000), "476 GB");
        assert_eq!(response_text(Some(0.0)), "idle");
        assert_eq!(response_text(Some(0.4)), "<1 ms");
        assert_eq!(response_text(Some(3.25)), "3.2 ms");
        assert_eq!(response_text(None), "—");
        assert_eq!(scan_status(0.0, ""), "Reading the folders… 0 %");
        assert_eq!(scan_status(0.45, "Windows"), "Reading Windows… 45 %");
    }

    #[test]
    fn lifetime_units_follow_the_original() {
        // sectors of 512 bytes unless the name gives the unit
        assert_eq!(lifetime_bytes(31_250_000_000, "Total LBAs Written"), Some(31_250_000_000.0 * 512.0));
        assert_eq!(lifetime_bytes(1000, "Host Writes 32MiB"), Some(1000.0 * 32.0 * 1_048_576.0));
        assert_eq!(lifetime_bytes(24_000, "Lifetime Writes GiB"), Some(24_000.0 * 1_073_741_824.0));
        assert_eq!(lifetime_bytes(5, "Host_Writes_TB"), Some(5e12));
        // too small to be sectors of a used drive: GiB (some drives count that way)
        assert_eq!(lifetime_bytes(24_000, "Unknown Attribute"), Some(24_000.0 * 1_073_741_824.0));
        assert_eq!(lifetime_bytes(0, "Total LBAs Written"), None);
        assert_eq!(fmt_lifetime(16.0e12), "16.0 TB");
        assert_eq!(fmt_lifetime(850.0e9), "850 GB");
        assert_eq!(fmt_lifetime(12.0e9), "12 GB");
        assert_eq!(fmt_lifetime(12.4e9), "12.4 GB");
        assert_eq!(fmt_lifetime(12.0e6), "12 MB");
    }

    #[test]
    fn facts_of_an_nvme_drive() {
        let ds = drive(NVME);
        let f = facts_from_smart(&ds, false);
        assert_eq!(f.source, Source::Smart);
        assert_eq!(f.count, ds.nvme_rows.len());
        assert_eq!(f.temp, Some(38.0));
        assert_eq!(f.read_errors, Some(0));
        assert_eq!(f.replaced, None);
        assert_eq!(f.spare_left.as_deref(), Some("100%"));
        assert_eq!(f.unsafe_shutdowns, Some(20));
        assert_eq!(f.hours, Some(1200));
        assert_eq!(f.cycles, Some(500));
        assert_eq!(f.written.as_deref(), Some("1.5 TB"));
        assert_eq!(f.read.as_deref(), Some("1.0 TB"));
        assert_eq!(f.wear, Some(7));
        assert!(!f.is_hdd);
    }

    #[test]
    fn facts_of_an_ata_drive() {
        let ds = drive(ATA);
        let f = facts_from_smart(&ds, false);
        assert_eq!(f.count, 6);
        assert_eq!(f.temp, Some(35.0));
        assert_eq!(f.replaced, Some(0));
        assert_eq!(f.spare_left, None);
        assert_eq!(f.pending, Some(2));
        assert_eq!(f.unsafe_shutdowns, Some(57));
        assert_eq!(f.hours, Some(4321));
        assert_eq!(f.written.as_deref(), Some("16.0 TB"));
        assert_eq!(f.read, None);
        assert!(f.is_hdd);
        let rows: Vec<&str> = smart_rows(&f).iter().map(|r| r.0).collect();
        assert_eq!(rows, ["Replaced sectors", "Unstable sectors", "Unsafe shutdowns"]);
        let usage: Vec<&str> = usage_rows(&f).iter().map(|r| r.0).collect();
        assert_eq!(usage, ["Data written", "Powered on", "Times turned on"]);
    }

    #[test]
    fn windows_counters_as_facts_and_tiles() {
        let w = WinReliability { disk_index: 1, temperature: Some(41), temperature_max: Some(60), wear: Some(3), power_on_hours: Some(100), read_errors_uncorrected: Some(0), write_errors_uncorrected: Some(2), start_stop_cycles: Some(80) };
        let f = facts_from_windows(&w, false);
        assert_eq!((f.source, f.temp, f.temp_max, f.write_errors, f.cycles), (Source::Windows, Some(41.0), Some(60.0), Some(2), Some(80)));
        assert_eq!(smart_rows(&f)[1].2, Some(Status::Crit));
        assert!(usage_rows(&f).iter().any(|r| r.0 == "Wear"));
        let d = disk("NVMe SSD", 512_000_000_000);
        let labels = |w: &WinReliability| windows_tiles(w, &d).into_iter().map(|t| t.label).collect::<Vec<_>>();
        // seven counters and the capacity fill four rows
        assert_eq!(labels(&w), ["Read errors", "Write errors", "Wear", "Powered on", "Power cycles", "Temperature", "Highest temperature", "Capacity"]);
        // six would leave the capacity alone in a half row: it goes
        let six = WinReliability { temperature_max: None, ..w };
        assert_eq!(labels(&six), ["Read errors", "Write errors", "Wear", "Powered on", "Power cycles", "Temperature"]);
    }

    #[test]
    fn nvme_tiles_use_the_nvme_names_and_the_dial_figure_for_wear() {
        let ds = drive(NVME);
        let tiles = smart_tiles(&ds, &disk("NVMe SSD", 1_024_209_543_168));
        let labels: Vec<&str> = tiles.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(&labels[..4], ["Media errors", "Spare left", "Critical warning", "Wear"]);
        assert_eq!(tiles[3].value, "7 %");
        assert!(labels.contains(&"Powered on") && labels.contains(&"Data written") && labels.contains(&"Data read"));
        assert_eq!(tiles.len() % 2, 0);
        assert!(tiles.iter().all(|t| t.status.is_none()));
    }

    #[test]
    fn ata_tiles_and_the_half_row_rule() {
        let ds = drive(ATA);
        let tiles = smart_tiles(&ds, &disk("HDD", 1_000_000_000_000));
        let labels: Vec<&str> = tiles.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["Reallocated sectors", "Pending sectors", "Unsafe shutdowns", "Powered on", "Power cycles", "Temperature", "Data written", "Capacity"]);
        assert_eq!(tiles[1].status, Some(Status::Crit));
        assert_eq!(tiles[3].value, "4,321 h");
        assert_eq!(tiles[3].sub, "180 days powered on");
    }

    #[test]
    fn verdict_words() {
        let ds = drive(NVME);
        assert_eq!(verdict_text(19, &ds.verdict, Some(20)), "All 19 values are within limits. Worth knowing: 20 unsafe shutdowns (power lost while running); Warning Composite Temperature Time.");
        let mut quiet = ds.verdict.clone();
        quiet.notes.clear();
        assert_eq!(verdict_text(19, &quiet, Some(0)), "All 19 values are within limits.");
        let ata = drive(ATA);
        assert_eq!(ata.verdict.level, Level::Watch);
        assert_eq!(verdict_text(6, &ata.verdict, None), "Values that need attention: Current Pending Sector. Back up important data.");
        let mut many = ata.verdict.clone();
        many.problems = vec!["A".into(), "B".into(), "C".into(), "D".into()];
        assert_eq!(verdict_text(6, &many, None), "Values that need attention: A, B, C…. Back up important data.");
    }

    #[test]
    fn table_rows_hide_the_columns_nvme_does_not_have() {
        let nv = attr_rows(&drive(NVME));
        assert!(nv.iter().all(|r| r.value.is_empty() && r.limit.is_empty()));
        assert_eq!(nv[0].id, "0x01");
        let ata = attr_rows(&drive(ATA));
        assert_eq!((ata[0].id.as_str(), ata[0].value.as_str(), ata[0].limit.as_str()), ("0x05", "200", "140"));
        assert_eq!(ata[4].light, Light::Red);
    }

    #[test]
    fn folder_kinds() {
        assert_eq!(folder_kind(r"C:\Windows"), Kind::Windows);
        assert_eq!(folder_kind(r"C:\Windows\Temp"), Kind::Safe);
        assert_eq!(folder_kind(r"C:\Program Files (x86)"), Kind::Programs);
        assert_eq!(folder_kind(r"C:\ProgramData"), Kind::Programs);
        assert_eq!(folder_kind(r"C:\$Recycle.Bin"), Kind::Safe);
        assert_eq!(folder_kind(r"D:\Games"), Kind::Games);
        assert_eq!(folder_kind(r"C:\Users\someone\Downloads"), Kind::Downloads);
        assert_eq!(folder_kind(r"C:\Users\someone\Documents"), Kind::Media);
        assert_eq!(folder_kind(r"C:\Users"), Kind::Other);
    }

    #[test]
    fn treemap_fills_the_area_without_overlap() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(600.0, 300.0));
        let sizes = [500.0, 300.0, 120.0, 60.0, 15.0, 5.0, 0.0];
        let rects = squarify(&sizes, area);
        assert_eq!(rects.len(), sizes.len());
        let total: f32 = rects.iter().map(|r| r.area()).sum();
        assert!((total - area.area()).abs() < 1.0, "{total}");
        for (i, a) in rects.iter().enumerate() {
            assert!(a.area() == 0.0 || area.expand(0.01).contains_rect(*a), "{i}: {a:?}");
            for b in rects.iter().skip(i + 1) {
                assert!(a.intersect(*b).area() < 0.01 || a.area() == 0.0 || b.area() == 0.0, "{a:?} {b:?}");
            }
        }
        // each rectangle keeps its share of the area
        let sum: f64 = sizes.iter().sum();
        for (s, r) in sizes.iter().zip(&rects) {
            assert!(((*s / sum) as f32 * area.area() - r.area()).abs() < 2.0, "{s} {r:?}");
        }
        assert_eq!(squarify(&[0.0, 0.0], area)[0].area(), 0.0);
    }

    #[test]
    fn almost_full_volumes_fullest_first() {
        let part = |l: &str, size: u64, free: u64| PartitionInfo { letter: l.into(), size, free: Some(free), ..Default::default() };
        let mut d = disk("NVMe SSD", 1_000_000_000_000);
        d.partitions = vec![part("C:", 100 * (1 << 30), 4 * (1 << 30)), part("D:", 100 * (1 << 30), 12 * (1 << 30)), part("E:", 100 * (1 << 30), 50 * (1 << 30)), part("F:", 1 << 28, 0)];
        let list: Vec<String> = almost_full(&[d]).into_iter().map(|x| x.0).collect();
        assert_eq!(list, ["C:", "D:"]);
    }
}
