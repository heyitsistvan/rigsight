// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! System Information: the whole PC on one screen, laid out like the original's table view. A header of three boxes
//! (the computer; Windows, license, power and uptime; what to check), one row per component with its name, up to three
//! facts and a status, and below them every detail the inventory has.

use super::{Cx, Page as PageTrait};
use crate::collect::smart::SmartScan;
use crate::collect::sysfacts::{self, Screen, SysFacts, Tpm};
use crate::inventory::{DiskInfo, Inventory, NetAdapter, PartitionInfo, RamModule, SystemInfo};
use crate::logic::smart::Level;
use crate::sampler::BatteryLive;
use crate::settings::fmt_temp;
use crate::theme::{self, Palette, mix, p};
use crate::util::{Loadable, fmt_bytes, fmt_duration, fmt_size_dec, opt, or_dash};
use crate::widgets::{self, Status};
use chrono::{Datelike, NaiveDate};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Galley, Layout, Painter, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use std::sync::Arc;
use std::time::Duration;

/// The screens, protections and power plan change while the program runs (a monitor plugged in, the plan switched, the
/// antivirus turned off), so they are read again after this long.
const FACTS_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Page {
    facts: Loadable<SysFacts>,
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let Some(inv) = cx.inv else {
            return;
        };
        let ctx = ui.ctx().clone();
        if self.facts.loaded_at.is_some_and(|t| t.elapsed() > FACTS_TTL) {
            self.facts.reload(&ctx, || Ok(sysfacts::collect()));
        } else {
            self.facts.ensure(&ctx, || Ok(sysfacts::collect()));
        }
        let facts = self.facts.get();
        let (uptime, battery) = {
            let l = cx.live.read();
            (l.uptime_secs, l.battery.clone())
        };

        top_bar(ui, cx, inv, facts, uptime, facts.is_none() && self.facts.is_loading());
        ui.add_space(10.0);

        let today = chrono::Local::now().date_naive();
        let smart = cx.smart.get();
        let rows: Vec<Row> = [
            row_cpu(inv),
            row_memory(inv),
            row_storage(inv, smart),
            row_graphics(inv, today),
            row_display(inv, facts),
            row_power(inv, facts, &battery),
            row_network(inv),
            row_peripherals(inv, facts),
            row_windows(inv, today),
            row_protection(inv, facts),
        ]
        .into_iter()
        .flatten()
        .collect();

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            header(ui, inv, facts, uptime, &battery, &to_check(inv, facts, today));
            ui.add_space(GAP + 4.0);
            let width = ui.available_width();
            let cols = Columns::new(ui, width, &rows);
            for (i, row) in rows.iter().enumerate() {
                let (rect, _) = ui.allocate_exact_size(vec2(width, row_height(row)), Sense::hover());
                if ui.is_rect_visible(rect) {
                    paint_row(ui, rect, row, &cols, i);
                }
                ui.add_space(GAP);
            }
        });

        ui.add_space(14.0);
        details(ui, inv, facts, uptime);
    }
}

// ───────────────────────────── top bar ─────────────────────────────

fn top_bar(ui: &mut Ui, cx: &mut Cx, inv: &Inventory, facts: Option<&SysFacts>, uptime: u64, first_read: bool) {
    const ADMIN_NOTE: &str = "Drive health (SMART) and BitLocker need administrator rights.";
    let mut note_below = false;
    ui.horizontal(|ui| {
        let summary: Vec<String> = [inv.title(), inv.system.computer_name.clone(), inv.os.caption.clone()].into_iter().filter(|s| !s.trim().is_empty()).collect();
        ui.label(widgets::dim(summary.join("  ·  ")));
        if first_read {
            ui.add_space(8.0);
            widgets::spinner(ui);
            ui.label(widgets::faint("Reading the screens, the protection and the power plan…"));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::button(ui, "📄 HTML report").on_hover_text("Opens the Health Check, where the full report (hardware, health, drives) is saved").clicked() {
                *cx.nav = Some(super::PageId::Health);
                cx.toast(Status::Info, "Use \"Save HTML report\" on the Health Check page.");
            }
            if widgets::button(ui, "📋 Copy as text").clicked() {
                ui.ctx().copy_text(as_text(inv, facts, uptime));
                cx.toast(Status::Ok, "System information copied to the clipboard.");
            }
            // egui does not stop a label from running over the summary, so a note that does not fit goes below
            if !inv.elevated {
                if text_width(ui, ADMIN_NOTE, theme::regular(12.0)) + 12.0 <= ui.available_width() {
                    ui.label(widgets::faint(ADMIN_NOTE));
                } else {
                    note_below = true;
                }
            }
        });
    });
    if note_below {
        ui.label(widgets::faint(ADMIN_NOTE));
    }
}

// ───────────────────────────── layout ─────────────────────────────

const GAP: f32 = 8.0;
const PAD_X: f32 = 18.0;
const PAD_Y: f32 = 12.0;
const ICON_BOX: f32 = 40.0;
/// From a row's left edge to its name column: the padding, the icon box and a gap.
const NAME_X: f32 = PAD_X + ICON_BOX + 16.0;
const CELL_MARGIN: f32 = 16.0;
const RADIUS: u8 = 8;
const LABEL_H: f32 = 16.0;
const LABEL_GAP: f32 = 3.0;
const VALUE_H: f32 = 20.0;
const NAME_H: f32 = LABEL_H + 2.0 + 21.0;
const MARK_D: f32 = 16.0;
/// Below this width each row keeps two cells, as the original does in a narrow window.
const NARROW: f32 = 1100.0;
const HEAD_GAP: f32 = 14.0;
const HEAD_MIN_H: f32 = 150.0;
const BOX_PAD: f32 = 18.0;
const GIB: f64 = 1_073_741_824.0;
/// No update for longer than this counts as "not updated" (the original's limit).
const UPDATE_STALE_DAYS: i64 = 60;

fn f_label() -> FontId {
    theme::regular(12.5)
}

fn f_value() -> FontId {
    theme::bold(15.0)
}

fn f_title() -> FontId {
    theme::bold(15.5)
}

fn f_status() -> FontId {
    theme::bold(13.5)
}

/// One line of text, cut with "…" at `max_w` (`Galley::elided` says whether it was).
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

/// A one-line label whose parts have their own colour and weight ("Wi-Fi · connected").
fn spans_galley(ui: &Ui, parts: &[Span], size: f32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for s in parts {
        job.append(&s.text, 0.0, TextFormat::simple(if s.bold { theme::bold(size) } else { theme::regular(size) }, s.color));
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

// ───────────────────────────── header ─────────────────────────────

struct Fact {
    label: String,
    value: String,
    tip: Option<String>,
}

/// The computer's name and the facts beside its drawing: the serial, the case, the motherboard, the BIOS, the boot
/// mode and the PC name, of which the original shows the first three and the last.
fn machine_facts(inv: &Inventory) -> (String, Vec<Fact>) {
    let s = &inv.system;
    let b = &inv.board;
    let title = inv.title();
    let board_name = format!("{} {}", if known(&b.manufacturer) { b.manufacturer.trim() } else { "" }, if known(&b.product) { b.product.trim() } else { "" }).trim().to_string();
    let system_differs = known(&s.model) && !s.model.trim().eq_ignore_ascii_case(b.product.trim());
    let fact = |label: String, value: &str| Fact { label, value: value.trim().to_string(), tip: None };
    let mut facts = Vec::new();
    if known(&s.serial) {
        facts.push(fact("Serial number".into(), &s.serial));
    }
    if !s.chassis.is_empty() {
        facts.push(fact("Case type".into(), &s.chassis));
    }
    if known(&b.product) && (system_differs || board_name != title) {
        let maker = if known(&b.manufacturer) { format!(" · {}", b.manufacturer.trim()) } else { String::new() };
        facts.push(fact(format!("Motherboard{maker}"), &b.product));
    }
    if known(&b.bios_version) {
        let about: Vec<&str> = ["BIOS", b.bios_date.as_str(), b.bios_vendor.as_str()].into_iter().filter(|x| known(x)).collect();
        facts.push(fact(about.join(" · "), &b.bios_version));
    }
    if !b.firmware.is_empty() {
        facts.push(fact("Boot mode".into(), &b.firmware));
    }
    if !s.computer_name.is_empty() {
        let mut f = fact("Computer name".into(), &s.computer_name);
        if !s.domain.is_empty() {
            f.tip = Some(format!("{}\n{}: {}", s.computer_name, if s.part_of_domain { "Domain" } else { "Workgroup" }, s.domain));
        }
        facts.push(f);
    }
    if facts.len() > 4 {
        let last = facts.pop().expect("more than four");
        facts.truncate(3);
        facts.push(last);
    }
    (title, facts)
}

/// The middle box: Windows, the license, the power source and how long the PC has been running.
fn summary_lines(inv: &Inventory, facts: Option<&SysFacts>, uptime: u64, bat: &BatteryLive) -> Vec<(&'static str, String, Color32)> {
    let pal = p();
    let mut lines = Vec::new();
    let os: Vec<&str> = [inv.os.caption.as_str(), inv.os.display_version.as_str(), inv.os.architecture.as_str()].into_iter().filter(|s| !s.trim().is_empty()).collect();
    if !os.is_empty() {
        lines.push(("Windows", os.join(" · "), pal.text));
    }
    let lic = inv.os.license.as_str();
    if !lic.is_empty() {
        let c = if lic.starts_with("Licensed") {
            pal.ok
        } else if lic == "Unknown" {
            pal.text_dim
        } else if lic == "Unlicensed" {
            pal.crit
        } else {
            pal.warn
        };
        lines.push(("License", lic.to_string(), c));
    }
    let power = if bat.present || inv.battery.present {
        let state = if bat.charging {
            "charging"
        } else if bat.on_ac == Some(false) {
            "on battery"
        } else {
            "plugged in"
        };
        match bat.percent {
            Some(pct) => format!("{pct}% · {state}"),
            None => state.to_string(),
        }
    } else {
        match facts.map(|f| f.power.plan.as_str()).filter(|s| !s.is_empty()) {
            Some(plan) => format!("Mains · {plan}"),
            None => "Mains".into(),
        }
    };
    lines.push(("Power", power, pal.text));
    if uptime > 0 {
        lines.push(("Running for", fmt_duration(uptime), pal.text));
    }
    lines
}

/// The "To check" list: nearly full drives, the Windows support and update state and the protections that are off.
fn to_check(inv: &Inventory, facts: Option<&SysFacts>, today: NaiveDate) -> Vec<(String, Status)> {
    let mut items = Vec::new();
    for d in inv.disks.iter().filter(|d| d.size > 0) {
        for part in d.partitions.iter().filter(|x| x.size > 0) {
            let Some(used) = used_frac(part) else { continue };
            if used >= 0.85 {
                let free = part.free.unwrap_or(0);
                items.push((format!("{} almost full · {} free", part.letter, gb_text(free)), if used >= 0.95 { Status::Crit } else { Status::Warn }));
            }
        }
    }
    if !windows_supported(inv, today) {
        items.push(("No more security updates".into(), Status::Crit));
    }
    if let Some(days) = parse_date(&inv.os.last_update).map(|d| (today - d).num_days().max(0))
        && days > UPDATE_STALE_DAYS
    {
        items.push((format!("No Windows update for {days} days"), Status::Warn));
    }
    if let Some(f) = facts {
        let pr = Protections::of(inv, f);
        let (active, known) = pr.score();
        if known > 0 && active < known {
            items.push((format!("{active} of {known} protections active"), if pr.av == Some(false) { Status::Crit } else { Status::Warn }));
        }
    }
    items
}

fn header(ui: &mut Ui, inv: &Inventory, facts: Option<&SysFacts>, uptime: u64, bat: &BatteryLive, checks: &[(String, Status)]) {
    let w = ui.available_width();
    let (title, mfacts) = machine_facts(inv);
    let lines = summary_lines(inv, facts, uptime, bat);
    let kind = machine_kind(&inv.system);
    let fact_rows = mfacts.len().div_ceil(2) as f32;
    let h1 = 24.0 + if mfacts.is_empty() { 0.0 } else { 6.0 + fact_rows * 40.0 };
    let h2 = lines.len() as f32 * 25.0;
    let h3 = 26.0 + checks.len() as f32 * 24.0;
    let need1 = h1.max(if kind.is_some() { 80.0 } else { 0.0 }) + 32.0;
    let need23 = h2.max(h3) + 32.0;

    // three boxes side by side (1.3 : 1 : 1); in a narrow window the computer on top and the other two below
    let (b1, b2, b3) = if w < NARROW {
        let (top_h, bottom_h) = (need1.max(120.0), need23.max(120.0));
        let (rect, _) = ui.allocate_exact_size(vec2(w, top_h + HEAD_GAP + bottom_h), Sense::hover());
        let b1 = Rect::from_min_size(rect.min, vec2(w, top_h));
        let y = b1.bottom() + HEAD_GAP;
        if checks.is_empty() {
            (b1, Rect::from_min_size(pos2(rect.left(), y), vec2(w, bottom_h)), None)
        } else {
            let half = (w - HEAD_GAP) / 2.0;
            (b1, Rect::from_min_size(pos2(rect.left(), y), vec2(half, bottom_h)), Some(Rect::from_min_size(pos2(rect.left() + half + HEAD_GAP, y), vec2(half, bottom_h))))
        }
    } else {
        let (units, gaps) = if checks.is_empty() { (2.3, HEAD_GAP) } else { (3.3, 2.0 * HEAD_GAP) };
        let unit = (w - gaps) / units;
        let h = HEAD_MIN_H.max(need1).max(need23);
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let b1 = Rect::from_min_size(rect.min, vec2(unit * 1.3, h));
        let b2 = Rect::from_min_size(pos2(b1.right() + HEAD_GAP, rect.top()), vec2(unit, h));
        (b1, b2, (!checks.is_empty()).then(|| Rect::from_min_max(pos2(b2.right() + HEAD_GAP, rect.top()), rect.max)))
    };
    if !ui.is_rect_visible(b1.union(b2)) {
        return;
    }
    paint_box(ui, b1);
    paint_machine_box(ui, b1, &title, &mfacts, kind.filter(|_| b1.width() >= 380.0), h1);
    paint_box(ui, b2);
    paint_lines_box(ui, b2, &lines, h2);
    // with nothing to check the box is left out, as in the original
    if let Some(b3) = b3 {
        paint_box(ui, b3);
        paint_checks_box(ui, b3, checks, h3);
    }
}

/// The computer: its drawing, its name and the facts on two columns, labels above values.
fn paint_machine_box(ui: &Ui, b: Rect, title: &str, facts: &[Fact], art: Option<Machine>, block_h: f32) {
    let pal = p();
    let painter = ui.painter();
    let mut x = b.left() + BOX_PAD;
    if let Some(kind) = art {
        paint_machine(painter, Rect::from_min_size(pos2(x, b.center().y - 40.0), vec2(104.0, 80.0)), kind, &pal);
        x += 104.0 + 18.0;
    }
    let tw = b.right() - BOX_PAD - x;
    let mut y = b.center().y - block_h / 2.0;
    let g = text(ui, title, theme::bold(17.0), pal.text, tw);
    let title_rect = Rect::from_min_size(pos2(x, y), g.size());
    if g.elided {
        hover(ui, title_rect, "si-head-title", title);
    }
    painter.galley(title_rect.min, g, pal.text);
    y += 30.0;
    let cw = tw / 2.0;
    for (i, f) in facts.iter().enumerate() {
        let fx = x + (i % 2) as f32 * cw;
        let fy = y + (i / 2) as f32 * 40.0;
        let lg = text(ui, &f.label, f_label(), pal.text_dim, cw - 14.0);
        let vg = text(ui, &f.value, theme::bold(14.5), pal.text, cw - 14.0);
        let elided = lg.elided || vg.elided;
        let area = Rect::from_min_size(pos2(fx, fy), vec2(lg.size().x.max(vg.size().x), 37.0));
        painter.galley(pos2(fx, fy), lg, pal.text_dim);
        painter.galley(pos2(fx, fy + 17.0), vg, pal.text);
        if let Some(t) = f.tip.clone().or_else(|| elided.then(|| format!("{}\n{}", f.label, f.value))) {
            hover(ui, area, ("si-head-fact", i), &t);
        }
    }
}

/// Windows, license, power, running for: labels in one column, values in the next.
fn paint_lines_box(ui: &Ui, b: Rect, lines: &[(&str, String, Color32)], block_h: f32) {
    let pal = p();
    let painter = ui.painter();
    let x = b.left() + BOX_PAD;
    let label_w = lines.iter().map(|(l, _, _)| text_width(ui, l, theme::regular(13.0))).fold(0.0, f32::max) + 14.0;
    let mut y = b.center().y - (block_h - 7.0) / 2.0;
    for (i, (label, value, color)) in lines.iter().enumerate() {
        painter.text(pos2(x, y), Align2::LEFT_TOP, label, theme::regular(13.0), pal.text_dim);
        let vg = text(ui, value, theme::bold(13.5), *color, b.right() - BOX_PAD - x - label_w);
        let vr = Rect::from_min_size(pos2(x + label_w, y), vg.size());
        if vg.elided {
            hover(ui, vr, ("si-head-line", i), value);
        }
        painter.galley(vr.min, vg, *color);
        y += 25.0;
    }
}

fn paint_checks_box(ui: &Ui, b: Rect, checks: &[(String, Status)], block_h: f32) {
    let pal = p();
    let painter = ui.painter();
    let x = b.left() + BOX_PAD;
    let mut y = b.center().y - (block_h - 6.0) / 2.0;
    painter.text(pos2(x, y), Align2::LEFT_TOP, format!("To check · {}", checks.len()), theme::bold(12.5), pal.text_dim);
    y += 26.0;
    for (i, (t, st)) in checks.iter().enumerate() {
        painter.circle_filled(pos2(x + 4.0, y + 9.0), 4.0, st.color());
        let g = text(ui, t, theme::regular(13.5), pal.text, b.right() - BOX_PAD - x - 18.0);
        let r = Rect::from_min_size(pos2(x + 18.0, y), g.size());
        if g.elided {
            hover(ui, r, ("si-head-check", i), t);
        }
        painter.galley(r.min, g, pal.text);
        y += 24.0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Machine {
    Laptop,
    Tablet,
    AllInOne,
    Desktop,
}

/// The outline drawn for the computer, chosen by the case type the firmware reports; none when it reports none.
fn machine_kind(sys: &SystemInfo) -> Option<Machine> {
    match sys.chassis.as_str() {
        "" => None,
        "Tablet" | "Detachable" | "Handheld" => Some(Machine::Tablet),
        "All-in-one" => Some(Machine::AllInOne),
        _ if sys.is_laptop => Some(Machine::Laptop),
        _ => Some(Machine::Desktop),
    }
}

/// A generic outline of the computer in a 104 × 80 area.
fn paint_machine(painter: &Painter, r: Rect, kind: Machine, pal: &Palette) {
    let frame = pal.text_dim;
    let glass = mix(pal.card, pal.accent, 0.85);
    let c = r.center();
    match kind {
        Machine::Laptop => {
            let lid = Rect::from_min_size(pos2(c.x - 40.0, c.y - 30.0), vec2(80.0, 52.0));
            painter.rect(lid, CornerRadius::same(5), glass, Stroke::new(3.0, frame), StrokeKind::Inside);
            let y = lid.bottom() + 1.0;
            let deck = vec![pos2(lid.left() - 11.0, y), pos2(lid.right() + 11.0, y), pos2(lid.right() + 7.0, y + 7.0), pos2(lid.left() - 7.0, y + 7.0)];
            painter.add(Shape::convex_polygon(deck, frame, Stroke::NONE));
            painter.rect_filled(Rect::from_center_size(pos2(c.x, y + 1.5), vec2(18.0, 3.0)), CornerRadius::same(1), mix(frame, pal.card, 0.5));
        }
        Machine::AllInOne => {
            let body = Rect::from_min_size(pos2(c.x - 44.0, c.y - 37.0), vec2(88.0, 58.0));
            painter.rect_filled(body, CornerRadius::same(5), frame);
            painter.rect_filled(Rect::from_min_max(body.min + vec2(4.0, 4.0), pos2(body.right() - 4.0, body.bottom() - 12.0)), CornerRadius::same(2), glass);
            let y = body.bottom();
            painter.add(Shape::convex_polygon(vec![pos2(c.x - 8.0, y), pos2(c.x + 8.0, y), pos2(c.x + 11.0, y + 11.0), pos2(c.x - 11.0, y + 11.0)], frame, Stroke::NONE));
            painter.rect_filled(Rect::from_center_size(pos2(c.x, y + 13.0), vec2(44.0, 4.0)), CornerRadius::same(2), frame);
        }
        Machine::Tablet => {
            let body = Rect::from_center_size(c, vec2(58.0, 78.0));
            painter.rect_filled(body, CornerRadius::same(8), frame);
            painter.rect_filled(body.shrink(5.0), CornerRadius::same(4), glass);
            painter.circle_filled(pos2(c.x, body.top() + 2.5), 1.2, mix(frame, pal.card, 0.5));
        }
        Machine::Desktop => {
            let body = Rect::from_center_size(c, vec2(48.0, 76.0));
            painter.rect(body, CornerRadius::same(6), mix(pal.card, frame, 0.15), Stroke::new(2.5, frame), StrokeKind::Inside);
            for dy in [12.0, 20.0] {
                painter.line_segment([pos2(body.left() + 9.0, body.top() + dy), pos2(body.right() - 9.0, body.top() + dy)], Stroke::new(2.0, frame));
            }
            painter.circle_filled(pos2(c.x, body.top() + 34.0), 4.0, pal.accent);
            for dy in [16.0, 11.0, 6.0] {
                painter.line_segment([pos2(body.left() + 14.0, body.bottom() - dy), pos2(body.right() - 14.0, body.bottom() - dy)], Stroke::new(1.5, mix(frame, pal.card, 0.35)));
            }
        }
    }
}

// ───────────────────────────── rows: model ─────────────────────────────

#[derive(Clone)]
struct Span {
    text: String,
    color: Color32,
    bold: bool,
}

fn dim_span(text: impl Into<String>) -> Span {
    Span { text: text.into(), color: p().text_dim, bold: false }
}

#[derive(Clone)]
struct ScreenShape {
    w: f32,
    h: f32,
    primary: bool,
    built_in: bool,
    number: String,
    tip: String,
}

struct Timeline {
    left: String,
    right: String,
    /// Where the last update sits between the installation (0) and today (1).
    frac: f32,
    stale: bool,
    tip: String,
}

enum Visual {
    Value(String, Color32),
    /// `lit` of `count` small blocks (cores, gigabytes of video memory, tenths of battery health).
    Blocks { count: usize, lit: usize, color: Color32, height: f32 },
    /// The memory slots: a module's capacity, or None for a free slot; with the slot's name for the tooltip.
    Slots(Vec<(Option<String>, String)>),
    Screens(Vec<ScreenShape>),
    Battery { pct: u8, charging: bool },
    Timeline(Timeline),
    /// Protections: name and whether it is on.
    Chips(Vec<(String, bool)>),
}

struct Cell {
    label: Vec<Span>,
    visual: Visual,
    span: usize,
    tip: Option<String>,
}

impl Cell {
    fn fact(label: impl Into<String>, value: impl Into<String>) -> Cell {
        Cell::fact_colored(label, value, p().text)
    }

    fn fact_colored(label: impl Into<String>, value: impl Into<String>, color: Color32) -> Cell {
        Cell { label: vec![dim_span(label)], visual: Visual::Value(value.into(), color), span: 1, tip: None }
    }

    fn visual(label: impl Into<String>, visual: Visual) -> Cell {
        Cell { label: vec![dim_span(label)], visual, span: 1, tip: None }
    }

    fn bare(visual: Visual) -> Cell {
        Cell { label: Vec::new(), visual, span: 1, tip: None }
    }

    fn tip(mut self, tip: impl Into<String>) -> Cell {
        self.tip = Some(tip.into());
        self
    }
}

struct Pill {
    text: String,
    color: Color32,
    icon: Option<&'static str>,
    /// Grey and regular weight: information, not a verdict.
    neutral: bool,
}

impl Pill {
    fn neutral(text: impl Into<String>) -> Pill {
        Pill { text: text.into(), color: p().text_dim, icon: None, neutral: true }
    }
}

struct DiskLine {
    model: String,
    sub: String,
    pills: Vec<Pill>,
    parts: Vec<PartitionInfo>,
}

struct Disks {
    lines: Vec<DiskLine>,
    more: usize,
}

enum Body {
    Cells(Vec<Cell>),
    Disks(Disks),
}

struct Mark {
    text: String,
    status: Status,
    tip: Option<String>,
}

impl Mark {
    fn new(status: Status, text: impl Into<String>) -> Option<Mark> {
        Some(Mark { text: text.into(), status, tip: None })
    }
}

struct Row {
    icon: &'static str,
    caption: String,
    title: String,
    /// The full text behind a shortened title, or the whole list behind a count.
    title_tip: Option<String>,
    title_dim: bool,
    body: Body,
    mark: Option<Mark>,
}

impl Row {
    fn new(icon: &'static str, caption: &str, title: impl Into<String>, body: Body) -> Row {
        Row { icon, caption: caption.into(), title: title.into(), title_tip: None, title_dim: false, body, mark: None }
    }
}

// ───────────────────────────── rows: data ─────────────────────────────

fn row_cpu(inv: &Inventory) -> Option<Row> {
    let c = &inv.cpu;
    if c.name.is_empty() && c.cores == 0 {
        return None;
    }
    let mut cells = Vec::new();
    if c.cores > 0 {
        let label = if c.threads > 0 { format!("{} cores · {} threads", c.cores, c.threads) } else { format!("{} cores", c.cores) };
        let n = c.cores as usize;
        cells.push(Cell::visual(label, Visual::Blocks { count: n, lit: n, color: p().accent, height: 8.0 }));
    }
    if let Some(ghz) = base_ghz(&c.name, c.max_mhz) {
        cells.push(Cell::fact("Base clock", format!("{} GHz", num2(ghz))));
    }
    let cache: Vec<String> = [("L2", c.l2_kb), ("L3", c.l3_kb)].into_iter().filter(|(_, v)| *v > 0).map(|(n, v)| format!("{n} {}", kb(v))).collect();
    if !cache.is_empty() {
        cells.push(Cell::fact("Cache", cache.join(" · ")));
    }
    let title = clean_cpu_name(&c.name);
    let mut row = Row::new("developer_board", "Processor", title.clone(), Body::Cells(cells));
    row.title_tip = (title != c.name).then(|| c.name.clone());
    Some(row)
}

fn row_memory(inv: &Inventory) -> Option<Row> {
    let pal = p();
    let m = &inv.memory;
    if m.modules.is_empty() && m.total == 0 {
        return None;
    }
    let kind = m.modules.first().map(|x| x.kind.as_str()).unwrap_or("");
    let title = format!("{:.0} GB {kind}", m.total as f64 / GIB).trim().to_string();
    let mut cells = Vec::new();
    if !m.modules.is_empty() {
        let total = (m.slots.unwrap_or(0) as usize).max(m.modules.len());
        let mut slots: Vec<(Option<String>, String)> = m.modules.iter().map(|x| (Some(format!("{} GB", num1(x.capacity as f64 / GIB))), module_tip(x))).collect();
        slots.extend((m.modules.len()..total).map(|_| (None, "Free slot".to_string())));
        slots.truncate(8);
        cells.push(Cell::visual(format!("Slots · {} of {total} in use", m.modules.len()), Visual::Slots(slots)));
        let running = m.modules.iter().filter_map(|x| x.configured_mhz.or(x.speed_mhz)).max();
        let rated = m.modules.iter().filter_map(|x| x.speed_mhz).max();
        if let Some(r) = running {
            let label = match rated {
                Some(x) if x > r => format!("Modules rated {x} MHz"),
                _ => "Running speed".into(),
            };
            cells.push(Cell::fact(label, format!("{r} MHz")));
        }
    }
    let (mode, about) = channel_mode(&m.modules, m.slots.unwrap_or(0) as usize);
    let single = mode == ChannelMode::Single;
    if let Some(word) = mode.word() {
        cells.push(Cell::fact_colored("Channels", word, if single { pal.warn } else { pal.text }).tip(about));
    }
    let mut row = Row::new("memory", "Memory", title, Body::Cells(cells));
    // "OK" only when the channels are known: there is nothing else here to judge the memory by
    row.mark = match mode {
        ChannelMode::Unknown => None,
        ChannelMode::Single => Mark::new(Status::Warn, "Single channel"),
        _ => Mark::new(Status::Ok, "OK"),
    };
    Some(row)
}

fn module_tip(m: &RamModule) -> String {
    let slot = slot_name(m);
    let what = format!("{} {} {}", fmt_bytes(m.capacity), m.kind, m.form_factor).trim().to_string();
    let speed = m.configured_mhz.or(m.speed_mhz).map(|s| format!("{s} MHz")).unwrap_or_default();
    [slot, what, speed, m.manufacturer.clone(), m.part_number.clone()].into_iter().map(|s| s.trim().to_string()).filter(|s| known(s)).collect::<Vec<_>>().join("\n")
}

/// The slot and the bank, since boards often give two slots the same name ("DIMM 0" on channels A and B).
fn slot_name(m: &RamModule) -> String {
    [m.slot.trim(), m.bank.trim()].into_iter().filter(|s| known(s)).collect::<Vec<_>>().join(" · ")
}

fn is_external(d: &DiskInfo) -> bool {
    d.bus == "USB" || d.kind == "USB stick" || d.kind == "External drive"
}

/// Used share of a volume, when Windows reported its free space.
fn used_frac(part: &PartitionInfo) -> Option<f32> {
    let free = part.free?;
    (part.size > 0).then(|| (1.0 - free as f64 / part.size as f64).clamp(0.0, 1.0) as f32)
}

fn row_storage(inv: &Inventory, smart: Option<&SmartScan>) -> Option<Row> {
    let pal = p();
    let mut disks: Vec<&DiskInfo> = inv.disks.iter().filter(|d| d.size > 0).collect();
    if disks.is_empty() {
        disks = inv.disks.iter().collect();
    }
    if disks.is_empty() {
        return None;
    }
    let internal: Vec<&DiskInfo> = disks.iter().copied().filter(|d| !is_external(d)).collect();
    let usb = disks.len() - internal.len();
    let mut title = match internal.as_slice() {
        [] => String::new(),
        [d] => {
            let t = if d.kind.contains("SSD") {
                " SSD"
            } else if d.kind == "HDD" {
                " HDD"
            } else {
                ""
            };
            format!("{}{t}", fmt_size_dec(d.size))
        }
        many => format!("{} · {} drives", fmt_size_dec(many.iter().map(|d| d.size).sum()), many.len()),
    };
    if usb > 0 {
        title = if title.is_empty() { format!("{usb} USB") } else { format!("{title} + {usb} USB") };
    }

    let mut lines = Vec::new();
    let mut worst: (f32, String) = (0.0, String::new());
    let mut min_health = 100;
    for d in disks.iter().take(3) {
        let kind = if d.kind == "Unknown" { "" } else { d.kind.as_str() };
        let sub: Vec<String> = [kind.to_string(), fmt_size_dec(d.size)].into_iter().filter(|s| !s.is_empty()).collect();
        let mut pills = Vec::new();
        // no pill while SMART is still being read: "no health data" would be premature
        if let Some(s) = smart {
            match s.for_disk(d.index).map(|x| &x.verdict).filter(|v| v.has_data) {
                Some(v) => {
                    min_health = min_health.min(v.percent);
                    let color = match v.level {
                        Level::Good => pal.ok,
                        Level::Watch => pal.warn,
                        Level::Failing => pal.crit,
                        Level::Unknown => pal.text_dim,
                    };
                    let text = if v.is_life_left { format!("Life left {}%", v.percent) } else { format!("Health {}%", v.percent) };
                    pills.push(Pill { text, color, icon: Some("shield_checkmark"), neutral: false });
                }
                None => pills.push(Pill::neutral("no health data")),
            }
            if let Some(t) = s.temperature(d.index).filter(|t| *t > 0.0 && *t < 120.0) {
                pills.push(Pill::neutral(fmt_temp(Some(t as f32))));
            }
        }
        for part in d.partitions.iter().filter(|x| x.size as f64 >= 0.5 * GIB) {
            if let Some(u) = used_frac(part)
                && u > worst.0
            {
                worst = (u, part.letter.clone());
            }
        }
        let model = if d.model.trim().is_empty() { format!("Disk {}", d.index) } else { d.model.trim().to_string() };
        lines.push(DiskLine { model, sub: sub.join(" · "), pills, parts: d.partitions.iter().filter(|x| x.size > 0).cloned().collect() });
    }
    let mut row = Row::new("hard_drive", "Storage", title, Body::Disks(Disks { lines, more: disks.len().saturating_sub(3) }));
    row.mark = if min_health < 60 {
        Mark::new(Status::Crit, format!("Health {min_health}%"))
    } else if worst.0 >= 0.95 {
        Mark::new(Status::Crit, format!("{} almost full", worst.1))
    } else if worst.0 >= 0.85 || min_health < 90 {
        Mark::new(Status::Warn, "Needs attention")
    } else {
        Mark::new(Status::Ok, "OK")
    };
    Some(row)
}

fn row_graphics(inv: &Inventory, today: NaiveDate) -> Option<Row> {
    let pal = p();
    let gpus = &inv.gpus;
    // the dedicated card is the one that matters; an integrated one shows only when it is the only one
    let main = gpus.iter().find(|g| !is_integrated(&g.name) && !is_basic_driver(&g.name)).or(gpus.first())?;
    let integrated = is_integrated(&main.name);
    let basic = is_basic_driver(&main.name);
    let mut cells = Vec::new();
    if !integrated
        && !basic
        && let Some(gb) = main.vram.map(|v| v as f64 / GIB).filter(|gb| *gb >= 0.5)
    {
        let n = gb.round().max(1.0) as usize;
        cells.push(Cell::visual(format!("Video memory · {} GB", num1(gb)), Visual::Blocks { count: n, lit: n, color: pal.accent, height: 8.0 }));
    }
    if basic {
        cells.push(
            Cell::fact_colored("Windows uses its basic one", "Driver not installed", pal.warn)
                .tip("Windows shows the picture with its basic display driver: no 3D acceleration, low resolutions, no brightness control. The video card's own driver has to be installed."),
        );
    } else {
        let about = if integrated {
            "Part of the processor"
        } else if inv.system.is_laptop {
            "Separate chip"
        } else {
            "Separate card"
        };
        cells.push(Cell::fact("Type", if integrated { "Integrated" } else { "Dedicated" }).tip(about));
    }
    let version = main.driver_version.trim();
    if !basic && !version.is_empty() {
        let shown = driver_text(&main.name, version);
        let label = match parse_date(&main.driver_date) {
            Some(d) => format!("Driver · {}", d.format("%d %b %Y")),
            None => "Driver".into(),
        };
        let mut cell = Cell::fact(label, shown.clone());
        if shown != version {
            cell = cell.tip(format!("Driver {shown} (Windows version {version})"));
        }
        cells.push(cell);
    }
    if integrated && cells.len() < 3 {
        cells.push(Cell::fact("Taken from the RAM", "Shared memory").tip("An integrated video card has no memory of its own: it borrows from the computer's RAM, as much as it needs."));
    }
    for other in gpus.iter().filter(|g| !std::ptr::eq(*g, main)) {
        if cells.len() >= 3 {
            break;
        }
        let label = if is_integrated(&other.name) { "Integrated, for light work" } else { "Second video card" };
        cells.push(Cell::fact(label, gpu_short_name(&other.name)).tip(other.name.clone()));
    }

    let title = gpu_short_name(&main.name);
    let mut row = Row::new("gpu", "Graphics", title.clone(), Body::Cells(cells));
    row.title_tip = (title != main.name).then(|| main.name.clone());
    let year = parse_date(&main.driver_date).map(|d| d.year());
    row.mark = if basic {
        Mark::new(Status::Crit, "No driver")
    } else if let Some(y) = year.filter(|y| *y <= today.year() - 4) {
        // often the last driver the maker released for an old card: said without a warning colour
        Some(Mark {
            text: format!("Driver from {y}"),
            status: Status::Idle,
            tip: Some(format!("This driver is from {y}. For older graphics cards it is often the last one the maker released — the maker's site says if there is a newer one.")),
        })
    } else {
        Mark::new(Status::Ok, "OK")
    };
    Some(row)
}

fn row_display(inv: &Inventory, facts: Option<&SysFacts>) -> Option<Row> {
    let screens = &facts?.screens;
    if screens.is_empty() {
        return None;
    }
    // a monitor that could not be matched to its connection: alone on a laptop or all-in-one it is the built-in panel
    let own_panel = (inv.system.is_laptop || inv.system.chassis == "All-in-one") && screens.len() == 1;
    let built_in = |s: &Screen| if s.technology.is_some() { s.built_in() } else { own_panel };
    let several = screens.len() > 1;

    let max = screens.iter().map(screen_size).fold(0.0_f32, f32::max).max(1.0);
    let shapes = screens
        .iter()
        .take(4)
        .map(|s| {
            let mut w = (56.0 * screen_size(s) / max).max(26.0);
            let mut h = if s.width > 0 { w * s.height as f32 / s.width as f32 } else { w * 9.0 / 16.0 };
            if h > 56.0 {
                w *= 56.0 / h;
                h = 56.0;
            }
            ScreenShape { w, h, primary: s.primary, built_in: built_in(s), number: if several { s.number.to_string() } else { String::new() }, tip: format!("{} × {}", s.width, s.height) }
        })
        .collect();
    let mut cells = vec![Cell::bare(Visual::Screens(shapes))];

    let title = if several {
        for s in screens.iter().take(2) {
            let hz = s.hz.map(|h| format!(" · {} Hz", round_hz(h))).unwrap_or_default();
            let diag = s.diagonal_in().map(diagonal_text).unwrap_or_default();
            let link = if built_in(s) { "built-in screen".to_string() } else { s.connection().to_string() };
            let name = if known(&s.name) { s.name.clone() } else { String::new() };
            let about: Vec<String> = [name, diag, link, if s.primary { "main".into() } else { String::new() }].into_iter().filter(|x| !x.is_empty()).collect();
            let label = if about.is_empty() { "Screen".to_string() } else { about.join(" · ") };
            cells.push(Cell::fact(label, format!("{} · {} × {}{hz}", s.number, s.width, s.height)));
        }
        format!("{} monitors", screens.len())
    } else {
        let s = &screens[0];
        let name = resolution_name(s.width, s.height);
        cells.push(Cell::fact(if name.is_empty() { "Resolution" } else { name }, format!("{} × {}", s.width, s.height)));
        if let Some(h) = s.hz {
            cells.push(Cell::fact("Refresh rate", format!("{} Hz", round_hz(h))));
        }
        if known(&s.name) && !s.name.to_ascii_lowercase().contains("generic") {
            s.name.clone()
        } else if built_in(s) {
            "Built-in screen".into()
        } else {
            format!("{} × {}", s.width, s.height)
        }
    };
    Some(Row::new("desktop", "Display", title, Body::Cells(cells)))
}

/// The width the drawing gives a screen: its real width when the monitor reports it, otherwise from its pixels.
fn screen_size(s: &Screen) -> f32 {
    if s.width_cm > 0 { s.width_cm as f32 } else { s.width as f32 / 40.0 }
}

fn row_power(inv: &Inventory, facts: Option<&SysFacts>, bat: &BatteryLive) -> Option<Row> {
    let pal = p();
    let has_battery = bat.present || inv.battery.present;
    let on_battery = has_battery && bat.on_ac == Some(false);
    let source = if on_battery { "On battery" } else { "Plugged in" };
    let title = match facts.map(|f| f.power.plan.as_str()).filter(|s| !s.is_empty()) {
        Some(plan) => format!("{source} · {plan}"),
        None => source.to_string(),
    };
    let mut cells = Vec::new();
    let mut mark = None;
    if has_battery {
        if let Some(pct) = bat.percent {
            let state = if bat.charging {
                "Charging"
            } else if pct >= 99 {
                "Full"
            } else if bat.on_ac == Some(true) {
                "Plugged in"
            } else {
                "On battery"
            };
            cells.push(Cell::visual(state, Visual::Battery { pct: pct.min(100), charging: bat.charging }));
        }
        if let Some(h) = inv.battery.health_pct() {
            let h = h.round() as i32;
            let color = if h >= 80 {
                pal.ok
            } else if h >= 60 {
                pal.warn
            } else {
                pal.crit
            };
            cells.push(Cell::visual(format!("Health {h}%"), Visual::Blocks { count: 10, lit: ((h as f32) / 10.0).round() as usize, color, height: 10.0 }));
            mark = if h >= 80 { Mark::new(Status::Ok, "OK") } else { Mark::new(if h >= 60 { Status::Warn } else { Status::Crit }, format!("Health {h}%")) };
        }
        if let (Some(full), Some(design)) = (inv.battery.full_mwh, inv.battery.design_mwh) {
            let label = match inv.battery.cycles {
                Some(1) => "Capacity · 1 cycle".to_string(),
                Some(n) => format!("Capacity · {n} cycles"),
                None => "Capacity".into(),
            };
            cells.push(Cell::fact(label, format!("{} / {} Wh", num1(full as f64 / 1000.0), num1(design as f64 / 1000.0))));
        }
    }
    if let Some(f) = facts {
        let pw = &f.power;
        let (screen, sleep) = if on_battery { (pw.screen_off_dc, pw.sleep_dc) } else { (pw.screen_off_ac, pw.sleep_ac) };
        let rest = [("Screen off after", screen.map(fmt_idle)), ("Sleep after", sleep.map(fmt_idle)), ("Fast startup", pw.fast_startup.map(|on| if on { "On" } else { "Off" }.to_string()))];
        for (label, value) in rest {
            if cells.len() < 3
                && let Some(v) = value
            {
                cells.push(Cell::fact(label, v));
            }
        }
    }
    if cells.is_empty() {
        return None;
    }
    let mut row = Row::new(if has_battery { "battery_5" } else { "flash" }, "Power plan", title, Body::Cells(cells));
    row.mark = mark;
    Some(row)
}

fn row_network(inv: &Inventory) -> Option<Row> {
    let pal = p();
    let mobile: Vec<&NetAdapter> = inv.adapters.iter().filter(|a| is_mobile(a)).collect();
    let wifi: Vec<&NetAdapter> = inv.adapters.iter().filter(|a| a.kind == "Wi-Fi" && !is_mobile(a)).collect();
    let wired: Vec<&NetAdapter> = inv.adapters.iter().filter(|a| a.kind == "Ethernet" && !is_mobile(a) && !a.name.to_ascii_lowercase().contains("bluetooth")).collect();
    // a virtual card (Hyper-V, VPN) stands for the LAN only when there is no real one
    let real: Vec<&NetAdapter> = wired.iter().copied().filter(|a| !is_virtual(a)).collect();
    let lan = if real.is_empty() { wired } else { real };
    let line = |kind: &str, a: &NetAdapter, state: &str, list: &[&NetAdapter]| {
        let up = has_ip(a);
        let mut name = short_device_name(&clean_name(&a.name));
        if kind == "Wi-Fi"
            && let Some(g) = wifi_generation(&a.name)
        {
            name = format!("{name} · {g}");
        }
        let label = vec![dim_span(format!("{kind}  ·  ")), Span { text: state.into(), color: if up { pal.ok } else { pal.text_dim }, bold: up }];
        let tip = list.iter().map(|x| describe(x)).collect::<Vec<_>>().join("\n\n");
        Cell { label, visual: Visual::Value(name, if up { pal.text } else { pal.text_dim }), span: 1, tip: Some(tip) }
    };
    let mut cells = Vec::new();
    if let Some(a) = pick(&wifi) {
        cells.push(line("Wi-Fi", a, if has_ip(a) { "connected" } else { "not connected" }, &wifi));
    }
    if let Some(a) = pick(&lan) {
        let state = if has_ip(a) {
            "connected"
        } else if a.status == "Media disconnected" {
            "no cable"
        } else {
            "not connected"
        };
        cells.push(line("LAN", a, state, &lan));
    }
    if let Some(a) = pick(&mobile) {
        cells.push(line("Mobile broadband (SIM)", a, if has_ip(a) { "connected" } else { "not connected" }, &mobile));
    }
    if let Some(bt) = inv.bluetooth.first() {
        let label = vec![dim_span("Bluetooth  ·  "), Span { text: "present".into(), color: pal.ok, bold: true }];
        cells.push(Cell { label, visual: Visual::Value(short_device_name(&clean_name(bt)), pal.text), span: 1, tip: Some(inv.bluetooth.join("\n")) });
    }
    if cells.is_empty() {
        return None;
    }
    cells.truncate(3);
    let connected = [&wifi, &lan, &mobile].iter().filter(|l| l.iter().any(|a| has_ip(a))).count();
    let title = match connected {
        0 => "Not connected".to_string(),
        1 => "1 connection active".to_string(),
        n => format!("{n} connections active"),
    };
    let mut row = Row::new("globe", "Network", title, Body::Cells(cells));
    row.title_dim = connected == 0;
    row.mark = if inv.adapters.iter().any(has_ip) { Mark::new(Status::Ok, "Connected") } else { Mark::new(Status::Warn, "Not connected") };
    Some(row)
}

/// The adapter a network row shows: the connected one, otherwise the first.
fn pick<'a>(list: &[&'a NetAdapter]) -> Option<&'a NetAdapter> {
    list.iter().copied().find(|a| has_ip(a)).or(list.first().copied())
}

/// The adapter's name, addresses and speed, for the tooltip.
fn describe(a: &NetAdapter) -> String {
    let ips: Vec<&str> = a.ipv4.iter().map(|s| s.as_str()).filter(|ip| real_ip(ip)).collect();
    let speed = a.speed_bps.map(|s| format!("{} Mb/s", s / 1_000_000)).unwrap_or_default();
    [a.name.clone(), ips.join(", "), a.mac.clone(), speed].into_iter().filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

fn row_peripherals(inv: &Inventory, facts: Option<&SysFacts>) -> Option<Row> {
    let usb = &facts?.usb;
    let audio = &inv.audio;
    if usb.is_empty() && audio.is_empty() {
        return None;
    }
    // hubs, controllers and generic HID entries are not devices the user recognises
    let candidates = usb.iter().filter(|n| !is_system_device(n)).chain(audio.iter());
    // the same device sometimes appears twice ("… Camera (Built-in)" and "… camera"): the longer name stays
    let mut shown: Vec<&str> = Vec::new();
    for n in candidates.map(String::as_str) {
        match shown.iter().position(|s| same_device_key(s) == same_device_key(n)) {
            Some(i) if n.len() > shown[i].len() => shown[i] = n,
            Some(_) => {}
            None => shown.push(n),
        }
    }
    let cells = shown.iter().take(3).map(|n| Cell::fact(device_kind(n), short_device_name(n)).tip(*n)).collect();
    let parts: Vec<String> = [(usb.len(), "USB"), (audio.len(), "audio")].into_iter().filter(|(n, _)| *n > 0).map(|(n, w)| format!("{n} {w}")).collect();
    let mut row = Row::new("usb_plug", "Peripherals", parts.join(" · "), Body::Cells(cells));
    row.title_tip = (shown.len() > 3).then(|| shown.join("\n"));
    Some(row)
}

fn row_windows(inv: &Inventory, today: NaiveDate) -> Option<Row> {
    let pal = p();
    let os = &inv.os;
    if os.caption.is_empty() {
        return None;
    }
    let installed = parse_date(&os.install_date);
    let updated = parse_date(&os.last_update);
    let days = updated.map(|d| (today - d).num_days().max(0));
    let stale = days.is_some_and(|d| d > UPDATE_STALE_DAYS);
    let mut cells = Vec::new();
    if let Some(t) = timeline(installed, updated, today, stale) {
        cells.push(Cell::bare(Visual::Timeline(t)));
    }
    if !os.build.is_empty() {
        cells.push(Cell::fact("Build", format!("{}{}", os.build, os.ubr.map(|u| format!(".{u}")).unwrap_or_default())));
    }
    if let (Some(d), Some(n)) = (updated, days) {
        let ago = match n {
            0 => "today".to_string(),
            1 => "yesterday".to_string(),
            n => format!("{n} days ago"),
        };
        cells.push(Cell::fact_colored("Last Update", ago, if stale { pal.warn } else { pal.text }).tip(d.format("%-d %b %Y").to_string()));
    }
    let mut row = Row::new("windows", "Operating System", os.caption.clone(), Body::Cells(cells));
    row.mark = if !windows_supported(inv, today) {
        Mark::new(Status::Crit, "No more security updates")
    } else if stale {
        Mark::new(Status::Warn, "Not updated")
    } else {
        Mark::new(Status::Ok, "OK")
    };
    Some(row)
}

/// Installed → last update → today, with the update's place on the line.
fn timeline(installed: Option<NaiveDate>, updated: Option<NaiveDate>, today: NaiveDate, stale: bool) -> Option<Timeline> {
    let mut start = installed.or(updated)?;
    let update = updated.unwrap_or(start);
    if update < start {
        start = update;
    }
    let total = (today - start).num_days().max(1) as f32;
    let frac = ((update - start).num_days() as f32 / total).clamp(0.08, 0.92);
    Some(Timeline {
        left: format!("Installed {}", start.format("%b %Y")),
        right: format!("Updated {}", update.format("%b %Y")),
        frac,
        stale,
        tip: format!("{} → {}", start.format("%-d %b %Y"), update.format("%-d %b %Y")),
    })
}

/// The five protections the original counts; None = could not be read.
struct Protections {
    av: Option<bool>,
    av_name: Option<String>,
    firewall: Option<bool>,
    secure_boot: Option<bool>,
    tpm: Option<bool>,
    bitlocker: Option<bool>,
}

impl Protections {
    fn of(inv: &Inventory, f: &SysFacts) -> Protections {
        let active = f.active_antivirus();
        let tpm = match f.tpm {
            Some(Tpm::Present(_)) => Some(true),
            Some(Tpm::Absent) => Some(false),
            None if inv.board.tpm.starts_with("TPM") || inv.board.tpm == "Present" => Some(true),
            None if inv.board.tpm == "Not present" => Some(false),
            None => None,
        };
        Protections {
            // on means switched on and with current signatures, as in Windows Security
            av: f.antivirus.as_ref().map(|_| active.is_some_and(|a| a.enabled && a.up_to_date)),
            av_name: active.map(|a| a.name.clone()),
            firewall: f.firewall,
            secure_boot: inv.board.secure_boot,
            tpm,
            bitlocker: f.bitlocker,
        }
    }

    fn named(&self) -> [(&'static str, Option<bool>); 5] {
        let defender = self.av_name.as_deref().is_none_or(|n| n.to_ascii_lowercase().contains("defender"));
        [(if defender { "Defender" } else { "Antivirus" }, self.av), ("Firewall", self.firewall), ("Secure Boot", self.secure_boot), ("TPM", self.tpm), ("BitLocker", self.bitlocker)]
    }

    /// (on, known)
    fn score(&self) -> (usize, usize) {
        let named = self.named();
        (named.iter().filter(|(_, v)| *v == Some(true)).count(), named.iter().filter(|(_, v)| v.is_some()).count())
    }
}

fn row_protection(inv: &Inventory, facts: Option<&SysFacts>) -> Option<Row> {
    let pal = p();
    let f = facts?;
    let pr = Protections::of(inv, f);
    let (active, known) = pr.score();
    if known == 0 {
        return None;
    }
    let chips = pr.named().iter().filter_map(|(n, v)| v.map(|on| (n.to_string(), on))).collect();
    let mut cells = vec![Cell { label: Vec::new(), visual: Visual::Chips(chips), span: 2, tip: None }];
    if f.antivirus.is_some() {
        let name = pr.av_name.clone().unwrap_or_else(|| "No antivirus found".into());
        cells.push(Cell::fact_colored("Antivirus", name, if pr.av == Some(true) { pal.text } else { pal.warn }));
    }
    let mut row = Row::new("shield_checkmark", "Protection", format!("{active} of {known} protections active"), Body::Cells(cells));
    row.mark = if active < known { Mark::new(if pr.av == Some(false) { Status::Crit } else { Status::Warn }, "Attention") } else { Mark::new(Status::Ok, "OK") };
    Some(row)
}

// ───────────────────────────── rows: painting ─────────────────────────────

/// Where the cells of every row sit, so that the columns line up from row to row.
struct Columns {
    name_w: f32,
    cells_x: f32,
    unit: f32,
    ratios: &'static [f32],
    status_w: f32,
}

impl Columns {
    fn new(ui: &Ui, width: f32, rows: &[Row]) -> Columns {
        let narrow = width < NARROW;
        let name_w = (width * 0.17).clamp(170.0, 250.0);
        let longest = rows.iter().filter_map(|r| r.mark.as_ref()).map(|m| text_width(ui, &m.text, f_status())).fold(0.0, f32::max);
        let status_w = longest.clamp(70.0, if narrow { 130.0 } else { 210.0 }) + MARK_D + 7.0 + 12.0;
        let ratios: &'static [f32] = if narrow { &[1.3, 1.0] } else { &[1.3, 1.0, 1.0] };
        let cells_x = NAME_X + name_w;
        let unit = (width - cells_x - PAD_X - status_w).max(140.0) / ratios.iter().sum::<f32>();
        Columns { name_w, cells_x, unit, ratios, status_w }
    }

    /// Left edge (from the row's left) and usable width of `span` columns from column `col`.
    fn cell(&self, col: usize, span: usize) -> (f32, f32) {
        let end = (col + span).min(self.ratios.len());
        let x = self.cells_x + self.unit * self.ratios[..col].iter().sum::<f32>();
        (x, (self.unit * self.ratios[col..end].iter().sum::<f32>() - CELL_MARGIN).max(10.0))
    }
}

fn visual_height(v: &Visual) -> f32 {
    match v {
        Visual::Value(..) => VALUE_H,
        Visual::Blocks { height, .. } => height + 4.0,
        Visual::Slots(_) => 22.0,
        Visual::Screens(list) => list.iter().map(|s| s.h + if s.built_in { 4.0 } else { 8.0 }).fold(0.0, f32::max),
        Visual::Battery { .. } => 18.0,
        Visual::Timeline(_) => LABEL_H + 4.0 + 12.0,
        Visual::Chips(_) => 24.0,
    }
}

fn cell_height(c: &Cell) -> f32 {
    (if c.label.is_empty() { 0.0 } else { LABEL_H + LABEL_GAP }) + visual_height(&c.visual)
}

fn disk_left_height(l: &DiskLine) -> f32 {
    18.0 + 16.0 + if l.pills.is_empty() { 0.0 } else { 25.0 }
}

const MAP_H: f32 = 16.0 + 3.0 + 14.0;

fn disk_line_height(l: &DiskLine) -> f32 {
    disk_left_height(l).max(if l.parts.is_empty() { 0.0 } else { MAP_H })
}

fn disks_height(d: &Disks) -> f32 {
    let lines: f32 = d.lines.iter().map(disk_line_height).sum();
    lines + 10.0 * d.lines.len().saturating_sub(1) as f32 + if d.more > 0 { 20.0 } else { 0.0 }
}

fn row_height(row: &Row) -> f32 {
    let content = match &row.body {
        Body::Cells(cells) => cells.iter().map(cell_height).fold(0.0, f32::max),
        Body::Disks(d) => disks_height(d),
    };
    content.max(NAME_H).max(ICON_BOX) + 2.0 * PAD_Y
}

fn paint_row(ui: &Ui, rect: Rect, row: &Row, cols: &Columns, key: usize) {
    let pal = p();
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let cy = rect.center().y;
    let icon_box = Rect::from_center_size(pos2(rect.left() + PAD_X + ICON_BOX / 2.0, cy), vec2(ICON_BOX, ICON_BOX));
    painter.rect_filled(icon_box, CornerRadius::same(9), mix(pal.card, pal.accent, if pal.dark { 0.16 } else { 0.10 }));
    crate::icons::paint(ui, Rect::from_center_size(icon_box.center(), vec2(22.0, 22.0)), row.icon, pal.accent);

    let nx = rect.left() + NAME_X;
    let nw = cols.name_w - CELL_MARGIN;
    let top = cy - NAME_H / 2.0;
    painter.galley(pos2(nx, top), text(ui, &row.caption, f_label(), pal.text_dim, nw), pal.text_dim);
    let color = if row.title_dim { pal.text_dim } else { pal.text };
    let title = text(ui, &row.title, f_title(), color, nw);
    let title_rect = Rect::from_min_size(pos2(nx, top + LABEL_H + 2.0), title.size());
    let tip = row.title_tip.clone().or_else(|| title.elided.then(|| row.title.clone()));
    painter.galley(title_rect.min, title, color);
    if let Some(t) = tip {
        hover(ui, title_rect, ("si-title", key), &t);
    }

    match &row.body {
        Body::Cells(cells) => {
            let mut col = 0;
            for (i, cell) in cells.iter().enumerate() {
                if col >= cols.ratios.len() {
                    break;
                }
                let (x, w) = cols.cell(col, cell.span);
                col += cell.span;
                let h = cell_height(cell);
                paint_cell(ui, Rect::from_min_size(pos2(rect.left() + x, cy - h / 2.0), vec2(w, h)), cell, (key, i));
            }
        }
        Body::Disks(d) => paint_disks(ui, rect, d, cols, key),
    }
    if let Some(m) = &row.mark {
        paint_mark(ui, rect, m, cols, key);
    }
}

fn paint_cell(ui: &Ui, area: Rect, cell: &Cell, key: (usize, usize)) {
    let pal = p();
    let mut y = area.top();
    let mut elided = false;
    if !cell.label.is_empty() {
        let g = spans_galley(ui, &cell.label, 12.5, area.width());
        elided |= g.elided;
        ui.painter().galley(pos2(area.left(), y), g, pal.text_dim);
        y += LABEL_H + LABEL_GAP;
    }
    let vis = Rect::from_min_max(pos2(area.left(), y), area.max);
    elided |= paint_visual(ui, vis, &cell.visual, key);
    let full = || {
        let label: String = cell.label.iter().map(|s| s.text.as_str()).collect();
        match &cell.visual {
            Visual::Value(v, _) => format!("{label}\n{v}").trim().to_string(),
            _ => label,
        }
    };
    if let Some(t) = cell.tip.clone().or_else(|| elided.then(full)) {
        hover(ui, area, ("si-cell", key), &t);
    }
}

/// Paints a cell's picture or value; returns true when its text had to be cut.
fn paint_visual(ui: &Ui, vis: Rect, v: &Visual, key: (usize, usize)) -> bool {
    let pal = p();
    let painter = ui.painter();
    match v {
        Visual::Value(s, color) => {
            let g = text(ui, s, f_value(), *color, vis.width());
            let elided = g.elided;
            painter.galley(vis.min, g, *color);
            return elided;
        }
        Visual::Blocks { count, lit, color, height } => {
            let n = (*count).clamp(1, 64);
            let pitch = (vis.width() / n as f32).min(30.0);
            let bw = if pitch > 10.0 { pitch - 4.0 } else { (pitch - 1.5).max(1.0) };
            for i in 0..n {
                let r = Rect::from_min_size(pos2(vis.left() + i as f32 * pitch, vis.top() + 3.0), vec2(bw, *height));
                painter.rect_filled(r, CornerRadius::same(2), if i < *lit { *color } else { pal.gauge_track });
            }
        }
        Visual::Slots(slots) => {
            let n = slots.len().max(1) as f32;
            let bw = ((vis.width() - 6.0 * (n - 1.0)) / n).clamp(20.0, 52.0);
            for (i, (cap, tip)) in slots.iter().enumerate() {
                let r = Rect::from_min_size(pos2(vis.left() + i as f32 * (bw + 6.0), vis.top()), vec2(bw, 22.0));
                match cap {
                    Some(c) => {
                        painter.rect_filled(r, CornerRadius::same(4), pal.accent);
                        painter.text(r.center(), Align2::CENTER_CENTER, c, theme::bold(12.0), Color32::WHITE);
                    }
                    None => {
                        let b = r.shrink(0.5);
                        let outline = [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom(), b.left_top()];
                        painter.extend(Shape::dashed_line(&outline, Stroke::new(1.0, pal.text_dim), 3.0, 2.0));
                        painter.text(r.center(), Align2::CENTER_CENTER, "free", theme::regular(11.5), pal.text_dim);
                    }
                }
                if !tip.is_empty() {
                    hover(ui, r, ("si-slot", key, i), tip);
                }
            }
        }
        Visual::Screens(list) => {
            let bottom = vis.top() + visual_height(v);
            let mut x = vis.left();
            for (i, s) in list.iter().enumerate() {
                let c = if s.primary { pal.accent } else { pal.text_dim };
                let stand = if s.built_in { 4.0 } else { 8.0 };
                let left = if s.built_in { x + 7.0 } else { x };
                let panel = Rect::from_min_size(pos2(left, bottom - stand - s.h), vec2(s.w, s.h));
                painter.rect(panel, CornerRadius::same(if s.built_in { 3 } else { 2 }), mix(pal.card, c, 0.10), Stroke::new(2.0, c), StrokeKind::Inside);
                if !s.number.is_empty() {
                    painter.text(panel.center(), Align2::CENTER_CENTER, &s.number, theme::bold(13.0), c);
                }
                if s.built_in {
                    let deck = Rect::from_min_size(pos2(x, panel.bottom()), vec2(s.w + 14.0, 4.0));
                    painter.rect_filled(deck, CornerRadius { nw: 0, ne: 0, sw: 3, se: 3 }, c);
                    x += s.w + 14.0 + 12.0;
                } else {
                    painter.rect_filled(Rect::from_center_size(pos2(panel.center().x, panel.bottom() + 2.5), vec2(4.0, 5.0)), CornerRadius::ZERO, c);
                    painter.rect_filled(Rect::from_center_size(pos2(panel.center().x, panel.bottom() + 6.5), vec2((s.w * 0.38).max(14.0), 3.0)), CornerRadius::same(1), c);
                    x += s.w + 12.0;
                }
                hover(ui, Rect::from_min_max(panel.min, pos2(panel.right(), bottom)), ("si-screen", key, i), &s.tip);
            }
        }
        Visual::Battery { pct, charging } => {
            let shell = Rect::from_min_size(vis.min, vec2(40.0, 18.0));
            painter.rect_stroke(shell, CornerRadius::same(4), Stroke::new(1.5, pal.text_dim), StrokeKind::Inside);
            let inner = shell.shrink(3.5);
            let fw = inner.width() * (*pct as f32 / 100.0).clamp(0.03, 1.0);
            painter.rect_filled(Rect::from_min_size(inner.min, vec2(fw, inner.height())), CornerRadius::same(2), if *pct >= 20 { pal.ok } else { pal.crit });
            let nub = Rect::from_min_size(pos2(shell.right() + 1.0, shell.center().y - 3.5), vec2(2.5, 7.0));
            painter.rect_filled(nub, CornerRadius { nw: 0, ne: 1, sw: 0, se: 1 }, pal.text_dim);
            let t = painter.text(pos2(nub.right() + 8.0, shell.center().y), Align2::LEFT_CENTER, format!("{pct} %"), theme::bold(14.0), pal.text);
            if *charging {
                crate::icons::paint(ui, Rect::from_min_size(pos2(t.right() + 8.0, shell.center().y - 8.0), vec2(16.0, 16.0)), "flash", pal.ok);
            }
        }
        Visual::Timeline(t) => {
            let half = vis.width() / 2.0 - 4.0;
            let a = text(ui, &t.left, f_label(), pal.text_dim, half);
            let (font, color) = if t.stale { (theme::bold(12.5), pal.warn) } else { (f_label(), pal.text_dim) };
            let b = text(ui, &t.right, font, color, half);
            let bx = vis.right() - b.size().x;
            painter.galley(vis.min, a, pal.text_dim);
            painter.galley(pos2(bx, vis.top()), b, color);
            hover(ui, Rect::from_min_size(vis.min, vec2(vis.width(), LABEL_H)), ("si-timeline", key), &t.tip);
            let ly = vis.top() + LABEL_H + 4.0 + 6.0;
            let (x0, x2) = (vis.left() + 4.5, vis.right() - 4.5);
            let x1 = x0 + (x2 - x0) * t.frac;
            let up = if t.stale { pal.warn } else { pal.accent };
            painter.line_segment([pos2(x0, ly), pos2(x1, ly)], Stroke::new(3.0, pal.accent));
            painter.line_segment([pos2(x1, ly), pos2(x2, ly)], Stroke::new(3.0, up));
            painter.circle_filled(pos2(x0, ly), 4.5, pal.accent);
            painter.circle_filled(pos2(x1, ly), 4.5, up);
            painter.circle_filled(pos2(x2, ly), 4.5, pal.text_dim);
        }
        Visual::Chips(list) => {
            let mut x = vis.left();
            for (i, (name, on)) in list.iter().enumerate() {
                let (font, color) = if *on { (theme::bold(12.5), pal.text) } else { (theme::regular(12.5), pal.text_dim) };
                let g = text(ui, name, font, color, 200.0);
                let w = 8.0 + 12.0 + 5.0 + g.size().x + 10.0;
                if x + w > vis.right() + CELL_MARGIN {
                    break;
                }
                let r = Rect::from_min_size(pos2(x, vis.top()), vec2(w, 24.0));
                let (fill, edge) = if *on { (mix(pal.card, pal.ok, 0.18), pal.ok) } else { (Color32::TRANSPARENT, pal.text_dim) };
                painter.rect(r, CornerRadius::same(12), fill, Stroke::new(1.2, edge), StrokeKind::Inside);
                let icon = Rect::from_min_size(pos2(r.left() + 8.0, r.center().y - 6.0), vec2(12.0, 12.0));
                crate::icons::paint(ui, icon, if *on { "checkmark" } else { "dismiss" }, if *on { pal.ok } else { pal.warn });
                let gy = r.center().y - g.size().y / 2.0;
                painter.galley(pos2(r.left() + 25.0, gy), g, color);
                hover(ui, r, ("si-chip", key, i), if *on { "On" } else { "Off" });
                x += w + 6.0;
            }
        }
    }
    false
}

fn paint_disks(ui: &Ui, rect: Rect, d: &Disks, cols: &Columns, key: usize) {
    let pal = p();
    let painter = ui.painter();
    let (lx, lw) = cols.cell(0, 1);
    let (mx, mw) = cols.cell(1, 2);
    let mut y = rect.center().y - disks_height(d) / 2.0;
    for (i, line) in d.lines.iter().enumerate() {
        let lh = disk_line_height(line);
        let x = rect.left() + lx;
        let mut ly = y + (lh - disk_left_height(line)) / 2.0;
        let g = text(ui, &line.model, theme::bold(13.5), pal.text, lw);
        let model_rect = Rect::from_min_size(pos2(x, ly), g.size());
        if g.elided {
            hover(ui, model_rect, ("si-disk", key, i), &line.model);
        }
        painter.galley(model_rect.min, g, pal.text);
        ly += 18.0;
        painter.galley(pos2(x, ly), text(ui, &line.sub, theme::regular(12.0), pal.text_dim, lw), pal.text_dim);
        ly += 16.0;
        if !line.pills.is_empty() {
            paint_pills(ui, pos2(x, ly + 5.0), &line.pills, lw);
        }
        if !line.parts.is_empty() {
            paint_partitions(ui, Rect::from_min_size(pos2(rect.left() + mx, y + (lh - MAP_H) / 2.0), vec2(mw, MAP_H)), &line.parts, (key, i));
        }
        y += lh + 10.0;
    }
    if d.more > 0 {
        painter.text(pos2(rect.left() + lx, y - 6.0), Align2::LEFT_TOP, format!("+ {}", d.more), theme::regular(12.0), pal.text_dim);
    }
}

fn paint_pills(ui: &Ui, at: egui::Pos2, pills: &[Pill], max_w: f32) {
    let pal = p();
    let painter = ui.painter();
    let mut x = at.x;
    for pill in pills {
        let font = if pill.neutral { theme::regular(12.0) } else { theme::bold(12.0) };
        let g = text(ui, &pill.text, font, pill.color, max_w);
        let icon_w = if pill.icon.is_some() { 18.0 } else { 0.0 };
        let w = 8.0 + icon_w + g.size().x + 9.0;
        if x + w > at.x + max_w {
            break;
        }
        let r = Rect::from_min_size(pos2(x, at.y), vec2(w, 20.0));
        painter.rect_filled(r, CornerRadius::same(10), mix(pal.card, pill.color, if pill.neutral { 0.12 } else { 0.15 }));
        if let Some(icon) = pill.icon {
            crate::icons::paint(ui, Rect::from_min_size(pos2(r.left() + 8.0, r.center().y - 6.5), vec2(13.0, 13.0)), icon, pill.color);
        }
        let gy = r.center().y - g.size().y / 2.0;
        painter.galley(pos2(r.left() + 8.0 + icon_w, gy), g, pill.color);
        x += w + 6.0;
    }
}

/// The partition map of a disk: each volume as wide as its share of the disk, filled as much as it is used, with the
/// letter and free space above (only the free space when the volume is narrow).
fn paint_partitions(ui: &Ui, area: Rect, parts: &[PartitionInfo], key: (usize, usize)) {
    let pal = p();
    let painter = ui.painter();
    let tiny = |x: &PartitionInfo| (x.size as f64) < 0.5 * GIB;
    let disk_total = parts.iter().map(|x| x.size as f64).sum::<f64>().max(1.0);
    let weight = |x: &PartitionInfo| (x.size as f64 / GIB).max(1.0);
    let flex_total: f64 = parts.iter().filter(|x| !tiny(x)).map(weight).sum::<f64>().max(1.0);
    let fixed = parts.iter().filter(|x| tiny(x)).count() as f32 * 14.0;
    let flex_w = (area.width() - 3.0 * parts.len().saturating_sub(1) as f32 - fixed).max(0.0);
    let mut x = area.left();
    for (j, part) in parts.iter().enumerate() {
        let w = if tiny(part) { 14.0 } else { flex_w * (weight(part) / flex_total) as f32 };
        let used = used_frac(part);
        let fill = match used {
            Some(u) if u >= 0.95 => pal.crit,
            Some(u) if u >= 0.85 => pal.warn,
            _ => pal.accent,
        };
        let letter = if part.letter.is_empty() { "—" } else { part.letter.as_str() };
        let full = match part.free {
            Some(f) => format!("{letter} · {} free of {}", gb_text(f), gb_text(part.size)),
            None => format!("{letter} · {}", gb_text(part.size)),
        };
        if !tiny(part) {
            let hot = used.is_some_and(|u| u >= 0.85);
            let (font, color) = if hot { (theme::bold(12.0), fill) } else { (theme::regular(12.0), pal.text_dim) };
            // a narrow volume, or one whose full text does not fit, shows only its free space
            let narrow = (part.size as f64 / disk_total) < 0.35 || text_width(ui, &full, font.clone()) > w - 4.0;
            let shown = match part.free {
                Some(f) if narrow => format!("{letter} · {} free", gb_text(f)),
                _ => full.clone(),
            };
            painter.galley(pos2(x, area.top()), text(ui, &shown, font, color, w - 4.0), color);
        }
        let track = Rect::from_min_size(pos2(x, area.top() + 19.0), vec2(w, 14.0));
        painter.rect_filled(track, CornerRadius::same(4), mix(pal.card, pal.text_dim, 0.22));
        if let Some(u) = used.filter(|_| !tiny(part)) {
            painter.rect_filled(Rect::from_min_size(track.min, vec2(track.width() * u, 14.0)), CornerRadius::same(4), fill);
        }
        let about: Vec<&str> = [part.label.trim(), part.fs.trim()].into_iter().filter(|s| !s.is_empty()).collect();
        let tip = if about.is_empty() { full } else { format!("{full}\n{}", about.join(" · ")) };
        hover(ui, Rect::from_min_max(pos2(x, area.top()), pos2(x + w, track.bottom())), ("si-part", key, j), &tip);
        x += w + 3.0;
    }
}

fn paint_mark(ui: &Ui, rect: Rect, m: &Mark, cols: &Columns, key: usize) {
    let color = m.status.color();
    let g = text(ui, &m.text, f_status(), color, cols.status_w - MARK_D - 7.0 - 12.0);
    let cy = rect.center().y;
    let tr = Rect::from_min_size(pos2(rect.right() - PAD_X - g.size().x, cy - g.size().y / 2.0), g.size());
    let icon = Rect::from_center_size(pos2(tr.left() - 7.0 - MARK_D / 2.0, cy), vec2(MARK_D, MARK_D));
    let name = match m.status {
        Status::Ok => "checkmark_circle_filled",
        Status::Info | Status::Idle => "info_filled",
        Status::Warn | Status::Crit => "error_circle_filled",
    };
    crate::icons::paint(ui, icon, name, color);
    let tip = m.tip.clone().or_else(|| g.elided.then(|| m.text.clone()));
    ui.painter().galley(tr.min, g, color);
    if let Some(t) = tip {
        hover(ui, icon.union(tr), ("si-mark", key), &t);
    }
}

// ───────────────────────────── details ─────────────────────────────

fn detail_card(ui: &mut Ui, icon: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    widgets::card(ui, |ui| {
        widgets::card_header(ui, icon, title, None);
        add(ui);
    });
    ui.add_space(8.0);
}

fn on_off(v: Option<bool>, on: &str, off: &str) -> String {
    match v {
        Some(true) => on.into(),
        Some(false) => off.into(),
        None => "—".into(),
    }
}

fn tpm_text(inv: &Inventory, facts: Option<&SysFacts>) -> String {
    match facts.and_then(|f| f.tpm) {
        Some(Tpm::Present("")) => "Present".into(),
        Some(Tpm::Present(v)) => format!("TPM {v}"),
        Some(Tpm::Absent) => "Not present".into(),
        None => or_dash(&inv.board.tpm),
    }
}

fn screen_text(s: &Screen) -> String {
    let mut t = format!("{} × {}", s.width, s.height);
    if let Some(h) = s.hz {
        t.push_str(&format!(" @ {} Hz", round_hz(h)));
    }
    let link = if s.built_in() { "built-in" } else { s.connection() };
    for part in [s.name.trim().to_string(), s.diagonal_in().map(diagonal_text).unwrap_or_default(), link.to_string(), if s.primary { "main".into() } else { String::new() }] {
        if !part.is_empty() {
            t.push_str(" · ");
            t.push_str(&part);
        }
    }
    t
}

fn details(ui: &mut Ui, inv: &Inventory, facts: Option<&SysFacts>, uptime: u64) {
    widgets::section(ui, "Details");
    ui.add_space(4.0);
    ui.columns(2, |cols| {
        let left = &mut cols[0];
        detail_card(left, "desktop", "System", |ui| {
            let s = &inv.system;
            widgets::kv_grid(ui, "si_sys", &[
                ("Manufacturer", or_dash(&s.manufacturer)),
                ("Model", or_dash(&s.model)),
                ("Family", or_dash(&s.family)),
                ("SKU", or_dash(&s.sku)),
                ("Serial number", or_dash(&s.serial)),
                ("Form", or_dash(&s.chassis)),
                ("Computer name", or_dash(&s.computer_name)),
                ("Signed-in user", or_dash(&s.user)),
            ]);
        });
        detail_card(left, "developer_board", "Processor", |ui| {
            let c = &inv.cpu;
            widgets::kv_grid(ui, "si_cpu", &[
                ("Name", or_dash(&c.name)),
                ("Cores / threads", format!("{} / {}", c.cores, c.threads)),
                ("Max clock", if c.max_mhz > 0 { format!("{} MHz", c.max_mhz) } else { "—".into() }),
                ("L2 / L3 cache", format!("{} / {}", kb(c.l2_kb), kb(c.l3_kb))),
                ("Socket", or_dash(&c.socket)),
                ("Architecture", or_dash(&c.architecture)),
                ("Virtualization", on_off(c.virtualization, "Enabled in firmware", "Disabled in firmware")),
            ]);
        });
        detail_card(left, "gpu", "Graphics & displays", |ui| {
            for g in &inv.gpus {
                ui.label(widgets::strong(&g.name));
                widgets::kv_grid(ui, "si_gpu", &[
                    ("Video memory", g.vram.map(fmt_bytes).unwrap_or_else(|| "—".into())),
                    ("Driver", format!("{} ({})", or_dash(&g.driver_version), or_dash(&g.driver_date))),
                    ("Mode", if g.resolution.is_empty() { "—".into() } else { format!("{}{}", g.resolution, g.refresh_hz.map(|r| format!(" @ {r} Hz")).unwrap_or_default()) }),
                    ("Status", or_dash(&g.status)),
                ]);
                ui.add_space(4.0);
            }
            if !inv.monitors.is_empty() {
                ui.label(widgets::strong("Monitors"));
                for m in &inv.monitors {
                    let maker = if m.manufacturer.is_empty() { String::new() } else { format!(" ({})", m.manufacturer) };
                    ui.label(format!("• {}{maker}{}", m.name, m.year.map(|y| format!(", {y}")).unwrap_or_default()));
                }
            }
            if let Some(f) = facts.filter(|f| !f.screens.is_empty()) {
                ui.add_space(4.0);
                ui.label(widgets::strong("Screens"));
                for s in &f.screens {
                    ui.label(format!("• {}: {}", s.number, screen_text(s)));
                }
            }
        });
        detail_card(left, "memory", "Memory", |ui| {
            let m = &inv.memory;
            widgets::kv_grid(ui, "si_mem", &[
                ("Installed", m.summary()),
                ("Modules", format!("{}{}", m.modules.len(), m.slots.map(|s| format!(" in {s} slot(s)")).unwrap_or_default())),
                ("Board maximum", m.max_capacity.map(fmt_bytes).unwrap_or_else(|| "—".into())),
            ]);
            for x in &m.modules {
                ui.add_space(4.0);
                ui.label(widgets::strong(format!("{} · {}", or_dash(&slot_name(x)), format!("{} {} {}", fmt_bytes(x.capacity), x.kind, x.form_factor).trim())));
                widgets::kv_grid(ui, "si_mod", &[
                    ("Speed", x.configured_mhz.or(x.speed_mhz).map(|s| format!("{s} MHz")).unwrap_or_else(|| "—".into())),
                    ("Manufacturer", or_dash(&x.manufacturer)),
                    ("Part number", or_dash(&x.part_number)),
                    ("Serial", or_dash(&x.serial)),
                ]);
            }
        });
        detail_card(left, "hard_drive", "Storage", |ui| {
            for (i, d) in inv.disks.iter().enumerate() {
                if i > 0 {
                    ui.add_space(4.0);
                }
                ui.label(widgets::strong(format!("{} · {}", d.index, or_dash(&d.model))));
                let volumes: Vec<String> = d
                    .partitions
                    .iter()
                    .map(|x| match x.free {
                        Some(f) => format!("{} {} free of {}", x.letter, gb_text(f), gb_text(x.size)),
                        None => format!("{} {}", x.letter, gb_text(x.size)),
                    })
                    .collect();
                widgets::kv_grid(ui, "si_disk", &[
                    ("Type", or_dash(&d.kind)),
                    ("Size", fmt_size_dec(d.size)),
                    ("Bus", or_dash(&d.bus)),
                    ("Firmware", or_dash(&d.firmware)),
                    ("Volumes", or_dash(&volumes.join(" · "))),
                ]);
            }
        });

        let right = &mut cols[1];
        detail_card(right, "board", "Motherboard & firmware", |ui| {
            let b = &inv.board;
            widgets::kv_grid(ui, "si_board", &[
                ("Board", or_dash(&format!("{} {}", b.manufacturer, b.product))),
                ("Board version", or_dash(&b.version)),
                ("BIOS", or_dash(&format!("{} {}", b.bios_vendor, b.bios_version))),
                ("BIOS date", or_dash(&b.bios_date)),
                ("Boot mode", or_dash(&b.firmware)),
                ("Secure Boot", match b.secure_boot {
                    Some(true) => "Enabled".into(),
                    Some(false) => "Disabled".into(),
                    None => "Not supported".into(),
                }),
                ("TPM", tpm_text(inv, facts)),
            ]);
        });
        detail_card(right, "windows", "Windows", |ui| {
            let os = &inv.os;
            let mut rows = vec![
                ("Edition", or_dash(&os.caption)),
                ("Version", format!("{} (build {}{})", or_dash(&os.display_version), os.build, os.ubr.map(|u| format!(".{u}")).unwrap_or_default())),
                ("Architecture", or_dash(&os.architecture)),
                ("Installed", or_dash(&os.install_date)),
                ("Last update", or_dash(&os.last_update)),
                ("Last boot", or_dash(&os.last_boot)),
            ];
            if uptime > 0 {
                rows.push(("Running for", fmt_duration(uptime)));
            }
            rows.push(("License", or_dash(&os.license)));
            rows.push((if inv.system.part_of_domain { "Domain" } else { "Workgroup" }, or_dash(&inv.system.domain)));
            if let Some(f) = facts {
                rows.push(("Power plan", or_dash(&f.power.plan)));
            }
            widgets::kv_grid(ui, "si_win", &rows);
        });
        if let Some(f) = facts {
            detail_card(right, "shield_checkmark", "Protection", |ui| {
                let mut rows: Vec<(&str, String)> = Vec::new();
                match &f.antivirus {
                    Some(list) if list.is_empty() => rows.push(("Antivirus", "None registered in Windows Security".into())),
                    Some(list) => {
                        for a in list {
                            let state = if a.enabled { if a.up_to_date { "on, up to date" } else { "on, signatures out of date" } } else { "off" };
                            rows.push(("Antivirus", format!("{} · {state}", a.name)));
                        }
                    }
                    None => rows.push(("Antivirus", "—".into())),
                }
                rows.push(("Firewall", on_off(f.firewall, "On", "Off")));
                rows.push(("Secure Boot", on_off(inv.board.secure_boot, "On", "Off")));
                rows.push(("TPM", tpm_text(inv, facts)));
                let bitlocker = match f.bitlocker {
                    None if !inv.elevated => "Needs administrator".into(),
                    v => on_off(v, "On (Windows drive)", "Off (Windows drive)"),
                };
                rows.push(("BitLocker", bitlocker));
                widgets::kv_grid(ui, "si_prot", &rows);
            });
        }
        detail_card(right, "wifi_1", "Network adapters", |ui| {
            for a in &inv.adapters {
                ui.horizontal(|ui| {
                    widgets::dot(ui, if a.connected { p().ok } else { p().text_faint });
                    ui.label(widgets::strong(&a.name));
                    ui.label(widgets::dim(format!("{} · {}", a.kind, a.status)));
                });
                if a.connected {
                    widgets::kv_grid(ui, "si_net", &[
                        ("IPv4", or_dash(&a.ipv4.join(", "))),
                        ("Gateway", or_dash(&a.gateway.join(", "))),
                        ("DNS", or_dash(&a.dns.join(", "))),
                        ("MAC", or_dash(&a.mac)),
                        ("Link speed", a.speed_bps.map(|s| format!("{} Mb/s", s / 1_000_000)).unwrap_or_else(|| "—".into())),
                        ("DHCP", opt(a.dhcp.map(|d| if d { "yes" } else { "no" }))),
                    ]);
                }
                ui.add_space(4.0);
            }
        });
        if inv.battery.present {
            detail_card(right, "battery_5", "Battery", |ui| {
                let b = &inv.battery;
                let wh = |v: Option<u64>| v.map(|v| format!("{:.1} Wh", v as f64 / 1000.0)).unwrap_or_else(|| "—".into());
                widgets::kv_grid(ui, "si_batt", &[
                    ("Name", or_dash(&b.name)),
                    ("Manufacturer", or_dash(&b.manufacturer)),
                    ("Chemistry", or_dash(&b.chemistry)),
                    ("Design capacity", wh(b.design_mwh)),
                    ("Full charge capacity", wh(b.full_mwh)),
                    ("Health", b.health_pct().map(|h| format!("{h:.0}%")).unwrap_or_else(|| "—".into())),
                    ("Cycles", opt(b.cycles)),
                ]);
            });
        }
        let usb = facts.map(|f| f.usb.as_slice()).unwrap_or_default();
        if !usb.is_empty() || !inv.audio.is_empty() || !inv.bluetooth.is_empty() {
            detail_card(right, "usb_plug", "Peripherals", |ui| {
                for (title, list) in [("USB", usb), ("Audio", inv.audio.as_slice()), ("Bluetooth", inv.bluetooth.as_slice())] {
                    if list.is_empty() {
                        continue;
                    }
                    ui.label(widgets::strong(title));
                    for n in list {
                        ui.label(format!("• {n}"));
                    }
                    ui.add_space(4.0);
                }
            });
        }
    });
    if !inv.errors.is_empty() {
        ui.add_space(4.0);
        ui.collapsing(format!("{} item(s) Windows did not report", inv.errors.len()), |ui| {
            for e in &inv.errors {
                ui.label(widgets::faint(e));
            }
        });
    }
}

/// Plain-text summary for the clipboard.
fn as_text(inv: &Inventory, facts: Option<&SysFacts>, uptime: u64) -> String {
    let mut s = String::new();
    let mut l = |k: &str, v: String| s.push_str(&format!("{k:<18} {v}\n"));
    l("Computer", inv.title());
    l("Serial", or_dash(&inv.system.serial));
    l("Processor", format!("{} ({}C/{}T)", inv.cpu.name, inv.cpu.cores, inv.cpu.threads));
    l("Memory", inv.memory.summary());
    for g in &inv.gpus {
        l("Graphics", format!("{} {}", g.name, g.vram.map(fmt_bytes).unwrap_or_default()));
    }
    if let Some(f) = facts {
        for sc in &f.screens {
            l("Screen", screen_text(sc));
        }
    }
    for d in &inv.disks {
        l("Disk", format!("{} · {} · {}", d.model, d.kind, fmt_size_dec(d.size)));
    }
    l("Board", format!("{} {}", inv.board.manufacturer, inv.board.product));
    l("BIOS", format!("{} {} ({})", inv.board.bios_vendor, inv.board.bios_version, inv.board.bios_date));
    l("Windows", format!("{} {} build {}", inv.os.caption, inv.os.display_version, inv.os.build));
    if uptime > 0 {
        l("Running for", fmt_duration(uptime));
    }
    if let Some(f) = facts {
        if !f.power.plan.is_empty() {
            l("Power plan", f.power.plan.clone());
        }
        if let Some(a) = f.active_antivirus() {
            l("Antivirus", format!("{} ({})", a.name, if a.enabled { "on" } else { "off" }));
        }
        l("Firewall", on_off(f.firewall, "on", "off"));
        l("Secure Boot", on_off(inv.board.secure_boot, "on", "off"));
        l("TPM", tpm_text(inv, facts));
        if f.bitlocker.is_some() {
            l("BitLocker", on_off(f.bitlocker, "on", "off"));
        }
    }
    for a in inv.adapters.iter().filter(|a| a.connected) {
        l("Network", format!("{} · {}", a.name, a.ipv4.join(", ")));
    }
    if inv.battery.present {
        l("Battery", format!("{} · health {}", inv.battery.name, inv.battery.health_pct().map(|h| format!("{h:.0}%")).unwrap_or_else(|| "—".into())));
    }
    s
}

// ───────────────────────────── text helpers ─────────────────────────────

/// Placeholders firmware writes instead of leaving a field empty.
const JUNK: [&str; 12] = [
    "to be filled by o.e.m.",
    "to be filled by oem",
    "default string",
    "system manufacturer",
    "system product name",
    "system serial number",
    "not applicable",
    "not specified",
    "unknown",
    "o.e.m",
    "n/a",
    "none",
];

fn known(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t != "—" && !JUNK.iter().any(|j| t.eq_ignore_ascii_case(j))
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn kb(v: u32) -> String {
    if v == 0 {
        "—".into()
    } else if v >= 1024 {
        format!("{} MB", v / 1024)
    } else {
        format!("{v} KB")
    }
}

/// "0.#": one decimal, none when it is zero.
fn num1(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// "0.0#": at least one decimal, at most two.
fn num2(v: f64) -> String {
    let s = format!("{v:.2}");
    s.strip_suffix('0').map(str::to_string).unwrap_or(s)
}

/// A volume size as Explorer shows it (binary units): "2.7 GB", "58 GB", "1.8 TB".
fn gb_text(bytes: u64) -> String {
    let gb = bytes as f64 / GIB;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

/// A power timer: "Never", "45 s", "20 min", "2 h 30 min".
fn fmt_idle(secs: u32) -> String {
    match secs {
        0 => "Never".into(),
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// Removes "(R)", "(TM)", "(C)" and their symbols, and collapses the spaces.
fn clean_name(name: &str) -> String {
    let mut s = name.to_string();
    for mark in ["(R)", "(r)", "(TM)", "(tm)", "(C)", "®", "™"] {
        s = s.replace(mark, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ends_word(s: &str, at: usize) -> bool {
    s[at..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

fn starts_word(s: &str, at: usize) -> bool {
    s[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

/// "Intel(R) Core(TM) i5-4570 CPU @ 3.20GHz" → "Intel Core i5-4570", as on the Dashboard.
fn clean_cpu_name(name: &str) -> String {
    let mut s = clean_name(name);
    if let Some(i) = s.find('@') {
        s.truncate(i);
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let core_count = w.strip_suffix("-Core").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if i > 0 && (w == "CPU" || w == "Processor") {
            i += 1;
        } else if i > 0 && core_count && words.get(i + 1) == Some(&"Processor") {
            i += 2;
        } else {
            out.push(w);
            i += 1;
        }
    }
    let cleaned = out.join(" ");
    if cleaned.is_empty() { name.trim().to_string() } else { cleaned }
}

/// The base clock: Intel writes it in the name ("@ 1.60GHz"), which is right where Windows' maximum clock is not;
/// otherwise Windows' maximum clock, which is the base clock on the processors that do not write it.
fn base_ghz(name: &str, max_mhz: u32) -> Option<f64> {
    let from_name = name.split_once('@').and_then(|(_, rest)| {
        let r = rest.trim();
        let i = r.to_ascii_lowercase().find("ghz")?;
        r[..i].trim().parse::<f64>().ok()
    });
    from_name.or((max_mhz > 0).then(|| max_mhz as f64 / 1000.0)).filter(|g| *g > 0.1)
}

/// Words that do not help recognise a device ("Realtek PCIe GbE Family Controller" → "Realtek PCIe GbE"); longer
/// phrases first, so that "Wireless LAN Card" goes as a whole.
const DEVICE_NOISE: [&str; 14] = [
    "wireless lan card",
    "wireless lan",
    "wireless network adapter",
    "wireless adapter",
    "network adapter",
    "network connection",
    "pci-e",
    "nic",
    "family",
    "controller",
    "device",
    "connection",
    "adapter",
    "dual band",
];

/// Length of an "802.11ac" or "802.11 a/b/g/n" mention at the start of `s`.
fn wifi_standard_len(s: &str) -> Option<usize> {
    let rest = s.strip_prefix("802.11")?;
    let trimmed = rest.trim_start();
    let letters = trimmed.chars().take_while(|c| c.is_ascii_alphabetic() || *c == '/').count();
    (letters > 0).then(|| 6 + (rest.len() - trimmed.len()) + letters)
}

/// Length of a "160 MHz" mention at the start of `s`.
fn mhz_len(s: &str) -> Option<usize> {
    let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let after = &s[digits..];
    let spaces = after.len() - after.trim_start().len();
    after.trim_start().starts_with("mhz").then_some(digits + spaces + 3)
}

/// The name of a device without the parts that do not help recognise it: the trademarks, anything in brackets,
/// "Controller", "Family", "Device", the Wi-Fi standard ("AMD High Definition Audio Device" → "AMD HD Audio").
/// When too little remains, the full name stays.
fn short_device_name(name: &str) -> String {
    let mut s = clean_name(name);
    while let (Some(a), Some(b)) = (s.find('('), s.find(')')) {
        if b < a {
            break;
        }
        s.replace_range(a..=b, " ");
    }
    let lower = s.to_ascii_lowercase();
    if let Some(i) = lower.find("high definition") {
        s.replace_range(i..i + 15, "HD");
    }
    let lower = s.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let at_word = starts_word(&lower, i);
        let cut = at_word
            .then(|| {
                DEVICE_NOISE
                    .iter()
                    .find(|w| lower[i..].starts_with(*w) && ends_word(&lower, i + w.len()))
                    .map(|w| w.len())
                    .or_else(|| wifi_standard_len(&lower[i..]))
                    .or_else(|| mhz_len(&lower[i..]).filter(|n| ends_word(&lower, i + n)))
            })
            .flatten();
        match cut {
            Some(n) => {
                out.push(' ');
                i += n;
            }
            None => {
                let c = s[i..].chars().next().expect("inside the string");
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    let short = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = short.trim_matches(|c: char| matches!(c, ' ' | '-' | '·' | ','));
    if short.chars().count() >= 3 { short.to_string() } else { name.trim().to_string() }
}

/// The Wi-Fi generation from the card's name ("802.11ac" → "Wi-Fi 5"), unless the name already says it.
fn wifi_generation(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let says = ["wi-fi", "wifi"].into_iter().any(|w| lower.match_indices(w).any(|(i, _)| lower[i + w.len()..].trim_start().starts_with(|c: char| c.is_ascii_digit())));
    if says {
        return None;
    }
    let at = lower.find("802.11")?;
    let len = wifi_standard_len(&lower[at..])?;
    let letters = lower[at + 6..at + len].trim_start();
    letters.rsplit('/').find_map(|g| match g {
        "be" => Some("Wi-Fi 7"),
        "ax" => Some("Wi-Fi 6"),
        "ac" => Some("Wi-Fi 5"),
        "n" => Some("Wi-Fi 4"),
        _ => None,
    })
}

fn real_ip(ip: &str) -> bool {
    let ip = ip.trim();
    !ip.is_empty() && ip != "0.0.0.0" && !ip.starts_with("169.254.")
}

/// Connected = has a real address (169.254.x means no network answered).
fn has_ip(a: &NetAdapter) -> bool {
    a.ipv4.iter().any(|ip| real_ip(ip))
}

/// A mobile-internet modem (SIM card).
fn is_mobile(a: &NetAdapter) -> bool {
    let t = format!("{} {}", a.kind, a.name).to_ascii_lowercase();
    let marks = ["mobile broadband", "wwan", "hspa", "sierra wireless", "fibocom", "snapdragon x", "5g modem", "mobile data"];
    // "LTE" only as a whole word, or "Filter" would match
    marks.iter().any(|m| t.contains(m)) || t.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "lte")
}

fn is_virtual(a: &NetAdapter) -> bool {
    let n = a.name.to_ascii_lowercase();
    ["virtual", "vpn", "tap-", "hyper-v", "vmware", "virtualbox", "miniport", "loopback"].iter().any(|m| n.contains(m))
}

/// Hubs, controllers, composite and generic input entries.
fn is_system_device(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    let words: Vec<&str> = l.split(|c: char| !c.is_alphanumeric()).collect();
    words.contains(&"hub")
        || words.contains(&"xhci")
        || words.contains(&"ehci")
        || ["root hub", "composite device", "input device", "hid-compliant", "hid compliant", "usb controller", "host controller", "generic usb", "billboard", "unknown"].iter().any(|m| l.contains(m))
        || l.trim_end().ends_with("usb device")
}

/// The key that finds the same device listed twice: without "(Built-in)" and similar, ignoring case and spacing.
fn same_device_key(name: &str) -> String {
    let mut l = name.to_ascii_lowercase();
    for noise in ["(built-in)", "(builtin)", "(integrated)", "(internal)", "(usb)", "(wdm)"] {
        l = l.replace(noise, "");
    }
    l.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The type of a peripheral from its name, the small label above it.
fn device_kind(name: &str) -> &'static str {
    let l = name.to_ascii_lowercase();
    let words: Vec<&str> = l.split(|c: char| !c.is_alphanumeric()).collect();
    let has = |list: &[&str]| list.iter().any(|m| l.contains(m));
    if has(&["camera", "webcam"]) || words.contains(&"cam") {
        "Camera"
    } else if has(&["audio", "sound", "speaker", "headset", "headphone", "microphone"]) || words.contains(&"mic") {
        "Audio"
    } else if has(&["keyboard"]) {
        "Keyboard"
    } else if has(&["mouse", "touchpad", "trackpad"]) {
        "Mouse"
    } else if has(&["printer", "scanner"]) {
        "Printer"
    } else if has(&["disk", "flash", "storage", "card reader"]) {
        "USB storage"
    } else if has(&["gamepad", "controller", "joystick"]) {
        "Game controller"
    } else {
        "Device"
    }
}

/// True for graphics that are part of the processor (Intel HD / UHD / Iris, Arc without a model number, Radeon
/// "Graphics" and the 700M series); Iris Xe MAX and the Arc A / B cards are separate chips.
fn is_integrated(name: &str) -> bool {
    let n = clean_name(name).to_ascii_lowercase();
    let w: Vec<&str> = n.split_whitespace().collect();
    let pair = |a: &str, b: &str| w.windows(2).any(|p| p[0] == a && p[1] == b);
    if pair("xe", "max") {
        return false;
    }
    if pair("hd", "graphics") || pair("uhd", "graphics") || pair("intel", "graphics") || w.contains(&"iris") {
        return true;
    }
    if let Some(i) = w.iter().position(|x| *x == "arc") {
        let mut j = i + 1;
        if w.get(j) == Some(&"pro") {
            j += 1;
        }
        let model = w.get(j).is_some_and(|m| {
            let b = m.as_bytes();
            b.len() >= 4 && matches!(b[0], b'a' | b'b') && b[1..4].iter().all(u8::is_ascii_digit)
        });
        return !model;
    }
    if let Some(i) = w.iter().position(|x| *x == "radeon") {
        let next = w.get(i + 1).copied().unwrap_or("");
        if next == "graphics" {
            return true;
        }
        let series_m = next.len() == 4 && next.ends_with('m') && next[..3].chars().all(|c| c.is_ascii_digit());
        if series_m {
            return true;
        }
        let family = next.strip_prefix("vega").or_else(|| next.strip_prefix('r').filter(|r| r.starts_with(['3', '4', '5', '6', '7']))).is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()));
        if family {
            let mut j = i + 2;
            if w.get(j).is_some_and(|x| x.chars().all(|c| c.is_ascii_digit())) {
                j += 1;
            }
            return w.get(j) == Some(&"graphics");
        }
    }
    false
}

/// Windows' fallback driver: the graphics driver is not installed.
fn is_basic_driver(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("microsoft basic display") || l.contains("microsoft basic render") || l.contains("standard vga")
}

/// "NVIDIA GeForce GTX 1050 Ti" → "GeForce GTX 1050 Ti"; "Intel(R) UHD Graphics 630" → "UHD Graphics 630".
fn gpu_short_name(name: &str) -> String {
    let s = clean_name(name);
    let lower = s.to_ascii_lowercase();
    let mut out = s.as_str();
    for vendor in ["nvidia ", "amd ", "ati ", "intel "] {
        if lower.starts_with(vendor) {
            out = &s[vendor.len()..];
            break;
        }
    }
    let mut out = out.trim().to_string();
    if let Some(i) = out.find(" (Microsoft Corporation") {
        out.truncate(i);
    }
    if let Some(stripped) = out.strip_suffix(" Series") {
        out = stripped.to_string();
    }
    if out.is_empty() { name.trim().to_string() } else { out }
}

/// The driver version as the maker writes it. NVIDIA: the last five digits of Windows' version ("31.0.15.3623" →
/// "536.23"); others: Windows' version as it is.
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

/// Windows still receives security updates: Windows 10 (builds below 22000) left support on 14 October 2025, older
/// versions before it; the long-term (LTSC) editions and Windows Server keep theirs longer.
fn windows_supported(inv: &Inventory, today: NaiveDate) -> bool {
    let Ok(build) = inv.os.build.trim().parse::<u32>() else {
        return true;
    };
    let caption = inv.os.caption.to_ascii_lowercase();
    if build == 0 || ["ltsc", "ltsb", "server"].iter().any(|m| caption.contains(m)) {
        return true;
    }
    if build < 10240 {
        return false;
    }
    let win10_end = NaiveDate::from_ymd_opt(2025, 10, 14).expect("valid date");
    !(build < 22000 && today >= win10_end)
}

/// Windows reports 59 / 119 / 143 Hz for 60 / 120 / 144 Hz screens (the real rate is 59.94 and so on).
fn round_hz(hz: u32) -> u32 {
    match hz {
        59 => 60,
        74 => 75,
        119 => 120,
        143 => 144,
        164 => 165,
        239 => 240,
        _ => hz,
    }
}

/// The sizes screens are sold in; a measured diagonal this close to one is that size.
const COMMON_INCHES: [f64; 38] = [
    10.1, 11.6, 12.5, 13.3, 14.0, 15.0, 15.6, 16.0, 17.0, 17.3, 18.5, 19.0, 19.5, 20.0, 21.5, 22.0, 23.0, 23.8, 24.0, 24.5, 25.0, 27.0, 28.0, 29.0, 31.5, 32.0, 34.0, 35.0, 38.0, 40.0, 42.0,
    43.0, 48.0, 49.0, 50.0, 55.0, 65.0, 75.0,
];

fn nice_diagonal(inches: f64) -> f64 {
    let nearest = COMMON_INCHES.iter().copied().min_by(|a, b| (a - inches).abs().total_cmp(&(b - inches).abs())).unwrap_or(inches);
    if (nearest - inches).abs() <= 0.35 { nearest } else { (inches * 10.0).round() / 10.0 }
}

fn diagonal_text(inches: f64) -> String {
    format!("{}″", num1(nice_diagonal(inches)))
}

/// The common name of a resolution ("Full HD", "4K"); empty for the others.
fn resolution_name(width: u32, height: u32) -> &'static str {
    match (width.max(height), width.min(height)) {
        (1280, 720) | (1366, 768) | (1360, 768) => "HD",
        (1600, 900) => "HD+",
        (1920, 1080) => "Full HD",
        (1920, 1200) => "WUXGA",
        (2560, 1080) => "UltraWide Full HD",
        (2560, 1440) => "QHD",
        (2560, 1600) => "WQXGA",
        (2880, 1800) => "2.8K",
        (3440, 1440) => "UltraWide QHD",
        (3840, 2160) => "4K",
        (5120, 2880) => "5K",
        _ => "",
    }
}

// ───────────────────────────── memory channels ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelMode {
    Unknown,
    Single,
    Dual,
    Flex,
    Quad,
}

impl ChannelMode {
    fn word(self) -> Option<&'static str> {
        match self {
            ChannelMode::Unknown => None,
            ChannelMode::Single => Some("Single channel"),
            ChannelMode::Dual => Some("Dual channel"),
            ChannelMode::Flex => Some("Flex mode"),
            ChannelMode::Quad => Some("Quad channel"),
        }
    }
}

/// The channel letter in one firmware label: "P0 CHANNEL A", "ChannelB-DIMM0", "DIMM_A1", "A2_DIMM". "BANK n" says
/// nothing (on many boards n is only the slot index).
fn channel_in(label: &str) -> Option<char> {
    let t = label.to_ascii_uppercase();
    let b = t.as_bytes();
    if let Some(i) = t.find("CHANNEL") {
        let mut j = i + 7;
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        if j < b.len() && b[j] == b'-' {
            j += 1;
        }
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        if j < b.len() && ((b'A'..=b'H').contains(&b[j]) || (b'0'..=b'7').contains(&b[j])) && b.get(j + 1).is_none_or(|c| !c.is_ascii_uppercase()) {
            return Some(b[j] as char);
        }
    }
    let sep = |c: u8| matches!(c, b'_' | b' ' | b'-');
    let free_before = |k: usize| k == 0 || !b[k - 1].is_ascii_uppercase();
    (0..b.len()).find(|&i| {
        if !(b'A'..=b'H').contains(&b[i]) {
            return false;
        }
        let mut j = i + 1;
        if j < b.len() && sep(b[j]) {
            j += 1;
        }
        let digit_after = j < b.len() && (b'0'..=b'3').contains(&b[j]) && b.get(j + 1).is_none_or(|c| !c.is_ascii_digit());
        if !digit_after {
            return false;
        }
        let k = if i > 0 && sep(b[i - 1]) { i - 1 } else { i };
        free_before(i) || ((t[..k].ends_with("DIMM") || t[..k].ends_with("SLOT")) && free_before(k - 4))
    })
    .map(|i| b[i] as char)
}

fn channel_of(m: &RamModule) -> Option<char> {
    channel_in(&m.slot).or_else(|| channel_in(&m.bank))
}

/// The channel mode, decided from the channels the firmware writes in the labels; slot positions are not a reliable
/// hint, so without labels it stays unknown, except two modules in a two-slot board.
fn channel_mode(modules: &[RamModule], slots: usize) -> (ChannelMode, String) {
    let count = modules.len();
    if count == 0 {
        return (ChannelMode::Unknown, String::new());
    }
    if count == 1 {
        let advice = if slots >= 2 { "\nA second matching module would turn on dual channel: up to twice the memory transfer speed." } else { "" };
        return (ChannelMode::Single, format!("Single channel — only 1 module installed.{advice}"));
    }
    let channels: Vec<Option<char>> = modules.iter().map(channel_of).collect();
    if channels.iter().all(Option::is_some) {
        let mut distinct: Vec<char> = channels.iter().flatten().copied().collect();
        distinct.sort_unstable();
        distinct.dedup();
        let n = distinct.len();
        if n == 1 {
            return (
                ChannelMode::Single,
                format!("Single channel — all modules are on channel {}.\nMoving one module to the other channel would double the memory speed. Check the motherboard manual for the slot order.", distinct[0]),
            );
        }
        if n >= 4 {
            return (ChannelMode::Quad, format!("Quad channel — modules on {n} channels."));
        }
        let per_channel: Vec<u64> = distinct.iter().map(|c| modules.iter().zip(&channels).filter(|(_, x)| **x == Some(*c)).map(|(m, _)| m.capacity).sum()).collect();
        if n == 2 && per_channel[0] != per_channel[1] {
            return (ChannelMode::Flex, "Flex mode — the two channels hold different amounts of memory.\nMatching amounts on both channels give full dual-channel speed.".into());
        }
        return (ChannelMode::Dual, format!("Dual channel — modules on {n} channels."));
    }
    if count == 2 && slots == 2 {
        return (ChannelMode::Dual, "Dual channel — both slots populated.".into());
    }
    (ChannelMode::Unknown, String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_names() {
        assert_eq!(clean_cpu_name("Intel(R) Core(TM) i5-4570 CPU @ 3.20GHz"), "Intel Core i5-4570");
        assert_eq!(clean_cpu_name("AMD Ryzen 7 3700X 8-Core Processor"), "AMD Ryzen 7 3700X");
        assert_eq!(clean_cpu_name("AMD Ryzen 5 5600H with Radeon Graphics"), "AMD Ryzen 5 5600H with Radeon Graphics");
        assert_eq!(clean_cpu_name("Intel(R) Core(TM) Ultra 7 155H"), "Intel Core Ultra 7 155H");
        assert_eq!(base_ghz("Intel(R) Core(TM) i5-10210U CPU @ 1.60GHz", 2112), Some(1.6));
        assert_eq!(base_ghz("AMD Ryzen 5 5600H", 3301).map(num2).as_deref(), Some("3.3"));
        assert_eq!(base_ghz("Unknown", 0), None);
    }

    #[test]
    fn device_names() {
        assert_eq!(short_device_name("Realtek PCIe GbE Family Controller"), "Realtek PCIe GbE");
        assert_eq!(short_device_name("AMD High Definition Audio Device"), "AMD HD Audio");
        assert_eq!(short_device_name("Intel(R) Wi-Fi 6 AX201 160MHz"), "Intel Wi-Fi 6 AX201");
        assert_eq!(short_device_name("Broadcom 802.11ac Network Adapter"), "Broadcom");
        assert_eq!(short_device_name("Device"), "Device");
        assert_eq!(wifi_generation("Broadcom 802.11ac Network Adapter"), Some("Wi-Fi 5"));
        assert_eq!(wifi_generation("Generic 802.11a/b/g/n/ac Card"), Some("Wi-Fi 5"));
        assert_eq!(wifi_generation("Some 802.11n USB Adapter"), Some("Wi-Fi 4"));
        assert_eq!(wifi_generation("Intel(R) Wi-Fi 6E AX211 160MHz"), None);
        assert_eq!(wifi_generation("Realtek PCIe GbE Family Controller"), None);
    }

    #[test]
    fn graphics_kinds() {
        for (name, integrated) in [
            ("Intel(R) UHD Graphics 630", true),
            ("Intel(R) Iris(R) Xe Graphics", true),
            ("Intel(R) Iris(R) Xe MAX Graphics", false),
            ("Intel(R) Arc(TM) Graphics", true),
            ("Intel(R) Arc(TM) A770 Graphics", false),
            ("Intel(R) Arc(TM) Pro A380 Graphics", false),
            ("AMD Radeon(TM) Graphics", true),
            ("AMD Radeon 780M Graphics", true),
            ("AMD Radeon Vega 8 Graphics", true),
            ("AMD Radeon R7 Graphics", true),
            ("AMD Radeon RX 6800M", false),
            ("NVIDIA GeForce RTX 3060 Laptop GPU", false),
        ] {
            assert_eq!(is_integrated(name), integrated, "{name}");
        }
        assert!(is_basic_driver("Microsoft Basic Display Adapter"));
        assert_eq!(gpu_short_name("NVIDIA GeForce GTX 1050 Ti"), "GeForce GTX 1050 Ti");
        assert_eq!(gpu_short_name("Intel(R) UHD Graphics 630"), "UHD Graphics 630");
        assert_eq!(gpu_short_name("AMD Radeon RX 580 Series"), "Radeon RX 580");
        assert_eq!(driver_text("NVIDIA GeForce GTX 1060", "31.0.15.3623"), "536.23");
        assert_eq!(driver_text("AMD Radeon RX 580", "31.0.21001.45002"), "31.0.21001.45002");
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_idle(0), "Never");
        assert_eq!(fmt_idle(45), "45 s");
        assert_eq!(fmt_idle(1200), "20 min");
        assert_eq!(fmt_idle(7200), "2 h");
        assert_eq!(fmt_idle(9000), "2 h 30 min");
        assert_eq!(gb_text(2_900_000_000), "2.7 GB");
        assert_eq!(gb_text(62_277_025_792), "58 GB");
        assert_eq!(gb_text(2_000_000_000_000), "1.8 TB");
        assert_eq!(num1(4.0), "4");
        assert_eq!(num1(41.66), "41.7");
        assert_eq!(num2(3.2), "3.2");
        assert_eq!(num2(2.45), "2.45");
        assert_eq!(kb(3072), "3 MB");
        assert_eq!(round_hz(59), 60);
        assert_eq!(nice_diagonal(27.15), 27.0);
        assert_eq!(diagonal_text(23.75), "23.8″");
        assert_eq!(resolution_name(1440, 2560), "QHD");
        assert!(!known("To Be Filled By O.E.M."));
        assert!(known("ABC123"));
    }

    fn module(slot: &str, bank: &str, gb: u64) -> RamModule {
        RamModule { slot: slot.into(), bank: bank.into(), capacity: gb << 30, ..Default::default() }
    }

    #[test]
    fn memory_channels() {
        assert_eq!(channel_in("P0 CHANNEL A"), Some('A'));
        assert_eq!(channel_in("ChannelB-DIMM0"), Some('B'));
        assert_eq!(channel_in("DIMM_A1"), Some('A'));
        assert_eq!(channel_in("A2_DIMM"), Some('A'));
        assert_eq!(channel_in("BANK 0"), None);
        assert_eq!(channel_in("DIMM 0"), None);
        assert_eq!(channel_mode(&[module("DIMM 0", "P0 CHANNEL A", 16), module("DIMM 0", "P0 CHANNEL B", 16)], 2).0, ChannelMode::Dual);
        assert_eq!(channel_mode(&[module("DIMM 0", "P0 CHANNEL A", 8), module("DIMM 1", "P0 CHANNEL A", 8)], 4).0, ChannelMode::Single);
        assert_eq!(channel_mode(&[module("DIMM_A1", "", 8), module("DIMM_B1", "", 16)], 4).0, ChannelMode::Flex);
        assert_eq!(channel_mode(&[module("DIMM1", "BANK 0", 8), module("DIMM2", "BANK 1", 8)], 2).0, ChannelMode::Dual);
        assert_eq!(channel_mode(&[module("DIMM1", "BANK 0", 8), module("DIMM2", "BANK 1", 8)], 4).0, ChannelMode::Unknown);
        assert_eq!(channel_mode(&[module("DIMM1", "BANK 0", 8)], 2).0, ChannelMode::Single);
        assert_eq!(channel_mode(&[], 2).0, ChannelMode::Unknown);
    }

    #[test]
    fn peripherals() {
        assert!(is_system_device("USB Composite Device"));
        assert!(is_system_device("Generic USB Hub"));
        assert!(is_system_device("Some USB Device"));
        assert!(!is_system_device("USB Mass Storage Device"));
        assert!(!is_system_device("Integrated Camera"));
        assert_eq!(device_kind("FaceTime HD Camera (Built-in)"), "Camera");
        assert_eq!(device_kind("NVIDIA High Definition Audio"), "Audio");
        assert_eq!(device_kind("USB Receiver Mouse"), "Mouse");
        assert_eq!(device_kind("Something"), "Device");
        assert_eq!(same_device_key("FaceTime HD Camera (Built-in)"), same_device_key("facetime hd  camera"));
    }

    #[test]
    fn windows_support() {
        let mut inv = Inventory::default();
        let after = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let before = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        inv.os.build = "19045".into();
        inv.os.caption = "Windows 10 Pro".into();
        assert!(!windows_supported(&inv, after));
        assert!(windows_supported(&inv, before));
        inv.os.caption = "Windows 10 Enterprise LTSC 2021".into();
        assert!(windows_supported(&inv, after));
        inv.os.build = "26100".into();
        inv.os.caption = "Windows 11 Pro".into();
        assert!(windows_supported(&inv, after));
        inv.os.build = "9600".into();
        inv.os.caption = "Windows 8.1".into();
        assert!(!windows_supported(&inv, before));
    }

    #[test]
    fn timeline_places_the_update() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        let t = timeline(Some(d(2024, 1, 1)), Some(d(2024, 7, 1)), d(2025, 1, 1), false).unwrap();
        assert!((t.frac - 0.5).abs() < 0.01);
        assert_eq!(t.left, "Installed Jan 2024");
        assert_eq!(t.right, "Updated Jul 2024");
        assert!(timeline(None, None, d(2025, 1, 1), false).is_none());
    }

    #[test]
    fn every_icon_exists() {
        for name in [
            "developer_board",
            "memory",
            "hard_drive",
            "gpu",
            "desktop",
            "battery_5",
            "flash",
            "globe",
            "usb_plug",
            "windows",
            "shield_checkmark",
            "checkmark",
            "dismiss",
            "checkmark_circle_filled",
            "info_filled",
            "error_circle_filled",
            "board",
            "wifi_1",
        ] {
            assert!(crate::icons::has(name), "{name}");
        }
    }
}
