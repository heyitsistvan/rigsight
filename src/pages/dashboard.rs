// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Dashboard: cards on a 12-column grid, each with its current values, a short history and a status. Which cards show,
//! where and how big are the user's (Customize: drag a card to move it, drag its corner to resize it, add and remove
//! cards), kept in the settings, as is the width of a card's gauges (drag the divider beside them). Every card lays itself
//! out in the room it is given.

use super::{Cx, Page as PageTrait, PageId};
use crate::logic::smart::Level;
use crate::sampler::{Live, SensorKind};
use crate::settings::{DashCard, DashboardLayout, fmt_temp, temp_unit, temp_value};
use crate::theme::p;
use crate::util::{fmt_bytes, fmt_duration, fmt_mhz, fmt_rate, or_dash};
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::{Align, Align2, Color32, CursorIcon, Id, LayerId, Layout, Order, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2};

/// Columns of the grid.
const COLS: i32 = 12;
/// Height of a grid row, and the gap between cells both ways.
const ROW: f32 = 32.0;
const GAP: f32 = 8.0;
/// The tallest a card can be made, in rows.
const MAX_H: i32 = 30;
/// Below this width the cards are shown one under another, in their grid order; the layout itself is kept.
const STACK_BELOW: f32 = 900.0;
/// Inside a card: its margin, its title row and its footer row.
const PAD: f32 = 16.0;
const HEADER_H: f32 = 34.0;
const FOOTER_H: f32 = 48.0;
/// The largest a gauge is made by itself; dragging the divider beside it makes it larger where there is room.
const GAUGE: f32 = 150.0;
/// The room at each side of the gauges, the divider between them and the chart, and the least width left to the chart.
const GAUGE_SIDE: f32 = 4.0;
const DIVIDER: f32 = 12.0;
const CHART_MIN_W: f32 = 190.0;
const WINDOW: usize = 300; // 5 minutes of history on the dashboard charts

#[derive(Default)]
pub struct Page {
    /// Customize mode: cards can be moved, resized, added and removed.
    pub editing: bool,
    drag: Option<Drag>,
}

// ───────────────────────────── the cards ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Card {
    Cpu,
    Gpu,
    Ram,
    Storage,
    Net,
    Battery,
    Windows,
    Threads,
    Processes,
    Clock,
    DiskActivity,
    Sensors,
    DriveHealth,
}

impl Card {
    const ALL: [Card; 13] = [
        Card::Cpu,
        Card::Gpu,
        Card::Ram,
        Card::Storage,
        Card::Net,
        Card::Battery,
        Card::Windows,
        Card::Threads,
        Card::Processes,
        Card::Clock,
        Card::DiskActivity,
        Card::Sensors,
        Card::DriveHealth,
    ];
    /// The cards of the default layout, in its order.
    const DEFAULT: [Card; 7] = [Card::Cpu, Card::Gpu, Card::Ram, Card::Storage, Card::Net, Card::Battery, Card::Windows];

    /// The name kept in the settings.
    fn id(self) -> &'static str {
        match self {
            Card::Cpu => "cpu",
            Card::Gpu => "gpu",
            Card::Ram => "memory",
            Card::Storage => "storage",
            Card::Net => "network",
            Card::Battery => "battery",
            Card::Windows => "windows",
            Card::Threads => "threads",
            Card::Processes => "processes",
            Card::Clock => "clock-power",
            Card::DiskActivity => "disk-activity",
            Card::Sensors => "fans-voltages",
            Card::DriveHealth => "drive-health",
        }
    }

    fn from_id(id: &str) -> Option<Card> {
        Card::ALL.into_iter().find(|c| c.id() == id)
    }

    /// The name in the list of cards to add.
    fn name(self) -> &'static str {
        match self {
            Card::Cpu => "Processor",
            Card::Gpu => "Graphics",
            Card::Ram => "Memory",
            Card::Storage => "Storage",
            Card::Net => "Network",
            Card::Battery => "Battery",
            Card::Windows => "Windows",
            Card::Threads => "Load per thread",
            Card::Processes => "Top processes",
            Card::Clock => "Clock and power",
            Card::DiskActivity => "Disk activity",
            Card::Sensors => "Fans and voltages",
            Card::DriveHealth => "Drive health",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Card::Cpu => "Load and temperature with their history, clock, power and the busiest process",
            Card::Gpu => "Load and temperature with their history, video memory, clock, driver and displays",
            Card::Ram => "Memory in use with its history, speed and the three largest processes",
            Card::Storage => "Every partition's free space, disk activity and drive health",
            Card::Net => "Download and upload with their history, address, gateway and DNS",
            Card::Battery => "Charge, wear, charge cycles and the charge or discharge rate",
            Card::Windows => "Windows version, install and update dates, uptime, Secure Boot and TPM",
            Card::Threads => "The load of each logical processor, as Task Manager's per-processor view",
            Card::Processes => "The processes using the most processor time and the most memory",
            Card::Clock => "The processor's clock and package power over the last minutes",
            Card::DiskActivity => "Read and write speed over the last minutes, response time and the busiest disk",
            Card::Sensors => "Fan speeds and voltages (from LibreHardwareMonitor, when it runs)",
            Card::DriveHealth => "Each drive's SMART verdict, temperature and hours in use",
        }
    }

    /// The smallest it can be made, in cells.
    fn min(self) -> (i32, i32) {
        match self {
            // load and temperature one above the other need six rows to keep both charts readable; the process
            // lists need them to show a row each
            Card::Cpu | Card::Gpu | Card::Processes => (3, 6),
            Card::Windows => (3, 5),
            _ => (3, 4),
        }
    }

    /// Its size when added.
    fn size(self) -> (i32, i32) {
        match self {
            Card::Cpu | Card::Gpu | Card::Ram | Card::Storage | Card::Net | Card::Battery | Card::Windows => (6, 8),
            Card::Processes => (6, 7),
            Card::DriveHealth => (6, 5),
            _ => (6, 6),
        }
    }
}

// ───────────────────────────── the grid ─────────────────────────────

/// A card's place and size in cells.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Item {
    card: Card,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Item {
    fn bottom(&self) -> i32 {
        self.y + self.h
    }

    /// Twice its middle row.
    fn mid2(&self) -> i32 {
        2 * self.y + self.h
    }

    fn overlaps(&self, o: &Item) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.bottom() && o.y < self.bottom()
    }

    fn shares_columns(&self, o: &Item) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w
    }

    /// Inside the grid and no smaller than the card allows.
    fn clamped(mut self) -> Item {
        let (mw, mh) = self.card.min();
        self.w = self.w.clamp(mw, COLS);
        self.h = self.h.clamp(mh, MAX_H);
        self.x = self.x.clamp(0, COLS - self.w);
        self.y = self.y.max(0);
        self
    }
}

/// Places the items in the order given, each as high as it fits: the first ones keep the higher places.
fn settle(order: impl IntoIterator<Item = Item>) -> Vec<Item> {
    let mut placed: Vec<Item> = Vec::new();
    for mut it in order {
        it.y = 0;
        // a card still in the way lies across every row down to its bottom: jump below the lowest of them
        while let Some(below) = placed.iter().filter(|p| p.overlaps(&it)).map(Item::bottom).max() {
            it.y = below;
        }
        placed.push(it);
    }
    placed
}

/// A layout made valid: sizes and places inside the grid, no overlaps, every card as high as it goes.
fn normalize(items: Vec<Item>) -> Vec<Item> {
    let mut v: Vec<Item> = items.into_iter().map(Item::clamped).collect();
    v.sort_by_key(|i| (i.mid2(), i.x));
    settle(v)
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Move { x: i32, y: i32 },
    Resize { w: i32, h: i32 },
}

/// `items` (the layout when the drag started) with `card` moved or resized; the other cards make room and every card
/// floats up. Dragged down, a card passes another of its column once its bottom passes that card's middle; dragged up,
/// once its top does; dropped on a card of another column, it takes that card's place. A resized card keeps its place,
/// and the cards in its new way move down.
fn arrange(items: &[Item], card: Card, change: Change) -> Vec<Item> {
    let Some(orig) = items.iter().find(|i| i.card == card).copied() else { return items.to_vec() };
    let mut m = orig;
    match change {
        Change::Move { x, y } => (m.x, m.y) = (x, y),
        Change::Resize { w, h } => (m.w, m.h) = (w, h),
    }
    let m = m.clamped();
    let mut order: Vec<Item> = items.iter().filter(|i| i.card != card).copied().collect();
    let at = match change {
        Change::Move { .. } => {
            order.sort_by_key(|i| (i.mid2(), i.x));
            order.iter().position(|o| {
                if o.shares_columns(&orig) && o.shares_columns(&m) {
                    if o.y >= orig.bottom() { 2 * m.bottom() <= o.mid2() } else { 2 * m.y <= o.mid2() }
                } else {
                    m.mid2() <= o.mid2()
                }
            })
        }
        Change::Resize { .. } => {
            order.sort_by_key(|i| (i.y, i.x));
            order.iter().position(|o| o.y >= orig.y || o.overlaps(&m))
        }
    };
    order.insert(at.unwrap_or(order.len()), m);
    settle(order)
}

/// `items` with `card` added at its size, in the first place it fits (top to bottom, left to right).
fn add(items: &[Item], card: Card) -> Vec<Item> {
    let (w, h) = card.size();
    let last = items.iter().map(Item::bottom).max().unwrap_or(0);
    let mut out = items.to_vec();
    for y in 0..=last {
        for x in 0..=COLS - w {
            let it = Item { card, x, y, w, h };
            if !items.iter().any(|o| o.overlaps(&it)) {
                out.push(it);
                return out;
            }
        }
    }
    out.push(Item { card, x: 0, y: last, w, h });
    out
}

/// The default layout: two cards a row, without the cards this computer does not have.
fn default_layout(present: &dyn Fn(Card) -> bool) -> Vec<Item> {
    Card::DEFAULT
        .into_iter()
        .filter(|&c| present(c))
        .enumerate()
        .map(|(i, card)| {
            let (w, h) = card.size();
            Item { card, x: (i as i32 % 2) * w, y: (i as i32 / 2) * h, w, h }
        })
        .collect()
}

/// The saved cards (also one this computer does not have), each once; the default layout when none are saved. Cards
/// saved without a size are placed after the others where they fit.
fn saved_items(layout: &DashboardLayout, present: &dyn Fn(Card) -> bool) -> Vec<Item> {
    let Some(cards) = &layout.cards else { return default_layout(present) };
    let mut items: Vec<Item> = Vec::new();
    let mut without_size: Vec<Card> = Vec::new();
    for c in cards {
        let Some(card) = Card::from_id(&c.id) else { continue };
        if items.iter().any(|i| i.card == card) || without_size.contains(&card) {
            continue;
        }
        if c.w <= 0 || c.h <= 0 {
            without_size.push(card);
        } else {
            items.push(Item { card, x: c.x, y: c.y, w: c.w, h: c.h }.clamped());
        }
    }
    for card in without_size {
        items = add(&normalize(items), card);
    }
    items
}

/// Saves `shown` (the cards on this computer's grid); a saved card this computer does not have keeps its place.
fn store(layout: &mut DashboardLayout, saved: &[Item], shown: Vec<Item>, present: &dyn Fn(Card) -> bool) {
    let mut all = normalize(shown);
    all.extend(saved.iter().filter(|i| !present(i.card)));
    layout.cards = Some(all.iter().map(|i| DashCard { id: i.card.id().to_owned(), x: i.x, y: i.y, w: i.w, h: i.h }).collect());
}

/// Where the grid is on screen and how wide its columns are.
#[derive(Clone, Copy)]
struct Geo {
    origin: Pos2,
    col: f32,
}

impl Geo {
    fn new(origin: Pos2, width: f32) -> Geo {
        Geo { origin, col: ((width - GAP * (COLS - 1) as f32) / COLS as f32).max(1.0) }
    }

    fn rect(&self, it: &Item) -> Rect {
        let min = self.origin + vec2(it.x as f32 * (self.col + GAP), it.y as f32 * (ROW + GAP));
        Rect::from_min_size(min, vec2(span_px(it.w, self.col), span_px(it.h, ROW)))
    }

    /// The cell nearest to a card's top left corner at `pos`.
    fn cell(&self, pos: Pos2) -> (i32, i32) {
        let d = pos - self.origin;
        ((d.x / (self.col + GAP)).round() as i32, (d.y / (ROW + GAP)).round() as i32)
    }

    /// The number of cells nearest to a size in pixels.
    fn cells(&self, size: Vec2) -> (i32, i32) {
        (((size.x + GAP) / (self.col + GAP)).round() as i32, ((size.y + GAP) / (ROW + GAP)).round() as i32)
    }
}

/// The pixels `n` cells of `cell` pixels take, with the gaps between them.
fn span_px(n: i32, cell: f32) -> f32 {
    n as f32 * cell + (n - 1).max(0) as f32 * GAP
}

// ───────────────────────────── customizing ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
enum DragKind {
    Move,
    Resize,
}

/// A card being moved or resized.
struct Drag {
    card: Card,
    kind: DragKind,
    /// The layout when the drag started: every preview is computed from it, so cards never drift.
    start: Vec<Item>,
    /// Where the button was pressed, and the card's corner and size then.
    press: Pos2,
    corner: Pos2,
    size: Vec2,
    preview: Vec<Item>,
}

impl Drag {
    fn follow(&mut self, geo: &Geo, pointer: Pos2) {
        let change = match self.kind {
            DragKind::Move => {
                let (x, y) = geo.cell(self.corner + (pointer - self.press));
                Change::Move { x, y }
            }
            DragKind::Resize => {
                let (w, h) = geo.cells(self.size + (pointer - self.press));
                Change::Resize { w, h }
            }
        };
        self.preview = arrange(&self.start, self.card, change);
    }
}

/// A change asked for while customizing, applied after the frame's cards are drawn.
enum Action {
    Add(Card),
    Remove(Card),
    /// The layout a drag ended with.
    Commit(Vec<Item>),
    Reset,
    Done,
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let shared = cx.live.clone();
        let live = shared.read();
        let before = cx.settings.dashboard.clone();
        let battery = live.battery.present;
        // the battery card only exists on a computer with one; a saved one keeps its place for when there is
        let present = move |c: Card| c != Card::Battery || battery;
        let saved = saved_items(&cx.settings.dashboard, &present);
        let shown = normalize(saved.iter().copied().filter(|i| present(i.card)).collect());
        if !self.editing {
            self.drag = None;
        }
        let stacked = ui.available_width() < STACK_BELOW;
        let mut action = None;
        if self.editing {
            edit_bar(ui, &shown, cx.settings.dashboard == DashboardLayout::default(), stacked, &present, &mut action);
            ui.add_space(GAP);
        }
        if shown.is_empty() {
            widgets::card(ui, |ui| {
                ui.label(widgets::dim("There are no cards on the dashboard."));
                if !self.editing && widgets::button(ui, "Customize").clicked() {
                    self.editing = true;
                }
            });
        }
        if stacked {
            self.drag = None;
            self.stack(ui, cx, &live, &shown, &mut action);
        } else {
            self.grid(ui, cx, &live, &shown, &mut action);
        }

        match action {
            None => {}
            Some(Action::Done) => self.editing = false,
            Some(Action::Reset) => cx.settings.dashboard = DashboardLayout::default(),
            Some(Action::Add(c)) => store(&mut cx.settings.dashboard, &saved, add(&shown, c), &present),
            Some(Action::Remove(c)) => {
                store(&mut cx.settings.dashboard, &saved, shown.iter().copied().filter(|i| i.card != c).collect(), &present);
                // added again, it comes as a new card
                cx.settings.dashboard.gauges.remove(c.id());
            }
            Some(Action::Commit(items)) => store(&mut cx.settings.dashboard, &saved, items, &present),
        }
        if cx.settings.dashboard != before {
            *cx.settings_changed = true;
        }
    }
}

impl Page {
    fn grid(&mut self, ui: &mut Ui, cx: &mut Cx, live: &Live, shown: &[Item], action: &mut Option<Action>) {
        let width = ui.available_width();
        let geo = Geo::new(ui.cursor().min, width);
        let (pointer, down, escape) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
        if escape {
            self.drag = None;
        }
        let mut dropped = None;
        if let Some(d) = &mut self.drag {
            if let Some(pos) = pointer {
                d.follow(&geo, pos);
            }
            if !down {
                // saved when the button is let go, not on every step; `shown` is still the layout from before the drag
                let items = std::mem::take(&mut d.preview);
                dropped = Some(items.clone());
                *action = Some(Action::Commit(items));
                self.drag = None;
            }
        }
        if self.drag.is_some() {
            autoscroll(ui);
        }

        let items = dropped.or_else(|| self.drag.as_ref().map(|d| d.preview.clone())).unwrap_or_else(|| shown.to_vec());
        let moving = self.drag.as_ref().filter(|d| d.kind == DragKind::Move).map(|d| d.card);
        // while a card is dragged there is room below the last row to drop it there
        let rows = items.iter().map(Item::bottom).max().unwrap_or(0) + if self.drag.is_some() { 8 } else { 0 };
        ui.allocate_exact_size(vec2(width, span_px(rows, ROW)), Sense::hover());

        let mut started = None;
        for it in &items {
            let rect = geo.rect(it);
            if Some(it.card) == moving {
                // where it will land
                let pal = p();
                ui.painter().rect(rect, 10.0, pal.accent.gamma_multiply(0.12), Stroke::new(1.5, pal.accent), StrokeKind::Inside);
                continue;
            }
            draw_card(ui, it.card, rect, cx, live, None, self.editing);
            if self.editing
                && let Some(kind) = handles(ui, rect, it.card, true, self.drag.is_none(), action)
            {
                started = Some((it.card, kind, rect));
            }
        }
        if let (Some((card, kind, rect)), Some(press)) = (started, ui.input(|i| i.pointer.press_origin())) {
            self.drag = Some(Drag { card, kind, start: items.clone(), press, corner: rect.min, size: rect.size(), preview: items });
        }

        // the card being moved, under the pointer
        if let (Some(d), Some(pos)) = (&self.drag, pointer) {
            match d.kind {
                DragKind::Move => {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    let rect = Rect::from_min_size(d.corner + (pos - d.press), d.size);
                    let layer = LayerId::new(Order::Foreground, Id::unique("dashboard_floating"));
                    ui.ctx().layer_painter(layer).rect_filled(rect.translate(vec2(0.0, 6.0)), 12.0, Color32::from_black_alpha(70));
                    draw_card(ui, d.card, rect, cx, live, Some(layer), true);
                    ui.ctx().layer_painter(layer).rect_stroke(rect, 10.0, Stroke::new(1.5, p().accent), StrokeKind::Inside);
                }
                DragKind::Resize => ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe),
            }
        }
    }

    /// A narrow window: the cards one under another, in their grid order, at their own heights.
    fn stack(&mut self, ui: &mut Ui, cx: &mut Cx, live: &Live, shown: &[Item], action: &mut Option<Action>) {
        let mut items = shown.to_vec();
        items.sort_by_key(|i| (i.y, i.x));
        let width = ui.available_width();
        for it in items {
            let (rect, _) = ui.allocate_exact_size(vec2(width, span_px(it.h, ROW)), Sense::hover());
            draw_card(ui, it.card, rect, cx, live, None, self.editing);
            if self.editing {
                handles(ui, rect, it.card, false, true, action);
            }
            ui.add_space(GAP);
        }
    }
}

/// The bar above the cards while customizing: how it works, the cards to add, Reset and Done.
fn edit_bar(ui: &mut Ui, shown: &[Item], is_default: bool, stacked: bool, present: &dyn Fn(Card) -> bool, action: &mut Option<Action>) {
    let pal = p();
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            crate::icons::show(ui, "edit", 18.0, pal.accent);
            ui.label(RichText::new("Customize the dashboard").font(crate::theme::bold(16.0)).color(pal.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary_button(ui, "Done").clicked() {
                    *action = Some(Action::Done);
                }
                if ui.add_enabled(!is_default, egui::Button::new("Reset")).on_hover_text("Back to the first layout").clicked() {
                    *action = Some(Action::Reset);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let how = if stacked {
                        "The window is too narrow to arrange the cards: widen it to move and resize them."
                    } else {
                        "Drag a card to move it; drag its bottom right corner to resize it. Changes are saved as you make them."
                    };
                    ui.add(egui::Label::new(widgets::dim(how)).truncate());
                });
            });
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(widgets::dim("Add a card"));
            let missing: Vec<Card> = Card::ALL.into_iter().filter(|&c| present(c) && !shown.iter().any(|i| i.card == c)).collect();
            if missing.is_empty() {
                ui.label(widgets::faint("every card is on the dashboard"));
            }
            for c in missing {
                if widgets::icon_button(ui, "add", c.name(), pal.text).on_hover_text(c.about()).clicked() {
                    *action = Some(Action::Add(c));
                }
            }
        });
    });
}

/// While a card is dragged near the top or bottom of the page, the page scrolls.
fn autoscroll(ui: &Ui) {
    let Some(pos) = ui.ctx().pointer_latest_pos() else { return };
    let clip = ui.clip_rect();
    let edge = 56.0;
    let dy = if pos.y < clip.top() + edge {
        14.0
    } else if pos.y > clip.bottom() - edge {
        -14.0
    } else {
        0.0
    };
    if dy != 0.0 {
        ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

/// Customizing: a border, the whole card as a handle to move it (its own buttons rest meanwhile), a remove button and
/// a resize grip. Returns the drag that started on it.
fn handles(ui: &mut Ui, rect: Rect, card: Card, arrange: bool, idle: bool, action: &mut Option<Action>) -> Option<DragKind> {
    let pal = p();
    ui.painter().rect_stroke(rect, 10.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
    let mut started = None;
    if arrange {
        let r = ui.interact(rect, Id::unique(("dashboard_move", card.id())), Sense::drag());
        if idle && r.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if r.drag_started() {
            started = Some(DragKind::Move);
        }
    }
    let x = Rect::from_min_size(pos2(rect.right() - 38.0, rect.top() + 10.0), vec2(28.0, 28.0));
    // also a drag, or pressing it would pick up the card under it
    let r = ui.interact(x, Id::unique(("dashboard_remove", card.id())), Sense::click_and_drag());
    ui.painter().rect(x, 6.0, if r.hovered() { pal.selection } else { pal.card_alt }, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    crate::icons::paint(ui, Rect::from_center_size(x.center(), vec2(14.0, 14.0)), "dismiss", if r.hovered() { pal.crit } else { pal.text });
    if r.on_hover_text("Remove this card (Add a card brings it back)").clicked() {
        *action = Some(Action::Remove(card));
    }
    if arrange {
        let grip = Rect::from_min_max(rect.max - vec2(24.0, 24.0), rect.max);
        let r = ui.interact(grip, Id::unique(("dashboard_resize", card.id())), Sense::drag());
        let color = if r.hovered() || r.dragged() { pal.accent } else { pal.text_dim };
        for k in 0..3 {
            let d = 6.0 + k as f32 * 4.5;
            let c = grip.max - vec2(6.0, 6.0);
            ui.painter().line_segment([c - vec2(d, 0.0), c - vec2(0.0, d)], Stroke::new(1.5, color));
        }
        if idle && r.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
        }
        if r.drag_started() {
            started = Some(DragKind::Resize);
        }
    }
    started
}

/// Paints a card's frame at `rect` and lays its contents out inside. `layer`: draw it there (the card being moved);
/// `rest`: its own buttons do nothing (customizing).
fn draw_card(ui: &mut Ui, card: Card, rect: Rect, cx: &mut Cx, live: &Live, layer: Option<LayerId>, rest: bool) {
    let pal = p();
    let mut b = UiBuilder::new().max_rect(rect).id_salt(("dashboard_card", card.id())).layout(Layout::top_down(Align::Min));
    if let Some(l) = layer {
        b = b.layer_id(l);
    }
    if rest {
        b = b.disabled();
    }
    let mut outer = ui.new_child(b);
    // resting, the card keeps its look
    outer.set_opacity(1.0);
    let clip = if layer.is_some() { rect } else { rect.intersect(ui.clip_rect()) };
    outer.set_clip_rect(clip);
    outer.painter().rect(rect, 10.0, pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let inner = rect.shrink(PAD + 1.0);
    let mut c = outer.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)));
    c.set_clip_rect(rect.shrink(2.0).intersect(clip));
    match card {
        Card::Cpu => cpu_card(&mut c, cx, live),
        Card::Gpu => gpu_card(&mut c, cx, live),
        Card::Ram => ram_card(&mut c, cx, live),
        Card::Storage => storage_card(&mut c, cx, live),
        Card::Net => network_card(&mut c, cx, live),
        Card::Battery => battery_card(&mut c, cx, live),
        Card::Windows => windows_card(&mut c, cx, live),
        Card::Threads => threads_card(&mut c, cx, live),
        Card::Processes => processes_card(&mut c, cx, live),
        Card::Clock => clock_card(&mut c, cx, live),
        Card::DiskActivity => disk_activity_card(&mut c, cx, live),
        Card::Sensors => sensors_card(&mut c, cx, live),
        Card::DriveHealth => drive_health_card(&mut c, cx, live),
    }
}

// ───────────────────────────── card layout ─────────────────────────────

/// A card's inside: the title row, the body, and the footer row when the card is tall enough to keep a body above it.
struct Shell {
    header: Rect,
    body: Rect,
    footer: Option<Rect>,
}

fn shell(ui: &Ui) -> Shell {
    shell_in(ui.max_rect())
}

fn shell_in(r: Rect) -> Shell {
    let with_footer = r.height() >= HEADER_H + FOOTER_H + 100.0;
    let bottom = if with_footer { r.bottom() - FOOTER_H } else { r.bottom() };
    Shell {
        header: Rect::from_min_size(r.min, vec2(r.width(), HEADER_H)),
        body: Rect::from_min_max(pos2(r.left(), r.top() + HEADER_H), pos2(r.right(), bottom.max(r.top() + HEADER_H))),
        footer: with_footer.then(|| Rect::from_min_max(pos2(r.left(), r.bottom() - 44.0), r.max)),
    }
}

/// Lays out `add` in `r` (clipped to it).
fn region<R>(ui: &mut Ui, r: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut c = ui.new_child(UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)));
    c.set_clip_rect(r.intersect(ui.clip_rect()));
    add(&mut c)
}

/// A card's body, clipped to it but for the card's margin at its left: the divider is there while the gauges are hidden.
fn body_region(ui: &mut Ui, r: Rect, add: impl FnOnce(&mut Ui)) {
    let mut c = ui.new_child(UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Min)));
    c.set_clip_rect(Rect::from_min_max(pos2(r.left() - PAD, r.top()), r.max).intersect(ui.clip_rect()));
    add(&mut c);
}

/// The sizes the gauges beside a chart can have in a body: by themselves, and the smallest and largest they can be made.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GaugeFit {
    auto: f32,
    min: f32,
    max: f32,
}

impl GaugeFit {
    /// One gauge, with `below` pixels kept under it. None when the body is too narrow or too low for one.
    fn one(body: Rect, below: f32) -> Option<GaugeFit> {
        GaugeFit::new(body.width(), body.height() - 8.0 - below, 90.0)
    }

    /// A gauge in each row of this height.
    fn rows(body: Rect, row_h: f32) -> Option<GaugeFit> {
        GaugeFit::new(body.width(), row_h, METRIC_MIN_H)
    }

    fn new(width: f32, height: f32, min: f32) -> Option<GaugeFit> {
        let max = height.min(width - CHART_MIN_W - DIVIDER - 2.0 * GAUGE_SIDE);
        (width >= 380.0 && max >= min).then_some(GaugeFit { auto: max.min(GAUGE), min, max })
    }

    /// The gauges' size in a column of this width (None = their own size); None when it is too narrow for them: hidden.
    fn size(&self, column: Option<f32>) -> Option<f32> {
        let size = column.map_or(self.auto, |w| (w - 2.0 * GAUGE_SIDE).min(self.max));
        (size >= self.min).then_some(size)
    }
}

/// The width of each card's gauge column where it was dragged (see `DashboardLayout::gauges`).
type GaugeWidths = std::collections::BTreeMap<String, f32>;

/// Lays out `body` as the gauges' column and the chart beside it. `gauges` gets the column and the size of a gauge in it,
/// and is not called while they are hidden. The divider between the two is dragged to make the gauges larger or smaller;
/// made too small for them, the column goes and the chart takes the whole width. A double click gives the gauges their
/// own size again. The width is saved when the button is let go; Escape leaves it as it was.
fn gauges_and_chart(
    ui: &mut Ui,
    card: Card,
    fit: Option<GaugeFit>,
    widths: &mut GaugeWidths,
    gauges: impl FnOnce(&mut Ui, Rect, f32),
    chart: impl FnOnce(&mut Ui, Rect),
) {
    let r = ui.max_rect();
    let Some(fit) = fit else { return chart(ui, r) };
    let id = Id::unique(("dashboard_gauges", card.id()));
    // where the column ends; hidden, the divider stands in the card's margin
    let end = |size: Option<f32>| size.map_or(-DIVIDER, |s| s + 2.0 * GAUGE_SIDE);

    let mut size = fit.size(widths.get(card.id()).copied());
    let mut edge = end(size);
    let (started, dragged, stopped) = (ui.ctx().drag_started_id(), ui.ctx().dragged_id(), ui.ctx().drag_stopped_id());
    let (press, pointer, down) = ui.input(|i| (i.pointer.press_origin(), i.pointer.latest_pos(), i.pointer.primary_down()));
    if let (true, Some(press)) = (started == Some(id), press) {
        // the edge's distance from the pointer, kept while dragging
        ui.data_mut(|d| d.insert_temp(id, edge - press.x));
    }
    // a drag that stops with the button still down was given up with Escape
    let let_go = stopped == Some(id) && !down;
    if (dragged == Some(id) || let_go)
        && let (Some(offset), Some(pointer)) = (ui.data(|d| d.get_temp::<f32>(id)), pointer)
    {
        edge = (pointer.x + offset).clamp(-DIVIDER, end(Some(fit.max)));
        size = fit.size(Some(edge));
        if let_go {
            let was = end(fit.size(widths.get(card.id()).copied()));
            edge = end(size);
            // held without moving it, the gauges keep fitting the card by themselves
            if (edge - was).abs() >= 1.0 {
                widths.insert(card.id().to_owned(), if size.is_some() { edge.round() } else { 0.0 });
            }
        }
    }

    match size {
        Some(size) => {
            gauges(ui, Rect::from_min_size(r.min, vec2(end(Some(size)), r.height())), size);
            chart(ui, Rect::from_min_max(pos2(r.left() + end(Some(size)) + DIVIDER, r.top()), r.max));
        }
        None => chart(ui, r),
    }

    if !ui.is_enabled() {
        return; // customizing: the whole card is a handle then
    }
    let pal = p();
    let bar = Rect::from_min_size(pos2(r.left() + edge, r.top()), vec2(DIVIDER, r.height()));
    // half way between what is seen of the gauges and the chart; hidden, in the middle of the margin
    let x = bar.left() + 3.0;
    let resp = ui.interact(bar, id, Sense::click_and_drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        ui.painter().vline(x, bar.y_range(), Stroke::new(2.0, pal.accent));
    } else {
        let grip = Rect::from_center_size(pos2(x, bar.center().y), vec2(3.0, 28.0));
        ui.painter().rect_filled(grip, 1.5, pal.border);
    }
    if resp.double_clicked() {
        widths.remove(card.id());
    }
    resp.on_hover_text(if size.is_some() {
        "Drag to resize the gauges, or to the left until they are hidden. Double-click for their own size."
    } else {
        "The gauges are hidden: drag to the right or double-click to show them."
    });
}

/// Gauge on the left (when there is room for one), the chart area on the right.
fn card_body(ui: &mut Ui, card: Card, widths: &mut GaugeWidths, below: f32, gauge: impl FnOnce(&mut Ui, f32), right: impl FnOnce(&mut Ui)) {
    let fit = GaugeFit::one(ui.max_rect(), below);
    gauges_and_chart(
        ui,
        card,
        fit,
        widths,
        |ui, col, size| {
            region(ui, col, |ui| {
                ui.with_layout(Layout::top_down(Align::Center), |ui| {
                    ui.add_space(8.0);
                    gauge(ui, size);
                });
            })
        },
        |ui, r| region(ui, r, right),
    );
}

/// A chart's label, a dim extra (shortened when the card is narrow) and the current value at the right.
fn chart_title(ui: &mut Ui, label: &str, extra: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(widgets::big(value, 18.0));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new(label).size(12.5).color(p().text_dim));
                if !extra.is_empty() {
                    ui.add(egui::Label::new(RichText::new(format!("· {extra}")).size(12.0).color(p().text_faint)).truncate());
                }
            });
        });
    });
}

/// A chart taking the room left, less `keep` pixels.
fn fill_chart(ui: &mut Ui, keep: f32, series: &[Series], opts: &ChartOpts) {
    let h = (ui.available_height() - keep).max(24.0);
    widgets::chart(ui, vec2(ui.available_width(), h), series, opts);
}

fn line(data: &[f32]) -> Series<'_> {
    Series { data, color: p().chart_line, fill: true }
}

/// One measure of a card that shows two: a small gauge, and beside it the chart with its title.
struct Metric<'a> {
    frac: Option<f32>,
    gauge_value: String,
    unit: &'a str,
    caption: &'a str,
    warn_from: f32,
    title: &'a str,
    extra: String,
    value: String,
    data: Vec<f32>,
    opts: ChartOpts,
}

/// The gap between two measures, and the least height of each.
const METRIC_GAP: f32 = 6.0;
const METRIC_MIN_H: f32 = 56.0;

/// A card showing two measures gives up its footer before its second measure.
fn for_two_metrics(s: Shell) -> Shell {
    match s.footer {
        Some(f) if (s.body.height() - METRIC_GAP) / 2.0 < METRIC_MIN_H => Shell { body: Rect::from_min_max(s.body.min, f.max), footer: None, ..s },
        _ => s,
    }
}

/// Two measures one above the other; only the first when the body is too low for two.
fn two_metrics(ui: &mut Ui, card: Card, widths: &mut GaugeWidths, a: &Metric, b: &Metric) {
    let body = ui.max_rect();
    let half = (body.height() - METRIC_GAP) / 2.0;
    let (row_h, shown) = if half < METRIC_MIN_H { (body.height(), vec![a]) } else { (half, vec![a, b]) };
    // a measure's part of the column `r`
    let row = |r: Rect, i: usize| Rect::from_min_size(pos2(r.left(), r.top() + i as f32 * (row_h + METRIC_GAP)), vec2(r.width(), row_h));
    gauges_and_chart(
        ui,
        card,
        GaugeFit::rows(body, row_h),
        widths,
        |ui, col, size| {
            for (i, m) in shown.iter().enumerate() {
                let g = Rect::from_center_size(row(col, i).center(), vec2(size, size));
                region(ui, g, |ui| widgets::ring_gauge(ui, size, m.frac, &m.gauge_value, m.unit, m.caption, m.warn_from));
            }
        },
        |ui, r| {
            for (i, m) in shown.iter().enumerate() {
                region(ui, row(r, i), |ui| {
                    chart_title(ui, m.title, &m.extra, &m.value);
                    fill_chart(ui, 0.0, &[line(&m.data)], &m.opts);
                });
            }
        },
    );
}

fn load_metric(now: Option<f32>, history: Vec<f32>) -> Metric<'static> {
    let max = history.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
    Metric {
        frac: now.map(|l| l / 100.0),
        gauge_value: now.map(|l| format!("{l:.0}")).unwrap_or_else(|| "—".into()),
        unit: "%",
        caption: "load",
        warn_from: 0.85,
        title: "Load",
        extra: if max.is_finite() { format!("highest {max:.0}%") } else { String::new() },
        value: now.map(|l| format!("{l:.0}%")).unwrap_or_else(|| "—".into()),
        data: history,
        opts: ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
    }
}

/// The temperature row. The gauge runs to 100 °C (or the critical level, when that is higher) and turns red from the
/// warning level; it shows the chosen unit. `source` is where the reading comes from, when that is worth saying.
fn temp_metric(now: Option<f32>, history_c: &[f32], warn: f32, crit: f32, source: &str) -> Metric<'static> {
    let top = crit.max(100.0);
    let max = history_c.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
    let mut extra = if max.is_finite() { format!("max {}", fmt_temp(Some(max))) } else { String::new() };
    if !source.is_empty() {
        extra.push_str(&format!("{}via {source}", if extra.is_empty() { "" } else { " · " }));
    }
    Metric {
        frac: now.map(|t| t / top),
        gauge_value: now.map(|t| format!("{:.0}", temp_value(t))).unwrap_or_else(|| "—".into()),
        unit: temp_unit(),
        caption: "temp",
        warn_from: warn / top,
        title: "Temperature",
        extra,
        value: fmt_temp(now),
        data: history_c.iter().map(|&c| temp_value(c)).collect(),
        opts: ChartOpts { capacity: WINDOW, fmt: |v| format!("{v:.0}°"), ..Default::default() },
    }
}

/// Rows one under another while they fit; when the rest do not, the last line says how many are left out. `row_h` is a
/// first guess at a row's height, corrected by each row drawn.
fn fitted_rows<T>(ui: &mut Ui, items: &[T], mut row_h: f32, mut row: impl FnMut(&mut Ui, &T)) {
    const NOTE_H: f32 = 20.0;
    for (i, item) in items.iter().enumerate() {
        let rest = items.len() - i;
        let room = ui.available_height();
        if room < row_h * rest as f32 && room < row_h + NOTE_H {
            ui.label(widgets::faint(format!("+{rest} more")));
            return;
        }
        let top = ui.cursor().top();
        row(ui, item);
        row_h = ui.cursor().top() - top;
    }
}

/// Label left, value right, in a row of the given height (lists of processes, sensors, drives).
fn list_row(ui: &mut Ui, h: f32, left: &str, right: RichText) {
    let w = ui.available_width();
    ui.allocate_ui_with_layout(vec2(w, h), Layout::right_to_left(Align::Center), |ui| {
        ui.label(right);
        ui.add_space(8.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(left).size(13.0).color(p().text)).truncate());
        });
    });
}

/// "—" for a missing value.
fn dash<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map(f).unwrap_or_else(|| "—".into())
}

// ───────────────────────────── the cards' contents ─────────────────────────────

fn cpu_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let h = &live.history;
    let temps = h.cpu_temp.last_n(WINDOW);
    // Once a temperature was read in the last minutes the card keeps both rows: a reading missed for a moment
    // shows as a gap in its chart instead of the card changing its layout.
    let split = live.cpu_temp.is_some() || temps.iter().any(|t| t.is_finite());
    let s = if split { for_two_metrics(shell(ui)) } else { shell(ui) };
    let name = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_else(|| "Processor".into());
    let (st, st_text) = match live.cpu_temp {
        Some(t) if t >= cx.settings.cpu_temp_crit => (Status::Crit, "Hot"),
        Some(t) if t >= cx.settings.cpu_temp_warn => (Status::Warn, "Warm"),
        _ if live.cpu_util > 90.0 => (Status::Info, "Busy"),
        _ => (Status::Ok, "OK"),
    };
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "developer_board", &name, Some((st, st_text))) {
            *cx.nav = Some(PageId::TempStress);
        }
    });
    body_region(ui, s.body, |ui| {
        if split {
            let load = load_metric(Some(live.cpu_util), h.cpu_util.last_n(WINDOW));
            let temp = temp_metric(live.cpu_temp, &temps, cx.settings.cpu_temp_warn, cx.settings.cpu_temp_crit, &live.cpu_temp_source);
            two_metrics(ui, Card::Cpu, &mut cx.settings.dashboard.gauges, &load, &temp);
            return;
        }
        card_body(
            ui,
            Card::Cpu,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                widgets::ring_gauge(ui, size, Some(live.cpu_util / 100.0), &format!("{:.0}", live.cpu_util), "%", "load", 0.85);
            },
            |ui| {
                let max = h.cpu_util.max_last(WINDOW).unwrap_or(0.0);
                chart_title(ui, "Load", &format!("highest {max:.0}%"), &format!("{:.0}%", live.cpu_util));
                // the chart leaves room for the line about the temperature
                let hint_h = 30.0;
                let data = h.cpu_util.last_n(WINDOW);
                let opts = ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() };
                fill_chart(ui, hint_h + ui.spacing().item_spacing.y, &[line(&data)], &opts);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), hint_h), Layout::right_to_left(Align::Center), |ui| {
                    // before the first sample the driver state is only the default: no button or hint yet
                    match crate::sensor_setup::short_hint(&live.cpu_sensor.driver).filter(|_| live.tick > 0) {
                        Some(hint) => {
                            // the button at the right; the hint shortened to the room left of it
                            crate::sensor_setup::button(ui, &live.cpu_sensor.driver);
                            ui.add(egui::Label::new(widgets::faint(hint)).truncate());
                        }
                        None if live.tick > 0 => {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(widgets::faint(live.cpu_temp_hint())).truncate());
                            });
                        }
                        None => {}
                    }
                });
            },
        );
    });
    if let Some(f) = s.footer {
        let top = live.top_cpu.first().map(|t| format!("{} · {:.0}%", t.name, t.cpu)).unwrap_or_else(|| "—".into());
        let third = if let Some(t) = live.cpu_core_temps.iter().copied().reduce(f32::max) {
            ("Hottest core", fmt_temp(Some(t)))
        } else {
            ("Cores / threads", cx.inv.map(|i| format!("{} / {}", i.cpu.cores, i.cpu.threads)).unwrap_or_else(|| "—".into()))
        };
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("Clock", dash(live.cpu_mhz, fmt_mhz)),
                    ("Package power", dash(live.cpu_power_w, |w| format!("{w:.0} W"))),
                    (third.0, third.1),
                    ("Top process", top),
                ],
            )
        });
    }
}

fn gpu_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let g = live.primary_gpu().cloned().unwrap_or_default();
    let h = &live.history;
    let temps = h.gpu_temp.last_n(WINDOW);
    let split = g.temp.is_some() || temps.iter().any(|t| t.is_finite());
    let s = if split { for_two_metrics(shell(ui)) } else { shell(ui) };
    let inv_gpu = cx.inv.and_then(|i| {
        i.gpus.iter().find(|x| !g.name.is_empty() && (x.name.contains(&g.name) || g.name.contains(&x.name))).or_else(|| i.gpus.first())
    });
    let name = if g.name.is_empty() { inv_gpu.map(|x| x.name.clone()).unwrap_or_else(|| "Graphics".into()) } else { g.name.clone() };
    let load = g.load.unwrap_or(0.0);
    let (st, st_text) = match g.temp {
        Some(t) if t >= 90.0 => (Status::Crit, "Hot"),
        Some(t) if t >= 82.0 => (Status::Warn, "Warm"),
        _ if load >= 15.0 => (Status::Ok, "Active"),
        _ => (Status::Info, "Idle"),
    };
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "gpu", &name, Some((st, st_text))) {
            *cx.nav = Some(PageId::TempStress);
        }
    });
    body_region(ui, s.body, |ui| {
        if split {
            // the same levels as the card's status
            two_metrics(ui, Card::Gpu, &mut cx.settings.dashboard.gauges, &load_metric(g.load, h.gpu_load.last_n(WINDOW)), &temp_metric(g.temp, &temps, 82.0, 90.0, ""));
            return;
        }
        card_body(
            ui,
            Card::Gpu,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                widgets::ring_gauge(ui, size, g.load.map(|l| l / 100.0), &dash(g.load, |l| format!("{l:.0}")), "%", "load", 0.85);
            },
            |ui| {
                let max = h.gpu_load.max_last(WINDOW).unwrap_or(0.0);
                chart_title(ui, "Load", &format!("highest {max:.0}%"), &dash(g.load, |l| format!("{l:.0}%")));
                let data = h.gpu_load.last_n(WINDOW);
                fill_chart(
                    ui,
                    0.0,
                    &[line(&data)],
                    &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
                );
            },
        );
    });
    if let Some(f) = s.footer {
        let display = cx
            .inv
            .map(|i| {
                i.gpus
                    .iter()
                    .filter(|x| !x.resolution.is_empty())
                    .map(|x| format!("{}{}", x.resolution, x.refresh_hz.map(|r| format!(" @ {r} Hz")).unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default();
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("VRAM in use", dash(g.vram_used, fmt_bytes)),
                    ("Clock", dash(g.clock_mhz, |m| fmt_mhz(m as f64))),
                    ("Driver", inv_gpu.map(|x| or_dash(&x.driver_version)).unwrap_or_else(|| "—".into())),
                    ("Display", or_dash(&display)),
                ],
            )
        });
    }
}

fn ram_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let title = cx.inv.map(|i| i.memory.summary()).unwrap_or_else(|| "Memory".into());
    let pct = live.mem_pct();
    let (st, st_text) = if pct >= 92.0 { (Status::Crit, "Full") } else if pct >= 85.0 { (Status::Warn, "High") } else { (Status::Ok, "OK") };
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "memory", &title, Some((st, st_text))) {
            *cx.nav = Some(PageId::Ram);
        }
    });
    body_region(ui, s.body, |ui| {
        card_body(
            ui,
            Card::Ram,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                widgets::ring_gauge(ui, size, Some(pct / 100.0), &format!("{pct:.0}"), "%", "in use", 0.85);
            },
            |ui| {
                let max = live.history.mem_pct.max_last(WINDOW).unwrap_or(pct);
                let gb = |b: u64| b as f64 / 1_073_741_824.0;
                chart_title(ui, "Usage", &format!("highest {max:.0}%"), &format!("{:.1} / {:.0} GB", gb(live.mem_used), gb(live.mem_total).round()));
                let data = live.history.mem_pct.last_n(WINDOW);
                fill_chart(
                    ui,
                    0.0,
                    &[line(&data)],
                    &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
                );
            },
        );
    });
    if let Some(f) = s.footer {
        let speed = cx
            .inv
            .and_then(|i| i.memory.modules.first().and_then(|m| m.configured_mhz.or(m.speed_mhz)))
            .map(|s| format!("{s} MHz"))
            .unwrap_or_else(|| "—".into());
        let tp = |i: usize| live.top_mem.get(i).map(|t| format!("{} · {}", t.name, fmt_bytes(t.mem))).unwrap_or_else(|| "—".into());
        region(ui, f, |ui| widgets::footer_cells(ui, &[("Speed", speed), ("Top process 1", tp(0)), ("Top process 2", tp(1)), ("Top process 3", tp(2))]));
    }
}

/// The worst SMART verdict among the drives, as a card status.
fn smart_status(cx: &Cx) -> (Status, String) {
    let smart = cx.smart.get();
    let worst = smart.and_then(|s| {
        s.drives.iter().map(|d| &d.verdict).max_by_key(|v| match v.level {
            Level::Failing => 3,
            Level::Watch => 2,
            Level::Good => 1,
            Level::Unknown => 0,
        })
    });
    match worst {
        Some(v) if v.level == Level::Failing => (Status::Crit, v.percent_text()),
        Some(v) if v.level == Level::Watch => (Status::Warn, v.percent_text()),
        Some(v) if v.level == Level::Good => (Status::Ok, v.percent_text()),
        _ if cx.smart.is_loading() => (Status::Idle, "reading SMART…".to_string()),
        _ => (Status::Idle, "no SMART data".to_string()),
    }
}

fn level_color(level: Level) -> Color32 {
    match level {
        Level::Good => Status::Ok.color(),
        Level::Watch => Status::Warn.color(),
        Level::Failing => Status::Crit.color(),
        Level::Unknown => p().text_dim,
    }
}

fn storage_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let disks = cx.inv.map(|i| i.disks.clone()).unwrap_or_default();
    let title = match disks.first() {
        Some(d) if disks.len() > 1 => format!("{}  +{}", d.model, disks.len() - 1),
        Some(d) => d.model.clone(),
        None => "Storage".into(),
    };
    let (st, st_text) = smart_status(cx);
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "hard_drive", &title, Some((st, &st_text))) {
            *cx.nav = Some(PageId::Storage);
        }
    });
    body_region(ui, s.body, |ui| {
        card_body(
            ui,
            Card::Storage,
            &mut cx.settings.dashboard.gauges,
            24.0,
            |ui, size| {
                let a = live.disk_active.unwrap_or(0.0);
                widgets::ring_gauge(ui, size, live.disk_active.map(|a| a / 100.0), &format!("{a:.0}"), "%", "active", 0.9);
                ui.label(RichText::new(fmt_rate(live.disk_read_bps + live.disk_write_bps)).color(p().text_dim));
            },
            |ui| {
                ui.add_space(if ui.available_height() > 160.0 { 30.0 } else { 4.0 });
                let mut rows = Vec::new();
                for d in &disks {
                    for part in d.partitions.iter().filter(|part| part.size > 0) {
                        let (free, size) = (part.free.unwrap_or(0), part.size);
                        let used = 1.0 - free as f32 / size as f32;
                        let label = format!("{}  {}", part.letter, if part.label.is_empty() { d.model.clone() } else { format!("{} · {}", part.label, d.model) });
                        rows.push((label, format!("{} free of {}", fmt_bytes(free), fmt_bytes(size)), used));
                    }
                }
                fitted_rows(ui, &rows, 47.0, |ui, (label, right, used)| widgets::usage_row(ui, label, right, *used, widgets::fill_color(*used)));
                if disks.is_empty() {
                    widgets::loading(ui, "Reading drives…");
                }
            },
        );
    });
    if let Some(f) = s.footer {
        let smart = cx.smart.get();
        let primary_idx = disks.first().map(|d| d.index).unwrap_or(0);
        let temp = smart.and_then(|s| s.temperature(primary_idx)).map(|t| fmt_temp(Some(t as f32))).unwrap_or_else(|| "—".into());
        let health = smart
            .and_then(|s| s.for_disk(primary_idx))
            .map(|d| format!("{} {}", d.verdict.percent_text(), d.verdict.level.word()))
            .unwrap_or_else(|| "—".into());
        region(ui, f, |ui| {
            widgets::footer_cells(ui, &[("Read", fmt_rate(live.disk_read_bps)), ("Write", fmt_rate(live.disk_write_bps)), ("Temperature", temp), ("Health", health)])
        });
    }
}

fn network_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let adapter = cx.inv.and_then(|i| i.primary_adapter()).cloned();
    let title = match &adapter {
        Some(a) => {
            // "Ethernet · Ethernet" says nothing: when the connection is named after its type, show the hardware
            let label = if a.connection_id.is_empty() || a.connection_id.eq_ignore_ascii_case(&a.kind) { &a.name } else { &a.connection_id };
            if label.is_empty() || label.eq_ignore_ascii_case(&a.kind) { a.kind.clone() } else { format!("{} · {}", a.kind, label) }
        }
        None => "Network".into(),
    };
    let connected = adapter.as_ref().map(|a| a.connected).unwrap_or(false);
    let st = if connected { (Status::Ok, "Connected") } else if cx.inv.is_some() { (Status::Warn, "Not connected") } else { (Status::Idle, "…") };
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "wifi_1", &title, Some(st)) {
            *cx.nav = Some(PageId::Network);
        }
    });
    body_region(ui, s.body, |ui| {
        card_body(
            ui,
            Card::Net,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                let mbps = live.net_rx_bps / 1_048_576.0;
                let link = adapter.as_ref().and_then(|a| a.speed_bps).map(|b| b as f64 / 8.0 / 1_048_576.0).unwrap_or(12.5);
                let (txt, unit) = if mbps >= 1.0 { (format!("{mbps:.1}"), "MB/s") } else { (format!("{:.0}", live.net_rx_bps / 1024.0), "KB/s") };
                widgets::ring_gauge(ui, size, Some((mbps / link.max(0.1)) as f32), &txt, unit, "↓ download", 0.9);
            },
            |ui| {
                chart_title(ui, "Traffic", &format!("↑ {}", fmt_rate(live.net_tx_bps)), &format!("↓ {}", fmt_rate(live.net_rx_bps)));
                let rx = live.history.net_rx.last_n(WINDOW);
                let tx = live.history.net_tx.last_n(WINDOW);
                fill_chart(
                    ui,
                    0.0,
                    &[line(&rx), Series { data: &tx, color: p().ok, fill: false }],
                    &ChartOpts { min: Some(0.0), capacity: WINDOW, y_labels: true, fmt: |v| crate::util::fmt_rate(v as f64), ..Default::default() },
                );
            },
        );
    });
    if let Some(f) = s.footer {
        let (ip, gw) = adapter
            .as_ref()
            .map(|a| (a.ipv4.first().cloned().unwrap_or_default(), format!("{} · {}", a.gateway.first().cloned().unwrap_or_default(), a.dns.first().cloned().unwrap_or_default())))
            .unwrap_or_default();
        let other = cx
            .inv
            .map(|i| {
                let other_kind = if adapter.as_ref().map(|a| a.kind.as_str()) == Some("Wi-Fi") { "Ethernet" } else { "Wi-Fi" };
                match i.adapters.iter().find(|a| a.kind == other_kind) {
                    Some(a) => (other_kind, if a.connected { "connected".to_string() } else { "disconnected".to_string() }),
                    None => (other_kind, "none".to_string()),
                }
            })
            .unwrap_or(("Other", "—".into()));
        let bt = cx.inv.map(|i| if i.bluetooth.is_empty() { "none".to_string() } else { "present".to_string() }).unwrap_or_else(|| "—".into());
        region(ui, f, |ui| {
            widgets::footer_cells(ui, &[("IP", or_dash(&ip)), ("Gateway · DNS", or_dash(gw.trim_matches(|c| c == ' ' || c == '·'))), (other.0, other.1), ("Bluetooth", bt)])
        });
    }
}

fn battery_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let b = &live.battery;
    let inv_b = cx.inv.map(|i| i.battery.clone()).unwrap_or_default();
    let health = inv_b.health_pct();
    let a = crate::logic::battery::assess(
        b.percent.unwrap_or(0) as i32,
        b.on_ac.unwrap_or(false),
        b.charging,
        b.percent == Some(100),
        b.voltage_v.unwrap_or(0.0),
        inv_b.design_voltage_mv.map(|v| v as f64 / 1000.0).unwrap_or(0.0),
        true,
    );
    let st = match a.severity {
        2 => Status::Crit,
        1 => Status::Warn,
        _ => Status::Ok,
    };
    region(ui, s.header, |ui| {
        let title = if inv_b.name.is_empty() { "Battery".to_string() } else { format!("Battery · {}", inv_b.name) };
        if widgets::card_header_nav(ui, "battery_5", &title, Some((st, a.verdict.text()))) {
            *cx.nav = Some(PageId::Power);
        }
    });
    body_region(ui, s.body, |ui| {
        card_body(
            ui,
            Card::Battery,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                let pc = b.percent.map(|v| v as f32 / 100.0);
                widgets::ring_gauge(ui, size, pc, &dash(b.percent, |v| v.to_string()), "%", "charge", 2.0);
            },
            |ui| {
                ui.add_space(if ui.available_height() > 150.0 { 20.0 } else { 0.0 });
                let rows = [
                    ("Health (capacity)", dash(health, |h| format!("{h:.0}%"))),
                    ("Design / full charge", match (inv_b.design_mwh, inv_b.full_mwh) {
                        (Some(d), Some(f)) => format!("{:.1} / {:.1} Wh", d as f64 / 1000.0, f as f64 / 1000.0),
                        _ => "—".into(),
                    }),
                    ("Cycles", dash(inv_b.cycles, |c| c.to_string())),
                    ("Rate", dash(b.rate_mw, |r| format!("{:+.1} W", r as f64 / 1000.0))),
                ];
                widgets::kv_grid(ui, "dash_batt", &rows);
            },
        );
    });
    if let Some(f) = s.footer {
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("Power source", match b.on_ac {
                        Some(true) => "Charger".into(),
                        Some(false) => "Battery".into(),
                        None => "—".to_string(),
                    }),
                    ("Time left", dash(b.remaining_secs, |s| fmt_duration(s as u64))),
                    ("Voltage", dash(b.voltage_v, |v| format!("{v:.2} V"))),
                    ("Chemistry", or_dash(&inv_b.chemistry)),
                ],
            )
        });
    }
}

fn windows_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let Some(inv) = cx.inv else {
        widgets::loading(ui, "Reading Windows information…");
        return;
    };
    let s = shell(ui);
    let os = &inv.os;
    let up = live.uptime_secs;
    let st = if up > 14 * 86_400 { (Status::Warn, "restart recommended") } else { (Status::Info, "running") };
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "windows", &os.caption, Some(st)) {
            *cx.nav = Some(PageId::SystemInfo);
        }
    });
    region(ui, s.body, |ui| {
        let r = ui.max_rect();
        let stats = [
            ("Installed", or_dash(&os.install_date)),
            ("Last update", or_dash(&os.last_update)),
            ("Uptime", fmt_duration(up)),
            ("Computer", or_dash(&inv.system.computer_name)),
            (if inv.system.part_of_domain { "Domain" } else { "Workgroup" }, or_dash(&inv.system.domain)),
            ("Architecture", or_dash(&os.architecture)),
        ];
        let version = |ui: &mut Ui| {
            ui.label(widgets::big(or_dash(&os.display_version), 30.0));
            ui.label(widgets::dim(format!("build {}{}", os.build, os.ubr.map(|u| format!(".{u}")).unwrap_or_default())));
        };
        let grid = |ui: &mut Ui, cols: usize| {
            ui.add_space(((ui.available_height() - 40.0 * (6 / cols) as f32) / 2.0).max(0.0));
            widgets::stat_grid(ui, cols, &stats, 10.0);
        };
        if r.width() >= 480.0 {
            let col = Rect::from_min_size(r.min, vec2(GAUGE + 30.0, r.height()));
            region(ui, col, |ui| {
                ui.with_layout(Layout::top_down(Align::Center), |ui| {
                    ui.add_space(((r.height() - 60.0) / 2.0).max(0.0));
                    version(ui);
                });
            });
            region(ui, Rect::from_min_max(pos2(col.right() + 10.0, r.top()), r.max), |ui| grid(ui, 3));
        } else {
            version(ui);
            grid(ui, 2);
        }
    });
    if let Some(f) = s.footer {
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("License", or_dash(&os.license)),
                    ("Boot mode", or_dash(&inv.board.firmware)),
                    ("Secure Boot", match inv.board.secure_boot {
                        Some(true) => "Enabled".into(),
                        Some(false) => "Disabled".into(),
                        None => "Not supported".into(),
                    }),
                    ("TPM", or_dash(&inv.board.tpm)),
                ],
            )
        });
    }
}

/// Each logical processor's load as a bar, as many to a row as fit.
fn threads_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let loads = &live.cpu_per_core;
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "grid", "Load per thread", None) {
            *cx.nav = Some(PageId::TempStress);
        }
    });
    region(ui, s.body, |ui| {
        if loads.is_empty() {
            widgets::loading(ui, "Reading the processor…");
            return;
        }
        let pal = p();
        let r = ui.max_rect();
        let gap = 14.0;
        let n = loads.len();
        let fit = |cell: f32| (((r.width() + gap) / (cell + gap)).floor() as usize).clamp(1, n);
        let max_rows = ((r.height() / 14.0).floor() as usize).max(1);
        // narrower cells before any thread is left out
        let mut cols = fit(150.0);
        if n.div_ceil(cols) > max_rows {
            cols = fit(104.0);
        }
        let rows = n.div_ceil(cols).min(max_rows);
        let row_h = (r.height() / rows as f32).clamp(14.0, 26.0);
        let cell_w = (r.width() - gap * (cols - 1) as f32) / cols as f32;
        let shown = (rows * cols).min(n);
        let painter = ui.painter();
        let font = crate::theme::regular(11.5);
        for (i, &v) in loads.iter().enumerate().take(shown) {
            let cell = Rect::from_min_size(pos2(r.left() + (i % cols) as f32 * (cell_w + gap), r.top() + (i / cols) as f32 * row_h), vec2(cell_w, row_h));
            let y = cell.center().y;
            if shown < n && i == shown - 1 {
                // the last place says how many are not shown
                painter.text(pos2(cell.left(), y), Align2::LEFT_CENTER, format!("+{} more", n - i), font.clone(), pal.text_faint);
                break;
            }
            painter.text(pos2(cell.left(), y), Align2::LEFT_CENTER, format!("CPU {i}"), font.clone(), pal.text_dim);
            painter.text(pos2(cell.right(), y), Align2::RIGHT_CENTER, format!("{v:.0}%"), font.clone(), pal.text);
            let bar = Rect::from_min_max(pos2(cell.left() + 46.0, y - 3.0), pos2(cell.right() - 38.0, y + 3.0));
            if bar.width() > 4.0 {
                painter.rect_filled(bar, 3.0, pal.gauge_track);
                let f = (v / 100.0).clamp(0.0, 1.0);
                let fill = Rect::from_min_size(bar.min, vec2(bar.width() * f, bar.height()));
                painter.rect_filled(fill, 3.0, if v >= 90.0 { pal.warn } else { pal.accent });
            }
        }
    });
    if let Some(f) = s.footer {
        let busiest = loads.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, v)| format!("CPU {i} · {v:.0}%")).unwrap_or_else(|| "—".into());
        let hottest = live.cpu_core_temps.iter().copied().reduce(f32::max);
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("Threads", if loads.is_empty() { "—".into() } else { loads.len().to_string() }),
                    ("Load", format!("{:.0}%", live.cpu_util)),
                    ("Busiest", busiest),
                    (if hottest.is_some() { "Hottest core" } else { "Clock" }, if hottest.is_some() { fmt_temp(hottest) } else { dash(live.cpu_mhz, fmt_mhz) }),
                ],
            )
        });
    }
}

/// The processes using the most processor time and the most memory, side by side or one above the other.
fn processes_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    let running = format!("{} running", live.process_count);
    region(ui, s.header, |ui| {
        let st = (live.process_count > 0).then_some((Status::Info, running.as_str()));
        if widgets::card_header_nav(ui, "pulse", "Top processes", st) {
            *cx.nav = Some(PageId::Processes);
        }
    });
    let list = |ui: &mut Ui, title: &str, rows: Vec<(String, String)>| {
        ui.label(widgets::dim(title));
        let row_h = 22.0;
        for (name, value) in rows {
            if ui.available_height() < row_h {
                break;
            }
            list_row(ui, row_h, &name, RichText::new(value).size(13.0).color(p().text_dim));
        }
        if live.tick == 0 {
            ui.label(widgets::faint("…"));
        }
    };
    let cpu: Vec<(String, String)> = live.top_cpu.iter().map(|t| (t.name.clone(), format!("{:.0}%", t.cpu))).collect();
    let mem: Vec<(String, String)> = live.top_mem.iter().map(|t| (t.name.clone(), fmt_bytes(t.mem))).collect();
    // the footer row would only repeat the lists: they take the whole card
    let body = Rect::from_min_max(s.body.min, s.footer.map(|f| f.max).unwrap_or(s.body.max));
    if body.width() >= 440.0 {
        let half = (body.width() - 24.0) / 2.0;
        region(ui, Rect::from_min_size(body.min, vec2(half, body.height())), |ui| list(ui, "Processor", cpu));
        region(ui, Rect::from_min_max(pos2(body.right() - half, body.top()), body.max), |ui| list(ui, "Memory", mem));
    } else {
        let half = (body.height() - 8.0) / 2.0;
        region(ui, Rect::from_min_size(body.min, vec2(body.width(), half)), |ui| list(ui, "Processor", cpu));
        region(ui, Rect::from_min_max(pos2(body.left(), body.bottom() - half), body.max), |ui| list(ui, "Memory", mem));
    }
}

/// The processor's clock and, where it is read, its package power over the last minutes.
fn clock_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "flash", "Clock and power", None) {
            *cx.nav = Some(PageId::TempStress);
        }
    });
    let h = &live.history;
    let ghz: Vec<f32> = h.cpu_mhz.last_n(WINDOW).into_iter().map(|m| m / 1000.0).collect();
    let watts = h.cpu_power.last_n(WINDOW);
    let has_power = live.cpu_power_w.is_some() || watts.iter().any(|w| w.is_finite());
    let clock_opts = ChartOpts { min: Some(0.0), capacity: WINDOW, fmt: |v| format!("{v:.1} GHz"), ..Default::default() };
    let max_ghz = ghz.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
    let clock_extra = if max_ghz.is_finite() { format!("highest {max_ghz:.2} GHz") } else { String::new() };
    region(ui, s.body, |ui| {
        let r = ui.max_rect();
        let two = has_power && r.height() >= 130.0;
        let clock_area = if two { Rect::from_min_size(r.min, vec2(r.width(), (r.height() - 8.0) / 2.0)) } else { r };
        region(ui, clock_area, |ui| {
            chart_title(ui, "Clock", &clock_extra, &dash(live.cpu_mhz, fmt_mhz));
            fill_chart(ui, 0.0, &[line(&ghz)], &clock_opts);
        });
        if two {
            region(ui, Rect::from_min_max(pos2(r.left(), r.bottom() - clock_area.height()), r.max), |ui| {
                let max = watts.iter().copied().filter(|v| v.is_finite()).fold(f32::NAN, f32::max);
                chart_title(ui, "Package power", &if max.is_finite() { format!("highest {max:.0} W") } else { String::new() }, &dash(live.cpu_power_w, |w| format!("{w:.0} W")));
                fill_chart(ui, 0.0, &[line(&watts)], &ChartOpts { min: Some(0.0), capacity: WINDOW, fmt: |v| format!("{v:.0} W"), ..Default::default() });
            });
        }
    });
    if let Some(f) = s.footer {
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("Clock", dash(live.cpu_mhz, fmt_mhz)),
                    ("Base clock", dash(live.cpu_base_mhz, fmt_mhz)),
                    ("Package power", dash(live.cpu_power_w, |w| format!("{w:.0} W"))),
                    ("Core voltage", dash(live.cpu_vcore, |v| format!("{v:.3} V"))),
                ],
            )
        });
    }
}

/// Read and write speed over the last minutes.
fn disk_activity_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "storage", "Disk activity", None) {
            *cx.nav = Some(PageId::Storage);
        }
    });
    body_region(ui, s.body, |ui| {
        card_body(
            ui,
            Card::DiskActivity,
            &mut cx.settings.dashboard.gauges,
            0.0,
            |ui, size| {
                let a = live.disk_active.unwrap_or(0.0);
                widgets::ring_gauge(ui, size, live.disk_active.map(|a| a / 100.0), &format!("{a:.0}"), "%", "active", 0.9);
            },
            |ui| {
                chart_title(ui, "Transfer", &format!("write {}", fmt_rate(live.disk_write_bps)), &format!("read {}", fmt_rate(live.disk_read_bps)));
                let read = live.history.disk_read.last_n(WINDOW);
                let write = live.history.disk_write.last_n(WINDOW);
                fill_chart(
                    ui,
                    0.0,
                    &[line(&read), Series { data: &write, color: p().ok, fill: false }],
                    &ChartOpts { min: Some(0.0), capacity: WINDOW, fmt: |v| crate::util::fmt_rate(v as f64), ..Default::default() },
                );
            },
        );
    });
    if let Some(f) = s.footer {
        let busiest = live
            .disks
            .iter()
            .max_by(|a, b| a.active_pct.total_cmp(&b.active_pct))
            .map(|d| format!("{} · {:.0}%", d.instance, d.active_pct))
            .unwrap_or_else(|| "—".into());
        region(ui, f, |ui| {
            widgets::footer_cells(
                ui,
                &[
                    ("Read", fmt_rate(live.disk_read_bps)),
                    ("Write", fmt_rate(live.disk_write_bps)),
                    ("Response time", dash(live.disk_response_ms, |ms| format!("{ms:.1} ms"))),
                    ("Busiest disk", busiest),
                ],
            )
        });
    }
}

/// Fan speeds and voltages, from the sensor readers that give them.
fn sensors_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let s = shell(ui);
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "fan", "Fans and voltages", None) {
            *cx.nav = Some(PageId::TempStress);
        }
    });
    let rows: Vec<(String, String)> = live
        .sensors
        .iter()
        .filter(|x| matches!(x.kind, SensorKind::Fan | SensorKind::Voltage))
        .map(|x| {
            let value = if x.kind == SensorKind::Fan { format!("{:.0} RPM", x.value) } else { format!("{:.3} V", x.value) };
            (format!("{} · {}", x.hardware, x.name), value)
        })
        .collect();
    let body = Rect::from_min_max(s.body.min, s.footer.map(|f| f.max).unwrap_or(s.body.max));
    region(ui, body, |ui| {
        if rows.is_empty() {
            if live.tick > 0 {
                ui.add(egui::Label::new(widgets::faint("No fan or voltage readings. Fans and voltages need LibreHardwareMonitor running.")).wrap());
            }
            return;
        }
        let r = ui.max_rect();
        let cols = if r.width() >= 560.0 { 2 } else { 1 };
        let row_h = 22.0;
        let per = rows.len().div_ceil(cols).min(((r.height() / row_h).floor() as usize).max(1));
        let shown = (per * cols).min(rows.len());
        let w = (r.width() - 24.0 * (cols - 1) as f32) / cols as f32;
        for (c, chunk) in rows[..shown].chunks(per).enumerate() {
            region(ui, Rect::from_min_size(pos2(r.left() + c as f32 * (w + 24.0), r.top()), vec2(w, r.height())), |ui| {
                for (i, (name, value)) in chunk.iter().enumerate() {
                    let at = c * per + i;
                    if shown < rows.len() && at == shown - 1 {
                        // the last place says how many are not shown
                        ui.label(widgets::faint(format!("+{} more", rows.len() - at)));
                        break;
                    }
                    list_row(ui, row_h, name, RichText::new(value).size(13.0).color(p().text_dim));
                }
            });
        }
    });
}

/// Each drive's SMART verdict, temperature and hours in use.
fn drive_health_card(ui: &mut Ui, cx: &mut Cx, _live: &Live) {
    let s = shell(ui);
    let (st, st_text) = smart_status(cx);
    region(ui, s.header, |ui| {
        if widgets::card_header_nav(ui, "shield_checkmark", "Drive health", Some((st, &st_text))) {
            *cx.nav = Some(PageId::Storage);
        }
    });
    let disks = cx.inv.map(|i| i.disks.clone()).unwrap_or_default();
    let elevated = cx.inv.map(|i| i.elevated).unwrap_or(false);
    let body = Rect::from_min_max(s.body.min, s.footer.map(|f| f.max).unwrap_or(s.body.max));
    let smart = cx.smart.get();
    region(ui, body, |ui| {
        if disks.is_empty() {
            widgets::loading(ui, "Reading drives…");
            return;
        }
        let wide = ui.available_width() >= 460.0;
        fitted_rows(ui, &disks, 22.0, |ui, d| {
            let drive = smart.and_then(|s| s.for_disk(d.index));
            let temp = smart.and_then(|s| s.temperature(d.index)).map(|t| fmt_temp(Some(t as f32)));
            let hours = drive.and_then(|x| x.report.power_on_hours).map(|h| format!("{h} h"));
            let (verdict, color) = match drive {
                Some(x) => (format!("{} {}", x.verdict.percent_text(), x.verdict.level.word()).trim_start_matches("— ").to_string(), level_color(x.verdict.level)),
                None => (Level::Unknown.word().to_string(), p().text_dim),
            };
            let mut right = verdict;
            if wide {
                for extra in [temp, hours].into_iter().flatten() {
                    right = format!("{extra}   {right}");
                }
            }
            list_row(ui, 22.0, &d.model, RichText::new(right).size(13.0).color(color));
        });
        if smart.is_none_or(|s| s.drives.is_empty()) && !cx.smart.is_loading() {
            ui.add_space(4.0);
            let why = if !elevated { "SMART needs administrator rights." } else { "No SMART data: see Storage for why." };
            ui.add(egui::Label::new(widgets::faint(why)).wrap());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(card: Card, x: i32, y: i32, w: i32, h: i32) -> Item {
        Item { card, x, y, w, h }
    }

    fn find(items: &[Item], c: Card) -> Item {
        *items.iter().find(|i| i.card == c).unwrap()
    }

    fn no_overlaps(items: &[Item]) -> bool {
        items.iter().enumerate().all(|(i, a)| items[i + 1..].iter().all(|b| !a.overlaps(b)))
    }

    /// Two equal cards a row, as the default layout.
    fn two_by_two() -> Vec<Item> {
        vec![it(Card::Cpu, 0, 0, 6, 8), it(Card::Gpu, 6, 0, 6, 8), it(Card::Ram, 0, 8, 6, 8), it(Card::Storage, 6, 8, 6, 8)]
    }

    #[test]
    fn the_default_layout_is_the_old_dashboard() {
        let all = default_layout(&|_| true);
        assert_eq!(all.len(), 7);
        assert_eq!(find(&all, Card::Battery), it(Card::Battery, 6, 16, 6, 8));
        assert_eq!(find(&all, Card::Windows), it(Card::Windows, 0, 24, 6, 8));
        // without a battery, Windows comes next to Network
        let no_battery = default_layout(&|c| c != Card::Battery);
        assert_eq!(find(&no_battery, Card::Windows), it(Card::Windows, 6, 16, 6, 8));
        assert_eq!(normalize(all.clone()), all);
    }

    #[test]
    fn settings_without_a_layout_or_from_the_column_version_still_load() {
        let s: crate::settings::Settings = serde_json::from_str(r#"{ "fahrenheit": true }"#).unwrap();
        assert!(s.fahrenheit);
        assert_eq!(s.dashboard.cards, None);
        assert_eq!(saved_items(&s.dashboard, &|_| true), default_layout(&|_| true));
        // the shape an earlier build of this version saved: no sizes, extra fields, a name not known here
        let json = r#"{ "theme": "Light", "dashboard": { "columns": 3, "cards": [
            { "id": "cpu", "wide": true }, { "id": "windows", "hidden": true }, { "id": "from-a-later-version" },
            { "id": "gpu" }, { "id": "cpu" } ] } }"#;
        let s: crate::settings::Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.theme, crate::settings::ThemeChoice::Light);
        let items = saved_items(&s.dashboard, &|_| true);
        assert_eq!(items.iter().map(|i| i.card).collect::<Vec<_>>(), vec![Card::Cpu, Card::Windows, Card::Gpu]);
        assert!(items.iter().all(|i| (i.w, i.h) == i.card.size()));
        assert!(no_overlaps(&items));
        // an empty list is every card removed, not the default
        let none = DashboardLayout { cards: Some(Vec::new()), ..Default::default() };
        assert!(saved_items(&none, &|_| true).is_empty());
    }

    #[test]
    fn a_saved_layout_is_made_valid() {
        let items = normalize(vec![it(Card::Cpu, 10, 3, 6, 8), it(Card::Gpu, 0, 0, 40, 1), it(Card::Ram, -4, 2, 0, 0)]);
        assert!(no_overlaps(&items));
        for i in &items {
            let (mw, mh) = i.card.min();
            assert!(i.x >= 0 && i.x + i.w <= COLS && i.y >= 0 && i.w >= mw && i.h >= mh, "{i:?}");
        }
        // every card as high as it goes: the top row is used
        assert!(items.iter().any(|i| i.y == 0));
    }

    #[test]
    fn dropped_on_a_card_of_another_column_a_card_takes_its_place() {
        let l = arrange(&two_by_two(), Card::Cpu, Change::Move { x: 6, y: 0 });
        assert_eq!(find(&l, Card::Cpu), it(Card::Cpu, 6, 0, 6, 8));
        assert_eq!(find(&l, Card::Gpu), it(Card::Gpu, 6, 8, 6, 8));
        assert_eq!(find(&l, Card::Ram), it(Card::Ram, 0, 0, 6, 8)); // floated up into the free place
        assert_eq!(find(&l, Card::Storage), it(Card::Storage, 6, 16, 6, 8));
    }

    #[test]
    fn dragged_down_a_card_passes_the_next_once_beyond_its_middle() {
        let start = two_by_two();
        let l = arrange(&start, Card::Cpu, Change::Move { x: 0, y: 4 });
        assert!(start.iter().all(|i| find(&l, i.card) == *i), "half way: nothing changes yet");
        let l = arrange(&start, Card::Cpu, Change::Move { x: 0, y: 5 });
        assert_eq!(find(&l, Card::Ram).y, 0);
        assert_eq!(find(&l, Card::Cpu).y, 8);
        // and back up
        let swapped = l;
        let l = arrange(&swapped, Card::Cpu, Change::Move { x: 0, y: 5 });
        assert_eq!(find(&l, Card::Cpu).y, 8);
        let l = arrange(&swapped, Card::Cpu, Change::Move { x: 0, y: 4 });
        assert_eq!(find(&l, Card::Cpu).y, 0);
        assert_eq!(find(&l, Card::Ram).y, 8);
    }

    #[test]
    fn a_resized_card_keeps_its_place_and_pushes_others_down() {
        // widened over the card beside it
        let l = arrange(&two_by_two(), Card::Cpu, Change::Resize { w: 12, h: 8 });
        assert_eq!(find(&l, Card::Cpu), it(Card::Cpu, 0, 0, 12, 8));
        assert!(find(&l, Card::Gpu).y >= 8);
        assert!(no_overlaps(&l));
        // made taller: the card below moves down
        let l = arrange(&two_by_two(), Card::Cpu, Change::Resize { w: 6, h: 12 });
        assert_eq!(find(&l, Card::Cpu), it(Card::Cpu, 0, 0, 6, 12));
        assert_eq!(find(&l, Card::Ram).y, 12);
        // never smaller than the card allows, never out of the grid
        let l = arrange(&two_by_two(), Card::Gpu, Change::Resize { w: 1, h: 1 });
        assert_eq!((find(&l, Card::Gpu).w, find(&l, Card::Gpu).h), Card::Gpu.min());
        let l = arrange(&two_by_two(), Card::Gpu, Change::Resize { w: 20, h: 8 });
        assert_eq!(find(&l, Card::Gpu).x + find(&l, Card::Gpu).w, COLS);
    }

    #[test]
    fn any_sequence_of_changes_keeps_a_valid_layout() {
        let mut l = default_layout(&|_| true);
        let mut seed = 7u32;
        let mut next = |m: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            ((seed >> 16) % m) as i32
        };
        for _ in 0..400 {
            let card = l[next(l.len() as u32) as usize].card;
            let change = if next(2) == 0 { Change::Move { x: next(14) - 1, y: next(40) - 2 } } else { Change::Resize { w: next(14), h: next(14) } };
            l = arrange(&l, card, change);
            assert_eq!(l.len(), 7);
            assert!(no_overlaps(&l), "{change:?} {l:?}");
            // saved and shown again, it is the layout seen while dragging
            let saved = normalize(l.clone());
            assert!(saved.len() == 7 && saved.iter().all(|i| l.contains(i)), "{change:?} {l:?} {saved:?}");
        }
    }

    #[test]
    fn an_added_card_takes_the_first_free_place() {
        let mut l = two_by_two();
        l.retain(|i| i.card != Card::Gpu);
        let l = add(&l, Card::Threads);
        assert_eq!(find(&l, Card::Threads), it(Card::Threads, 6, 0, 6, 6));
        let full = add(&two_by_two(), Card::Threads);
        assert_eq!(find(&full, Card::Threads).y, 16);
        assert!(no_overlaps(&full));
    }

    #[test]
    fn a_card_with_load_and_temperature_shows_both_at_every_height() {
        for card in [Card::Cpu, Card::Gpu] {
            for rows in card.min().1..=MAX_H {
                let inner = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, span_px(rows, ROW))).shrink(PAD + 1.0);
                let s = for_two_metrics(shell_in(inner));
                assert!((s.body.height() - METRIC_GAP) / 2.0 >= METRIC_MIN_H, "{} at {rows} rows", card.id());
            }
        }
    }

    #[test]
    fn the_gauge_column_fits_its_gauges_and_hides_when_made_too_small() {
        let body = |w: f32, h: f32| Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h));
        // by themselves the gauges fill the height they have, up to their usual size
        let low = GaugeFit::rows(body(600.0, 196.0), 95.0).unwrap();
        assert_eq!(low.size(None), Some(95.0));
        let tall = GaugeFit::rows(body(600.0, 406.0), 200.0).unwrap();
        assert_eq!(tall.size(None), Some(GAUGE));
        // dragged, they take the column's width, up to the height there is
        assert_eq!(tall.size(Some(188.0)), Some(188.0 - 2.0 * GAUGE_SIDE));
        assert_eq!(tall.size(Some(5000.0)), Some(200.0));
        assert_eq!(low.size(Some(5000.0)), Some(95.0));
        // too small, hidden; also for a width no drag saves
        assert_eq!(tall.size(Some(METRIC_MIN_H + 2.0 * GAUGE_SIDE)), Some(METRIC_MIN_H));
        for w in [METRIC_MIN_H + 2.0 * GAUGE_SIDE - 1.0, 0.0, -50.0] {
            assert_eq!(tall.size(Some(w)), None);
        }
        // the chart keeps its least width, and a card too narrow or too low has no gauges to drag
        let narrow = GaugeFit::one(body(380.0, 500.0), 0.0).unwrap();
        assert!(380.0 - (narrow.max + 2.0 * GAUGE_SIDE + DIVIDER) >= CHART_MIN_W);
        assert_eq!(GaugeFit::one(body(379.0, 500.0), 0.0), None);
        assert_eq!(GaugeFit::one(body(600.0, 97.0), 0.0), None);
        assert_eq!(GaugeFit::one(body(600.0, 121.0), 24.0), None);
    }

    /// A card's body of 600 × 406 at (100, 100) with two gauges in it, as the mouse meets it.
    struct DragTest {
        ctx: egui::Context,
        widths: GaugeWidths,
        time: f64,
    }

    impl DragTest {
        /// One pass with `events`; returns the gauges' size and the chart's left edge.
        fn pass(&mut self, events: Vec<egui::Event>) -> (Option<f32>, f32) {
            self.time += 0.05;
            let body = Rect::from_min_size(pos2(100.0, 100.0), vec2(600.0, 406.0));
            let input = egui::RawInput { events, time: Some(self.time), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))), ..Default::default() };
            let (mut size, mut left) = (None, f32::NAN);
            let widths = &mut self.widths;
            let mut out = self.ctx.run_ui(input, |ui| {
                let fit = GaugeFit::rows(body, 200.0);
                body_region(ui, body, |ui| gauges_and_chart(ui, Card::Cpu, fit, widths, |_, _, s| size = Some(s), |_, r| left = r.left()));
            });
            out.textures_delta.clear(); // no renderer here to hand the font texture to
            (size, left)
        }

        fn at(&mut self, x: f32) -> (Option<f32>, f32) {
            self.pass(vec![egui::Event::PointerMoved(pos2(x, 300.0))])
        }

        fn button(&mut self, x: f32, pressed: bool) -> (Option<f32>, f32) {
            let button = egui::PointerButton::Primary;
            self.pass(vec![egui::Event::PointerButton { pos: pos2(x, 300.0), button, pressed, modifiers: egui::Modifiers::NONE }])
        }
    }

    #[test]
    fn the_divider_is_dragged_hides_the_gauges_and_brings_them_back() {
        let mut t = DragTest { ctx: egui::Context::default(), widths: GaugeWidths::new(), time: 0.0 };
        let own = GAUGE + 2.0 * GAUGE_SIDE;
        assert_eq!(t.pass(vec![]), (Some(GAUGE), 100.0 + own + DIVIDER));

        // 30 px to the right: the gauges grow with the column, saved only when the button is let go
        let x = 100.0 + own + DIVIDER / 2.0;
        t.at(x);
        t.button(x, true);
        t.at(x + 20.0);
        assert_eq!(t.at(x + 30.0), (Some(GAUGE + 30.0), 100.0 + own + 30.0 + DIVIDER));
        assert!(t.widths.is_empty());
        assert_eq!(t.button(x + 30.0, false), (Some(GAUGE + 30.0), 100.0 + own + 30.0 + DIVIDER), "no jump when let go");
        assert_eq!(t.widths.get("cpu"), Some(&(own + 30.0)));
        assert_eq!(t.pass(vec![]), (Some(GAUGE + 30.0), 100.0 + own + 30.0 + DIVIDER));

        // given up with Escape, the width is as before
        t.at(x + 30.0);
        t.button(x + 30.0, true);
        t.at(x - 20.0);
        assert_eq!(t.at(x - 30.0).0, Some(GAUGE - 30.0));
        let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        assert_eq!(t.pass(vec![escape]).0, Some(GAUGE + 30.0));
        t.button(x - 30.0, false);
        assert_eq!(t.widths.get("cpu"), Some(&(own + 30.0)));

        // dragged to the left until they are too small: the chart takes the whole width
        t.at(x + 30.0);
        t.button(x + 30.0, true);
        t.at(x);
        assert_eq!(t.at(130.0), (None, 100.0));
        t.button(130.0, false);
        assert_eq!(t.widths.get("cpu"), Some(&0.0));
        assert_eq!(t.pass(vec![]), (None, 100.0));

        // the divider now stands in the card's margin: dragged from there, they are back
        let hidden = 100.0 - DIVIDER / 2.0;
        t.at(hidden);
        t.button(hidden, true);
        t.at(hidden + 60.0);
        t.at(hidden + 120.0);
        t.button(hidden + 120.0, false);
        assert_eq!(t.widths.get("cpu"), Some(&(120.0 - DIVIDER)));
        assert_eq!(t.pass(vec![]).0, Some(120.0 - DIVIDER - 2.0 * GAUGE_SIDE));

        // a double click gives them their own size again
        let x = 100.0 + 120.0 - DIVIDER / 2.0;
        t.at(x);
        for pressed in [true, false, true, false] {
            t.button(x, pressed);
        }
        assert!(t.widths.is_empty());
        assert_eq!(t.pass(vec![]).0, Some(GAUGE));
    }

    /// The dashboard in Customize, drawn and clicked as in the app (without a window, and without readings).
    struct Customizing {
        ctx: egui::Context,
        page: Page,
        settings: crate::settings::Settings,
        live: crate::sampler::Shared,
        time: f64,
    }

    impl Customizing {
        fn new() -> Customizing {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let page = Page { editing: true, ..Default::default() };
            let mut c = Customizing { ctx, page, settings: Default::default(), live: Default::default(), time: 0.0 };
            c.pass(vec![]);
            c
        }

        /// One pass with `events`; returns whether the settings were to be saved.
        fn pass(&mut self, events: Vec<egui::Event>) -> bool {
            self.time += 0.05;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 1600.0));
            let input = egui::RawInput { events, time: Some(self.time), screen_rect: Some(screen), ..Default::default() };
            let (mut smart, mut nav, mut toasts, mut save) = (Default::default(), None, Vec::new(), false);
            let overlay = crate::overlay::Overlay::default();
            let (page, settings, live) = (&mut self.page, &mut self.settings, &self.live);
            let mut out = self.ctx.run_ui(input, |ui| {
                let cx = &mut Cx { live, inv: None, smart: &mut smart, settings, nav: &mut nav, toasts: &mut toasts, settings_changed: &mut save, overlay: &overlay };
                page.ui(ui, cx);
            });
            out.textures_delta.clear(); // no renderer here to hand the font texture to
            save
        }

        fn at(&mut self, pos: Pos2) -> bool {
            self.pass(vec![egui::Event::PointerMoved(pos)])
        }

        fn button(&mut self, pos: Pos2, pressed: bool) -> bool {
            self.pass(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }])
        }

        /// Where a card's handle was drawn in the last pass: "dashboard_move", "dashboard_resize" or "dashboard_remove".
        fn handle(&self, name: &str, card: Card) -> Rect {
            self.ctx.read_response(Id::unique((name, card.id()))).unwrap().rect
        }
    }

    #[test]
    fn a_card_is_removed_with_its_button() {
        let mut c = Customizing::new();
        let x = c.handle("dashboard_remove", Card::Gpu).center();
        c.at(x);
        c.button(x, true);
        c.pass(vec![]); // the button is held for a few passes
        c.pass(vec![]);
        assert!(c.button(x, false), "saved");
        let cards = c.settings.dashboard.cards.clone().expect("a layout of one's own");
        assert!(!cards.iter().any(|k| k.id == "gpu"));
        assert_eq!(cards.len(), Card::DEFAULT.len() - 2, "only that card (and no battery here)");
    }

    #[test]
    fn a_resized_or_moved_card_stays_where_it_was_let_go() {
        for (name, by) in [("dashboard_resize", vec2(-330.0, 80.0)), ("dashboard_move", vec2(690.0, 0.0))] {
            let mut c = Customizing::new();
            let before = c.handle("dashboard_move", Card::Cpu);
            // the title row for a move
            let from = if name == "dashboard_move" { before.left_top() + vec2(200.0, 20.0) } else { c.handle(name, Card::Cpu).center() };
            c.at(from);
            c.button(from, true);
            c.at(from + by / 2.0);
            c.at(from + by);
            let held = c.page.drag.as_ref().map(|d| find(&d.preview, Card::Cpu)).expect("a drag");
            assert!(c.button(from + by, false), "saved");
            // in the very pass the button is let go, and in the next ones, the card is drawn at its new place
            let dropped = c.handle("dashboard_move", Card::Cpu);
            assert_ne!(dropped, before, "{name}");
            for _ in 0..3 {
                assert!(!c.pass(vec![]));
                assert_eq!(c.handle("dashboard_move", Card::Cpu), dropped, "{name}");
            }
            assert_eq!(find(&saved_items(&c.settings.dashboard, &|k| k != Card::Battery), Card::Cpu), held);
        }
    }

    #[test]
    fn the_gauge_widths_are_kept_with_the_layout() {
        let s: crate::settings::Settings = serde_json::from_str(r#"{ "dashboard": { "cards": null, "gauges": { "cpu": 0, "memory": 120.0 } } }"#).unwrap();
        assert_eq!(s.dashboard.gauges.get("cpu"), Some(&0.0));
        assert!(s.dashboard != DashboardLayout::default(), "Reset is offered");
        // moving cards keeps them
        let mut layout = s.dashboard.clone();
        store(&mut layout, &two_by_two(), two_by_two(), &|_| true);
        assert_eq!(layout.gauges, s.dashboard.gauges);
        // a file from before has none
        let old: crate::settings::Settings = serde_json::from_str(r#"{ "dashboard": { "cards": [] } }"#).unwrap();
        assert!(old.dashboard.gauges.is_empty());
    }

    #[test]
    fn pointer_to_cells() {
        let geo = Geo::new(pos2(100.0, 50.0), 1240.0); // 12 columns of 96 px and 8 px gaps
        assert_eq!(geo.col, 96.0);
        assert_eq!(geo.rect(&it(Card::Cpu, 1, 1, 2, 2)), Rect::from_min_size(pos2(204.0, 90.0), vec2(200.0, 72.0)));
        assert_eq!(geo.cell(pos2(204.0, 90.0)), (1, 1));
        assert_eq!(geo.cell(pos2(204.0 + 60.0, 90.0 + 21.0)), (2, 2)); // nearer the next cell
        assert_eq!(geo.cells(vec2(200.0, 72.0)), (2, 2));
        assert_eq!(geo.cells(vec2(250.0, 60.0)), (2, 2));
    }
}
