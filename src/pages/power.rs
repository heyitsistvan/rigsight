// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (power page) © Paul Chirilă — unofficial Rust port.
//
//! Power: battery state and wear, power plans, the plan's idle timers and processor limits, sleep / wake history,
//! fast startup, what keeps the PC awake, the power use now and the Windows battery report. A laptop gets the
//! original's two tabs (Battery · Power & sleep); a PC without a battery gets the second one alone. Everything here is
//! read locally; the only change it can make is switching the power plan, and only after the user confirms.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{Local, NaiveDate};
use egui::epaint::{PathShape, PathStroke};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::{Cx, Page as PageTrait};
use crate::collect::plan_settings::{self, PlanSettings};
use crate::collect::power::{self, EventKind, PowerEvent, PowerPlan, PowerSettings};
use crate::inventory::BatteryInfo;
use crate::logic::battery::{self, Assessment};
use crate::logic::power_rules::{self as rules, Request};
use crate::sampler::{BatteryLive, HISTORY_LEN, Live, ProcLive};
use crate::theme::{self, mix, p};
use crate::util::{Job, Loadable, fmt_duration};
use crate::widgets::{self, ChartOpts, Confirm, Series, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Battery,
    Sleep,
}

/// Value, label, icon and the name `RIGSIGHT_POWER_TAB` takes.
const TABS: [(Tab, &str, &str, &str); 2] = [(Tab::Battery, "Battery", "battery_5", "battery"), (Tab::Sleep, "Power & sleep", "flash", "sleep")];

/// Space between cards.
const GAP: f32 = 12.0;
/// What a card's frame adds to its content's height: the inner margin and the stroke, top and bottom.
const FRAME_V: f32 = 34.0;
/// From this width the cards sit side by side.
const WIDE: f32 = 1100.0;
/// The event list never gets shorter than this when it shares a column.
const MIN_LIST: f32 = 150.0;
/// Battery saver turns itself on and off, and the timers can be changed in Windows meanwhile.
const REREAD: Duration = Duration::from_secs(30);

pub struct Page {
    tab: Tab,
    /// charge in percent, one point per sampler tick while the page is open
    hist: Vec<f32>,
    /// the watts "Power use now" shows, one point per sampler tick while the page is open
    use_hist: Vec<f32>,
    last_tick: u64,
    /// battery state of the previous reading and how many readings in a row had it
    prev_key: Option<(bool, bool, bool, bool)>,
    streak: u32,

    plans: Loadable<Vec<PowerPlan>>,
    events: Loadable<Vec<PowerEvent>>,
    settings: Loadable<PowerSettings>,
    plan_cfg: Loadable<PlanSettings>,
    requests: Loadable<String>,
    elevated: Option<bool>,
    /// Which source's processor limits the plan card shows on a laptop; None follows the charger.
    source_dc: Option<bool>,
    /// The heights the cards of each row needed last frame, so that a row's cards end on one line.
    heights: HashMap<&'static str, f32>,

    confirm: Option<Confirm>,
    pending_plan: Option<PowerPlan>,
    set_job: Option<Job<Result<(), String>>>,
    report_job: Option<Job<Result<PathBuf, String>>>,
    message: Option<(Status, String)>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_POWER_TAB=battery|sleep opens that tab first (used for screenshots of the other tab).
        let tab = std::env::var("RIGSIGHT_POWER_TAB")
            .ok()
            .and_then(|t| TABS.iter().find(|x| x.3.eq_ignore_ascii_case(t.trim())).map(|x| x.0))
            .unwrap_or(Tab::Battery);
        Self {
            tab,
            hist: Vec::new(),
            use_hist: Vec::new(),
            last_tick: u64::MAX,
            prev_key: None,
            streak: 0,
            plans: Loadable::default(),
            events: Loadable::default(),
            settings: Loadable::default(),
            plan_cfg: Loadable::default(),
            requests: Loadable::default(),
            elevated: None,
            source_dc: None,
            heights: HashMap::new(),
            confirm: None,
            pending_plan: None,
            set_job: None,
            report_job: None,
            message: None,
        }
    }
}

fn dash<T: ToString>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "—".into())
}

fn push_capped(v: &mut Vec<f32>, x: f32) {
    v.push(x);
    if v.len() > HISTORY_LEN {
        v.remove(0);
    }
}

/// What "Power use now" can say: the battery's own reading of the whole laptop, or the measured processor and
/// graphics card; nothing estimated.
struct PowerNow {
    total: Option<f32>,
    by_battery: bool,
    cpu: Option<f32>,
    gpu: Option<f32>,
    /// running on the battery now (a laptop unplugged)
    on_battery: bool,
}

impl PowerNow {
    fn of(l: &Live) -> Self {
        let b = &l.battery;
        let on_battery = b.present && b.on_ac == Some(false);
        if on_battery && let Some(r) = b.rate_mw.filter(|r| *r < 0) {
            return Self { total: Some(-r as f32 / 1000.0), by_battery: true, cpu: None, gpu: None, on_battery };
        }
        let gpu = l.gpus.iter().filter_map(|g| g.power_w).reduce(|a, b| a + b);
        let total = match (l.cpu_power_w, gpu) {
            (None, None) => None,
            (c, g) => Some(c.unwrap_or(0.0) + g.unwrap_or(0.0)),
        };
        Self { total, by_battery: false, cpu: l.cpu_power_w, gpu, on_battery }
    }

    fn note(&self) -> &'static str {
        match (self.by_battery, self.cpu.is_some(), self.gpu.is_some()) {
            (true, _, _) => "measured by the battery: the whole laptop",
            (false, true, true) => "processor and graphics card, measured; the rest of the PC is not included",
            (false, true, false) => "processor only, measured; the rest of the PC is not included",
            _ => "graphics card only, measured; the rest of the PC is not included",
        }
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.plans.ensure(&ctx, power::plans);
        self.events.ensure(&ctx, || power::events(40));
        self.settings.ensure(&ctx, || Ok(power::settings()));
        self.plan_cfg.ensure(&ctx, || Ok(plan_settings::read()));
        if self.plan_cfg.loaded_at.is_some_and(|t| t.elapsed() > REREAD) {
            self.plan_cfg.reload(&ctx, || Ok(plan_settings::read()));
        }
        let elevated = *self.elevated.get_or_insert_with(crate::util::is_elevated);
        if elevated {
            self.requests.ensure(&ctx, power::requests);
        }
        self.poll_jobs(&ctx, cx);

        // battery reading (once per sampler tick)
        let (b, tick, now, top, uptime) = {
            let live = cx.live.read();
            (live.battery.clone(), live.tick, PowerNow::of(&live), live.top_cpu.clone(), live.uptime_secs)
        };
        // None while the inventory is still being read
        let inv = cx.inv.map(|i| i.battery.clone());
        let inv_b = inv.clone().unwrap_or_default();
        if tick != self.last_tick {
            // readings must be consecutive: after a gap (page was hidden) start counting again
            if tick.wrapping_sub(self.last_tick) > 3 {
                self.prev_key = None;
                self.streak = 0;
            }
            self.last_tick = tick;
            push_capped(&mut self.use_hist, now.total.unwrap_or(f32::NAN));
            if b.present {
                if let Some(pc) = b.percent {
                    push_capped(&mut self.hist, pc as f32);
                }
                let pc = b.percent.unwrap_or(0) as i32;
                let key = (b.on_ac.unwrap_or(false), b.charging, pc <= battery::STUCK_BELOW_PERCENT, pc >= 100);
                self.streak = if self.prev_key == Some(key) { self.streak + 1 } else { 1 };
                self.prev_key = Some(key);
            }
        }
        let reqs: Option<Vec<Request>> = if elevated { self.requests.get().map(|t| rules::parse_requests(t)) } else { None };

        if let Some((st, msg)) = &self.message {
            widgets::note(ui, *st, msg);
            ui.add_space(8.0);
        }

        let laptop = b.present || inv_b.present;
        let wide = ui.available_width() >= WIDE;
        if laptop {
            let bad = reqs.as_ref().map(|r| r.iter().filter(|q| q.blocks_sleep()).count());
            self.top_row(ui, &b, &inv_b, bad);
            ui.add_space(10.0);
        } else {
            no_battery_strip(ui);
            ui.add_space(10.0);
        }
        if laptop && self.tab == Tab::Battery {
            self.battery_tab(ui, wide, &b, inv.as_ref(), &now, &top);
        } else {
            self.sleep_tab(ui, wide, laptop, elevated, &now, uptime, reqs.as_deref());
        }

        if let Some(tag) = widgets::confirm_dialog(&ctx, &mut self.confirm) {
            if tag == "plan" {
                if let Some(plan) = self.pending_plan.take() {
                    let g = plan.guid;
                    self.message = None;
                    self.set_job = Some(Job::spawn(&ctx, move |_| power::set_active(&g)));
                    self.pending_plan = Some(plan);
                }
            }
        }
    }
}

// ───────────────────────────── layout helpers ─────────────────────────────

/// Space so that the next card starts `GAP` below the last one (the layout already added its item spacing).
fn gap_after(ui: &mut Ui) {
    let sy = ui.spacing().item_spacing.y;
    ui.add_space((GAP - sy).max(0.0));
}

/// Columns of the given relative widths, `GAP` apart; `add` draws column `i`.
fn columns(ui: &mut Ui, weights: &[f32], mut add: impl FnMut(usize, &mut Ui)) {
    let total: f32 = weights.iter().sum();
    let free = ui.available_width() - GAP * (weights.len() as f32 - 1.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        for (i, w) in weights.iter().enumerate() {
            let cw = (free * w / total).floor();
            ui.allocate_ui_with_layout(vec2(cw, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(cw);
                add(i, ui);
            });
        }
    });
}

/// A card at least `min_h` tall, so that it lines up with the rest of its row; returns the height its content needs.
fn card(ui: &mut Ui, min_h: f32, add: impl FnOnce(&mut Ui)) -> f32 {
    let mut natural = 0.0;
    widgets::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let top = ui.max_rect().top();
        ui.with_layout(Layout::top_down(Align::Min), add);
        natural = ui.min_rect().height();
        // `set_min_height` would count from the end of the content; the card's height counts from its top
        ui.expand_to_include_y(top + (min_h - FRAME_V).max(0.0));
    });
    natural + FRAME_V
}

/// Card title row with an optional dim text after the title and something at the right.
fn header(ui: &mut Ui, icon: &str, title: &str, sub: Option<&str>, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        crate::icons::show(ui, icon, 18.0, p().accent);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            right(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new(title).font(theme::bold(16.0)).color(p().text));
                if let Some(s) = sub {
                    ui.add(egui::Label::new(RichText::new(s).size(13.0).color(p().text_dim)).truncate());
                }
            });
        });
    });
    ui.add_space(4.0);
}

/// The original's row surface: a slightly lighter box with a thin border.
fn surface(edge: Option<Color32>) -> Frame {
    let pal = p();
    Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, edge.map_or(pal.border, |c| mix(pal.card_alt, c, 0.7))))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
}

fn text_width(ui: &Ui, s: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), font, Color32::WHITE).size().x
}

/// The Windows-style mark: a tick, "!" or "i" in a filled circle.
fn mark(ui: &mut Ui, st: Status) {
    let name = match st {
        Status::Ok => "checkmark_circle_filled",
        Status::Info | Status::Idle => "info_filled",
        Status::Warn | Status::Crit => "error_circle_filled",
    };
    crate::icons::show(ui, name, 14.0, st.color());
}

/// Label left, value right.
fn kv_line(ui: &mut Ui, key: &str, value: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(13.0).color(p().text_dim));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).font(theme::bold(13.0)).color(color));
        });
    });
}

fn sev_status(sev: u8) -> Status {
    match sev {
        2 => Status::Crit,
        1 => Status::Warn,
        _ => Status::Ok,
    }
}

/// Where a laptop has its tabs, a PC says why there are none.
fn no_battery_strip(ui: &mut Ui) {
    let pal = p();
    Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(22.0);
                crate::icons::show(ui, "plug_connected", 16.0, pal.text_dim);
                ui.label(RichText::new("Battery: none").font(theme::bold(13.5)).color(pal.text));
                ui.label(RichText::new("No battery — this PC runs on mains power.").size(13.0).color(pal.text_dim));
            });
        });
}

fn tab_strip(ui: &mut Ui, current: &mut Tab, badges: [&str; 2]) {
    let pal = p();
    Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for ((tab, label, icon, _), badge) in TABS.into_iter().zip(badges) {
                    let sel = *current == tab;
                    let color = if sel { pal.text } else { pal.text_dim };
                    let mut job = LayoutJob::default();
                    job.append(label, 0.0, TextFormat::simple(if sel { theme::bold(13.5) } else { theme::regular(13.5) }, color));
                    if !badge.is_empty() {
                        job.append(badge, 8.0, TextFormat::simple(theme::regular(12.0), pal.text_dim));
                    }
                    let b = match crate::icons::image(icon, 14.0, color) {
                        Some(img) => egui::Button::image_and_text(img, job),
                        None => egui::Button::new(job),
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

/// The plan dial of the original: Saver at the left, Max at the right, `level` of its segments lit.
fn paint_dial(ui: &mut Ui, level: Option<u8>) {
    let pal = p();
    let w = ui.available_width().min(290.0);
    let r = w * 0.4;
    let thick = r * 0.2;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), r * 1.38 + 26.0), Sense::hover());
    let painter = ui.painter();
    let c = pos2(rect.center().x, rect.top() + r + 6.0);
    let at = |a: f32, rad: f32| c + vec2(a.cos(), -a.sin()) * rad;
    let n = rules::DIAL_SEGMENTS;
    let start = 200f32.to_radians();
    let sweep = 220f32.to_radians();
    let seg = sweep / n as f32;
    let gap = seg * 0.16;
    let lit = level.unwrap_or(0).min(n);
    let violet = Color32::from_rgb(0x81, 0x6c, 0xf3);
    let mid = r - thick / 2.0;
    for i in 0..n {
        let a0 = start - i as f32 * seg - gap / 2.0;
        let a1 = a0 - seg + gap;
        let pts: Vec<Pos2> = (0..=6).map(|k| at(a0 + (a1 - a0) * k as f32 / 6.0, mid)).collect();
        let col = if i < lit { mix(violet, pal.accent, i as f32 / (lit.max(2) - 1) as f32) } else { pal.gauge_track };
        painter.add(PathShape::line(pts, PathStroke::new(thick, col)));
    }
    if level.is_some() {
        let a = start - lit as f32 * seg;
        painter.line_segment([c, at(a, r - thick - 8.0)], Stroke::new(3.5, pal.text));
    }
    painter.circle(c, 9.0, pal.card, Stroke::new(3.0, pal.text));
    let below = vec2(0.0, thick / 2.0 + 10.0);
    painter.text(at(start, mid) + below, Align2::CENTER_TOP, "Saver", theme::regular(12.0), pal.text_dim);
    painter.text(at(start - sweep, mid) + below, Align2::CENTER_TOP, "Max", theme::regular(12.0), pal.text_dim);
}

/// The minimum – maximum processor state as a filled stretch of a track (read-only, so no handles).
fn range_bar(ui: &mut Ui, lo: u32, hi: u32) {
    let pal = p();
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 10.0), Sense::hover());
    let track = Rect::from_center_size(r.center(), vec2(w, 4.0));
    ui.painter().rect_filled(track, CornerRadius::same(2), mix(pal.card, pal.text_dim, 0.3));
    let x = |v: u32| track.left() + track.width() * v.min(100) as f32 / 100.0;
    let (x0, x1) = (x(lo.min(hi)), x(hi));
    ui.painter().rect_filled(Rect::from_min_max(pos2(x0, track.top()), pos2(x1.max(x0 + 4.0), track.bottom())), CornerRadius::same(2), pal.accent);
}

/// One timer or action of "When the PC is not used" in a read-only box: the value at the right.
fn value_box(ui: &mut Ui, width: f32, value: Option<u32>, action: bool) {
    let pal = p();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
    ui.painter().rect(rect, CornerRadius::same(6), pal.card_alt, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let (text, color, icon) = match value {
        None => ("—".to_string(), pal.text_faint, None),
        Some(v) if action => (rules::action_text(v).to_string(), pal.text, Some(rules::action_icon(v))),
        Some(0) => ("Never".to_string(), pal.text_dim, None),
        Some(v) => (rules::idle_text(v), pal.text, None),
    };
    let g = ui.painter().layout_no_wrap(text, theme::bold(13.0), color);
    let tx = rect.right() - 12.0 - g.size().x;
    if let Some(name) = icon {
        crate::icons::paint(ui, Rect::from_center_size(pos2(tx - 12.0, rect.center().y), vec2(14.0, 14.0)), name, pal.text_dim);
    }
    ui.painter().galley(pos2(tx, rect.center().y - g.size().y / 2.0), g, color);
}

/// A row of "When the PC is not used": icon, title and explanation, then one value box (PC) or two (laptop).
fn idle_row(ui: &mut Ui, label_w: f32, icon: &str, title: &str, sub: &str, values: &[Option<u32>], action: bool) {
    let pal = p();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(label_w, 36.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_width(label_w);
            ui.set_min_height(36.0);
            crate::icons::show(ui, icon, 18.0, pal.text_dim);
            ui.add_space(10.0);
            let title = egui::Label::new(RichText::new(title).font(theme::bold(13.5)).color(pal.text)).truncate();
            if sub.is_empty() {
                ui.add(title);
            } else {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(title);
                    ui.add(egui::Label::new(RichText::new(sub).size(12.0).color(pal.text_dim)).truncate());
                });
            }
        });
        let n = values.len().max(1) as f32;
        let cw = ((ui.available_width() - 8.0 * (n - 1.0)) / n).floor();
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                ui.add_space(8.0);
            }
            value_box(ui, cw, *v, action);
        }
    });
}

/// A row of "Start-up and shut-down": icon and title (with the explanation under it when there is room, else on
/// hover), the state at the right.
fn startup_row(ui: &mut Ui, icon: &str, title: &str, sub: &str, sub_color: Color32, roomy: bool, right: impl FnOnce(&mut Ui)) {
    let pal = p();
    let resp = surface(None)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(if roomy { 34.0 } else { 26.0 });
                crate::icons::show(ui, icon, 16.0, pal.accent);
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    right(ui);
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if !roomy {
                            ui.add_space(4.0);
                        }
                        ui.add(egui::Label::new(RichText::new(title).font(theme::bold(13.5)).color(pal.text)).truncate());
                        // a warning stays in sight even where the explanations only show on hover
                        if (roomy || sub_color == pal.warn) && !sub.is_empty() {
                            ui.add(egui::Label::new(RichText::new(sub).size(12.0).color(sub_color)).truncate());
                        }
                    });
                });
            });
        })
        .response;
    if !sub.is_empty() {
        resp.on_hover_text(sub);
    }
}

fn event_row(ui: &mut Ui, e: &PowerEvent, today: NaiveDate) {
    let pal = p();
    let (icon, color) = match e.kind {
        EventKind::Sleep => ("weather_moon", pal.info),
        EventKind::Wake => ("eye", pal.warn),
        EventKind::Start => ("play", pal.ok),
        EventKind::Shutdown => ("power", pal.text_dim),
        EventKind::Unexpected => ("warning", pal.crit),
    };
    surface((e.kind == EventKind::Unexpected).then_some(pal.crit)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            crate::icons::show(ui, icon, 14.0, color);
            ui.label(RichText::new(e.kind.text()).font(theme::bold(13.0)).color(color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(rules::when_text(e.local().naive_local(), today)).size(12.0).color(pal.text_dim));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let detail = if e.detail.is_empty() { "—" } else { &e.detail };
                    ui.add(egui::Label::new(RichText::new(detail).size(13.0).color(pal.text)).truncate());
                });
            });
        });
    });
}

/// Label, a bar of `frac` and the watts.
fn watt_row(ui: &mut Ui, label: &str, w: f32, frac: f32, color: Color32) {
    let pal = p();
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(110.0, 18.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_width(110.0);
            ui.add(egui::Label::new(RichText::new(label).size(12.0).color(pal.text_dim)).truncate());
        });
        let bw = (ui.available_width() - 60.0).max(20.0);
        widgets::bar(ui, bw, 5.0, frac, color);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(format!("{w:.0} W")).font(theme::bold(12.5)).color(pal.text));
        });
    });
}

/// Value tiles in `cols` equal columns.
fn tiles(ui: &mut Ui, cells: &[(&str, String, String)], cols: usize) {
    let pal = p();
    let gap = 8.0;
    let cols = cols.max(1);
    let tw = ((ui.available_width() - gap * (cols - 1) as f32) / cols as f32).floor();
    for row in cells.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (label, value, sub) in row {
                ui.allocate_ui_with_layout(vec2(tw, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(tw);
                    surface(None).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(egui::Label::new(RichText::new(label.to_uppercase()).size(11.0).color(pal.text_dim)).truncate());
                        ui.add(egui::Label::new(RichText::new(value).font(theme::bold(18.0)).color(pal.text)).truncate());
                        // an empty line keeps the tiles of a row equally tall
                        let sub = if sub.is_empty() { " " } else { sub.as_str() };
                        ui.add(egui::Label::new(RichText::new(sub).size(11.0).color(pal.text_dim)).truncate());
                    });
                });
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
    }
}

/// A small round badge with a number, as before the title of the original's awake card.
fn count_badge(ui: &mut Ui, n: usize) {
    let pal = p();
    let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
    ui.painter().circle(rect.center(), 10.5, mix(pal.card, pal.warn, 0.22), Stroke::new(1.0, pal.warn));
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, n.to_string(), theme::bold(12.0), pal.warn);
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ───────────────────────────── the page ─────────────────────────────

impl Page {
    fn poll_jobs(&mut self, ctx: &egui::Context, cx: &mut Cx) {
        if let Some(r) = self.set_job.as_ref().and_then(|j| j.take()) {
            self.set_job = None;
            let name = self.pending_plan.take().map(|p| p.name).unwrap_or_default();
            match r {
                Ok(()) => cx.toast(Status::Ok, format!("Power plan: {name}")),
                Err(e) => self.message = Some((Status::Crit, e)),
            }
            self.plans.reload(ctx, power::plans);
            self.plan_cfg.reload(ctx, || Ok(plan_settings::read()));
        }
        if let Some(r) = self.report_job.as_ref().and_then(|j| j.take()) {
            self.report_job = None;
            match r {
                Ok(path) => {
                    let p = path.to_string_lossy().to_string();
                    if !crate::util::open(&p) {
                        self.message = Some((Status::Warn, format!("The report was saved to {p} but could not be opened.")));
                    } else {
                        cx.toast(Status::Ok, "Battery report opened");
                    }
                }
                Err(e) => self.message = Some((Status::Crit, format!("Battery report failed: {e}"))),
            }
        }
    }

    fn row_h(&self, key: &'static str) -> f32 {
        self.heights.get(key).copied().unwrap_or(0.0)
    }

    /// Remembers what a row's tallest card needed, and draws once more when that changed.
    fn keep_row_h(&mut self, ctx: &egui::Context, key: &'static str, natural: &[f32]) {
        let h = natural.iter().copied().fold(0.0, f32::max);
        if (self.row_h(key) - h).abs() > 0.5 {
            self.heights.insert(key, h);
            ctx.request_repaint();
        }
    }

    fn top_row(&mut self, ui: &mut Ui, b: &BatteryLive, inv_b: &BatteryInfo, bad: Option<usize>) {
        let ctx = ui.ctx().clone();
        let charge = match (b.percent, inv_b.health_pct()) {
            (Some(pc), Some(h)) => format!("{pc} % · health {h:.0} %"),
            (Some(pc), None) => format!("{pc} %"),
            _ => String::new(),
        };
        let awake = bad.filter(|n| *n > 0).map(|n| n.to_string()).unwrap_or_default();
        ui.horizontal(|ui| {
            tab_strip(ui, &mut self.tab, [&charge, &awake]);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.report_job.is_some() {
                    widgets::loading(ui, "Writing the battery report…");
                } else if widgets::button(ui, "📄 Battery report").on_hover_text("powercfg /batteryreport — saved in the Data folder and opened").clicked() {
                    self.message = None;
                    self.report_job = Some(Job::spawn(&ctx, |_| power::battery_report()));
                }
            });
        });
    }

    // ───────────────────────────── Battery tab ─────────────────────────────

    fn battery_tab(&mut self, ui: &mut Ui, wide: bool, b: &BatteryLive, inv: Option<&BatteryInfo>, now: &PowerNow, top: &[ProcLive]) {
        let ctx = ui.ctx().clone();
        let unread = BatteryInfo::default();
        let inv_b = inv.unwrap_or(&unread);
        let pc = b.percent.unwrap_or(0) as i32;
        let design_v = inv_b.design_voltage_mv.map(|v| v as f64 / 1000.0).unwrap_or(0.0);
        let a = battery::assess(pc, b.on_ac.unwrap_or(false), b.charging, b.percent == Some(100), b.voltage_v.unwrap_or(0.0), design_v, self.streak >= 2);
        if !wide {
            self.battery_card(ui, b, inv_b, &a, 0.0);
            gap_after(ui);
            self.health_card(ui, inv, &a, 0.0);
            gap_after(ui);
            self.saver_card(ui, b, 0.0);
            gap_after(ui);
            apps_card(ui, top, 0.0);
            gap_after(ui);
            self.use_card(ui, now, 0.0);
            return;
        }
        let h0 = self.row_h("bat0");
        let mut nat0 = [0.0; 2];
        columns(ui, &[1.45, 1.0], |i, ui| {
            nat0[i] = if i == 0 { self.battery_card(ui, b, inv_b, &a, h0) } else { self.health_card(ui, inv, &a, h0) };
        });
        self.keep_row_h(&ctx, "bat0", &nat0);
        gap_after(ui);
        // the last row reaches down to the bottom of the window, as in the original
        let h1 = self.row_h("bat1").max(ui.available_height() - 2.0);
        let mut nat1 = [0.0; 3];
        columns(ui, &[1.0, 1.0, 1.0], |i, ui| {
            nat1[i] = match i {
                0 => self.saver_card(ui, b, h1),
                1 => apps_card(ui, top, h1),
                _ => self.use_card(ui, now, h1),
            };
        });
        self.keep_row_h(&ctx, "bat1", &nat1);
    }

    fn battery_card(&self, ui: &mut Ui, b: &BatteryLive, inv_b: &BatteryInfo, a: &Assessment, min_h: f32) -> f32 {
        let pal = p();
        let st = sev_status(a.severity);
        let health = inv_b.health_pct();
        let design_v = inv_b.design_voltage_mv.map(|v| v as f64 / 1000.0).unwrap_or(0.0);
        card(ui, min_h, |ui| {
            let name = inv_b.name.trim();
            header(ui, "battery_5", "Battery", (!name.is_empty()).then_some(name), |_| {});
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(170.0, 0.0), Layout::top_down(Align::Center), |ui| {
                    ui.set_width(170.0);
                    widgets::ring_gauge(ui, 150.0, b.percent.map(|v| v as f32 / 100.0), &dash(b.percent), "%", "charge", 2.0);
                    let color = match (a.severity, a.verdict) {
                        (0, battery::Verdict::Charging | battery::Verdict::Full) => pal.ok,
                        (0, _) => pal.text_dim,
                        _ => st.color(),
                    };
                    ui.label(RichText::new(a.verdict.text()).font(theme::bold(13.5)).color(color));
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    let rate = match b.rate_mw.filter(|r| *r != 0) {
                        Some(r) if r > 0 => ("Charging at", format!("+{:.1} W", r as f64 / 1000.0), "from the charger".to_string()),
                        Some(r) => ("Using now", format!("{:.1} W", -r as f64 / 1000.0), "the whole laptop".to_string()),
                        None => ("Rate", "—".to_string(), String::new()),
                    };
                    let time_left = if b.on_ac == Some(true) {
                        (if b.charging { "charging" } else { "plugged in" }.to_string(), String::new())
                    } else {
                        match b.remaining_secs.filter(|s| *s > 0) {
                            Some(s) => (fmt_duration(s as u64), "at this rate".to_string()),
                            None => ("—".to_string(), String::new()),
                        }
                    };
                    let source = match b.on_ac {
                        Some(true) => "Mains",
                        Some(false) => "Battery",
                        None => "—",
                    };
                    let volt = b.voltage_v.map_or("—".to_string(), |v| format!("{v:.2} V"));
                    let stored = b.remaining_mwh.map_or("—".to_string(), |m| format!("{:.1} Wh", m as f64 / 1000.0));
                    let cells = [
                        (rate.0, rate.1, rate.2),
                        ("Time left", time_left.0, time_left.1),
                        ("Power source", source.to_string(), String::new()),
                        ("Charge cycles", dash(inv_b.cycles), if inv_b.cycles.is_some() { "usually 500–1000".to_string() } else { String::new() }),
                        ("Voltage", volt, if design_v > 0.0 { format!("nominal {design_v:.1} V") } else { String::new() }),
                        ("Stored now", stored, inv_b.full_mwh.map_or(String::new(), |f| format!("of {:.1} Wh", f as f64 / 1000.0))),
                    ];
                    tiles(ui, &cells, if ui.available_width() >= 480.0 { 3 } else { 2 });
                    if a.verdict == battery::Verdict::NotCharging {
                        widgets::note(ui, Status::Crit, "Plugged in but not charging at an almost empty level. Check the charger and cable; if it persists, the battery or charging circuit may be faulty. The health figure is not reliable in this state.");
                    } else if a.voltage_low {
                        widgets::note(ui, Status::Warn, "The battery voltage is far below nominal — the cells may be deeply discharged or worn.");
                    } else if let Some(h) = health.filter(|_| a.health_trusted) {
                        let (_, sev) = battery::wear_status(h);
                        if sev >= 1 {
                            widgets::note(ui, sev_status(sev), &format!("The battery holds {h:.0} % of its design capacity — expect shorter runtime."));
                        }
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(widgets::small("Charge history"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(widgets::faint("one point per second while this page is open"));
                });
            });
            widgets::chart(
                ui,
                vec2(ui.available_width(), 96.0),
                &[Series { data: &self.hist, color: pal.ok, fill: true }],
                &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: HISTORY_LEN, fmt: |v| format!("{v:.0} %"), ..Default::default() },
            );
        })
    }

    fn health_card(&self, ui: &mut Ui, inv: Option<&BatteryInfo>, a: &Assessment, min_h: f32) -> f32 {
        let pal = p();
        let Some(inv_b) = inv else {
            return card(ui, min_h, |ui| {
                widgets::card_header(ui, "shield_checkmark", "Battery health", None);
                widgets::loading(ui, "Reading the battery…");
            });
        };
        let health = inv_b.health_pct();
        let status = health.map(|h| {
            let (w, sev) = battery::wear_status(h);
            if a.health_trusted { (sev_status(sev), w) } else { (Status::Warn, "not reliable now") }
        });
        let wh = |m: u64| format!("{:.1} Wh", m as f64 / 1000.0);
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "shield_checkmark", "Battery health", status);
            ui.horizontal_top(|ui| {
                widgets::ring_gauge(ui, 118.0, health.map(|h| h as f32 / 100.0), &health.map_or("—".to_string(), |h| format!("{h:.0}")), "%", "health", 2.0);
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    ui.add_space(18.0);
                    match (inv_b.full_mwh, inv_b.design_mwh) {
                        (Some(f), Some(d)) if d > 0 => {
                            kv_line(ui, "Holds now", &wh(f), pal.text);
                            let frac = f as f32 / d as f32;
                            let color = status.map_or(pal.accent, |(s, _)| s.color());
                            widgets::bar(ui, ui.available_width(), 8.0, frac, color);
                            kv_line(ui, "When new", &wh(d), pal.text_dim);
                            if let Some(c) = inv_b.cycles {
                                ui.label(RichText::new(format!("{c} cycles")).size(12.0).color(pal.text_dim));
                            }
                        }
                        (Some(_), _) => {
                            ui.add(egui::Label::new(RichText::new("The battery does not report its capacity when new, so its wear cannot be worked out.").size(12.0).color(pal.text_dim)).wrap());
                        }
                        _ => {
                            ui.add(egui::Label::new(RichText::new("The battery does not report its capacity, so its health cannot be worked out.").size(12.0).color(pal.text_dim)).wrap());
                        }
                    }
                });
            });
            ui.add_space(8.0);
            let design_v = inv_b.design_voltage_mv.map(|v| format!("{:.1} V", v as f64 / 1000.0));
            let rows = [
                ("Maker", Some(inv_b.manufacturer.trim().to_string()).filter(|s| !s.is_empty())),
                ("Chemistry", Some(inv_b.chemistry.trim().to_string()).filter(|s| !s.is_empty())),
                ("Design capacity", inv_b.design_mwh.map(wh)),
                ("Full charge now", inv_b.full_mwh.map(wh)),
                ("Charge cycles", inv_b.cycles.map(|c| c.to_string())),
                ("Nominal voltage", design_v),
            ];
            for (k, v) in rows {
                kv_line(ui, k, v.as_deref().unwrap_or("—"), pal.text);
            }
        })
    }

    fn saver_card(&self, ui: &mut Ui, b: &BatteryLive, min_h: f32) -> f32 {
        let pal = p();
        let cfg = self.plan_cfg.get();
        let on = cfg.and_then(|c| c.saver_on).map(|o| if o { (Status::Ok, "On now") } else { (Status::Idle, "Off now") });
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "leaf_one", "Battery saver", on);
            let Some(cfg) = cfg else {
                match self.plan_cfg.error() {
                    Some(e) => widgets::error_box(ui, e),
                    None => widgets::loading(ui, "Reading the plan settings…"),
                }
                return;
            };
            let Some(thr) = cfg.saver_threshold else {
                ui.add(egui::Label::new(widgets::dim("The battery saver setting could not be read on this laptop.")).wrap());
                return;
            };
            let dims = cfg.saver_brightness.map(|v| v < 100);
            let mut job = LayoutJob::default();
            let plain = TextFormat::simple(theme::regular(13.0), pal.text_dim);
            if thr == 0 {
                job.append("Never turns on by itself — only from the Windows quick settings.", 0.0, plain);
            } else {
                job.append("Turns on by itself when the battery drops to ", 0.0, plain.clone());
                job.append(&format!("{thr} %"), 0.0, TextFormat::simple(theme::bold(13.0), pal.text));
                job.append(if dims == Some(true) { ": less background activity, lower brightness." } else { ": less background activity." }, 0.0, plain);
            }
            job.wrap = TextWrapping::wrap_at_width(ui.available_width());
            ui.label(job);
            ui.add_space(6.0);
            if let Some(pc) = b.percent {
                kv_line(ui, "Battery now", &format!("{pc} %"), pal.text);
                let w = ui.available_width();
                let (r, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
                let bar = Rect::from_min_size(r.min + vec2(0.0, 2.0), vec2(w, 8.0));
                let painter = ui.painter();
                painter.rect_filled(bar, CornerRadius::same(4), pal.gauge_track);
                let fill = if (pc as u32) <= thr { pal.warn } else { pal.ok };
                painter.rect_filled(Rect::from_min_size(bar.min, vec2((w * pc.min(100) as f32 / 100.0).max(8.0), 8.0)), CornerRadius::same(4), fill);
                if thr > 0 {
                    let x = bar.left() + w * thr.min(100) as f32 / 100.0;
                    painter.line_segment([pos2(x, bar.top() - 2.0), pos2(x, bar.bottom() + 2.0)], Stroke::new(2.0, pal.text));
                    painter.text(pos2(x, bar.bottom() + 3.0), Align2::CENTER_TOP, format!("saver at {thr} %"), theme::regular(11.0), pal.text_dim);
                }
            }
            if let Some(d) = dims {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Lower the brightness on battery saver").size(13.0).color(pal.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        widgets::pill(ui, if d { Status::Ok } else { Status::Idle }, if d { "Yes" } else { "No" });
                    });
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new("When battery saver is on").font(theme::bold(13.0)).color(pal.text));
            let points = [
                ("apps_list", "Apps in the background are paused or slowed down", false),
                ("arrow_sync", "Mail, calendar and other sync happen less often", false),
                ("arrow_download", "Some Windows updates wait until it turns off", false),
                ("desktop", if dims == Some(true) { "The screen gets a little darker" } else { "The screen brightness stays as it is" }, dims != Some(true)),
                ("plug_connected", "It turns off by itself when the charger is plugged in", true),
            ];
            for (icon, text, muted) in points {
                ui.horizontal(|ui| {
                    crate::icons::show(ui, icon, 14.0, if muted { pal.text_dim } else { pal.accent });
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(if muted { pal.text_dim } else { pal.text })).truncate());
                });
            }
        })
    }

    fn use_card(&self, ui: &mut Ui, now: &PowerNow, min_h: f32) -> f32 {
        let pal = p();
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "flash", "Power use now", None);
            let Some(total) = now.total else {
                ui.add(egui::Label::new(widgets::dim("The power use cannot be read on this PC right now (no sensor reading).")).wrap());
                return;
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{total:.0}")).font(theme::bold(34.0)).color(pal.text));
                ui.label(RichText::new("W").size(16.0).color(pal.text_dim));
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(now.note()).size(12.0).color(pal.text_dim)).wrap());
            });
            widgets::chart(
                ui,
                vec2(ui.available_width(), 84.0),
                &[Series { data: &self.use_hist, color: pal.accent, fill: true }],
                &ChartOpts { min: Some(0.0), capacity: HISTORY_LEN, fmt: |v| format!("{v:.0} W"), ..Default::default() },
            );
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.label(widgets::faint("one point per second while this page is open"));
            });
            let scale = total.max(1.0);
            if now.by_battery {
                watt_row(ui, "Whole laptop", total, 1.0, pal.accent);
            } else {
                if let Some(c) = now.cpu {
                    watt_row(ui, "Processor", c, c / scale, pal.accent);
                }
                if let Some(g) = now.gpu {
                    watt_row(ui, "Graphics card", g, g / scale, pal.warn);
                }
            }
        })
    }

    // ───────────────────────────── Power & sleep tab ─────────────────────────────

    fn sleep_tab(&mut self, ui: &mut Ui, wide: bool, laptop: bool, elevated: bool, now: &PowerNow, uptime: u64, reqs: Option<&[Request]>) {
        let ctx = ui.ctx().clone();
        let on_battery = laptop && now.on_battery;
        if !wide {
            self.plan_card(ui, laptop, on_battery, 0.0);
            gap_after(ui);
            self.idle_card(ui, laptop, on_battery, 0.0);
            gap_after(ui);
            self.events_card(ui, None);
            gap_after(ui);
            self.awake_card(ui, elevated, reqs, 0.0);
            gap_after(ui);
            self.startup_card(ui, uptime, 0.0);
            if !laptop {
                gap_after(ui);
                self.use_card(ui, now, 0.0);
            }
            return;
        }
        // The plan card sets the row's height; the events below the idle timers fill what is left of it and scroll.
        let h0 = self.row_h("sleep0");
        let idle_h = self.row_h("idle");
        let mut nat0 = [0.0; 3];
        columns(ui, &[1.0, 1.4], |i, ui| {
            if i == 0 {
                nat0[0] = self.plan_card(ui, laptop, on_battery, h0);
            } else {
                nat0[1] = self.idle_card(ui, laptop, on_battery, 0.0);
                gap_after(ui);
                nat0[2] = self.events_card(ui, Some(h0 - idle_h - GAP));
            }
        });
        self.keep_row_h(&ctx, "idle", &[nat0[1]]);
        self.keep_row_h(&ctx, "sleep0", &[nat0[0], nat0[1] + GAP + nat0[2]]);
        gap_after(ui);
        let h1 = self.row_h("sleep1").max(ui.available_height() - 2.0);
        let mut nat1 = [0.0; 3];
        let weights: &[f32] = if laptop { &[2.0, 1.0] } else { &[2.3, 0.85, 1.0] };
        columns(ui, weights, |i, ui| {
            nat1[i] = match i {
                0 => self.awake_card(ui, elevated, reqs, h1),
                1 => self.startup_card(ui, uptime, h1),
                _ => self.use_card(ui, now, h1),
            };
        });
        self.keep_row_h(&ctx, "sleep1", &nat1);
    }

    fn plan_card(&mut self, ui: &mut Ui, laptop: bool, on_battery: bool, min_h: f32) -> f32 {
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "flash", "Power plan", None);
            let active = self.plans.get().and_then(|l| l.iter().find(|p| p.active)).cloned();
            let scheme = active.as_ref().map(|a| a.guid.to_u128());
            paint_dial(ui, scheme.and_then(rules::plan_level));
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(active.as_ref().map_or("—", |a| a.name.as_str())).font(theme::bold(22.0)).color(p().text));
                if let Some(s) = scheme {
                    ui.label(RichText::new(rules::plan_about(s)).size(13.0).color(p().text_dim));
                }
            });
            ui.add_space(8.0);
            self.plan_list(ui);
            ui.add_space(6.0);
            widgets::separator(ui);
            self.processor(ui, laptop, on_battery);
        })
    }

    /// Every plan Windows has, the active one marked; clicking another asks before switching to it.
    fn plan_list(&mut self, ui: &mut Ui) {
        match self.plans.get() {
            None if self.plans.error().is_some() => widgets::error_box(ui, self.plans.error().unwrap_or_default()),
            None => widgets::loading(ui, "Reading power plans…"),
            Some(list) if list.is_empty() => {
                ui.label(widgets::dim("No power plans were found (modern standby systems may hide them)."));
            }
            Some(list) => {
                let pal = p();
                let busy = self.set_job.is_some();
                let mut ask: Option<PowerPlan> = None;
                let pad = ui.spacing().button_padding.x * 2.0;
                let total = list.iter().map(|pl| text_width(ui, &pl.name, if pl.active { theme::bold(13.0) } else { theme::regular(13.0) }) + pad).sum::<f32>()
                    + 2.0 * (list.len() as f32 - 1.0)
                    + 8.0;
                let avail = ui.available_width();
                let mut track = |ui: &mut Ui| {
                    Frame::new()
                        .fill(pal.card_alt)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::same(3))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                                for plan in list {
                                    let text = if plan.active { RichText::new(&plan.name).font(theme::bold(13.0)).color(pal.text) } else { RichText::new(&plan.name).size(13.0).color(pal.text_dim) };
                                    let b = egui::Button::new(text)
                                        .fill(if plan.active { pal.card } else { Color32::TRANSPARENT })
                                        .stroke(if plan.active { Stroke::new(1.0, pal.border) } else { Stroke::NONE })
                                        .corner_radius(CornerRadius::same(5))
                                        .min_size(vec2(0.0, 26.0));
                                    let r = ui.add_enabled(!busy, b).on_hover_text(if plan.active { "The active plan" } else { "Make it the active plan — asks first" });
                                    if r.clicked() && !plan.active {
                                        ask = Some(plan.clone());
                                    }
                                }
                            });
                        });
                };
                if total <= avail {
                    ui.horizontal(|ui| {
                        ui.add_space(((avail - total) / 2.0).floor());
                        track(ui);
                    });
                } else {
                    track(ui);
                }
                if busy {
                    widgets::loading(ui, "Switching…");
                }
                if let Some(plan) = ask {
                    let mut c = Confirm::new("plan", "Switch power plan?", format!("Make \"{}\" the active power plan? This changes how Windows balances speed, noise and battery life. You can switch back here at any time.", plan.name), "Switch");
                    c.danger = false;
                    self.confirm = Some(c);
                    self.pending_plan = Some(plan);
                }
            }
        }
    }

    /// The active plan's processor limits: the original's three steps, boost mode, state range and USB suspend.
    fn processor(&mut self, ui: &mut Ui, laptop: bool, on_battery: bool) {
        let pal = p();
        let dc = laptop && self.source_dc.unwrap_or(on_battery);
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.label(RichText::new("Processor").font(theme::bold(14.0)).color(pal.text));
            if laptop {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut v = dc;
                    if widgets::segmented(ui, &mut v, &[(false, "Plugged in"), (true, "On battery")]) {
                        self.source_dc = Some(v);
                    }
                });
            }
        });
        let Some(cfg) = self.plan_cfg.get() else {
            match self.plan_cfg.error() {
                Some(e) => widgets::error_box(ui, e),
                None => widgets::loading(ui, "Reading the plan settings…"),
            }
            return;
        };
        let (boost, lo, hi, usb) = (cfg.boost.get(dc), cfg.cpu_min.get(dc), cfg.cpu_max.get(dc), cfg.usb_suspend.get(dc));
        if let Some(m) = rules::cpu_mode(boost, lo, hi) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(m.title()).font(theme::bold(13.5)).color(pal.text));
                ui.label(RichText::new(format!("· {}", m.sub())).size(13.0).color(pal.text_dim));
            });
            ui.add(egui::Label::new(RichText::new(m.explain()).size(12.5).color(pal.text_dim)).wrap());
        }
        ui.add_space(6.0);
        Frame::new().stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            widgets::setting_row(ui, true, "Processor Boost Mode (Turbo)", "Turbo gives full speed. Turn it off for less heat and a quieter fan.", |ui| {
                ui.label(RichText::new(boost.map_or("—", rules::boost_text)).font(theme::bold(13.5)).color(pal.text));
            });
            let range = match (lo, hi) {
                (Some(l), Some(h)) => format!("{l} % – {h} %"),
                _ => "—".into(),
            };
            widgets::setting_row(ui, false, "Processor State Range (Min – Max)", "Limit the processor speed", |ui| {
                ui.label(RichText::new(range).font(theme::bold(13.5)).color(pal.accent));
            });
            if let (Some(l), Some(h)) = (lo, hi) {
                range_bar(ui, l, h);
                ui.add_space(6.0);
            }
            widgets::setting_row(ui, false, "USB Selective Suspend", "Saves power on idle USB devices", |ui| match usb {
                Some(v) => {
                    widgets::pill(ui, if v != 0 { Status::Ok } else { Status::Idle }, if v != 0 { "On" } else { "Off" });
                }
                None => {
                    ui.label(widgets::dim("—"));
                }
            });
        });
    }

    fn idle_card(&self, ui: &mut Ui, laptop: bool, on_battery: bool, min_h: f32) -> f32 {
        let pal = p();
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "weather_moon", "When the PC is not used", None);
            let Some(cfg) = self.plan_cfg.get() else {
                match self.plan_cfg.error() {
                    Some(e) => widgets::error_box(ui, e),
                    None => widgets::loading(ui, "Reading the plan settings…"),
                }
                return;
            };
            if cfg.scheme.is_none() {
                ui.label(widgets::dim("The plan settings could not be read."));
                return;
            }
            let can_sleep = cfg.sleep.is_none_or(|s| s.s3 || s.modern_standby);
            let has_lid = cfg.sleep.is_none_or(|s| s.lid);
            let hibernate_on = self.settings.get().and_then(|s| s.hibernate) == Some(true);
            let w = ui.available_width();
            let label_w = (if laptop { w * 1.15 / 3.15 } else { w * 0.9 / 1.9 }).floor();
            let vals = |v: plan_settings::AcDc| if laptop { vec![v.ac, v.dc] } else { vec![v.ac] };
            if laptop {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(label_w);
                    let cw = ((ui.available_width() - 8.0) / 2.0).floor();
                    for (i, (icon, text)) in [("plug_connected", "PLUGGED IN"), ("battery_5", "ON BATTERY")].into_iter().enumerate() {
                        if i > 0 {
                            ui.add_space(8.0);
                        }
                        ui.allocate_ui_with_layout(vec2(cw, 18.0), Layout::right_to_left(Align::Center), |ui| {
                            ui.set_width(cw);
                            ui.label(RichText::new(text).font(theme::bold(11.0)).color(pal.text_dim));
                            crate::icons::show(ui, icon, 12.0, pal.text_dim);
                        });
                    }
                });
            }
            idle_row(ui, label_w, "desktop", "Turn off the screen", "after no mouse or keyboard", &vals(cfg.screen_off), false);
            if can_sleep {
                idle_row(ui, label_w, "weather_moon", "Go to sleep", "pauses, wakes in seconds", &vals(cfg.sleep_after), false);
            }
            if laptop && hibernate_on && can_sleep {
                idle_row(ui, label_w, "document", "Then hibernate", "saves to disk, turns off", &vals(cfg.hibernate_after), false);
            } else {
                idle_row(ui, label_w, "hard_drive", "Stop the hard disks", "only for HDDs, not SSDs", &vals(cfg.disk_off), false);
            }
            idle_row(ui, label_w, "power", "Power button", "", &vals(cfg.power_button), true);
            if laptop && has_lid {
                idle_row(ui, label_w, "desktop", "Closing the lid", "", &vals(cfg.lid_close), true);
            }
            if let Some(s) = rules::idle_sentence(cfg.screen_off.get(on_battery), cfg.sleep_after.get(on_battery), can_sleep) {
                ui.add_space(4.0);
                let s = if laptop { format!("{} now — {}", if on_battery { "On battery" } else { "Plugged in" }, lower_first(&s)) } else { s };
                ui.add(egui::Label::new(RichText::new(s).size(12.5).color(pal.text_dim)).wrap());
            }
        })
    }

    /// `fill`: the height the card should take (the list scrolls inside); None lists the events at a fixed height.
    /// Returns the height the card needs at least: its content with a list of `MIN_LIST`.
    fn events_card(&mut self, ui: &mut Ui, fill: Option<f32>) -> f32 {
        let ctx = ui.ctx().clone();
        let mut list_h = 0.0;
        let natural = card(ui, fill.unwrap_or(0.0), |ui| {
            let top = ui.cursor().top();
            header(ui, "history", "Recent sleeps, wakes, starts and stops", None, |ui| {
                if self.events.is_loading() {
                    widgets::spinner(ui);
                } else if widgets::button(ui, "⟳ Refresh").clicked() {
                    self.events.reload(&ctx, || power::events(40));
                }
            });
            match self.events.get() {
                None => match self.events.error() {
                    Some(e) => widgets::error_box(ui, e),
                    None => widgets::loading(ui, "Reading the System log…"),
                },
                Some(list) if list.is_empty() => {
                    ui.label(widgets::dim("No sleep, wake or start events in the System log."));
                }
                Some(list) => {
                    let week = chrono::Utc::now() - chrono::Duration::days(7);
                    let count = |k: EventKind| list.iter().filter(|e| e.kind == k && e.time > week).count();
                    ui.label(widgets::dim(format!(
                        "Last 7 days: {} sleeps, {} wakes, {} starts{}",
                        count(EventKind::Sleep),
                        count(EventKind::Wake),
                        count(EventKind::Start),
                        match count(EventKind::Unexpected) {
                            0 => String::new(),
                            n => format!(", {n} unexpected shutdown(s)"),
                        }
                    )));
                    let used = ui.cursor().top() - top;
                    list_h = match fill {
                        Some(h) => (h - FRAME_V - used).max(MIN_LIST),
                        None => 330.0,
                    };
                    let today = Local::now().date_naive();
                    egui::ScrollArea::vertical().id_salt("pw-events").auto_shrink([false, false]).min_scrolled_height(list_h).max_height(list_h).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for e in list.iter().take(25) {
                            event_row(ui, e, today);
                        }
                    });
                }
            }
        });
        if list_h > 0.0 { natural - list_h + MIN_LIST } else { natural }
    }

    fn awake_card(&mut self, ui: &mut Ui, elevated: bool, reqs: Option<&[Request]>, min_h: f32) -> f32 {
        let pal = p();
        let ctx = ui.ctx().clone();
        let bad = reqs.map(|r| r.iter().filter(|q| q.blocks_sleep()).count());
        let title = match bad {
            Some(0) => "Nothing keeps the PC awake".to_string(),
            Some(1) => "1 thing keeps the PC awake".to_string(),
            Some(n) => format!("{n} things keep the PC awake"),
            None => "What keeps the PC awake".to_string(),
        };
        let last_wake = self.events.get().and_then(|l| l.iter().find(|e| e.kind == EventKind::Wake)).cloned();
        card(ui, min_h, |ui| {
            ui.horizontal(|ui| {
                match bad.filter(|n| *n > 0) {
                    Some(n) => count_badge(ui, n),
                    None => {
                        crate::icons::show(ui, "weather_moon", 18.0, pal.accent);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if elevated {
                        if self.requests.is_loading() {
                            widgets::spinner(ui);
                        } else if widgets::button(ui, "⟳ Refresh").clicked() {
                            self.requests.reload(&ctx, power::requests);
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(&title).font(theme::bold(16.0)).color(pal.text)).truncate());
                    });
                });
            });
            ui.add_space(4.0);
            if !elevated {
                ui.add(egui::Label::new(widgets::dim("Windows only shows this to administrators. Use \"Run as administrator\" at the top to see the list.")).wrap());
            } else {
                match (reqs, self.requests.error()) {
                    (Some(list), _) => {
                        let keep = list.len() - bad.unwrap_or(0);
                        ui.horizontal(|ui| {
                            let n = bad.unwrap_or(0);
                            widgets::pill(ui, if n > 0 { Status::Warn } else { Status::Ok }, &format!("Stop sleep · {n}"));
                            widgets::pill(ui, Status::Idle, &format!("Keep running · {keep}"));
                        });
                        ui.add_space(2.0);
                        let mut sorted: Vec<&Request> = list.iter().collect();
                        sorted.sort_by_key(|q| !q.blocks_sleep());
                        if sorted.is_empty() {
                            surface(None).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    mark(ui, Status::Ok);
                                    ui.label(RichText::new("Nothing").font(theme::bold(13.0)).color(pal.text));
                                    ui.add(egui::Label::new(RichText::new("The PC can sleep and turn off the screen normally").size(12.5).color(pal.text_dim)).truncate());
                                });
                            });
                        }
                        for q in sorted.iter().take(12) {
                            surface(None).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    mark(ui, if q.blocks_sleep() { Status::Warn } else { Status::Idle });
                                    let font = theme::bold(13.0);
                                    let name_w = text_width(ui, &q.name, font.clone()).min(ui.available_width() * 0.45).ceil();
                                    ui.allocate_ui_with_layout(vec2(name_w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                                        ui.set_width(name_w);
                                        ui.add(egui::Label::new(RichText::new(&q.name).font(font).color(pal.text)).truncate());
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if !q.blocks_sleep() {
                                            widgets::pill(ui, Status::Ok, "Normal");
                                        }
                                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                            let detail = if q.reason.is_empty() { q.what().to_string() } else { format!("{} · {}", q.what(), q.reason) };
                                            ui.add(egui::Label::new(RichText::new(detail).size(12.5).color(pal.text_dim)).truncate());
                                        });
                                    });
                                });
                            });
                        }
                        if sorted.len() > 12 {
                            ui.label(widgets::dim(format!("+{} more", sorted.len() - 12)));
                        }
                    }
                    (None, Some(e)) => widgets::error_box(ui, e),
                    (None, None) => widgets::loading(ui, "Running powercfg…"),
                }
                if let Some(text) = self.requests.get() {
                    egui::CollapsingHeader::new(RichText::new("Full powercfg /requests output").size(12.5).color(pal.text_dim)).id_salt("pw-req").default_open(false).show(ui, |ui| {
                        egui::ScrollArea::vertical().id_salt("pw-req-scroll").max_height(220.0).show(ui, |ui| {
                            ui.label(RichText::new(text).font(FontId::monospace(12.0)).color(pal.text));
                        });
                    });
                }
            }
            if let Some(e) = last_wake {
                ui.add_space(4.0);
                let mut job = LayoutJob::default();
                job.append("Last wake-up: ", 0.0, TextFormat::simple(theme::regular(12.5), pal.text_dim));
                let when = rules::when_text(e.local().naive_local(), Local::now().date_naive());
                job.append(&if e.detail.is_empty() { when } else { format!("{when} · {}", e.detail) }, 0.0, TextFormat::simple(theme::regular(12.5), pal.text));
                job.wrap = TextWrapping::wrap_at_width(ui.available_width());
                ui.label(job);
            }
        })
    }

    fn startup_card(&self, ui: &mut Ui, uptime: u64, min_h: f32) -> f32 {
        let pal = p();
        let s = self.settings.get().cloned().unwrap_or_default();
        let sleep = self.plan_cfg.get().and_then(|c| c.sleep);
        card(ui, min_h, |ui| {
            widgets::card_header(ui, "power", "Start-up and shut-down", None);
            let roomy = ui.available_width() >= 380.0;
            let on_off = |ui: &mut Ui, v: Option<bool>| match v {
                Some(true) => {
                    widgets::pill(ui, Status::Ok, "On");
                }
                Some(false) => {
                    widgets::pill(ui, Status::Idle, "Off");
                }
                None => {
                    ui.label(widgets::dim("—"));
                }
            };
            // GetTickCount64, as the original's kernel uptime: fast startup keeps it counting across shut-downs
            let days = uptime / 86_400;
            let (fast_sub, fast_color) = match s.fast_startup {
                Some(true) if days >= 2 => (format!("Not fully restarted for {days} days"), if days >= 14 { pal.warn } else { pal.text_dim }),
                Some(true) => ("Starts faster; \u{201c}Shut down\u{201d} does not fully restart Windows".to_string(), pal.text_dim),
                Some(false) => ("\u{201c}Shut down\u{201d} fully turns Windows off.".to_string(), pal.text_dim),
                None => (String::new(), pal.text_dim),
            };
            startup_row(ui, "flash", "Fast Startup", &fast_sub, fast_color, roomy, |ui| on_off(ui, s.fast_startup));
            let hib_sub = match s.hibernate {
                Some(true) => "Saves everything to the disk and turns off; fast startup needs it.",
                Some(false) => "Off — fast startup needs it.",
                None => "",
            };
            startup_row(ui, "document", "Hibernate", hib_sub, pal.text_dim, roomy, |ui| on_off(ui, s.hibernate));
            if let Some(st) = sleep {
                let (kind, sub, status) = if st.modern_standby {
                    ("Modern Standby", "The PC stays connected while asleep and wakes instantly; it uses a little battery.", Status::Ok)
                } else if st.s3 {
                    ("Classic sleep (S3)", "The PC is fully paused while asleep.", Status::Ok)
                } else {
                    ("No sleep", "Windows offers no sleep state — often a missing chipset or graphics driver.", Status::Warn)
                };
                startup_row(ui, "weather_moon", "Sleep type", sub, pal.text_dim, roomy, |ui| {
                    widgets::pill(ui, status, kind);
                });
            }
            if s.fast_startup == Some(true) {
                ui.add_space(2.0);
                ui.add(egui::Label::new(widgets::faint("With fast startup on, \"Shut down\" is not a full restart — use Restart when troubleshooting drivers.")).wrap());
            }
        })
    }
}

/// The processes using the processor most, now — what drains a battery fastest.
fn apps_card(ui: &mut Ui, top: &[ProcLive], min_h: f32) -> f32 {
    let pal = p();
    card(ui, min_h, |ui| {
        header(ui, "apps_list", "Apps using the battery", None, |ui| {
            ui.label(widgets::small("by processor use, now"));
        });
        if top.is_empty() {
            widgets::loading(ui, "Reading the processes…");
            return;
        }
        let most = top.iter().map(|p| p.cpu).fold(0.0, f32::max).max(0.1);
        for pr in top.iter().take(8) {
            ui.horizontal(|ui| {
                ui.set_min_height(22.0);
                let name_w = (ui.available_width() - 160.0).max(60.0);
                ui.allocate_ui_with_layout(vec2(name_w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_width(name_w);
                    let name = if pr.count > 1 { format!("{} ×{}", pr.name, pr.count) } else { pr.name.clone() };
                    ui.add(egui::Label::new(RichText::new(name).size(13.0).color(pal.text)).truncate());
                });
                widgets::bar(ui, 90.0, 5.0, pr.cpu / most, pal.accent);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{:.1} %", pr.cpu)).font(theme::bold(12.5)).color(pal.text));
                });
            });
        }
    })
}
