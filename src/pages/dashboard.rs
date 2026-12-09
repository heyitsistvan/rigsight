// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Dashboard: one card per component — current value, short history and status.

use super::{Cx, Page as PageTrait, PageId};
use crate::logic::smart::Level;
use crate::sampler::Live;
use crate::settings::{fmt_temp, temp_unit, temp_value};
use crate::theme::p;
use crate::util::{fmt_bytes, fmt_duration, fmt_mhz, fmt_rate, or_dash};
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::{Align, Layout, RichText, Ui, vec2};

#[derive(Default)]
pub struct Page {}

const CARD_H: f32 = 318.0;
const GAUGE: f32 = 150.0;
const WINDOW: usize = 300; // 5 minutes of history on the dashboard charts

#[derive(Clone, Copy)]
enum Card {
    Cpu,
    Gpu,
    Ram,
    Storage,
    Net,
    Battery,
    Windows,
}

fn draw(card: Card, ui: &mut Ui, cx: &mut Cx, live: &Live) {
    match card {
        Card::Cpu => cpu_card(ui, cx, live),
        Card::Gpu => gpu_card(ui, cx, live),
        Card::Ram => ram_card(ui, cx, live),
        Card::Storage => storage_card(ui, cx, live),
        Card::Net => network_card(ui, cx, live),
        Card::Battery => battery_card(ui, cx, live),
        Card::Windows => windows_card(ui, cx, live),
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let shared = cx.live.clone();
        let live = shared.read();
        let wide = ui.available_width() > 980.0;
        let mut cards = vec![Card::Cpu, Card::Gpu, Card::Ram, Card::Storage, Card::Net];
        if live.battery.present {
            cards.push(Card::Battery);
        }
        cards.push(Card::Windows);

        if wide {
            for pair in cards.chunks(2) {
                ui.columns(2, |cols| {
                    draw(pair[0], &mut cols[0], cx, &live);
                    if let Some(&b) = pair.get(1) {
                        draw(b, &mut cols[1], cx, &live);
                    }
                });
                ui.add_space(8.0);
            }
        } else {
            for c in cards {
                draw(c, ui, cx, &live);
                ui.add_space(8.0);
            }
        }
    }
}

/// Gauge on the left, chart area on the right, footer cells at the bottom.
fn card_body(ui: &mut Ui, gauge: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(GAUGE + 30.0, GAUGE + 30.0), Layout::top_down(Align::Center), |ui| {
            ui.add_space(8.0);
            gauge(ui);
        });
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            right(ui);
        });
    });
}

fn chart_title(ui: &mut Ui, label: &str, extra: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(p().text_dim));
        if !extra.is_empty() {
            ui.label(RichText::new(format!("· {extra}")).size(12.0).color(p().text_faint));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(widgets::big(value, 18.0));
        });
    });
}

fn chart_h(ui: &Ui) -> f32 {
    let _ = ui;
    GAUGE + 10.0
}

fn cpu_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let name = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_else(|| "Processor".into());
    let (st, st_text) = match live.cpu_temp {
        Some(t) if t >= cx.settings.cpu_temp_crit => (Status::Crit, "Hot"),
        Some(t) if t >= cx.settings.cpu_temp_warn => (Status::Warn, "Warm"),
        _ if live.cpu_util > 90.0 => (Status::Info, "Busy"),
        _ => (Status::Ok, "OK"),
    };
    widgets::card_h(ui, CARD_H, |ui| {
        if widgets::card_header_nav(ui, "developer_board", &name, Some((st, st_text))) {
            *cx.nav = Some(PageId::TempStress);
        }
        card_body(
            ui,
            |ui| {
                widgets::ring_gauge(ui, GAUGE, Some(live.cpu_util / 100.0), &format!("{:.0}", live.cpu_util), "%", "load", 0.85);
            },
            |ui| {
                let h = &live.history;
                if live.cpu_temp.is_some() {
                    let max = h.cpu_temp.max_last(WINDOW).unwrap_or(0.0);
                    chart_title(ui, "Temperature", &format!("max {}", fmt_temp(Some(max))), &fmt_temp(live.cpu_temp));
                    let data: Vec<f32> = h.cpu_temp.last_n(WINDOW).into_iter().map(temp_value).collect();
                    widgets::chart(
                        ui,
                        vec2(ui.available_width(), chart_h(ui)),
                        &[Series { data: &data, color: p().chart_line, fill: true }],
                        &ChartOpts { capacity: WINDOW, fmt: |v| format!("{v:.0}°"), ..Default::default() },
                    );
                    if !live.cpu_temp_source.is_empty() {
                        ui.label(widgets::faint(format!("source: {}", live.cpu_temp_source)));
                    }
                } else {
                    let max = h.cpu_util.max_last(WINDOW).unwrap_or(0.0);
                    chart_title(ui, "Load", &format!("highest {max:.0}%"), &format!("{:.0}%", live.cpu_util));
                    widgets::chart(
                        ui,
                        vec2(ui.available_width(), chart_h(ui)),
                        &[Series { data: &h.cpu_util.last_n(WINDOW), color: p().chart_line, fill: true }],
                        &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
                    );
                    // before the first sample the driver state is only the default: no button yet
                    match crate::sensor_setup::short_hint(&live.cpu_sensor.driver).filter(|_| live.tick > 0) {
                        Some(hint) => {
                            // the button at the right; the hint shortened to the room left of it
                            ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                crate::sensor_setup::button(ui, &live.cpu_sensor.driver);
                                ui.add(egui::Label::new(widgets::faint(hint)).truncate());
                            });
                        }
                        None if live.tick > 0 => {
                            ui.add(egui::Label::new(widgets::faint(live.cpu_temp_hint())).wrap());
                        }
                        None => {}
                    }
                }
            },
        );
        let top = live.top_cpu.first().map(|t| format!("{} · {:.0}%", t.name, t.cpu)).unwrap_or_else(|| "—".into());
        let third = if let Some(t) = live.cpu_core_temps.iter().copied().reduce(f32::max) {
            ("Hottest core", fmt_temp(Some(t)))
        } else {
            ("Cores / threads", cx.inv.map(|i| format!("{} / {}", i.cpu.cores, i.cpu.threads)).unwrap_or_else(|| "—".into()))
        };
        widgets::footer_cells(
            ui,
            &[
                ("Clock", live.cpu_mhz.map(fmt_mhz).unwrap_or_else(|| "—".into())),
                ("Package power", live.cpu_power_w.map(|w| format!("{w:.0} W")).unwrap_or_else(|| "—".into())),
                (third.0, third.1),
                ("Top process", top),
            ],
        );
    });
}

fn gpu_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let g = live.primary_gpu().cloned().unwrap_or_default();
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
    widgets::card_h(ui, CARD_H, |ui| {
        if widgets::card_header_nav(ui, "gpu", &name, Some((st, st_text))) {
            *cx.nav = Some(PageId::TempStress);
        }
        card_body(
            ui,
            |ui| {
                widgets::ring_gauge(ui, GAUGE, g.load.map(|l| l / 100.0), &g.load.map(|l| format!("{l:.0}")).unwrap_or_else(|| "—".into()), "%", "load", 0.85);
            },
            |ui| {
                let h = &live.history;
                if g.temp.is_some() {
                    let max = h.gpu_temp.max_last(WINDOW).unwrap_or(0.0);
                    chart_title(ui, "Temperature", &format!("max {}", fmt_temp(Some(max))), &fmt_temp(g.temp));
                    let data: Vec<f32> = h.gpu_temp.last_n(WINDOW).into_iter().map(temp_value).collect();
                    widgets::chart(ui, vec2(ui.available_width(), chart_h(ui)), &[Series { data: &data, color: p().chart_line, fill: true }], &ChartOpts { capacity: WINDOW, fmt: |v| format!("{v:.0}°"), ..Default::default() });
                } else {
                    let max = h.gpu_load.max_last(WINDOW).unwrap_or(0.0);
                    chart_title(ui, "Load", &format!("highest {max:.0}%"), &g.load.map(|l| format!("{l:.0}%")).unwrap_or_else(|| "—".into()));
                    widgets::chart(
                        ui,
                        vec2(ui.available_width(), chart_h(ui)),
                        &[Series { data: &h.gpu_load.last_n(WINDOW), color: p().chart_line, fill: true }],
                        &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
                    );
                }
            },
        );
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
        widgets::footer_cells(
            ui,
            &[
                ("VRAM in use", g.vram_used.map(fmt_bytes).unwrap_or_else(|| "—".into())),
                ("Clock", g.clock_mhz.map(|m| fmt_mhz(m as f64)).unwrap_or_else(|| "—".into())),
                ("Driver", inv_gpu.map(|x| or_dash(&x.driver_version)).unwrap_or_else(|| "—".into())),
                ("Display", or_dash(&display)),
            ],
        );
    });
}

fn ram_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let title = cx.inv.map(|i| i.memory.summary()).unwrap_or_else(|| "Memory".into());
    let pct = live.mem_pct();
    let (st, st_text) = if pct >= 92.0 { (Status::Crit, "Full") } else if pct >= 85.0 { (Status::Warn, "High") } else { (Status::Ok, "OK") };
    widgets::card_h(ui, CARD_H, |ui| {
        if widgets::card_header_nav(ui, "memory", &title, Some((st, st_text))) {
            *cx.nav = Some(PageId::Ram);
        }
        card_body(
            ui,
            |ui| {
                widgets::ring_gauge(ui, GAUGE, Some(pct / 100.0), &format!("{pct:.0}"), "%", "in use", 0.85);
            },
            |ui| {
                let max = live.history.mem_pct.max_last(WINDOW).unwrap_or(pct);
                let gb = |b: u64| b as f64 / 1_073_741_824.0;
                chart_title(ui, "Usage", &format!("highest {max:.0}%"), &format!("{:.1} / {:.0} GB", gb(live.mem_used), gb(live.mem_total).round()));
                widgets::chart(
                    ui,
                    vec2(ui.available_width(), chart_h(ui)),
                    &[Series { data: &live.history.mem_pct.last_n(WINDOW), color: p().chart_line, fill: true }],
                    &ChartOpts { min: Some(0.0), max: Some(100.0), capacity: WINDOW, fmt: |v| format!("{v:.0}%"), ..Default::default() },
                );
            },
        );
        let speed = cx
            .inv
            .and_then(|i| i.memory.modules.first().and_then(|m| m.configured_mhz.or(m.speed_mhz)))
            .map(|s| format!("{s} MHz"))
            .unwrap_or_else(|| "—".into());
        let tp = |i: usize| live.top_mem.get(i).map(|t| format!("{} · {}", t.name, fmt_bytes(t.mem))).unwrap_or_else(|| "—".into());
        widgets::footer_cells(ui, &[("Speed", speed), ("Top process 1", tp(0)), ("Top process 2", tp(1)), ("Top process 3", tp(2))]);
    });
}

fn storage_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let disks = cx.inv.map(|i| i.disks.clone()).unwrap_or_default();
    let title = match disks.first() {
        Some(d) if disks.len() > 1 => format!("{}  +{}", d.model, disks.len() - 1),
        Some(d) => d.model.clone(),
        None => "Storage".into(),
    };
    // the worst verdict among the drives decides the card status
    let smart = cx.smart.get();
    let verdicts: Vec<_> = smart.map(|s| s.drives.iter().map(|d| (d.disk_index, d.verdict.clone())).collect()).unwrap_or_default();
    let worst = verdicts.iter().map(|(_, v)| v).max_by_key(|v| match v.level {
        Level::Failing => 3,
        Level::Watch => 2,
        Level::Good => 1,
        Level::Unknown => 0,
    });
    let status = match worst {
        Some(v) if v.level == Level::Failing => Some((Status::Crit, v.percent_text())),
        Some(v) if v.level == Level::Watch => Some((Status::Warn, v.percent_text())),
        Some(v) if v.level == Level::Good => Some((Status::Ok, v.percent_text())),
        _ if cx.smart.is_loading() => Some((Status::Idle, "reading SMART…".to_string())),
        _ => Some((Status::Idle, "no SMART data".to_string())),
    };
    widgets::card_h(ui, CARD_H, |ui| {
        let st = status.as_ref().map(|(s, t)| (*s, t.as_str()));
        if widgets::card_header_nav(ui, "hard_drive", &title, st) {
            *cx.nav = Some(PageId::Storage);
        }
        card_body(
            ui,
            |ui| {
                let a = live.disk_active.unwrap_or(0.0);
                widgets::ring_gauge(ui, GAUGE, live.disk_active.map(|a| a / 100.0), &format!("{a:.0}"), "%", "active", 0.9);
                ui.label(RichText::new(fmt_rate(live.disk_read_bps + live.disk_write_bps)).color(p().text_dim));
            },
            |ui| {
                ui.add_space(30.0);
                for d in &disks {
                    for part in &d.partitions {
                        let (free, size) = (part.free.unwrap_or(0), part.size);
                        if size == 0 {
                            continue;
                        }
                        let used = 1.0 - free as f32 / size as f32;
                        let label = format!("{}  {}", part.letter, if part.label.is_empty() { d.model.clone() } else { format!("{} · {}", part.label, d.model) });
                        let right = format!("{} free of {}", fmt_bytes(free), fmt_bytes(size));
                        let c = widgets::fill_color(used);
                        widgets::usage_row(ui, &label, &right, used, c);
                    }
                }
                if disks.is_empty() {
                    widgets::loading(ui, "Reading drives…");
                }
            },
        );
        let primary_idx = disks.first().map(|d| d.index).unwrap_or(0);
        let temp = smart.and_then(|s| s.temperature(primary_idx)).map(|t| fmt_temp(Some(t as f32))).unwrap_or_else(|| "—".into());
        let health = verdicts.iter().find(|(i, _)| *i == Some(primary_idx)).map(|(_, v)| format!("{} {}", v.percent_text(), v.level.word())).unwrap_or_else(|| "—".into());
        widgets::footer_cells(ui, &[("Read", fmt_rate(live.disk_read_bps)), ("Write", fmt_rate(live.disk_write_bps)), ("Temperature", temp), ("Health", health)]);
    });
}

fn network_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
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
    widgets::card_h(ui, CARD_H, |ui| {
        if widgets::card_header_nav(ui, "wifi_1", &title, Some(st)) {
            *cx.nav = Some(PageId::Network);
        }
        card_body(
            ui,
            |ui| {
                let mbps = live.net_rx_bps / 1_048_576.0;
                let link = adapter.as_ref().and_then(|a| a.speed_bps).map(|b| b as f64 / 8.0 / 1_048_576.0).unwrap_or(12.5);
                let (txt, unit) = if mbps >= 1.0 { (format!("{mbps:.1}"), "MB/s") } else { (format!("{:.0}", live.net_rx_bps / 1024.0), "KB/s") };
                widgets::ring_gauge(ui, GAUGE, Some((mbps / link.max(0.1)) as f32), &txt, unit, "↓ download", 0.9);
            },
            |ui| {
                chart_title(ui, "Traffic", &format!("↑ {}", fmt_rate(live.net_tx_bps)), &format!("↓ {}", fmt_rate(live.net_rx_bps)));
                let rx = live.history.net_rx.last_n(WINDOW);
                let tx = live.history.net_tx.last_n(WINDOW);
                widgets::chart(
                    ui,
                    vec2(ui.available_width(), chart_h(ui)),
                    &[Series { data: &rx, color: p().chart_line, fill: true }, Series { data: &tx, color: p().ok, fill: false }],
                    &ChartOpts { min: Some(0.0), capacity: WINDOW, y_labels: true, fmt: |v| crate::util::fmt_rate(v as f64), ..Default::default() },
                );
            },
        );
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
        widgets::footer_cells(ui, &[("IP", or_dash(&ip)), ("Gateway · DNS", or_dash(gw.trim_matches(|c| c == ' ' || c == '·'))), (other.0, other.1), ("Bluetooth", bt)]);
    });
}

fn battery_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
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
    widgets::card_h(ui, CARD_H, |ui| {
        let title = if inv_b.name.is_empty() { "Battery".to_string() } else { format!("Battery · {}", inv_b.name) };
        if widgets::card_header_nav(ui, "battery_5", &title, Some((st, a.verdict.text()))) {
            *cx.nav = Some(PageId::Power);
        }
        card_body(
            ui,
            |ui| {
                let pc = b.percent.map(|v| v as f32 / 100.0);
                widgets::ring_gauge(ui, GAUGE, pc, &b.percent.map(|v| v.to_string()).unwrap_or_else(|| "—".into()), "%", "charge", 2.0);
            },
            |ui| {
                ui.add_space(20.0);
                let rows = [
                    ("Health (capacity)", health.map(|h| format!("{h:.0}%")).unwrap_or_else(|| "—".into())),
                    ("Design / full charge", match (inv_b.design_mwh, inv_b.full_mwh) {
                        (Some(d), Some(f)) => format!("{:.1} / {:.1} Wh", d as f64 / 1000.0, f as f64 / 1000.0),
                        _ => "—".into(),
                    }),
                    ("Cycles", inv_b.cycles.map(|c| c.to_string()).unwrap_or_else(|| "—".into())),
                    ("Rate", b.rate_mw.map(|r| format!("{:+.1} W", r as f64 / 1000.0)).unwrap_or_else(|| "—".into())),
                ];
                widgets::kv_grid(ui, "dash_batt", &rows);
            },
        );
        widgets::footer_cells(
            ui,
            &[
                ("Power source", match b.on_ac { Some(true) => "Charger".into(), Some(false) => "Battery".into(), None => "—".to_string() }),
                ("Time left", b.remaining_secs.map(|s| fmt_duration(s as u64)).unwrap_or_else(|| "—".into())),
                ("Voltage", b.voltage_v.map(|v| format!("{v:.2} V")).unwrap_or_else(|| "—".into())),
                ("Chemistry", or_dash(&inv_b.chemistry)),
            ],
        );
    });
}

fn windows_card(ui: &mut Ui, cx: &mut Cx, live: &Live) {
    let Some(inv) = cx.inv else {
        widgets::card_h(ui, CARD_H, |ui| widgets::loading(ui, "Reading Windows information…"));
        return;
    };
    let os = &inv.os;
    widgets::card_h(ui, CARD_H, |ui| {
        let up = live.uptime_secs;
        let st = if up > 14 * 86_400 { (Status::Warn, "restart recommended") } else { (Status::Info, "running") };
        if widgets::card_header_nav(ui, "windows", &os.caption, Some(st)) {
            *cx.nav = Some(PageId::SystemInfo);
        }
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(GAUGE + 30.0, GAUGE + 30.0), Layout::top_down(Align::Center), |ui| {
                ui.add_space(50.0);
                ui.label(widgets::big(or_dash(&os.display_version), 30.0));
                ui.label(widgets::dim(format!("build {}{}", os.build, os.ubr.map(|u| format!(".{u}")).unwrap_or_default())));
            });
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(40.0);
                widgets::stat_grid(
                    ui,
                    3,
                    &[
                        ("Installed", or_dash(&os.install_date)),
                        ("Last update", or_dash(&os.last_update)),
                        ("Uptime", fmt_duration(up)),
                        ("Computer", or_dash(&inv.system.computer_name)),
                        (if inv.system.part_of_domain { "Domain" } else { "Workgroup" }, or_dash(&inv.system.domain)),
                        ("Architecture", or_dash(&os.architecture)),
                    ],
                    10.0,
                );
            });
        });
        ui.add_space((CARD_H - 260.0).max(0.0));
        widgets::footer_cells(
            ui,
            &[
                ("License", or_dash(&os.license)),
                ("Boot mode", or_dash(&inv.board.firmware)),
                ("Secure Boot", match inv.board.secure_boot { Some(true) => "Enabled".into(), Some(false) => "Disabled".into(), None => "Not supported".into() }),
                ("TPM", or_dash(&inv.board.tpm)),
            ],
        );
    });
    let _ = temp_unit;
}
