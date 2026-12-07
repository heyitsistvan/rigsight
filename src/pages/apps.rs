// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Applications, laid out like the original's page: the figures and the search, quick filters, the table of programs
//! (tile, name and publisher, size bar, install date, version) and beside it a card that sums up the list or, once a
//! program is chosen, shows its details. Uninstalling only starts the program's own uninstaller, behind a confirmation.

use super::{Cx, Page as PageTrait, PageId};
use crate::collect::appinsight::{self, Insight};
use crate::collect::apps::{self, AppInfo};
use crate::collect::drivers::web_search_url;
use crate::collect::startup::{self, StartupItem};
use crate::theme::{self, mix, p};
use crate::util::{self, Job, Loadable, fmt_bytes, or_dash};
use crate::widgets::{self, Confirm, Status};
use chrono::NaiveDate;
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use std::sync::Arc;

const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const RADIUS: u8 = 8;
/// Width of the card beside the table, as in the original.
const SIDE_W: f32 = 340.0;
/// The narrowest the side card gets in a small window; below this its two-column fields would wrap.
const SIDE_MIN: f32 = 300.0;
const ROW_H: f32 = 50.0;
/// The width the application column wants before Installed and Version give way.
const NAME_MIN: f32 = 240.0;
/// Size, Installed and Version, in the order they appear.
const COL_W: [f32; 3] = [150.0, 118.0, 170.0];
const GIB: u64 = 1 << 30;
/// "Recent" and "New" mean installed in the last 30 days, as in the original.
const RECENT_DAYS: i64 = 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Large,
    Recent,
    Unwanted,
    Drivers,
}

/// Value, label, tooltip and the name `RIGSIGHT_APPS_TAB` takes.
const FILTERS: [(Filter, &str, &str, &str); 5] = [
    (Filter::All, "All", "Every installed program", "all"),
    (Filter::Large, "Large (1 GB+)", "Programs that report 1 GB or more", "large"),
    (Filter::Recent, "Recent", "Installed in the last 30 days", "recent"),
    (Filter::Unwanted, "Possibly unwanted", "Common preinstalled trials, vendor utilities and promo apps — a hint for the technician, not a rule", "unwanted"),
    (Filter::Drivers, "Drivers", "Drivers installed with their own uninstaller (\"Windows Driver Package\") — kept apart from the programs", "drivers"),
];

impl Filter {
    /// The order a view opens in: newest first for Recent, largest first for the rest, as in the original.
    fn default_sort(self) -> Sort {
        if self == Filter::Recent { Sort::Newest } else { Sort::Size }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Name,
    Size,
    Newest,
    Oldest,
}

impl Sort {
    fn note(self) -> &'static str {
        match self {
            Sort::Name => "Sorted by name",
            Sort::Size => "Sorted by size",
            Sort::Newest => "Newest first",
            Sort::Oldest => "Oldest first",
        }
    }
}

pub struct Page {
    list: Loadable<Vec<AppInfo>>,
    filter: Filter,
    sort: Sort,
    search: String,
    /// Selected registry key path.
    selected: Option<String>,
    /// Scroll the table to the selected row on the next frame (it was chosen in the side card).
    reveal: bool,
    /// The startup entries, read once a program is chosen, for "Starts with Windows".
    startup: Loadable<Vec<StartupItem>>,
    /// The chosen program's folder size and processes, being read (by registry key) and read.
    insight_job: Option<(String, Job<Insight>)>,
    insight: Option<(String, Insight)>,
    /// Folders many programs share, which say nothing about which program a startup entry belongs to.
    shared: Vec<String>,
    confirm: Option<Confirm>,
    pending: Option<AppInfo>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_APPS_TAB=all|large|recent|unwanted|drivers opens that filter first (used for screenshots).
        let filter = std::env::var("RIGSIGHT_APPS_TAB")
            .ok()
            .and_then(|t| FILTERS.iter().find(|x| x.3.eq_ignore_ascii_case(t.trim())).map(|x| x.0))
            .unwrap_or(Filter::All);
        Self {
            list: Loadable::default(),
            filter,
            sort: filter.default_sort(),
            search: String::new(),
            selected: None,
            reveal: false,
            startup: Loadable::default(),
            insight_job: None,
            insight: None,
            shared: appinsight::shared_folders(),
            confirm: None,
            pending: None,
        }
    }
}

// ───────────────────────────── what the list says ─────────────────────────────

/// Names of commonly preinstalled or bundled programs, from the original: only a hint for the technician, not a rule.
const BLOAT_HINTS: [&str; 26] = [
    "McAfee",
    "Norton",
    "WildTangent",
    "Candy Crush",
    "Booking.com",
    "ExpressVPN",
    "Dropbox Promotion",
    "HP Documentation",
    "HP JumpStart",
    "HP Sure",
    "Lenovo Vantage Service",
    "Acer Care Center",
    "ASUS GiftBox",
    "Dell SupportAssist Remediation",
    "CyberLink Power2Go",
    "CyberLink PowerDVD",
    "WPS Office",
    "Avast",
    "AVG ",
    "Opera Browser Assistant",
    "Driver Booster",
    "Driver Easy",
    "CCleaner",
    "WinZip",
    "Amazon Alexa",
    "Disney+",
];

/// A driver installed with its own uninstaller is not a program: it gets its own filter and stays out of the counts.
fn is_driver(a: &AppInfo) -> bool {
    a.name.to_lowercase().starts_with("windows driver package")
}

fn is_bloat(a: &AppInfo) -> bool {
    let name = a.name.to_lowercase();
    BLOAT_HINTS.iter().any(|h| name.contains(&h.to_lowercase()))
}

fn is_large(a: &AppInfo) -> bool {
    a.size_bytes.is_some_and(|b| b >= GIB)
}

fn is_recent(a: &AppInfo, today: NaiveDate) -> bool {
    a.install_date.is_some_and(|d| (today - d).num_days() <= RECENT_DAYS)
}

fn matches(a: &AppInfo, query: &str) -> bool {
    query.is_empty() || [&a.name, &a.publisher, &a.version].iter().any(|s| s.to_lowercase().contains(query))
}

/// The rows of a view: the filter, the search (name, publisher or version) and the order.
fn view<'a>(list: &'a [AppInfo], filter: Filter, sort: Sort, query: &str, today: NaiveDate) -> Vec<&'a AppInfo> {
    let q = query.trim().to_lowercase();
    let mut rows: Vec<&AppInfo> = list
        .iter()
        .filter(|a| is_driver(a) == (filter == Filter::Drivers))
        .filter(|a| match filter {
            Filter::All | Filter::Drivers => true,
            Filter::Large => is_large(a),
            Filter::Recent => is_recent(a, today),
            Filter::Unwanted => is_bloat(a),
        })
        .filter(|a| matches(a, &q))
        .collect();
    rows.sort_by_key(|a| a.name.to_lowercase());
    // stable sorts: equal sizes and dates stay in name order; unknown ones go last
    match sort {
        Sort::Name => {}
        Sort::Size => rows.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes)),
        Sort::Newest => rows.sort_by(|a, b| b.install_date.cmp(&a.install_date)),
        Sort::Oldest => rows.sort_by_key(|a| a.install_date.unwrap_or(NaiveDate::MAX)),
    }
    rows
}

/// The figures above the table; they count programs only (drivers apart), whatever the filter.
#[derive(Debug, PartialEq)]
struct Totals {
    programs: usize,
    bytes: u64,
    recent: usize,
    unwanted: usize,
    publishers: usize,
    drivers: usize,
}

fn totals(list: &[AppInfo], today: NaiveDate) -> Totals {
    let programs: Vec<&AppInfo> = list.iter().filter(|a| !is_driver(a)).collect();
    Totals {
        programs: programs.len(),
        bytes: programs.iter().filter_map(|a| a.size_bytes).sum(),
        recent: programs.iter().filter(|a| is_recent(a, today)).count(),
        unwanted: programs.iter().filter(|a| is_bloat(a)).count(),
        publishers: programs.iter().map(|a| a.publisher.to_lowercase()).filter(|s| !s.is_empty()).collect::<std::collections::HashSet<_>>().len(),
        drivers: list.len() - programs.len(),
    }
}

/// The original's tile colours: mid tones that white text reads well on in both themes.
const TILE_COLORS: [Color32; 10] = [
    Color32::from_rgb(0x25, 0x63, 0xeb),
    Color32::from_rgb(0x7c, 0x3a, 0xed),
    Color32::from_rgb(0xdb, 0x27, 0x77),
    Color32::from_rgb(0xdc, 0x26, 0x26),
    Color32::from_rgb(0xea, 0x58, 0x0c),
    Color32::from_rgb(0xb4, 0x53, 0x09),
    Color32::from_rgb(0x15, 0x80, 0x3d),
    Color32::from_rgb(0x0f, 0x76, 0x6e),
    Color32::from_rgb(0x0e, 0x74, 0x90),
    Color32::from_rgb(0x4b, 0x55, 0x63),
];

/// FNV-1a over the trimmed, lower-cased name in UTF-16 units, as the original hashes it, so a program has the same
/// colour in both apps and on every start.
fn tile_index(name: &str) -> usize {
    let mut hash: u32 = 2_166_136_261;
    for unit in name.trim().to_lowercase().encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash % TILE_COLORS.len() as u32) as usize
}

/// The first letter or digit of the name, upper case.
fn initial(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

fn publisher_line(a: &AppInfo) -> &str {
    if a.publisher.is_empty() { "Unknown publisher" } else { &a.publisher }
}

fn date_text(a: &AppInfo) -> String {
    a.install_date.map(|d| d.format("%d %b %Y").to_string()).unwrap_or_else(|| "—".into())
}

fn size_text(a: &AppInfo) -> String {
    a.size_bytes.map(fmt_bytes).unwrap_or_else(|| "—".into())
}

/// How many table columns fit in `width`: Version gives way first, then Installed, so the name and the
/// size always stay whole (the detail card still shows both).
fn visible_columns(width: f32, spacing: f32) -> usize {
    let mut need = NAME_MIN + spacing + COL_W[0];
    let mut n = 2;
    for w in &COL_W[1..] {
        need += spacing + w;
        if width < need {
            break;
        }
        n += 1;
    }
    n
}

/// The registry keeps the day of the install, not the hour, so this counts days.
fn ago_text(d: NaiveDate, today: NaiveDate) -> String {
    match (today - d).num_days() {
        i64::MIN..=0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

fn plural(n: i64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Why a program may deserve a look, in the original's words; its age when nothing stands out.
fn about_text(a: &AppInfo, today: NaiveDate) -> String {
    let mut parts: Vec<String> = Vec::new();
    if is_bloat(a) {
        parts.push("Often preinstalled by the PC maker or bundled with other software. Check whether it is still needed — removing it frees space and background activity.".into());
    }
    if is_recent(a, today) {
        parts.push("Installed in the last 30 days. If the problems started recently, new programs are a good place to look.".into());
    }
    if is_large(a) {
        parts.push("One of the larger programs on this PC.".into());
    }
    if parts.is_empty() {
        if let Some(d) = a.install_date {
            let days = (today - d).num_days();
            let years = days / 365;
            let months = (days / 30).max(1);
            parts.push(if years >= 1 { format!("Installed about {years} year{} ago.", plural(years)) } else { format!("Installed about {months} month{} ago.", plural(months)) });
        }
    }
    parts.join(" ")
}

fn has_own_folder(a: &AppInfo, shared: &[String]) -> bool {
    appinsight::is_own_folder(&a.install_location, shared)
}

/// The startup entries of a program: those started from its own folder, or named like it.
fn startup_hits<'a>(a: &AppInfo, items: &'a [StartupItem], shared: &[String]) -> Vec<&'a StartupItem> {
    let own = has_own_folder(a, shared);
    let inside = format!("{}\\", appinsight::norm_dir(&a.install_location));
    let name = a.name.to_lowercase();
    items
        .iter()
        .filter(|i| (own && (startup::expand_env(&i.command).to_lowercase().contains(&inside) || i.target.to_lowercase().starts_with(&inside))) || i.name.to_lowercase() == name)
        .collect()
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

fn hover(ui: &Ui, rect: Rect, key: impl std::hash::Hash + std::fmt::Debug, tip: &str) {
    ui.interact(rect, ui.make_persistent_id(key), Sense::hover()).on_hover_text(tip);
}

fn paint_box(ui: &Ui, rect: Rect) {
    let pal = p();
    ui.painter().rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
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

/// The program's square: its initial on its colour, or a chip for a driver package (their icons were a random mix).
fn paint_tile(ui: &Ui, r: Rect, a: &AppInfo) {
    let pal = p();
    let radius = CornerRadius::same((r.width() * 0.23) as u8);
    if is_driver(a) {
        ui.painter().rect_filled(r, radius, mix(pal.card, pal.text_dim, 0.18));
        crate::icons::paint(ui, r.shrink(r.width() * 0.2), "developer_board", pal.text_dim);
    } else {
        ui.painter().rect_filled(r, radius, TILE_COLORS[tile_index(&a.name)]);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, initial(&a.name), theme::bold(r.height() * 0.5), Color32::WHITE);
    }
}

/// A small tinted label ending at `right`; returns its width.
fn paint_pill(ui: &Ui, right: f32, cy: f32, label: &str, color: Color32) -> f32 {
    let pal = p();
    let g = ui.painter().layout_no_wrap(label.to_owned(), theme::bold(11.5), color);
    let r = Rect::from_min_max(pos2(right - g.size().x - 16.0, cy - 10.0), pos2(right, cy + 10.0));
    ui.painter().rect(r, CornerRadius::same(5), mix(pal.card, color, 0.14), Stroke::new(1.0, mix(pal.card, color, 0.35)), StrokeKind::Inside);
    ui.painter().galley(pos2(r.left() + 8.0, cy - g.size().y / 2.0), g, color);
    r.width()
}

/// The marks a row carries, as the original's table: New for a recent install, Possibly unwanted for a known name.
fn row_pills(a: &AppInfo, today: NaiveDate) -> Vec<(&'static str, Color32)> {
    let pal = p();
    let mut out = Vec::new();
    if is_recent(a, today) {
        out.push(("New", pal.accent));
    }
    if is_bloat(a) {
        out.push(("Possibly unwanted", pal.warn));
    }
    out
}

/// A column title that sorts the table; `arrow` is the chevron of the order in effect.
fn sort_header(ui: &mut Ui, label: &str, arrow: Option<&str>, tip: &str) -> bool {
    let pal = p();
    let color = if arrow.is_some() { pal.text } else { pal.text_dim };
    let g = ui.painter().layout_no_wrap(label.to_owned(), theme::bold(12.5), color);
    let w = g.size().x + if arrow.is_some() { 18.0 } else { 0.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
    ui.painter().galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, color);
    if let Some(icon) = arrow {
        crate::icons::paint(ui, Rect::from_center_size(pos2(r.right() - 6.0, r.center().y), vec2(12.0, 12.0)), icon, color);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip).clicked()
}

/// The quick filters in the storage page's tab look; returns the one clicked. Drivers only shows when there are some.
fn filter_strip(ui: &mut Ui, current: Filter, drivers: usize) -> Option<Filter> {
    let pal = p();
    let mut clicked = None;
    egui::Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (f, label, tip, _) in FILTERS {
                    if f == Filter::Drivers && drivers == 0 {
                        continue;
                    }
                    let label = if f == Filter::Drivers { format!("{label} · {drivers}") } else { label.to_owned() };
                    let sel = current == f;
                    let color = if sel { pal.text } else { pal.text_dim };
                    let rt = if sel { RichText::new(label).font(theme::bold(13.5)).color(color) } else { RichText::new(label).size(13.5).color(color) };
                    let b = egui::Button::new(rt)
                        .fill(if sel { pal.card } else { Color32::TRANSPARENT })
                        .stroke(if sel { Stroke::new(1.0, pal.border) } else { Stroke::NONE })
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(0.0, 28.0));
                    if ui.add(b).on_hover_text(tip).clicked() {
                        clicked = Some(f);
                    }
                }
            });
        });
    clicked
}

/// The search box of the figures card, with the original's clear button.
fn search_box(ui: &mut Ui, text: &mut String, r: Rect) {
    let pal = p();
    let mut child = child_ui(ui, r, Layout::left_to_right(Align::Center));
    child.add(
        egui::TextEdit::singleline(text)
            .hint_text("Search name or publisher")
            .desired_width(r.width())
            .min_size(r.size())
            .align(Align2::LEFT_CENTER)
            .margin(Margin { left: 10, right: 28, top: 4, bottom: 4 }),
    );
    if !text.is_empty() {
        let br = Rect::from_center_size(pos2(r.right() - 15.0, r.center().y), vec2(20.0, 20.0));
        let resp = ui.interact(br, ui.make_persistent_id("apps-search-clear"), Sense::click()).on_hover_text("Clear search");
        if resp.hovered() {
            ui.painter().rect_filled(br, CornerRadius::same(4), pal.selection);
        }
        crate::icons::paint(ui, br.shrink(4.0), "dismiss", pal.text_dim);
        if resp.clicked() {
            text.clear();
        }
    }
}

/// A label over a value in a cell of fixed width; the value is a link when `link` is set.
fn field(ui: &mut Ui, w: f32, key: &str, value: &str, color: Color32, link: bool) -> egui::Response {
    ui.allocate_ui_with_layout(vec2(w, 40.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(w);
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add(egui::Label::new(RichText::new(key).size(12.0).color(p().text_dim)).truncate());
        let rt = RichText::new(value).font(theme::bold(13.5)).color(color);
        if link {
            ui.add(egui::Label::new(rt.underline()).truncate().sense(Sense::click())).on_hover_cursor(CursorIcon::PointingHand)
        } else {
            ui.add(egui::Label::new(rt).truncate())
        }
    })
    .inner
}

/// A label over a long value that wraps (paths, commands).
fn long_field(ui: &mut Ui, key: &str, value: &str) {
    ui.spacing_mut().item_spacing.y = 1.0;
    ui.label(RichText::new(key).size(12.0).color(p().text_dim));
    ui.add(egui::Label::new(RichText::new(value).size(12.5).color(p().text)).wrap());
    ui.add_space(8.0);
}

/// A button that fills a slot of the given size.
fn wide_button(ui: &mut Ui, w: f32, label: &str, danger: bool) -> egui::Response {
    ui.allocate_ui_with_layout(vec2(w, 30.0), Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
        if danger { widgets::danger_button(ui, label) } else { widgets::button(ui, label) }
    })
    .inner
}

enum RowEnd {
    Value(String),
    Pill(&'static str, Color32),
}

/// A program in the side card's summary: tile, name over a line, a value or mark at the right; true when clicked.
fn side_row(ui: &Ui, r: Rect, a: &AppInfo, sub: &str, end: &RowEnd, key: (&str, usize)) -> bool {
    let pal = p();
    let resp = ui.interact(r, ui.make_persistent_id(("apps-side", key)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(r.expand2(vec2(6.0, 0.0)), CornerRadius::same(6), pal.selection);
    }
    paint_tile(ui, Rect::from_min_size(pos2(r.left(), r.center().y - 13.0), vec2(26.0, 26.0)), a);
    let end_w = match end {
        RowEnd::Value(v) => {
            let g = text(ui, v, theme::bold(13.5), pal.text, 90.0);
            let w = g.size().x;
            ui.painter().galley(pos2(r.right() - w, r.center().y - g.size().y / 2.0), g, pal.text);
            w
        }
        RowEnd::Pill(label, color) => paint_pill(ui, r.right(), r.center().y, label, *color),
    };
    let x = r.left() + 34.0;
    let max_w = r.right() - end_w - 8.0 - x;
    let name = text(ui, &a.name, theme::bold(13.5), pal.text, max_w);
    let line = text(ui, sub, theme::regular(12.0), pal.text_dim, max_w);
    let y0 = r.center().y - (name.size().y + line.size().y) / 2.0;
    let name_h = name.size().y;
    if name.elided {
        hover(ui, Rect::from_min_size(pos2(x, y0), name.size()), ("apps-side-name", key), &a.name);
    }
    ui.painter().galley(pos2(x, y0), name, pal.text);
    ui.painter().galley(pos2(x, y0 + name_h), line, pal.text_dim);
    resp.clicked()
}

// ───────────────────────────── the page ─────────────────────────────

impl Page {
    fn uninstall(&mut self, cx: &mut Cx, a: &AppInfo) {
        let (prog, params) = apps::split_command(&a.uninstall);
        if prog.is_empty() || !util::launch(&prog, &params) {
            cx.toast(Status::Crit, format!("The uninstaller of {} could not be started.", a.name));
        } else {
            cx.toast(Status::Info, format!("The uninstaller of {} was started — follow its window. Press Reload afterwards.", a.name));
        }
    }

    /// The page actions at the right, as in the original's header, with the note on where sizes come from.
    fn actions(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.list.is_loading() {
                    widgets::spinner(ui);
                } else if widgets::button(ui, "⟳ Reload").on_hover_text("Read the installed programs again").clicked() {
                    self.list.reload(&ctx, apps::installed);
                    self.startup = Loadable::default();
                    self.insight = None;
                }
                if widgets::button(ui, "Programs & Features").on_hover_text("Windows' own list of installed programs").clicked() {
                    util::launch("control.exe", "appwiz.cpl");
                }
                if widgets::button(ui, "Apps & features").on_hover_text("The installed apps page of Windows Settings").clicked() {
                    util::open("ms-settings:appsfeatures");
                }
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new("Sizes are what each installer reported; some programs report none.").size(12.5).color(p().text_dim)).truncate());
            });
        });
    }

    /// Starts reading the chosen program's folder and processes, once per program (a read still running for another
    /// program is cancelled). Shared folders are not read: their size and processes would not be the program's.
    fn update_insight(&mut self, ctx: &egui::Context, a: &AppInfo) {
        let done = self.insight_job.as_ref().and_then(|(k, j)| j.take().map(|r| (k.clone(), r)));
        if done.is_some() {
            self.insight = done;
            self.insight_job = None;
        }
        let known = self.insight.as_ref().is_some_and(|(k, _)| *k == a.key_path) || self.insight_job.as_ref().is_some_and(|(k, _)| *k == a.key_path);
        if known || !has_own_folder(a, &self.shared) {
            return;
        }
        if let Some((_, job)) = self.insight_job.take() {
            job.cancel();
        }
        let folder = std::path::PathBuf::from(a.install_location.trim().trim_matches('"'));
        self.insight_job = Some((a.key_path.clone(), Job::spawn(ctx, move |jc| appinsight::read(&folder, &|| jc.cancelled()))));
    }

    /// ① The figures and the search.
    fn figures_card(&mut self, ui: &mut Ui, t: Option<&Totals>) {
        let pal = p();
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 80.0), Sense::hover());
        paint_box(ui, rect);
        let inner = rect.shrink2(vec2(PAD, 14.0));
        let figure = |v: Option<usize>| v.map(|n| n.to_string()).unwrap_or_else(|| "—".into());
        let lit = |v: Option<usize>, color: Color32| if v.is_some_and(|n| n > 0) { color } else { pal.text };
        let recent = t.map(|t| t.recent);
        let unwanted = t.map(|t| t.unwanted);
        let cells: [(String, &str, Color32, &str); 5] = [
            (figure(t.map(|t| t.programs)), "installed programs", pal.text, "Drivers installed with their own uninstaller are counted apart"),
            (t.map(|t| fmt_bytes(t.bytes)).unwrap_or_else(|| "—".into()), "used on disk", pal.text, "The sizes the installers reported; some programs report none"),
            (figure(recent), "installed in the last 30 days", lit(recent, pal.accent), "See them with the Recent filter"),
            (figure(unwanted), "possibly unwanted", lit(unwanted, pal.warn), "Common preinstalled trials, vendor utilities and promo apps — a hint, not a rule"),
            (figure(t.map(|t| t.publishers)), "publishers", pal.text, "Different publishers among the programs"),
        ];
        let search_w = 280.0;
        let mut x = inner.left();
        for (i, (value, label, color, tip)) in cells.iter().enumerate() {
            let vg = ui.painter().layout_no_wrap(value.clone(), theme::bold(26.0), *color);
            let lg = ui.painter().layout_no_wrap((*label).to_owned(), theme::regular(12.5), pal.text_dim);
            let cell_w = vg.size().x.max(lg.size().x) + if i > 0 { 18.0 } else { 0.0 };
            // in a narrow window the last figures give way to the search box instead of running under it
            if x + cell_w > inner.right() - search_w - 20.0 {
                break;
            }
            if i > 0 {
                ui.painter().vline(x, inner.y_range(), Stroke::new(1.0, pal.border));
                x += 18.0;
            }
            let right = x + vg.size().x.max(lg.size().x);
            ui.painter().galley(pos2(x, inner.top() - 3.0), vg, *color);
            ui.painter().galley(pos2(x, inner.bottom() + 1.0 - lg.size().y), lg, pal.text_dim);
            hover(ui, Rect::from_min_max(pos2(x, inner.top()), pos2(right, inner.bottom())), ("apps-figure", i), tip);
            x = right + 20.0;
        }
        let sr = Rect::from_min_size(pos2(inner.right() - search_w, rect.center().y - 16.0), vec2(search_w, 32.0));
        search_box(ui, &mut self.search, sr);
    }

    /// ② The quick filters and the order in effect.
    fn filter_row(&mut self, ui: &mut Ui, t: Option<&Totals>) {
        let drivers = t.map_or(0, |t| t.drivers);
        if t.is_some() && drivers == 0 && self.filter == Filter::Drivers {
            self.filter = Filter::All;
        }
        ui.horizontal(|ui| {
            if let Some(f) = filter_strip(ui, self.filter, drivers) {
                if f != self.filter {
                    self.filter = f;
                    self.sort = f.default_sort();
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(self.sort.note()).size(12.5).color(p().text_dim));
            });
        });
    }

    /// ③ The table card: title with the count and size of the view, then the programs.
    fn table_card(&mut self, ui: &mut Ui, rect: Rect, loaded: bool, rows: &[&AppInfo], today: NaiveDate) {
        let pal = p();
        paint_box(ui, rect);
        let hy = rect.top() + 26.0;
        let left = rect.left() + PAD;
        crate::icons::paint(ui, Rect::from_center_size(pos2(left + 10.0, hy), vec2(20.0, 20.0)), "grid", pal.accent);
        let title = ui.painter().text(pos2(left + 31.0, hy), Align2::LEFT_CENTER, "Installed", theme::bold(16.0), pal.text);
        let sub = if loaded {
            let bytes: u64 = rows.iter().filter_map(|a| a.size_bytes).sum();
            format!("{} {} · {}", rows.len(), if rows.len() == 1 { "program" } else { "programs" }, fmt_bytes(bytes))
        } else {
            "—".into()
        };
        ui.painter().text(pos2(title.right() + 9.0, hy + 1.0), Align2::LEFT_CENTER, sub, theme::regular(13.0), pal.text_dim);
        let body = Rect::from_min_max(pos2(rect.left() + 1.0, rect.top() + 52.0), pos2(rect.right() - 1.0, rect.bottom() - 6.0));
        if !loaded {
            let mut c = child_ui(ui, Rect::from_center_size(body.center() - vec2(0.0, 40.0), vec2(280.0, 24.0)), Layout::left_to_right(Align::Center));
            widgets::loading(&mut c, "Reading installed applications…");
            return;
        }
        if rows.is_empty() {
            let empty = if self.search.trim().is_empty() { "Nothing in this view." } else { "No application matches." };
            ui.painter().text(body.center() - vec2(0.0, 40.0), Align2::CENTER_CENTER, empty, theme::regular(13.5), pal.text_dim);
            return;
        }
        // the column titles on a band of their own, as the original's grid
        let band = Rect::from_min_size(body.min, vec2(body.width(), 32.0));
        ui.painter().rect_filled(band, CornerRadius::ZERO, mix(pal.card, pal.bg, 0.55));
        ui.painter().hline(band.x_range(), band.bottom(), Stroke::new(1.0, pal.border));
        let mut child = child_ui(ui, Rect::from_min_max(pos2(body.left() + PAD - 8.0, body.top() + 1.0), pos2(body.right() - 6.0, body.bottom())), Layout::top_down(Align::Min));
        self.table(&mut child, rows, body.height() - 34.0, today);
    }

    fn table(&mut self, ui: &mut Ui, rows: &[&AppInfo], body_h: f32, today: NaiveDate) {
        let pal = p();
        let max_bytes = rows.iter().filter_map(|a| a.size_bytes).max().unwrap_or(1).max(1);
        let reveal = if std::mem::take(&mut self.reveal) { self.selected.as_ref().and_then(|k| rows.iter().position(|a| &a.key_path == k)) } else { None };
        let selected = self.selected.clone();
        let mut sort = self.sort;
        let mut clicked: Option<String> = None;
        ui.scope(|ui| {
            ui.style_mut().interaction.selectable_labels = false;
            // a soft selection as in the original: the theme's selection blue is meant for text, not whole rows
            let v = ui.visuals_mut();
            v.table.selected_row_fill = Some(mix(pal.card, pal.accent, 0.20));
            v.table.hovered_row_fill = Some(mix(pal.card, pal.text, 0.05));
            v.selection.stroke.color = pal.text;
            let spacing = ui.spacing().item_spacing.x;
            let cols = visible_columns(ui.available_width(), spacing);
            let fixed: f32 = COL_W[..cols - 1].iter().map(|w| w + spacing).sum();
            // with only the size left beside it the name takes what remains, so the size never runs past the card;
            // 120 still holds the tile and a clipped name, and only a window below the app's minimum gets there
            let name_min = (ui.available_width() - fixed).clamp(120.0, NAME_MIN);
            let mut tb = TableBuilder::new(ui)
                .id_salt("apps_table")
                .striped(false)
                .sense(Sense::click())
                .vscroll(true)
                .max_scroll_height(body_h)
                .min_scrolled_height(body_h)
                .auto_shrink([false, false])
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::remainder().at_least(name_min).clip(true));
            for w in &COL_W[..cols - 1] {
                tb = tb.column(Column::exact(*w).clip(true));
            }
            if let Some(i) = reveal {
                tb = tb.scroll_to_row(i, Some(Align::Center));
            }
            tb.header(30.0, |mut h| {
                h.col(|ui| {
                    if sort_header(ui, "Application", (sort == Sort::Name).then_some("chevron_up"), "Sort by name") {
                        sort = Sort::Name;
                    }
                });
                h.col(|ui| {
                    if sort_header(ui, "Size", (sort == Sort::Size).then_some("chevron_down"), "Sort by size, largest first") {
                        sort = Sort::Size;
                    }
                });
                if cols > 2 {
                    h.col(|ui| {
                        let arrow = match sort {
                            Sort::Newest => Some("chevron_down"),
                            Sort::Oldest => Some("chevron_up"),
                            _ => None,
                        };
                        if sort_header(ui, "Installed", arrow, "Sort by install date; click again for the oldest first") {
                            sort = if sort == Sort::Newest { Sort::Oldest } else { Sort::Newest };
                        }
                    });
                }
                if cols > 3 {
                    h.col(|ui| widgets::th(ui, "Version"));
                }
            })
            .body(|body| {
                body.rows(ROW_H, rows.len(), |mut row| {
                    let a = rows[row.index()];
                    row.set_selected(selected.as_deref() == Some(a.key_path.as_str()));
                    row.col(|ui| app_cell(ui, a, today));
                    row.col(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                        match a.size_bytes {
                            Some(b) => {
                                paint_bar(ui, Rect::from_min_size(pos2(r.left(), r.center().y - 2.5), vec2(60.0, 5.0)), b as f32 / max_bytes as f32, pal.accent);
                                ui.painter().text(pos2(r.left() + 70.0, r.center().y), Align2::LEFT_CENTER, fmt_bytes(b), theme::bold(13.5), pal.text);
                            }
                            None => {
                                ui.painter().text(pos2(r.left() + 70.0, r.center().y), Align2::LEFT_CENTER, "—", theme::regular(13.5), pal.text_dim);
                            }
                        }
                    });
                    if cols > 2 {
                        row.col(|ui| {
                            ui.label(RichText::new(date_text(a)).size(13.0).color(pal.text_dim));
                        });
                    }
                    if cols > 3 {
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(or_dash(&a.version)).size(13.0).color(pal.text_dim)).truncate());
                        });
                    }
                    if row.response().clicked() {
                        clicked = Some(a.key_path.clone());
                    }
                });
            });
        });
        self.sort = sort;
        if let Some(k) = clicked {
            self.selected = if self.selected.as_deref() == Some(k.as_str()) { None } else { Some(k) };
        }
    }

    /// The side card with nothing chosen: the largest programs, the recent installs and the possibly unwanted ones.
    fn summary_side(&mut self, ui: &mut Ui, rect: Rect, list: Option<&[AppInfo]>, today: NaiveDate) {
        let pal = p();
        paint_box(ui, rect);
        let inner = rect.shrink2(vec2(PAD, 16.0));
        let mut y = inner.top();
        let programs: Vec<&AppInfo> = list.unwrap_or_default().iter().filter(|a| !is_driver(a)).collect();

        let mut largest: Vec<&AppInfo> = programs.iter().copied().filter(|a| a.size_bytes.is_some()).collect();
        largest.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        let mut recent: Vec<&AppInfo> = programs.iter().copied().filter(|a| is_recent(a, today)).collect();
        recent.sort_by(|a, b| b.install_date.cmp(&a.install_date));
        let mut bloat: Vec<&AppInfo> = programs.iter().copied().filter(|a| is_bloat(a)).collect();
        bloat.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

        let sections: [(String, Vec<(&AppInfo, String, RowEnd)>); 3] = [
            ("LARGEST".into(), largest.iter().take(3).map(|a| (*a, publisher_line(a).to_owned(), RowEnd::Value(size_text(a)))).collect()),
            (
                "INSTALLED RECENTLY".into(),
                recent.iter().take(3).map(|a| (*a, a.install_date.map(|d| ago_text(d, today)).unwrap_or_default(), RowEnd::Pill("New", pal.accent))).collect(),
            ),
            (format!("POSSIBLY UNWANTED · {}", bloat.len()), bloat.iter().take(3).map(|a| (*a, publisher_line(a).to_owned(), RowEnd::Pill("Check it", pal.warn))).collect()),
        ];
        let mut chosen = None;
        for (caption, items) in &sections {
            if items.is_empty() || y + 70.0 > inner.bottom() {
                continue;
            }
            ui.painter().text(pos2(inner.left(), y), Align2::LEFT_TOP, caption, theme::bold(12.0), pal.text_dim);
            y += 24.0;
            for (i, (a, sub, end)) in items.iter().enumerate() {
                if y + 45.0 > inner.bottom() {
                    break;
                }
                if side_row(ui, Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 42.0)), a, sub, end, (caption.as_str(), i)) {
                    chosen = Some(a.key_path.clone());
                }
                y += 45.0;
            }
            y += 12.0;
        }
        if programs.is_empty() {
            ui.painter().text(pos2(inner.left(), y), Align2::LEFT_TOP, "SELECTED", theme::bold(12.0), pal.text_dim);
            y += 24.0;
        }
        let hint = wrapped(ui, "Click a program to see what it is, how much space it takes and how to remove it.", theme::regular(12.5), pal.text_dim, inner.width());
        if y + hint.size().y <= inner.bottom() {
            ui.painter().galley(pos2(inner.left(), y), hint, pal.text_dim);
        }
        if chosen.is_some() {
            self.selected = chosen;
            self.reveal = true;
        }
    }

    /// The side card for the chosen program: what it is, its details, its actions, and where it is registered.
    fn detail_card(&mut self, ui: &mut Ui, rect: Rect, a: &AppInfo, cx: &mut Cx, today: NaiveDate) {
        let pal = p();
        paint_box(ui, rect);
        let footer_h = 52.0;
        let body = Rect::from_min_max(pos2(rect.left() + PAD, rect.top() + 16.0), pos2(rect.right() - 8.0, rect.bottom() - footer_h - 4.0));
        let mut child = child_ui(ui, body, Layout::top_down(Align::Min));
        egui::ScrollArea::vertical().id_salt("apps_detail").auto_shrink([false, false]).show(&mut child, |ui| {
            ui.set_width(body.width() - 10.0);
            self.detail_body(ui, a, cx, today);
        });

        // the footer band: whether an uninstaller is registered, and where the entry lives
        let band = Rect::from_min_max(pos2(rect.left() + PAD, rect.bottom() - footer_h), pos2(rect.right() - PAD, rect.bottom()));
        ui.painter().hline(rect.x_range().shrink(1.0), band.top(), Stroke::new(1.0, pal.border));
        let half = band.width() / 2.0;
        let registry = format!("{} · {}", a.hive, a.scope);
        let cells = [
            ("Uninstaller", if a.uninstall.is_empty() { "missing" } else { "found" }, if a.uninstall.is_empty() { pal.warn } else { pal.text }),
            ("Registry", registry.as_str(), pal.text),
        ];
        for (i, (key, value, color)) in cells.iter().enumerate() {
            let x = band.left() + i as f32 * half + if i > 0 { 14.0 } else { 0.0 };
            if i > 0 {
                ui.painter().vline(band.left() + half, (band.top() + 10.0)..=(band.bottom() - 10.0), Stroke::new(1.0, pal.border));
            }
            ui.painter().text(pos2(x, band.top() + 9.0), Align2::LEFT_TOP, *key, theme::regular(12.0), pal.text_dim);
            let g = text(ui, value, theme::bold(13.5), *color, half - 16.0);
            ui.painter().galley(pos2(x, band.top() + 25.0), g, *color);
        }
        hover(ui, Rect::from_min_size(pos2(band.left() + half, band.top()), vec2(half, footer_h)), "apps-registry", &a.key_path);
    }

    fn detail_body(&mut self, ui: &mut Ui, a: &AppInfo, cx: &mut Cx, today: NaiveDate) {
        let pal = p();
        let w = ui.available_width();

        // the tile and the name, with a way back to the summary
        let name = wrapped(ui, &a.name, theme::bold(16.0), pal.text, w - 32.0 - 11.0 - 30.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, name.size().y.max(32.0)), Sense::hover());
        paint_tile(ui, Rect::from_min_size(pos2(r.left(), r.center().y - 16.0), vec2(32.0, 32.0)), a);
        ui.painter().galley(pos2(r.left() + 43.0, r.center().y - name.size().y / 2.0), name, pal.text);
        let close = Rect::from_center_size(pos2(r.right() - 12.0, r.top() + 12.0), vec2(24.0, 24.0));
        let resp = ui.interact(close, ui.make_persistent_id("apps-close"), Sense::click()).on_hover_text("Back to the summary");
        if resp.hovered() {
            ui.painter().rect_filled(close, CornerRadius::same(6), pal.selection);
        }
        crate::icons::paint(ui, close.shrink(5.0), "dismiss", pal.text_dim);
        if resp.clicked() {
            self.selected = None;
        }
        ui.add_space(8.0);

        let pill = if is_bloat(a) {
            Some(("Possibly unwanted", pal.warn))
        } else if is_recent(a, today) {
            Some(("New", pal.accent))
        } else {
            None
        };
        if let Some((label, color)) = pill {
            let (pr, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
            let pw = ui.painter().layout_no_wrap(label.to_owned(), theme::bold(11.5), color).size().x + 16.0;
            paint_pill(ui, pr.left() + pw, pr.center().y, label, color);
            ui.add_space(6.0);
        }
        let about = about_text(a, today);
        if !about.is_empty() {
            ui.add(egui::Label::new(RichText::new(about).size(12.5).color(pal.text_dim)).wrap());
            ui.add_space(10.0);
        }

        let (start_text, start_color, start_link, start_tip) = match (self.startup.get(), self.startup.error()) {
            (Some(items), _) => {
                let hits = startup_hits(a, items, &self.shared);
                match hits.len() {
                    0 => ("No".to_owned(), pal.text, false, String::new()),
                    n => (
                        format!("Yes · {n} {}", if n == 1 { "entry" } else { "entries" }),
                        pal.warn,
                        true,
                        format!("{}\nClick to see it in Startup Manager", hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(", ")),
                    ),
                }
            }
            (None, Some(e)) => ("—".to_owned(), pal.text_dim, false, e.to_owned()),
            (None, None) => ("…".to_owned(), pal.text_dim, false, String::new()),
        };

        const NO_FOLDER: &str = "The installer did not report a folder that belongs only to this program";
        let own = has_own_folder(a, &self.shared);
        let insight = self.insight.as_ref().filter(|(k, _)| *k == a.key_path).map(|(_, i)| i);
        let (disk_text, disk_color, disk_tip) = match (own, insight.map(|i| i.disk)) {
            (false, _) => ("—".to_owned(), pal.text_dim, NO_FOLDER),
            (true, None) => ("…".to_owned(), pal.text_dim, "Counting the program folder"),
            (true, Some(Some((b, false)))) => (fmt_bytes(b), pal.text, "What the program's folder takes on the disk now"),
            (true, Some(Some((b, true)))) => (format!("≥ {}", fmt_bytes(b)), pal.text, "A large folder — counting stopped after a few seconds; the real size is at least this"),
            (true, Some(None)) => ("—".to_owned(), pal.text_dim, "The program folder could not be read"),
        };
        let (run_text, run_color, run_link, run_tip) = match (own, insight) {
            (false, _) => ("—".to_owned(), pal.text_dim, false, NO_FOLDER.to_owned()),
            (true, None) => ("…".to_owned(), pal.text_dim, false, "Looking for its processes".to_owned()),
            (true, Some(i)) if i.processes == 0 => ("No".to_owned(), pal.text, false, "Nothing runs from the program's folder".to_owned()),
            (true, Some(i)) => (
                format!("Yes · {} {}", i.processes, if i.processes == 1 { "process" } else { "processes" }),
                pal.accent,
                true,
                format!("{}
Click to see it in Process Monitor", i.running.join(", ")),
            ),
        };

        let half = (w - 12.0) / 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            field(ui, half, "Publisher", publisher_line(a), pal.text, false);
            field(ui, half, "Version", &or_dash(&a.version), pal.text, false);
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            field(ui, half, "Size", &size_text(a), pal.text, false).on_hover_text("What the installer reported");
            field(ui, half, "On disk", &disk_text, disk_color, false).on_hover_text(disk_tip);
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            field(ui, half, "Installed", &date_text(a), pal.text, false);
            if field(ui, half, "Running now", &run_text, run_color, run_link).on_hover_text(&run_tip).clicked() && run_link {
                *cx.nav = Some(PageId::Processes);
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let resp = field(ui, half, "Starts with Windows", &start_text, start_color, start_link);
            let resp = if start_tip.is_empty() { resp } else { resp.on_hover_text(&start_tip) };
            if start_link && resp.clicked() {
                *cx.nav = Some(PageId::Startup);
            }
            field(ui, half, "Installed for", if a.hive == "HKLM" { "All users" } else { "This user" }, pal.text, false);
        });
        ui.add_space(10.0);

        long_field(ui, "Location", if a.install_location.is_empty() { "Not reported by the installer" } else { &a.install_location });
        long_field(ui, "Uninstall command", &or_dash(&a.uninstall));
        long_field(ui, "Registry key", &a.key_path);
        ui.add_space(4.0);

        if a.uninstall.is_empty() {
            ui.label(widgets::faint("No uninstaller registered."));
        } else if wide_button(ui, w, "🗑 Uninstall…", true).clicked() {
            self.confirm = Some(Confirm::new(
                "uninstall",
                "Uninstall application",
                format!("Start the uninstaller of \"{}\"?\n\nThe program's own uninstaller opens; it may ask for administrator rights and remove the program's files and settings.", a.name),
                "Uninstall",
            ));
            self.pending = Some(a.clone());
        }
        ui.add_space(8.0);
        let half_b = (w - 8.0) / 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let can_open = !a.install_location.is_empty() && std::path::Path::new(&a.install_location).is_dir();
            let open = ui.add_enabled_ui(can_open, |ui| wide_button(ui, half_b, "📁 Open folder", false)).inner;
            if open.on_disabled_hover_text("The installer did not report a folder that exists").clicked() {
                util::open(&a.install_location);
            }
            if wide_button(ui, half_b, "🔍 Search online", false).clicked() {
                util::open(&web_search_url(&format!("{} {}", a.name, a.publisher)));
            }
        });
        ui.add_space(8.0);
        if wide_button(ui, w, "📋 Copy", false).on_hover_text("Name, version and publisher").clicked() {
            ui.ctx().copy_text(format!("{} {} — {}", a.name, a.version, a.publisher));
            cx.toast(Status::Ok, "Copied.");
        }
        ui.add_space(6.0);
    }
}

/// The Application cell: tile, name over publisher, and the row's marks at the right.
fn app_cell(ui: &mut Ui, a: &AppInfo, today: NaiveDate) {
    let pal = p();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let tile = Rect::from_min_size(pos2(r.left() + 2.0, r.center().y - 13.0), vec2(26.0, 26.0));
    paint_tile(ui, tile, a);
    let mut right = r.right() - 12.0;
    for (label, color) in row_pills(a, today).iter().rev() {
        right -= paint_pill(ui, right, r.center().y, label, *color) + 6.0;
    }
    let x = tile.right() + 10.0;
    let max_w = (right - 8.0 - x).max(20.0);
    let name = text(ui, &a.name, theme::bold(14.0), pal.text, max_w);
    let line = text(ui, publisher_line(a), theme::regular(12.0), pal.text_dim, max_w);
    let y0 = r.center().y - (name.size().y + line.size().y) / 2.0;
    let name_h = name.size().y;
    if name.elided {
        hover(ui, Rect::from_min_size(pos2(x, y0), name.size()), ("apps-name", &a.key_path), &a.name);
    }
    ui.painter().galley(pos2(x, y0), name, pal.text);
    ui.painter().galley(pos2(x, y0 + name_h), line, pal.text_dim);
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.list.ensure(&ctx, apps::installed);
        if self.selected.is_some() {
            self.startup.ensure(&ctx, startup::items);
        }

        if widgets::confirm_dialog(&ctx, &mut self.confirm).as_deref() == Some("uninstall") {
            if let Some(a) = self.pending.take() {
                self.uninstall(cx, &a);
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        self.actions(ui);
        ui.add_space(10.0);
        if let Some(e) = self.list.error() {
            widgets::error_box(ui, e);
            return;
        }
        let list = self.list.get().cloned();
        let today = chrono::Local::now().date_naive();
        let t = list.as_deref().map(|l| totals(l, today));
        self.figures_card(ui, t.as_ref());
        ui.add_space(GAP);
        self.filter_row(ui, t.as_ref());
        ui.add_space(10.0);

        let rows = list.as_deref().map(|l| view(l, self.filter, self.sort, &self.search, today)).unwrap_or_default();
        let width = ui.available_width();
        let room = ui.clip_rect().bottom() - ui.cursor().top() - 16.0;
        let (rect, _) = ui.allocate_exact_size(vec2(width, room.max(460.0)), Sense::hover());
        // in a small window the side card yields a little before the table starts dropping columns
        let side_w = SIDE_W.min((width * 0.34).max(SIDE_MIN));
        let table_rect = Rect::from_min_max(rect.min, pos2(rect.right() - side_w - GAP, rect.bottom()));
        let side_rect = Rect::from_min_max(pos2(rect.right() - side_w, rect.top()), rect.max);
        self.table_card(ui, table_rect, list.is_some(), &rows, today);
        let chosen = self.selected.as_ref().and_then(|k| list.as_deref()?.iter().find(|a| &a.key_path == k)).cloned();
        if let Some(a) = &chosen {
            self.update_insight(&ctx, a);
        }
        match chosen {
            Some(a) => self.detail_card(ui, side_rect, &a, cx, today),
            None => self.summary_side(ui, side_rect, list.as_deref(), today),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::startup::ApprovedRef;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn app(name: &str, publisher: &str, size_mb: Option<u64>, date: Option<NaiveDate>) -> AppInfo {
        AppInfo {
            name: name.into(),
            publisher: publisher.into(),
            version: "1.0".into(),
            size_bytes: size_mb.map(|m| m << 20),
            install_date: date,
            key_path: format!(r"HKLM\Uninstall\{name}"),
            hive: "HKLM",
            scope: "64-bit",
            ..Default::default()
        }
    }

    fn sample() -> Vec<AppInfo> {
        vec![
            app("Contoso Writer", "Contoso", Some(2048), Some(day(2026, 11, 30))),
            app("Fabrikam Player", "Fabrikam", Some(300), Some(day(2023, 5, 1))),
            app("McAfee LiveSafe", "McAfee", None, Some(day(2026, 12, 6))),
            app("Windows Driver Package - Contoso (usbport) USB", "Contoso", Some(1), None),
            app("alpha tool", "", Some(300), None),
        ]
    }

    fn names(rows: &[&AppInfo]) -> Vec<String> {
        rows.iter().map(|a| a.name.clone()).collect()
    }

    #[test]
    fn kinds_of_program() {
        let today = day(2026, 12, 7);
        let l = sample();
        assert!(is_driver(&l[3]) && !is_driver(&l[0]));
        assert!(is_bloat(&l[2]) && !is_bloat(&l[0]));
        // "AVG " keeps its space: it must not catch names that merely contain the letters
        assert!(!is_bloat(&app("Savegame Manager", "", None, None)));
        assert!(is_bloat(&app("AVG AntiVirus Free", "", None, None)));
        assert!(is_large(&l[0]) && !is_large(&l[1]) && !is_large(&l[2]));
        assert!(is_recent(&l[0], today) && is_recent(&l[2], today) && !is_recent(&l[1], today) && !is_recent(&l[4], today));
        assert!(is_recent(&app("x", "", None, Some(day(2026, 11, 7))), today));
        assert!(!is_recent(&app("x", "", None, Some(day(2026, 11, 6))), today));
    }

    #[test]
    fn views_filter_search_and_sort() {
        let today = day(2026, 12, 7);
        let l = sample();
        assert_eq!(names(&view(&l, Filter::All, Sort::Name, "", today)), ["alpha tool", "Contoso Writer", "Fabrikam Player", "McAfee LiveSafe"]);
        // equal sizes stay in name order; no size goes last
        assert_eq!(names(&view(&l, Filter::All, Sort::Size, "", today)), ["Contoso Writer", "alpha tool", "Fabrikam Player", "McAfee LiveSafe"]);
        assert_eq!(names(&view(&l, Filter::All, Sort::Newest, "", today)), ["McAfee LiveSafe", "Contoso Writer", "Fabrikam Player", "alpha tool"]);
        assert_eq!(names(&view(&l, Filter::All, Sort::Oldest, "", today)), ["Fabrikam Player", "Contoso Writer", "McAfee LiveSafe", "alpha tool"]);
        assert_eq!(names(&view(&l, Filter::Large, Sort::Size, "", today)), ["Contoso Writer"]);
        assert_eq!(names(&view(&l, Filter::Recent, Sort::Newest, "", today)), ["McAfee LiveSafe", "Contoso Writer"]);
        assert_eq!(names(&view(&l, Filter::Unwanted, Sort::Size, "", today)), ["McAfee LiveSafe"]);
        assert_eq!(names(&view(&l, Filter::Drivers, Sort::Size, "", today)), ["Windows Driver Package - Contoso (usbport) USB"]);
        // the search matches name, publisher and version, in any case
        assert_eq!(names(&view(&l, Filter::All, Sort::Name, "  CONTOSO ", today)), ["Contoso Writer"]);
        assert_eq!(view(&l, Filter::All, Sort::Name, "1.0", today).len(), 4);
        assert!(view(&l, Filter::All, Sort::Name, "nothing like it", today).is_empty());
        assert_eq!(Filter::Recent.default_sort(), Sort::Newest);
        assert_eq!(Filter::Large.default_sort(), Sort::Size);
    }

    #[test]
    fn totals_count_programs_only() {
        let t = totals(&sample(), day(2026, 12, 7));
        assert_eq!(t, Totals { programs: 4, bytes: (2048 + 300 + 300) << 20, recent: 2, unwanted: 1, publishers: 3, drivers: 1 });
    }

    #[test]
    fn tiles_follow_the_original() {
        assert_eq!(initial("3-Way Merge"), "3");
        assert_eq!(initial("  (beta) écran"), "B");
        assert_eq!(initial("élan"), "É");
        assert_eq!(initial("—"), "?");
        // FNV-1a 32 of "a" is 0xE40C292C; 3826002220 % 10 = 0
        assert_eq!(tile_index("a"), 0);
        assert_eq!(tile_index("  A "), tile_index("a"));
        assert_eq!(tile_index(""), (2_166_136_261u32 % 10) as usize);
        assert!(tile_index("Contoso Writer") < TILE_COLORS.len());
    }

    #[test]
    fn version_then_date_give_way_in_a_narrow_table() {
        let all = NAME_MIN + COL_W.iter().sum::<f32>() + 3.0 * 8.0;
        assert_eq!(visible_columns(all, 8.0), 4);
        assert_eq!(visible_columns(all - 1.0, 8.0), 3);
        assert_eq!(visible_columns(all - COL_W[2] - 8.0, 8.0), 3);
        assert_eq!(visible_columns(all - COL_W[2] - 9.0, 8.0), 2);
        // name and size stay even when they do not fit; the name column clips instead
        assert_eq!(visible_columns(100.0, 8.0), 2);
    }

    #[test]
    fn words_for_age_and_reasons() {
        let today = day(2026, 12, 7);
        assert_eq!(ago_text(today, today), "today");
        assert_eq!(ago_text(day(2026, 12, 6), today), "yesterday");
        assert_eq!(ago_text(day(2026, 12, 1), today), "6 days ago");
        assert_eq!(ago_text(day(2026, 12, 9), today), "today");
        let l = sample();
        assert_eq!(about_text(&l[1], today), "Installed about 3 years ago.");
        assert_eq!(about_text(&app("x", "", None, Some(day(2026, 10, 20))), today), "Installed about 1 month ago.");
        assert_eq!(about_text(&app("x", "", None, Some(day(2026, 8, 1))), today), "Installed about 4 months ago.");
        assert_eq!(about_text(&app("x", "", None, Some(day(2025, 12, 7))), today), "Installed about 1 year ago.");
        assert_eq!(about_text(&l[4], today), "");
        let w = about_text(&l[0], today);
        assert!(w.starts_with("Installed in the last 30 days.") && w.ends_with("One of the larger programs on this PC."));
        assert!(about_text(&l[2], today).starts_with("Often preinstalled"));
        assert_eq!(date_text(&l[1]), "01 May 2023");
        assert_eq!(date_text(&l[4]), "—");
        assert_eq!(publisher_line(&l[4]), "Unknown publisher");
    }

    fn entry(name: &str, command: &str) -> StartupItem {
        StartupItem {
            name: name.into(),
            command: command.into(),
            target: startup::exe_path(command),
            publisher: String::new(),
            location: "Registry — this user",
            enabled: true,
            target_exists: true,
            source: String::new(),
            approved: ApprovedRef { machine: false, subkey: "Run", value: name.into() },
        }
    }

    #[test]
    fn startup_entries_of_a_program() {
        let items = vec![
            entry("Contoso Sync", r#""C:\Apps\Contoso\sync.exe" --tray"#),
            entry("Other", r"C:\Apps\Contoso Two\run.exe"),
            entry("fabrikam player", r"D:\Elsewhere\fp.exe"),
            entry("Shared", r"C:\Program Files\Common\x.exe"),
            entry("Profile", r"C:\Users\someone\AppData\Local\tool.exe"),
        ];
        let shared: Vec<String> = [r"C:\Program Files", r"C:\Users\someone"].iter().map(|s| appinsight::norm_dir(s)).collect();
        let mut a = app("Contoso Writer", "Contoso", None, None);
        a.install_location = r"C:\Apps\Contoso\".into();
        assert_eq!(startup_hits(&a, &items, &shared).iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Contoso Sync"]);
        // named like the program, wherever it starts from
        let b = app("Fabrikam Player", "Fabrikam", None, None);
        assert_eq!(startup_hits(&b, &items, &shared).len(), 1);
        // a shared folder, a parent of one or a drive root claims nothing
        let mut c = app("Common", "", None, None);
        for folder in [r"C:\Program Files", r"C:\Users", r"C:\"] {
            c.install_location = folder.into();
            assert!(startup_hits(&c, &items, &shared).is_empty(), "{folder}");
        }
    }
}
