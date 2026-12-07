// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! System Information: the whole PC on one screen.

use super::{Cx, Page as PageTrait};
use crate::inventory::Inventory;
use crate::util::{fmt_bytes, fmt_size_dec, opt, or_dash};
use crate::widgets::{self, Status};
use egui::Ui;

#[derive(Default)]
pub struct Page {}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let Some(inv) = cx.inv else {
            return;
        };
        ui.horizontal(|ui| {
            if widgets::button(ui, "📋 Copy as text").clicked() {
                ui.ctx().copy_text(as_text(inv));
                cx.toast(Status::Ok, "System information copied to the clipboard.");
            }
            if widgets::button(ui, "📄 HTML report").on_hover_text("Opens the Health Check, where the full report (hardware, health, drives) is saved").clicked() {
                *cx.nav = Some(super::PageId::Health);
                cx.toast(Status::Info, "Use \"Save HTML report\" on the Health Check page.");
            }
            if !inv.elevated {
                ui.label(widgets::faint("Some fields (TPM, SMART) need administrator rights."));
            }
        });
        ui.add_space(8.0);

        let sections: Vec<(&str, &str, Vec<(&str, String)>)> = vec![
            ("🖥", "System", vec![
                ("Manufacturer", or_dash(&inv.system.manufacturer)),
                ("Model", or_dash(&inv.system.model)),
                ("Family", or_dash(&inv.system.family)),
                ("SKU", or_dash(&inv.system.sku)),
                ("Serial number", or_dash(&inv.system.serial)),
                ("Form", or_dash(&inv.system.chassis)),
                ("Computer name", or_dash(&inv.system.computer_name)),
                ("Signed-in user", or_dash(&inv.system.user)),
            ]),
            ("▣", "Processor", vec![
                ("Name", or_dash(&inv.cpu.name)),
                ("Cores / threads", format!("{} / {}", inv.cpu.cores, inv.cpu.threads)),
                ("Max clock", if inv.cpu.max_mhz > 0 { format!("{} MHz", inv.cpu.max_mhz) } else { "—".into() }),
                ("L2 / L3 cache", format!("{} / {}", kb(inv.cpu.l2_kb), kb(inv.cpu.l3_kb))),
                ("Socket", or_dash(&inv.cpu.socket)),
                ("Architecture", or_dash(&inv.cpu.architecture)),
                ("Virtualization", match inv.cpu.virtualization { Some(true) => "Enabled in firmware".into(), Some(false) => "Disabled in firmware".into(), None => "—".into() }),
            ]),
            ("▥", "Motherboard & firmware", vec![
                ("Board", format!("{} {}", inv.board.manufacturer, inv.board.product).trim().to_string()),
                ("Board version", or_dash(&inv.board.version)),
                ("BIOS", format!("{} {}", inv.board.bios_vendor, inv.board.bios_version).trim().to_string()),
                ("BIOS date", or_dash(&inv.board.bios_date)),
                ("Boot mode", or_dash(&inv.board.firmware)),
                ("Secure Boot", match inv.board.secure_boot { Some(true) => "Enabled".into(), Some(false) => "Disabled".into(), None => "Not supported".into() }),
                ("TPM", or_dash(&inv.board.tpm)),
            ]),
            ("⊞", "Windows", vec![
                ("Edition", or_dash(&inv.os.caption)),
                ("Version", format!("{} (build {}{})", or_dash(&inv.os.display_version), inv.os.build, inv.os.ubr.map(|u| format!(".{u}")).unwrap_or_default())),
                ("Architecture", or_dash(&inv.os.architecture)),
                ("Installed", or_dash(&inv.os.install_date)),
                ("Last update", or_dash(&inv.os.last_update)),
                ("Last boot", or_dash(&inv.os.last_boot)),
                ("License", or_dash(&inv.os.license)),
                (if inv.system.part_of_domain { "Domain" } else { "Workgroup" }, or_dash(&inv.system.domain)),
            ]),
        ];
        let half = (sections.len() + 1) / 2;
        ui.columns(2, |cols| {
            for (i, (icon, title, rows)) in sections.iter().enumerate() {
                let col = &mut cols[if i < half { 0 } else { 1 }];
                widgets::card(col, |ui| {
                    widgets::card_header(ui, icon, title, None);
                    widgets::kv_grid(ui, &format!("si_{title}"), rows);
                });
                col.add_space(8.0);
            }
        });

        // graphics
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "▤", "Graphics & displays", None);
            for g in &inv.gpus {
                ui.label(widgets::strong(&g.name));
                widgets::kv_grid(ui, &format!("gpu_{}", g.pnp_id), &[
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
                    ui.label(format!("• {}{}{}", m.name, if m.manufacturer.is_empty() { String::new() } else { format!(" ({})", m.manufacturer) }, m.year.map(|y| format!(", {y}")).unwrap_or_default()));
                }
            }
        });
        ui.add_space(8.0);

        // memory
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "▦", &format!("Memory — {}", inv.memory.summary()), None);
            ui.label(widgets::dim(format!(
                "{} module(s){}{}",
                inv.memory.modules.len(),
                inv.memory.slots.map(|s| format!(" in {s} slot(s)")).unwrap_or_default(),
                inv.memory.max_capacity.map(|c| format!(" · board maximum {}", fmt_bytes(c))).unwrap_or_default()
            )));
            egui::Grid::new("ram_mods").striped(true).num_columns(7).spacing([16.0, 4.0]).show(ui, |ui| {
                for h in ["Slot", "Size", "Type", "Speed", "Manufacturer", "Part number", "Serial"] {
                    widgets::th(ui, h);
                }
                ui.end_row();
                for m in &inv.memory.modules {
                    ui.label(or_dash(&m.slot));
                    ui.label(fmt_bytes(m.capacity));
                    ui.label(format!("{} {}", m.kind, m.form_factor).trim().to_string());
                    ui.label(m.configured_mhz.or(m.speed_mhz).map(|s| format!("{s} MHz")).unwrap_or_else(|| "—".into()));
                    ui.label(or_dash(&m.manufacturer));
                    ui.label(or_dash(&m.part_number));
                    ui.label(or_dash(&m.serial));
                    ui.end_row();
                }
            });
        });
        ui.add_space(8.0);

        // storage
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🖴", "Storage", None);
            egui::Grid::new("disks").striped(true).num_columns(7).spacing([16.0, 4.0]).show(ui, |ui| {
                for h in ["#", "Model", "Type", "Size", "Bus", "Firmware", "Volumes"] {
                    widgets::th(ui, h);
                }
                ui.end_row();
                for d in &inv.disks {
                    ui.label(d.index.to_string());
                    ui.label(&d.model);
                    ui.label(&d.kind);
                    ui.label(fmt_size_dec(d.size));
                    ui.label(or_dash(&d.bus));
                    ui.label(or_dash(&d.firmware));
                    ui.label(d.partitions.iter().map(|p| p.letter.clone()).collect::<Vec<_>>().join(" "));
                    ui.end_row();
                }
            });
        });
        ui.add_space(8.0);

        // network
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "📶", "Network adapters", None);
            for a in &inv.adapters {
                ui.horizontal(|ui| {
                    widgets::dot(ui, if a.connected { crate::theme::p().ok } else { crate::theme::p().text_faint });
                    ui.label(widgets::strong(&a.name));
                    ui.label(widgets::dim(format!("{} · {}", a.kind, a.status)));
                });
                if a.connected {
                    widgets::kv_grid(ui, &format!("net_{}", a.mac), &[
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
        ui.add_space(8.0);

        if inv.battery.present || !inv.audio.is_empty() {
            ui.columns(2, |cols| {
                if inv.battery.present {
                    widgets::card(&mut cols[0], |ui| {
                        widgets::card_header(ui, "🔋", "Battery", None);
                        let b = &inv.battery;
                        widgets::kv_grid(ui, "si_batt", &[
                            ("Name", or_dash(&b.name)),
                            ("Manufacturer", or_dash(&b.manufacturer)),
                            ("Chemistry", or_dash(&b.chemistry)),
                            ("Design capacity", b.design_mwh.map(|v| format!("{:.1} Wh", v as f64 / 1000.0)).unwrap_or_else(|| "—".into())),
                            ("Full charge capacity", b.full_mwh.map(|v| format!("{:.1} Wh", v as f64 / 1000.0)).unwrap_or_else(|| "—".into())),
                            ("Health", b.health_pct().map(|h| format!("{h:.0}%")).unwrap_or_else(|| "—".into())),
                            ("Cycles", opt(b.cycles)),
                        ]);
                    });
                }
                widgets::card(&mut cols[1], |ui| {
                    widgets::card_header(ui, "🔊", "Audio & Bluetooth", None);
                    for a in &inv.audio {
                        ui.label(format!("• {a}"));
                    }
                    for b in &inv.bluetooth {
                        ui.label(format!("• {b}"));
                    }
                });
            });
        }
        if !inv.errors.is_empty() {
            ui.add_space(8.0);
            ui.collapsing(format!("{} item(s) Windows did not report", inv.errors.len()), |ui| {
                for e in &inv.errors {
                    ui.label(widgets::faint(e));
                }
            });
        }
    }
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

/// Plain-text summary for the clipboard.
pub fn as_text(inv: &Inventory) -> String {
    let mut s = String::new();
    let mut l = |k: &str, v: String| s.push_str(&format!("{k:<18} {v}\n"));
    l("Computer", inv.title());
    l("Serial", or_dash(&inv.system.serial));
    l("Processor", format!("{} ({}C/{}T)", inv.cpu.name, inv.cpu.cores, inv.cpu.threads));
    l("Memory", inv.memory.summary());
    for g in &inv.gpus {
        l("Graphics", format!("{} {}", g.name, g.vram.map(fmt_bytes).unwrap_or_default()));
    }
    for d in &inv.disks {
        l("Disk", format!("{} · {} · {}", d.model, d.kind, fmt_size_dec(d.size)));
    }
    l("Board", format!("{} {}", inv.board.manufacturer, inv.board.product));
    l("BIOS", format!("{} {} ({})", inv.board.bios_vendor, inv.board.bios_version, inv.board.bios_date));
    l("Windows", format!("{} {} build {}", inv.os.caption, inv.os.display_version, inv.os.build));
    for a in inv.adapters.iter().filter(|a| a.connected) {
        l("Network", format!("{} · {}", a.name, a.ipv4.join(", ")));
    }
    if inv.battery.present {
        l("Battery", format!("{} · health {}", inv.battery.name, inv.battery.health_pct().map(|h| format!("{h:.0}%")).unwrap_or_else(|| "—".into())));
    }
    s
}
