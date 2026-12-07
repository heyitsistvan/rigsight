// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The visual vocabulary shared by every page: cards, segmented ring gauges, area charts, status pills, bars,
//! key/value grids, segmented toggles and the confirm dialog.

use crate::theme::{self, mix, p};
use egui::epaint::{PathShape, PathStroke};
use egui::{Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};

// ───────────────────────────── status ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    Ok,
    Info,
    Idle,
    Warn,
    Crit,
}

impl Status {
    pub fn color(self) -> Color32 {
        let pal = p();
        match self {
            Status::Ok => pal.ok,
            Status::Warn => pal.warn,
            Status::Crit => pal.crit,
            Status::Info => pal.info,
            Status::Idle => pal.text_dim,
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Status::Ok => "✔",
            Status::Warn => "⚠",
            Status::Crit => "✖",
            Status::Info | Status::Idle => "ℹ",
        }
    }
    /// From a value and two thresholds (higher = worse).
    pub fn from_level(v: f32, warn: f32, crit: f32) -> Status {
        if v >= crit {
            Status::Crit
        } else if v >= warn {
            Status::Warn
        } else {
            Status::Ok
        }
    }
}

// ───────────────────────────── text helpers ─────────────────────────────

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(p().text_dim)
}

pub fn faint(text: impl Into<String>) -> RichText {
    RichText::new(text).color(p().text_faint).size(12.0)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(12.0).color(p().text_dim)
}

pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).font(theme::bold(14.0)).color(p().text)
}

pub fn big(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(theme::bold(size)).color(p().text)
}

pub fn colored(text: impl Into<String>, c: Color32) -> RichText {
    RichText::new(text).color(c)
}

// ───────────────────────────── containers ─────────────────────────────

pub fn card_frame() -> Frame {
    let pal = p();
    Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
}

/// A rounded card that fills the available width.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    })
}

/// A card with a fixed outer height (contents are clipped).
pub fn card_h<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height((height - 34.0).max(0.0));
        add(ui)
    })
}

/// Card title row: icon, title, and an optional status at the right.
pub fn card_header(ui: &mut Ui, icon: &str, title: &str, status: Option<(Status, &str)>) {
    card_header_impl(ui, icon, title, status, false);
}

/// Card title row with a "›" button at the right; returns true when it was clicked (open the detail page).
pub fn card_header_nav(ui: &mut Ui, icon: &str, title: &str, status: Option<(Status, &str)>) -> bool {
    card_header_impl(ui, icon, title, status, true)
}

fn card_header_impl(ui: &mut Ui, icon: &str, title: &str, status: Option<(Status, &str)>, nav: bool) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon).size(16.0).color(p().accent));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if nav {
                clicked = ui
                    .add(egui::Button::new(RichText::new("›").size(20.0).color(p().text_dim)).frame(false))
                    .on_hover_text("Open details")
                    .clicked();
            }
            if let Some((st, text)) = status {
                status_text(ui, st, text);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(title).font(theme::bold(16.0)).color(p().text)).truncate());
            });
        });
    });
    ui.add_space(4.0);
    clicked
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).font(theme::bold(15.0)).color(p().text));
    ui.add_space(2.0);
}

/// "✔ OK" in the status colour.
pub fn status_text(ui: &mut Ui, st: Status, text: &str) {
    ui.label(RichText::new(format!("{} {}", st.icon(), text)).color(st.color()).font(theme::bold(13.0)));
}

/// A rounded pill with a tinted background.
pub fn pill(ui: &mut Ui, st: Status, text: &str) -> Response {
    let c = st.color();
    let bg = mix(p().card, c, 0.18);
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(c).size(12.0).font(theme::bold(12.0)));
        })
        .response
}

pub fn dot(ui: &mut Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, c);
}

/// Vertical label / value cell (footer of the dashboard cards).
pub fn stat(ui: &mut Ui, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(small(label));
        ui.add(egui::Label::new(RichText::new(value).font(theme::bold(13.5)).color(p().text)).truncate());
    });
}

/// A row of equal-width stat cells separated by thin lines.
pub fn footer_cells(ui: &mut Ui, cells: &[(&str, String)]) {
    if cells.is_empty() {
        return;
    }
    let pal = p();
    let w = ui.available_width();
    let n = cells.len() as f32;
    let cw = w / n;
    let h = 38.0;
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, pal.border));
    for (i, (label, value)) in cells.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * cw, rect.top() + 6.0), vec2(cw - 10.0, h - 6.0));
        if i > 0 {
            ui.painter().vline(r.left() - 6.0, r.top()..=r.bottom() - 4.0, Stroke::new(1.0, pal.border));
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)));
        child.set_clip_rect(r.intersect(ui.clip_rect()));
        stat(&mut child, label, value);
    }
}

pub fn kv_grid(ui: &mut Ui, id: &str, rows: &[(&str, String)]) {
    egui::Grid::new(id).num_columns(2).spacing([18.0, 5.0]).show(ui, |ui| {
        for (k, v) in rows {
            ui.label(dim(*k));
            ui.add(egui::Label::new(RichText::new(v).color(p().text)).wrap());
            ui.end_row();
        }
    });
}

/// A box with a coloured left edge for notes, warnings and errors.
pub fn note(ui: &mut Ui, st: Status, text: &str) {
    let c = st.color();
    Frame::new()
        .fill(mix(p().card, c, 0.10))
        .stroke(Stroke::new(1.0, mix(p().card, c, 0.35)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(st.icon()).color(c));
                ui.label(RichText::new(text).color(p().text));
            });
        });
}

pub fn loading(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(dim(text));
    });
}

pub fn error_box(ui: &mut Ui, text: &str) {
    note(ui, Status::Crit, text);
}

// ───────────────────────────── inputs ─────────────────────────────

pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE).font(theme::bold(14.0)))
            .fill(p().accent)
            .corner_radius(CornerRadius::same(6))
            .min_size(vec2(0.0, 30.0)),
    )
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE).font(theme::bold(14.0)))
            .fill(p().crit)
            .corner_radius(CornerRadius::same(6))
            .min_size(vec2(0.0, 30.0)),
    )
}

pub fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).corner_radius(CornerRadius::same(6)).min_size(vec2(0.0, 28.0)))
}

/// A group of toggle buttons; returns true when the value changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, current: &mut T, options: &[(T, &str)]) -> bool {
    let pal = p();
    let mut changed = false;
    Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (v, label) in options {
                    let sel = *current == *v;
                    let text = if sel { RichText::new(*label).font(theme::bold(13.0)).color(pal.text) } else { RichText::new(*label).size(13.0).color(pal.text_dim) };
                    let b = egui::Button::new(text)
                        .fill(if sel { pal.card } else { Color32::TRANSPARENT })
                        .stroke(if sel { Stroke::new(1.0, pal.border) } else { Stroke::NONE })
                        .corner_radius(CornerRadius::same(5))
                        .min_size(vec2(0.0, 24.0));
                    if ui.add(b).clicked() && !sel {
                        *current = *v;
                        changed = true;
                    }
                }
            });
        });
    changed
}

pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    ui.add(egui::TextEdit::singleline(text).hint_text(format!("🔍 {hint}")).desired_width(width))
}

// ───────────────────────────── bars ─────────────────────────────

/// A thin horizontal bar.
pub fn bar(ui: &mut Ui, width: f32, height: f32, frac: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let r = CornerRadius::same((height / 2.0).min(255.0) as u8);
    ui.painter().rect_filled(rect, r, p().gauge_track.gamma_multiply(0.6));
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let fr = Rect::from_min_size(rect.min, vec2((rect.width() * f).max(height), rect.height()));
        ui.painter().rect_filled(fr, r, color);
    }
    resp
}

/// Colour of a "fullness" fraction: green → amber → red.
pub fn fill_color(frac: f32) -> Color32 {
    let pal = p();
    if frac >= 0.9 {
        pal.crit
    } else if frac >= 0.75 {
        pal.warn
    } else {
        pal.accent
    }
}

/// Label left, value right, bar below (drive usage rows).
pub fn usage_row(ui: &mut Ui, left: &str, right: &str, frac: f32, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(left).color(p().text).size(13.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(right).color(color).size(13.0));
        });
    });
    let w = ui.available_width();
    bar(ui, w, 5.0, frac, color);
    ui.add_space(4.0);
}

/// Bar of small squares (top processes list).
pub fn block_bar(ui: &mut Ui, frac: f32, blocks: usize) {
    let pal = p();
    let (rect, _) = ui.allocate_exact_size(vec2(blocks as f32 * 8.0, 10.0), Sense::hover());
    let filled = (frac.clamp(0.0, 1.0) * blocks as f32).ceil() as usize;
    for i in 0..blocks {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * 8.0, rect.top()), vec2(6.0, 10.0));
        ui.painter().rect_filled(r, CornerRadius::same(1), if i < filled { pal.accent } else { pal.gauge_track.gamma_multiply(0.7) });
    }
}

pub fn progress(ui: &mut Ui, frac: f32, text: &str) {
    ui.add(egui::ProgressBar::new(frac.clamp(0.0, 1.0)).text(text).fill(p().accent).desired_height(18.0));
}

// ───────────────────────────── ring gauge ─────────────────────────────

/// Segmented 270° ring like the original's dials. `frac` 0–1; `warn_from` is where the red zone starts.
pub fn ring_gauge(ui: &mut Ui, size: f32, frac: Option<f32>, value: &str, unit: &str, caption: &str, warn_from: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_ring(ui, rect, frac, value, unit, caption, warn_from);
    resp
}

pub fn paint_ring(ui: &Ui, rect: Rect, frac: Option<f32>, value: &str, unit: &str, caption: &str, warn_from: f32) {
    let pal = p();
    let painter = ui.painter();
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let radius = size * 0.42;
    let thick = (size * 0.075).max(4.0);
    let segs = 30usize;
    let start = 135f32.to_radians();
    let sweep = 270f32.to_radians();
    let seg_angle = sweep / segs as f32;
    let gap = seg_angle * 0.28;
    let f = frac.unwrap_or(0.0).clamp(0.0, 1.0);
    let lit = (f * segs as f32).round() as usize;
    let blue_a = pal.accent;
    let blue_b = Color32::from_rgb(0x81, 0x6c, 0xf3);
    for i in 0..segs {
        let pos = (i as f32 + 0.5) / segs as f32;
        let a0 = start + i as f32 * seg_angle + gap / 2.0;
        let a1 = a0 + seg_angle - gap;
        let pts: Vec<Pos2> = (0..=6).map(|k| {
            let a = a0 + (a1 - a0) * k as f32 / 6.0;
            c + vec2(a.cos(), a.sin()) * radius
        }).collect();
        let col = if frac.is_some() && i < lit {
            if pos >= warn_from { mix(pal.warn, pal.crit, (pos - warn_from) / (1.0 - warn_from).max(0.01)) } else { mix(blue_a, blue_b, pos / warn_from.max(0.01)) }
        } else if pos >= warn_from {
            mix(pal.gauge_track, pal.crit, 0.35)
        } else {
            pal.gauge_track
        };
        painter.add(PathShape::line(pts, PathStroke::new(thick, col)));
    }
    let value_size = size * 0.24;
    let galley_v = painter.layout_no_wrap(value.to_string(), theme::regular(value_size), pal.text);
    let galley_u = painter.layout_no_wrap(unit.to_string(), theme::regular(value_size * 0.42), pal.text_dim);
    let total_w = galley_v.size().x + galley_u.size().x + 2.0;
    let vy = c.y - galley_v.size().y * 0.62;
    let vx = c.x - total_w / 2.0;
    painter.galley(pos2(vx, vy), galley_v.clone(), pal.text);
    painter.galley(pos2(vx + galley_v.size().x + 2.0, vy + galley_v.size().y * 0.18), galley_u, pal.text_dim);
    painter.text(pos2(c.x, c.y + size * 0.16), Align2::CENTER_CENTER, caption, theme::regular((size * 0.09).max(11.0)), pal.text_dim);
}

// ───────────────────────────── charts ─────────────────────────────

pub struct Series<'a> {
    pub data: &'a [f32],
    pub color: Color32,
    pub fill: bool,
}

pub struct ChartOpts {
    pub min: Option<f32>,
    pub max: Option<f32>,
    /// dashed limit line and its label
    pub limit: Option<(f32, String)>,
    pub y_labels: bool,
    pub fmt: fn(f32) -> String,
    /// number of points the full width represents (data is right-aligned)
    pub capacity: usize,
    pub grid: bool,
}

impl Default for ChartOpts {
    fn default() -> Self {
        Self { min: None, max: None, limit: None, y_labels: true, fmt: |v| format!("{v:.0}"), capacity: 300, grid: true }
    }
}

/// An area / line chart. NaN values break the line. Hovering shows the value.
pub fn chart(ui: &mut Ui, size: Vec2, series: &[Series], opts: &ChartOpts) -> Response {
    let pal = p();
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    let plot = rect.shrink2(vec2(0.0, 6.0));

    // range
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for s in series {
        let skip = s.data.len().saturating_sub(opts.capacity);
        for &v in &s.data[skip..] {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
    }
    if let Some((l, _)) = &opts.limit {
        hi = hi.max(*l);
    }
    let mut min = opts.min.unwrap_or(if lo.is_finite() { lo } else { 0.0 });
    let mut max = opts.max.unwrap_or(if hi.is_finite() { hi } else { 1.0 });
    if opts.min.is_none() && opts.max.is_none() && lo.is_finite() {
        let pad = ((hi - lo) * 0.15).max(1.0);
        min = (lo - pad).floor();
        max = (hi + pad).ceil();
    } else if opts.max.is_none() && hi.is_finite() {
        max = (hi * 1.15).max(min + 1.0);
    }
    if opts.max.is_some() && hi.is_finite() && hi > max {
        max = hi;
    }
    if (max - min).abs() < 1e-6 {
        max = min + 1.0;
    }
    let y_of = |v: f32| plot.bottom() - (v - min) / (max - min) * plot.height();
    let step = plot.width() / (opts.capacity.max(2) - 1) as f32;

    if opts.grid {
        for k in 0..=3 {
            let y = plot.top() + plot.height() * k as f32 / 3.0;
            painter.hline(plot.x_range(), y, Stroke::new(1.0, pal.chart_grid));
        }
    }
    if let Some((l, label)) = &opts.limit {
        let y = y_of(*l);
        let mut x = plot.left();
        while x < plot.right() {
            painter.line_segment([pos2(x, y), pos2((x + 5.0).min(plot.right()), y)], Stroke::new(1.0, pal.warn));
            x += 9.0;
        }
        painter.text(pos2(plot.right() - 2.0, y - 2.0), Align2::RIGHT_BOTTOM, label, theme::regular(10.0), pal.warn);
    }

    for s in series {
        let skip = s.data.len().saturating_sub(opts.capacity);
        let data = &s.data[skip..];
        let x0 = plot.right() - (data.len().saturating_sub(1)) as f32 * step;
        let mut run: Vec<Pos2> = Vec::new();
        let flush = |run: &mut Vec<Pos2>| {
            if run.len() >= 2 {
                if s.fill {
                    let fill = Color32::from_rgba_unmultiplied(s.color.r(), s.color.g(), s.color.b(), if pal.dark { 40 } else { 45 });
                    // vertical strips as quads (handles concave areas)
                    let mut mesh = egui::Mesh::default();
                    for w in run.windows(2) {
                        let (a, b) = (w[0], w[1]);
                        let idx = mesh.vertices.len() as u32;
                        mesh.colored_vertex(a, fill);
                        mesh.colored_vertex(b, fill);
                        mesh.colored_vertex(pos2(b.x, plot.bottom()), fill);
                        mesh.colored_vertex(pos2(a.x, plot.bottom()), fill);
                        mesh.add_triangle(idx, idx + 1, idx + 2);
                        mesh.add_triangle(idx, idx + 2, idx + 3);
                    }
                    painter.add(egui::Shape::mesh(mesh));
                }
                painter.add(PathShape::line(run.clone(), PathStroke::new(1.8, s.color)));
            } else if run.len() == 1 {
                painter.circle_filled(run[0], 1.5, s.color);
            }
            run.clear();
        };
        for (i, &v) in data.iter().enumerate() {
            if v.is_finite() {
                run.push(pos2(x0 + i as f32 * step, y_of(v.clamp(min, max))));
            } else {
                flush(&mut run);
            }
        }
        let last = run.last().copied();
        flush(&mut run);
        if let Some(lp) = last {
            painter.circle_filled(lp, 3.5, s.color);
        }
    }

    if opts.y_labels && lo.is_finite() {
        painter.text(plot.left_top() + vec2(2.0, 0.0), Align2::LEFT_TOP, (opts.fmt)(max), theme::regular(10.0), pal.text_faint);
        painter.text(plot.left_bottom() + vec2(2.0, 0.0), Align2::LEFT_BOTTOM, (opts.fmt)(min), theme::regular(10.0), pal.text_faint);
    }

    // hover readout
    if let (Some(pos), Some(s)) = (resp.hover_pos(), series.first()) {
        let skip = s.data.len().saturating_sub(opts.capacity);
        let data = &s.data[skip..];
        if !data.is_empty() {
            let x0 = plot.right() - (data.len() - 1) as f32 * step;
            let i = (((pos.x - x0) / step).round() as isize).clamp(0, data.len() as isize - 1) as usize;
            let x = x0 + i as f32 * step;
            painter.vline(x, plot.y_range(), Stroke::new(1.0, pal.text_faint));
            let secs_ago = data.len() - 1 - i;
            let mut txt = String::new();
            for (k, s) in series.iter().enumerate() {
                let skip = s.data.len().saturating_sub(opts.capacity);
                let d = &s.data[skip..];
                if let Some(v) = d.get(i + d.len().saturating_sub(data.len())) {
                    if k > 0 {
                        txt.push_str("  ·  ");
                    }
                    txt.push_str(&if v.is_finite() { (opts.fmt)(*v) } else { "—".into() });
                }
            }
            txt.push_str(&format!("   {secs_ago} s ago"));
            let tx = if x > plot.center().x { x - 6.0 } else { x + 6.0 };
            let align = if x > plot.center().x { Align2::RIGHT_TOP } else { Align2::LEFT_TOP };
            let g = painter.layout_no_wrap(txt, theme::regular(11.0), pal.text);
            let r = align.anchor_size(pos2(tx, plot.top() + 2.0), g.size()).expand(3.0);
            painter.rect_filled(r, CornerRadius::same(4), pal.card_alt);
            painter.galley(r.min + vec2(3.0, 3.0), g, pal.text);
        }
    }
    resp
}

/// A small chart with sensible defaults (single series, filled).
#[allow(dead_code)]
pub fn spark(ui: &mut Ui, size: Vec2, data: &[f32], color: Color32, min: Option<f32>, max: Option<f32>) -> Response {
    chart(
        ui,
        size,
        &[Series { data, color, fill: true }],
        &ChartOpts { min, max, y_labels: false, grid: false, capacity: data.len().max(60), ..Default::default() },
    )
}

// ───────────────────────────── score colours ─────────────────────────────

/// Continuous red → green colour for a 0–10 mark (benchmark scale).
pub fn mark_color(mark: f64) -> Color32 {
    let stops: [(f64, [u8; 3]); 5] = [(0.0, [220, 38, 38]), (2.5, [249, 115, 22]), (4.7, [234, 179, 8]), (6.8, [132, 204, 22]), (10.0, [22, 163, 74])];
    let m = mark.clamp(0.0, 10.0);
    for i in 1..stops.len() {
        if m <= stops[i].0 {
            let (a, ca) = stops[i - 1];
            let (z, cz) = stops[i];
            let f = ((m - a) / (z - a)) as f32;
            let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f) as u8;
            return Color32::from_rgb(l(ca[0], cz[0]), l(ca[1], cz[1]), l(ca[2], cz[2]));
        }
    }
    Color32::from_rgb(22, 163, 74)
}

// ───────────────────────────── confirm dialog ─────────────────────────────

/// A pending confirmation. Pages keep `Option<Confirm>`; `confirm_dialog` returns the tag when the user confirms.
#[derive(Clone, Debug)]
pub struct Confirm {
    pub tag: String,
    pub title: String,
    pub body: String,
    pub action: String,
    pub danger: bool,
}

impl Confirm {
    pub fn new(tag: impl Into<String>, title: impl Into<String>, body: impl Into<String>, action: impl Into<String>) -> Self {
        Self { tag: tag.into(), title: title.into(), body: body.into(), action: action.into(), danger: true }
    }
}

pub fn confirm_dialog(ctx: &egui::Context, state: &mut Option<Confirm>) -> Option<String> {
    let c = state.clone()?;
    let mut result = None;
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique(("confirm", &c.tag))).show(ctx, |ui| {
        ui.set_max_width(460.0);
        ui.label(big(&c.title, 18.0));
        ui.add_space(6.0);
        ui.label(RichText::new(&c.body).color(p().text));
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let ok = if c.danger { danger_button(ui, &c.action) } else { primary_button(ui, &c.action) };
            if ok.clicked() {
                result = Some(c.tag.clone());
                close = true;
            }
            if button(ui, "Cancel").clicked() {
                close = true;
            }
        });
    });
    if modal.should_close() {
        close = true;
    }
    if close {
        *state = None;
    }
    result
}

/// Simple table header label.
pub fn th(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::bold(12.5)).color(p().text_dim));
}

/// Paints a small horizontal separator line.
pub fn separator(ui: &mut Ui) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 9.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, p().border));
}
