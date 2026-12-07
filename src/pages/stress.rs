// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Temp & Stress: live processor / graphics sensors, every sensor in a table, and a processor / memory stress test with
//! a throttling verdict at the end. The test runs on its own threads (see `collect::stress`), so it keeps going — and
//! stops on time — while another page is open.

use super::{Cx, Page as PageTrait};
use crate::collect::stress::{Config, Mode, Snapshot, Stress};
use crate::logic::throttle::{self, Reason, Sample};
use crate::sampler::{Live, ProcLive, Sensor, SensorKind, sensor_key};
use crate::settings::{fmt_temp, temp_value};
use crate::theme::p;
use crate::util::fmt_mhz;
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::{Align, Layout, RichText, Ui, vec2};
use std::time::Duration;

const WINDOW: usize = 300;
const GAUGE: f32 = 150.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopAfter {
    M3,
    M10,
    M30,
    M60,
    Never,
}

impl StopAfter {
    fn duration(self) -> Option<Duration> {
        let m = match self {
            StopAfter::M3 => 3,
            StopAfter::M10 => 10,
            StopAfter::M30 => 30,
            StopAfter::M60 => 60,
            StopAfter::Never => return None,
        };
        Some(Duration::from_secs(m * 60))
    }
}

pub struct Page {
    mode: Mode,
    stop_after: StopAfter,
    engine: Option<Stress>,
    summary_dismissed: bool,
    selected_sensor: Option<String>,
}

impl Default for Page {
    fn default() -> Self {
        Page { mode: Mode::Cpu, stop_after: StopAfter::M10, engine: None, summary_dismissed: false, selected_sensor: None }
    }
}

// ───────────────────────────── helpers shared with the other hardware pages ─────────────────────────────

/// Two top-aligned columns; `left_frac` of the width goes to the left one.
pub(super) fn two_cols(ui: &mut Ui, left_frac: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let gap = 12.0;
    let w = ui.available_width();
    let lw = ((w - gap) * left_frac).floor();
    let rw = (w - gap - lw).max(10.0);
    let spacing = ui.spacing().item_spacing;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = spacing;
            ui.set_width(lw);
            left(ui);
        });
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = spacing;
            ui.set_width(rw);
            right(ui);
        });
    });
}

/// Small label at the left, big value at the right (above a chart).
pub(super) fn chart_title(ui: &mut Ui, label: &str, extra: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(p().text_dim));
        if !extra.is_empty() {
            ui.label(RichText::new(format!("· {extra}")).size(12.0).color(p().text_faint));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(widgets::big(value, 16.0));
        });
    });
}

/// "m:ss" or "h:mm:ss".
pub(super) fn clock_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Top processes as rows with a block bar. `value` gives (fraction, text) for a process.
pub(super) fn process_rows(ui: &mut Ui, id: &str, procs: &[ProcLive], value: impl Fn(&ProcLive) -> (f32, String)) {
    if procs.is_empty() {
        ui.label(widgets::dim("—"));
        return;
    }
    egui::Grid::new(id).num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
        for pr in procs {
            let (frac, text) = value(pr);
            let name = if pr.count > 1 { format!("{} ({})", pr.name, pr.count) } else { pr.name.clone() };
            fixed(ui, 160.0, |ui| {
                ui.add(egui::Label::new(RichText::new(name).color(p().text)).truncate());
            });
            widgets::block_bar(ui, frac, 10);
            ui.label(RichText::new(text).color(p().text_dim).size(12.5));
            ui.end_row();
        }
    });
}

/// A left-aligned cell of fixed width (for grids whose first column must not grow).
pub(super) fn fixed(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(width, 18.0), Layout::left_to_right(Align::Center), |ui| {
        ui.set_width(width);
        add(ui);
    });
}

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

fn sensor_value(kind: SensorKind, v: f32) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    match kind {
        SensorKind::Temperature => fmt_temp(Some(v)),
        SensorKind::Load => format!("{v:.0} %"),
        SensorKind::Clock => format!("{v:.0} MHz"),
        SensorKind::Power => format!("{v:.1} W"),
        SensorKind::Voltage => format!("{v:.3} V"),
        SensorKind::Fan => format!("{v:.0} RPM"),
        SensorKind::Data => format!("{v:.1} GB"),
        SensorKind::Other => format!("{v:.1}"),
    }
}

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
                ui.add_space(8.0);
            }
        }
        let wide = ui.available_width() > 1000.0;
        if wide {
            two_cols(
                ui,
                0.6,
                |ui| {
                    cpu_card(ui, cx, &live, snap.as_ref());
                    ui.add_space(8.0);
                    gpu_card(ui, &live);
                },
                |ui| {
                    self.sensors_card(ui, &live);
                    ui.add_space(8.0);
                    procs_card(ui, &live);
                },
            );
        } else {
            cpu_card(ui, cx, &live, snap.as_ref());
            ui.add_space(8.0);
            gpu_card(ui, &live);
            ui.add_space(8.0);
            self.sensors_card(ui, &live);
            ui.add_space(8.0);
            procs_card(ui, &live);
        }
    }
}

impl Page {
    fn toolbar(&mut self, ui: &mut Ui, cx: &mut Cx, live: &Live, snap: Option<&Snapshot>) {
        let running = snap.is_some_and(|s| s.running);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Test"));
                ui.add_enabled_ui(!running, |ui| {
                    widgets::segmented(ui, &mut self.mode, &[(Mode::Cpu, "CPU"), (Mode::Memory, "Memory"), (Mode::Both, "CPU + Memory")]);
                });
                ui.add_space(14.0);
                ui.label(widgets::dim("Stop after"));
                ui.add_enabled_ui(!running, |ui| {
                    widgets::segmented(
                        ui,
                        &mut self.stop_after,
                        &[(StopAfter::M3, "3 min"), (StopAfter::M10, "10 min"), (StopAfter::M30, "30 min"), (StopAfter::M60, "60 min"), (StopAfter::Never, "∞")],
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if running {
                        if widgets::danger_button(ui, "■  Stop").clicked() {
                            if let Some(e) = &self.engine {
                                e.stop();
                            }
                        }
                    } else if widgets::primary_button(ui, "▶  Start").clicked() {
                        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
                        let avail = live.mem_total.saturating_sub(live.mem_used) as usize;
                        let mem_bytes = (avail / 2).clamp(256 << 20, 8 << 30);
                        let cfg = Config { mode: self.mode, duration: self.stop_after.duration(), threads, mem_bytes };
                        // dropping the old engine joins its (already finished) threads
                        self.engine = Some(Stress::start(cfg, Some(cx.live.clone()), Some(ui.ctx().clone())));
                        self.summary_dismissed = false;
                        cx.toast(Status::Info, format!("{} stress test started", self.mode.label()));
                    }
                    if let Some(s) = snap.filter(|s| s.running) {
                        let total = self.engine.as_ref().and_then(|e| e.config.duration).map(|d| format!(" / {}", clock_text(d))).unwrap_or_default();
                        let err = if s.errors == 0 { Status::Ok } else { Status::Crit };
                        widgets::status_text(ui, err, &format!("{} error(s)", s.errors));
                        ui.label(widgets::strong(format!("{}{total}", clock_text(s.elapsed))));
                        ui.spinner();
                    }
                });
            });
            let what = match self.mode {
                Mode::Cpu => "Loads every logical processor with floating-point and integer math and checks each result against a reference.",
                Mode::Memory => "Fills half of the free memory with patterns and reads them back, on several threads.",
                Mode::Both => "Processor math on most threads and memory patterns on the rest, at the same time.",
            };
            ui.label(widgets::faint(format!("{what} Errors mean the PC is unstable (overclock, voltage, heat or a faulty part).")));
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
        });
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
        let (st, head) = if s.errors > 0 {
            (Status::Crit, "Errors found — the PC is not stable")
        } else if v.throttled {
            (Status::Warn, "Passed, but the processor slowed down")
        } else if s.stopped_by_user && s.elapsed < Duration::from_secs(60) {
            (Status::Info, "Stopped early — no errors so far")
        } else {
            (Status::Ok, "Passed — no errors")
        };
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("✔").size(16.0).color(p().accent));
                ui.label(RichText::new("Test result").font(crate::theme::bold(16.0)).color(p().text));
                widgets::status_text(ui, st, head);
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
                ui.label(widgets::faint("No processor temperature sensor was readable — start LibreHardwareMonitor to add temperatures to the verdict."));
            }
            for n in &s.notes {
                widgets::note(ui, Status::Warn, n);
            }
        });
    }

    fn sensors_card(&mut self, ui: &mut Ui, live: &Live) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "≋", "All sensors", Some((Status::Idle, &format!("{}", live.sensors.len()))));
            if let Some(key) = self.selected_sensor.clone() {
                let sensor = live.sensors.iter().find(|s| sensor_key(s) == key);
                match (sensor, live.history.sensors.get(&key)) {
                    (Some(s), Some(ring)) => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{} · {}", s.hardware, s.name)).color(p().text).size(12.5));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("✕").on_hover_text("Close the chart").clicked() {
                                    self.selected_sensor = None;
                                }
                                ui.label(widgets::big(sensor_value(s.kind, s.value), 15.0));
                            });
                        });
                        let mut data = ring.last_n(WINDOW);
                        if s.kind == SensorKind::Temperature {
                            data.iter_mut().for_each(|v| *v = temp_value(*v));
                        }
                        widgets::chart(ui, vec2(ui.available_width(), 90.0), &[Series { data: &data, color: p().chart_line, fill: true }], &ChartOpts { capacity: WINDOW, ..Default::default() });
                        ui.add_space(4.0);
                    }
                    _ => self.selected_sensor = None,
                }
            } else if !live.sensors.is_empty() {
                ui.label(widgets::faint("Click a sensor to chart it."));
            }
            if live.sensors.is_empty() {
                ui.label(widgets::dim("—"));
                ui.label(widgets::faint("No sensors yet. For temperatures, fans and voltages start LibreHardwareMonitor (it publishes its sensors to Windows)."));
                return;
            }
            let mut groups: Vec<&str> = Vec::new();
            for s in &live.sensors {
                if !groups.contains(&s.group.as_str()) {
                    groups.push(&s.group);
                }
            }
            egui::ScrollArea::vertical().id_salt("stress-sensors").max_height(420.0).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new("stress-sensor-grid").num_columns(4).striped(false).spacing([10.0, 4.0]).min_col_width(40.0).show(ui, |ui| {
                    widgets::th(ui, "Sensor");
                    widgets::th(ui, "Now");
                    widgets::th(ui, "Min");
                    widgets::th(ui, "Max");
                    ui.end_row();
                    for g in groups {
                        ui.label(RichText::new(g).font(crate::theme::bold(13.0)).color(p().accent));
                        ui.end_row();
                        let list: Vec<&Sensor> = live.sensors.iter().filter(|s| s.group == g).collect();
                        let mut last_hw = "";
                        for s in list {
                            if !s.hardware.is_empty() && s.hardware != s.group && s.hardware != last_hw {
                                last_hw = &s.hardware;
                                fixed(ui, 210.0, |ui| {
                                    ui.add(egui::Label::new(RichText::new(&s.hardware).size(11.5).color(p().text_faint)).truncate());
                                });
                                ui.end_row();
                            }
                            let key = sensor_key(s);
                            let sel = self.selected_sensor.as_deref() == Some(key.as_str());
                            let mut clicked = false;
                            fixed(ui, 210.0, |ui| {
                                let r = ui.add(egui::Button::selectable(sel, RichText::new(format!("  {}", s.name)).size(12.5)));
                                clicked = r.on_hover_text(format!("{} · {} — source: {}", s.hardware, s.name, s.source)).clicked();
                            });
                            if clicked {
                                self.selected_sensor = if sel { None } else { Some(key) };
                            }
                            ui.label(RichText::new(sensor_value(s.kind, s.value)).color(p().text).size(12.5));
                            ui.label(RichText::new(sensor_value(s.kind, s.min)).color(p().text_dim).size(12.5));
                            ui.label(RichText::new(sensor_value(s.kind, s.max)).color(p().text_dim).size(12.5));
                            ui.end_row();
                        }
                    }
                });
            });
        });
    }
}

fn cpu_card(ui: &mut Ui, cx: &mut Cx, live: &Live, snap: Option<&Snapshot>) {
    let name = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_else(|| "Processor".into());
    let crit = cx.settings.cpu_temp_crit;
    let warn = cx.settings.cpu_temp_warn;
    let running = snap.is_some_and(|s| s.running);
    let (st, st_text) = match live.cpu_temp {
        Some(t) if t >= crit => (Status::Crit, "Hot"),
        Some(t) if t >= warn => (Status::Warn, "Warm"),
        _ if running => (Status::Info, "Under test"),
        _ => (Status::Ok, "OK"),
    };
    let samples = match snap {
        Some(s) if s.running => s.samples.clone(),
        _ => history_samples(live, 120),
    };
    let on_battery = live.battery.present && live.battery.on_ac == Some(false);
    let verdict = throttle::assess(&samples, live.cpu_base_mhz.map(|v| v as f32), on_battery, crit);
    let h = &live.history;
    widgets::card(ui, |ui| {
        widgets::card_header(ui, "▣", &name, Some((st, st_text)));
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(GAUGE + 20.0, GAUGE + 40.0), Layout::top_down(Align::Center), |ui| {
                ui.add_space(10.0);
                match live.cpu_temp {
                    Some(t) => {
                        let frac = (t / crit.max(1.0)).clamp(0.0, 1.0);
                        let v = temp_value(t);
                        widgets::ring_gauge(ui, GAUGE, Some(frac), &format!("{v:.0}"), crate::settings::temp_unit(), "temperature", warn / crit.max(1.0));
                    }
                    None => {
                        widgets::ring_gauge(ui, GAUGE, Some(live.cpu_load / 100.0), &format!("{:.0}", live.cpu_load), "%", "load", 0.85);
                        ui.label(widgets::faint("no temperature sensor"));
                    }
                }
            });
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                let w = ui.available_width();
                if live.cpu_temp.is_some() {
                    let max = h.cpu_temp.max_last(WINDOW);
                    chart_title(ui, "Temperature", &format!("max {}", fmt_temp(max)), &fmt_temp(live.cpu_temp));
                    let data: Vec<f32> = h.cpu_temp.last_n(WINDOW).into_iter().map(temp_value).collect();
                    widgets::chart(
                        ui,
                        vec2(w, 70.0),
                        &[Series { data: &data, color: p().crit, fill: true }],
                        &ChartOpts { capacity: WINDOW, limit: Some((temp_value(crit), format!("limit {}", fmt_temp(Some(crit))))), fmt: |v| format!("{v:.0}°"), ..Default::default() },
                    );
                }
                let hi = h.cpu_load.max_last(WINDOW).unwrap_or(0.0);
                chart_title(ui, "Load", &format!("highest {hi:.0}%"), &format!("{:.0}%", live.cpu_load));
                let load = h.cpu_load.last_n(WINDOW);
                widgets::chart(
                    ui,
                    vec2(w, if live.cpu_temp.is_some() { 55.0 } else { 70.0 }),
                    &[Series { data: &load, color: p().chart_line, fill: true }],
                    &ChartOpts { capacity: WINDOW, min: Some(0.0), max: Some(100.0), fmt: |v| format!("{v:.0}%"), ..Default::default() },
                );
                let mhz = h.cpu_mhz.last_n(WINDOW);
                let clock_now = live.cpu_mhz.map(fmt_mhz).unwrap_or_else(|| "—".into());
                let base = live.cpu_base_mhz.map(|b| format!("base {}", fmt_mhz(b))).unwrap_or_default();
                chart_title(ui, "Clock", &base, &clock_now);
                widgets::chart(
                    ui,
                    vec2(w, if live.cpu_temp.is_some() { 55.0 } else { 70.0 }),
                    &[Series { data: &mhz, color: p().ok, fill: false }],
                    &ChartOpts {
                        capacity: WINDOW,
                        min: Some(0.0),
                        limit: live.cpu_base_mhz.map(|b| (b as f32, "base".to_string())),
                        fmt: |v| format!("{:.1} GHz", v / 1000.0),
                        ..Default::default()
                    },
                );
            });
        });
        let hottest = live.cpu_core_temps.iter().copied().filter(|t| t.is_finite()).reduce(f32::max);
        let throttle_text = if verdict.reason == Reason::NotEnoughData { "—".to_string() } else { verdict.label.clone() };
        widgets::footer_cells(
            ui,
            &[
                ("Power", live.cpu_power_w.map(|w| format!("{w:.1} W")).unwrap_or_else(|| "—".into())),
                ("VCore", live.cpu_vcore.map(|v| format!("{v:.3} V")).unwrap_or_else(|| "—".into())),
                ("Hottest core", fmt_temp(hottest)),
                ("Throttling", throttle_text),
            ],
        );
        if verdict.throttled {
            widgets::note(ui, Status::Warn, &verdict.detail);
        } else if verdict.reason == Reason::NotEnoughData {
            ui.label(widgets::faint("Throttling is judged under full load — run the CPU test to see it."));
        }
    });
}

fn gpu_card(ui: &mut Ui, live: &Live) {
    let g = live.primary_gpu();
    let name = g.map(|g| g.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Graphics".into());
    let h = &live.history;
    widgets::card(ui, |ui| {
        let st = match g.and_then(|g| g.temp) {
            Some(t) if t >= 90.0 => (Status::Crit, "Hot"),
            Some(t) if t >= 80.0 => (Status::Warn, "Warm"),
            Some(_) => (Status::Ok, "OK"),
            None => (Status::Idle, "monitor only"),
        };
        widgets::card_header(ui, "▢", &name, Some(st));
        let Some(g) = g else {
            ui.label(widgets::dim("—"));
            ui.label(widgets::faint("No graphics data from the sampler."));
            return;
        };
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(130.0, 130.0), Layout::top_down(Align::Center), |ui| {
                ui.add_space(4.0);
                match (g.temp, g.load) {
                    (Some(t), _) => {
                        widgets::ring_gauge(ui, 120.0, Some((t / 100.0).clamp(0.0, 1.0)), &format!("{:.0}", temp_value(t)), crate::settings::temp_unit(), "temperature", 0.85);
                    }
                    (None, l) => {
                        widgets::ring_gauge(ui, 120.0, l.map(|v| v / 100.0), &l.map(|v| format!("{v:.0}")).unwrap_or_else(|| "—".into()), "%", "load", 0.9);
                    }
                }
            });
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                let w = ui.available_width();
                chart_title(ui, "Load", "", &g.load.map(|v| format!("{v:.0}%")).unwrap_or_else(|| "—".into()));
                let load = h.gpu_load.last_n(WINDOW);
                widgets::chart(ui, vec2(w, 45.0), &[Series { data: &load, color: p().chart_line, fill: true }], &ChartOpts { capacity: WINDOW, min: Some(0.0), max: Some(100.0), y_labels: false, ..Default::default() });
                chart_title(ui, "Temperature", "", &fmt_temp(g.temp));
                let temp: Vec<f32> = h.gpu_temp.last_n(WINDOW).into_iter().map(temp_value).collect();
                widgets::chart(ui, vec2(w, 45.0), &[Series { data: &temp, color: p().crit, fill: true }], &ChartOpts { capacity: WINDOW, y_labels: false, ..Default::default() });
            });
        });
        let vram = match (g.vram_used, g.vram_total) {
            (Some(u), Some(t)) => format!("{} / {}", crate::util::fmt_bytes(u), crate::util::fmt_bytes(t)),
            (None, Some(t)) => crate::util::fmt_bytes(t),
            _ => "—".into(),
        };
        widgets::footer_cells(
            ui,
            &[
                ("Clock", g.clock_mhz.map(|m| fmt_mhz(m as f64)).unwrap_or_else(|| "—".into())),
                ("Memory", vram),
                ("Power", g.power_w.map(|w| format!("{w:.0} W")).unwrap_or_else(|| "—".into())),
                ("Fan", g.fan_pct.map(|f| format!("{f:.0} %")).unwrap_or_else(|| "—".into())),
            ],
        );
        ui.label(widgets::faint("The graphics card is only monitored here — a GPU stress test is not part of Rigsight."));
    });
}

fn procs_card(ui: &mut Ui, live: &Live) {
    widgets::card(ui, |ui| {
        widgets::card_header(ui, "≡", "Top processes", Some((Status::Idle, "by processor")));
        let procs: Vec<ProcLive> = live.top_cpu.iter().take(8).cloned().collect();
        process_rows(ui, "stress-procs", &procs, |pr| (pr.cpu / 100.0, format!("{:.1} %", pr.cpu)));
    });
}
