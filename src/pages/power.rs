// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (power page) © Paul Chirilă — unofficial Rust port.
//
//! Power: battery state and wear, power plans, sleep / wake history, fast startup, what keeps the PC awake and the
//! Windows battery report. Everything here is read locally; the only change it can make is switching the power plan,
//! and only after the user confirms.

use std::path::PathBuf;

use egui::{Align, Layout, RichText, Ui, vec2};

use super::{Cx, Page as PageTrait};
use crate::collect::power::{self, EventKind, PowerEvent, PowerPlan, PowerSettings};
use crate::inventory::BatteryInfo;
use crate::logic::battery;
use crate::sampler::{BatteryLive, HISTORY_LEN};
use crate::theme::{self, p};
use crate::util::{Job, Loadable, fmt_duration};
use crate::widgets::{self, ChartOpts, Confirm, Series, Status};

pub struct Page {
    /// charge in percent, one point per sampler tick while the page is open
    hist: Vec<f32>,
    last_tick: u64,
    /// battery state of the previous reading and how many readings in a row had it
    prev_key: Option<(bool, bool, bool, bool)>,
    streak: u32,

    plans: Loadable<Vec<PowerPlan>>,
    events: Loadable<Vec<PowerEvent>>,
    settings: Loadable<PowerSettings>,
    requests: Loadable<String>,
    elevated: Option<bool>,

    confirm: Option<Confirm>,
    pending_plan: Option<PowerPlan>,
    set_job: Option<Job<Result<(), String>>>,
    report_job: Option<Job<Result<PathBuf, String>>>,
    message: Option<(Status, String)>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            hist: Vec::new(),
            last_tick: u64::MAX,
            prev_key: None,
            streak: 0,
            plans: Loadable::default(),
            events: Loadable::default(),
            settings: Loadable::default(),
            requests: Loadable::default(),
            elevated: None,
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

fn on_off(v: Option<bool>) -> (&'static str, Status) {
    match v {
        Some(true) => ("On", Status::Ok),
        Some(false) => ("Off", Status::Idle),
        None => ("—", Status::Idle),
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.plans.ensure(&ctx, power::plans);
        self.events.ensure(&ctx, || power::events(40));
        self.settings.ensure(&ctx, || Ok(power::settings()));
        let elevated = *self.elevated.get_or_insert_with(crate::util::is_elevated);
        if elevated {
            self.requests.ensure(&ctx, power::requests);
        }
        self.poll_jobs(&ctx, cx);

        // battery reading (once per sampler tick)
        let (b, tick) = {
            let live = cx.live.read();
            (live.battery.clone(), live.tick)
        };
        let inv_b = cx.inv.map(|i| i.battery.clone()).unwrap_or_default();
        if tick != self.last_tick {
            // readings must be consecutive: after a gap (page was hidden) start counting again
            if tick.wrapping_sub(self.last_tick) > 3 {
                self.prev_key = None;
                self.streak = 0;
            }
            self.last_tick = tick;
            if b.present {
                if let Some(pc) = b.percent {
                    self.hist.push(pc as f32);
                    if self.hist.len() > HISTORY_LEN {
                        self.hist.remove(0);
                    }
                }
                let pc = b.percent.unwrap_or(0) as i32;
                let key = (b.on_ac.unwrap_or(false), b.charging, pc <= battery::STUCK_BELOW_PERCENT, pc >= 100);
                self.streak = if self.prev_key == Some(key) { self.streak + 1 } else { 1 };
                self.prev_key = Some(key);
            }
        }

        if let Some((st, msg)) = &self.message {
            widgets::note(ui, *st, msg);
            ui.add_space(8.0);
        }

        if b.present || inv_b.present {
            self.battery_card(ui, &b, &inv_b);
        } else {
            widgets::card(ui, |ui| {
                widgets::card_header(ui, "🔌", "Battery", Some((Status::Idle, "None")));
                ui.label(widgets::dim("No battery — this PC runs on mains power."));
            });
        }
        ui.add_space(8.0);

        if ui.available_width() > 980.0 {
            ui.columns(2, |cols| {
                self.plans_card(&mut cols[0]);
                self.settings_card(&mut cols[1], elevated);
            });
        } else {
            self.plans_card(ui);
            ui.add_space(8.0);
            self.settings_card(ui, elevated);
        }
        ui.add_space(8.0);
        self.events_card(ui);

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

    fn battery_card(&mut self, ui: &mut Ui, b: &BatteryLive, inv_b: &BatteryInfo) {
        let ctx = ui.ctx().clone();
        let pc = b.percent.unwrap_or(0) as i32;
        let design_v = inv_b.design_voltage_mv.map(|v| v as f64 / 1000.0).unwrap_or(0.0);
        let a = battery::assess(pc, b.on_ac.unwrap_or(false), b.charging, b.percent == Some(100), b.voltage_v.unwrap_or(0.0), design_v, self.streak >= 2);
        let st = match a.severity {
            2 => Status::Crit,
            1 => Status::Warn,
            _ => Status::Ok,
        };
        let health = inv_b.health_pct();
        widgets::card(ui, |ui| {
            let title = if inv_b.name.trim().is_empty() { "Battery".to_string() } else { format!("Battery · {}", inv_b.name.trim()) };
            widgets::card_header(ui, "🔋", &title, Some((st, a.verdict.text())));
            ui.horizontal_top(|ui| {
                widgets::ring_gauge(ui, 170.0, b.percent.map(|v| v as f32 / 100.0), &dash(b.percent), "%", "charge", 2.0);
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    let wear = health.map(|h| {
                        let (w, _) = battery::wear_status(h);
                        if a.health_trusted { format!("{h:.0} % — {w}") } else { format!("{h:.0} % (not reliable now)") }
                    });
                    let cap = match (inv_b.full_mwh, inv_b.design_mwh) {
                        (Some(f), Some(d)) => format!("{:.1} of {:.1} Wh", f as f64 / 1000.0, d as f64 / 1000.0),
                        _ => "—".into(),
                    };
                    let rate = b.rate_mw.filter(|r| *r != 0).map(|r| {
                        let w = r as f64 / 1000.0;
                        if w > 0.0 { format!("+{w:.1} W (charging)") } else { format!("{w:.1} W (draining)") }
                    });
                    let time_left = if b.on_ac == Some(true) {
                        if b.charging { "charging".to_string() } else { "plugged in".to_string() }
                    } else {
                        b.remaining_secs.filter(|s| *s > 0).map(|s| fmt_duration(s as u64)).unwrap_or_else(|| "—".into())
                    };
                    let volt = match (b.voltage_v, design_v > 0.0) {
                        (Some(v), true) => format!("{v:.2} V (nominal {design_v:.1} V)"),
                        (Some(v), false) => format!("{v:.2} V"),
                        _ => "—".into(),
                    };
                    egui::Grid::new("pw-batt").num_columns(4).spacing([18.0, 6.0]).show(ui, |ui| {
                        let row = |ui: &mut Ui, k: &str, v: String| {
                            ui.label(widgets::dim(k));
                            ui.label(RichText::new(v).color(p().text));
                        };
                        row(ui, "Health", wear.unwrap_or_else(|| "—".into()));
                        row(ui, "Power source", match b.on_ac {
                            Some(true) => "Mains".into(),
                            Some(false) => "Battery".into(),
                            None => "—".into(),
                        });
                        ui.end_row();
                        row(ui, "Capacity", cap);
                        row(ui, "Rate", rate.unwrap_or_else(|| "—".into()));
                        ui.end_row();
                        row(ui, "Cycles", dash(inv_b.cycles));
                        row(ui, "Time left", time_left);
                        ui.end_row();
                        row(ui, "Chemistry", if inv_b.chemistry.trim().is_empty() { "—".into() } else { inv_b.chemistry.clone() });
                        row(ui, "Voltage", volt);
                        ui.end_row();
                        row(ui, "Remaining", b.remaining_mwh.map(|m| format!("{:.1} Wh", m as f64 / 1000.0)).unwrap_or_else(|| "—".into()));
                        row(ui, "Maker", if inv_b.manufacturer.trim().is_empty() { "—".into() } else { inv_b.manufacturer.trim().to_string() });
                        ui.end_row();
                    });
                    ui.add_space(8.0);
                    if a.verdict == battery::Verdict::NotCharging {
                        widgets::note(ui, Status::Crit, "Plugged in but not charging at an almost empty level. Check the charger and cable; if it persists, the battery or charging circuit may be faulty. The health figure is not reliable in this state.");
                    } else if a.voltage_low {
                        widgets::note(ui, Status::Warn, "The battery voltage is far below nominal — the cells may be deeply discharged or worn.");
                    } else if let Some(h) = health.filter(|_| a.health_trusted) {
                        let (_, sev) = battery::wear_status(h);
                        if sev >= 1 {
                            widgets::note(ui, if sev >= 2 { Status::Crit } else { Status::Warn }, &format!("The battery holds {h:.0} % of its design capacity — expect shorter runtime."));
                        }
                    }
                    ui.horizontal(|ui| {
                        if self.report_job.is_some() {
                            widgets::loading(ui, "Writing the battery report…");
                        } else if widgets::button(ui, "📄 Battery report").on_hover_text("powercfg /batteryreport — saved in the Data folder and opened").clicked() {
                            self.message = None;
                            self.report_job = Some(Job::spawn(&ctx, |_| power::battery_report()));
                        }
                    });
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
                vec2(ui.available_width(), 110.0),
                &[Series { data: &self.hist, color: p().ok, fill: true }],
                &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: HISTORY_LEN, fmt: |v| format!("{v:.0} %"), ..Default::default() },
            );
        });
    }

    fn plans_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            let active = self.plans.get().and_then(|l| l.iter().find(|p| p.active)).map(|p| p.name.clone());
            widgets::card_header(ui, "⚡", "Power plans", active.as_deref().map(|a| (Status::Ok, a)));
            match self.plans.get() {
                None if self.plans.error().is_some() => widgets::error_box(ui, self.plans.error().unwrap_or_default()),
                None => widgets::loading(ui, "Reading power plans…"),
                Some(list) if list.is_empty() => {
                    ui.label(widgets::dim("No power plans were found (modern standby systems may hide them)."));
                }
                Some(list) => {
                    let busy = self.set_job.is_some();
                    let mut ask: Option<PowerPlan> = None;
                    for plan in list {
                        ui.horizontal(|ui| {
                            let (icon, color) = if plan.active { ("◉", p().ok) } else { ("○", p().text_faint) };
                            ui.label(RichText::new(icon).color(color).size(16.0));
                            ui.label(if plan.active { widgets::strong(&plan.name) } else { RichText::new(&plan.name).color(p().text) });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if plan.active {
                                    widgets::pill(ui, Status::Ok, "Active");
                                } else if ui.add_enabled(!busy, egui::Button::new("Activate…").corner_radius(6)).clicked() {
                                    ask = Some(plan.clone());
                                }
                            });
                        });
                        ui.add_space(2.0);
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
        });
    }

    fn settings_card(&mut self, ui: &mut Ui, elevated: bool) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🌙", "Sleep & startup", None);
            let s = self.settings.get().cloned().unwrap_or_default();
            let (fs, fs_st) = on_off(s.fast_startup);
            let (hb, hb_st) = on_off(s.hibernate);
            egui::Grid::new("pw-set").num_columns(2).spacing([18.0, 8.0]).show(ui, |ui| {
                ui.label(widgets::dim("Fast startup"));
                ui.horizontal(|ui| {
                    widgets::pill(ui, fs_st, fs);
                    ui.label(widgets::faint("shutdown saves the kernel to disk; drivers are not fully reloaded"));
                });
                ui.end_row();
                ui.label(widgets::dim("Hibernate"));
                ui.horizontal(|ui| {
                    widgets::pill(ui, hb_st, hb);
                    ui.label(widgets::faint("needed by fast startup"));
                });
                ui.end_row();
            });
            if s.fast_startup == Some(true) {
                ui.add_space(4.0);
                ui.label(widgets::faint("With fast startup on, \"Shut down\" is not a full restart — use Restart when troubleshooting drivers."));
            }
            ui.add_space(8.0);
            widgets::separator(ui);
            if elevated {
                egui::CollapsingHeader::new(RichText::new("What keeps the PC awake (powercfg /requests)").color(p().text)).id_salt("pw-req").default_open(false).show(ui, |ui| {
                    match self.requests.get() {
                        Some(text) => {
                            egui::ScrollArea::vertical().id_salt("pw-req-scroll").max_height(220.0).show(ui, |ui| {
                                ui.label(RichText::new(text).font(egui::FontId::monospace(12.0)).color(p().text));
                            });
                        }
                        None => match self.requests.error() {
                            Some(e) => widgets::error_box(ui, e),
                            None => widgets::loading(ui, "Running powercfg…"),
                        },
                    }
                    if widgets::button(ui, "⟳ Refresh").clicked() {
                        self.requests.reload(ui.ctx(), power::requests);
                    }
                });
            } else {
                ui.label(widgets::strong("What keeps the PC awake"));
                ui.label(widgets::dim("Windows only shows this to administrators. Use \"Run as administrator\" at the top to see the list."));
            }
        });
    }

    fn events_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("🕑").size(16.0).color(p().accent));
                ui.label(RichText::new("Recent sleeps, wakes, starts and stops").font(theme::bold(16.0)).color(p().text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.events.is_loading() {
                        ui.spinner();
                    } else if widgets::button(ui, "⟳ Refresh").clicked() {
                        self.events.reload(&ctx, || power::events(40));
                    }
                });
            });
            ui.add_space(4.0);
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
                    ui.add_space(4.0);
                    egui::Grid::new("pw-events").num_columns(3).striped(true).spacing([18.0, 5.0]).show(ui, |ui| {
                        for e in list.iter().take(25) {
                            let (icon, color) = match e.kind {
                                EventKind::Sleep => ("☾", p().info),
                                EventKind::Wake => ("☀", p().warn),
                                EventKind::Start => ("▶", p().ok),
                                EventKind::Shutdown => ("■", p().text_dim),
                                EventKind::Unexpected => ("✖", p().crit),
                            };
                            ui.label(widgets::dim(e.local().format("%a %d %b, %H:%M").to_string()));
                            ui.label(RichText::new(format!("{icon}  {}", e.kind.text())).color(color).strong());
                            ui.label(RichText::new(if e.detail.is_empty() { "—" } else { &e.detail }).color(p().text));
                            ui.end_row();
                        }
                    });
                }
            }
        });
    }
}
