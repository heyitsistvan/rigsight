// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings: appearance, units, smartctl path, report branding, about.

use super::{Cx, Page as PageTrait};
use crate::settings::ThemeChoice;
use crate::widgets::{self, Status};
use egui::Ui;

#[derive(Default)]
pub struct Page {}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let mut changed = false;
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🎨", "Appearance", None);
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Theme"));
                changed |= widgets::segmented(ui, &mut cx.settings.theme, &[(ThemeChoice::Dark, "Dark"), (ThemeChoice::Light, "Light")]);
            });
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Temperature unit"));
                changed |= widgets::segmented(ui, &mut cx.settings.fahrenheit, &[(false, "°C"), (true, "°F")]);
            });
        });
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🌡", "Temperature alerts", None);
            ui.horizontal(|ui| {
                ui.label(widgets::dim("CPU warm from"));
                changed |= ui.add(egui::Slider::new(&mut cx.settings.cpu_temp_warn, 60.0..=100.0).suffix(" °C")).changed();
            });
            ui.horizontal(|ui| {
                ui.label(widgets::dim("CPU hot from"));
                changed |= ui.add(egui::Slider::new(&mut cx.settings.cpu_temp_crit, 70.0..=110.0).suffix(" °C")).changed();
            });
        });
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🖴", "SMART (smartmontools)", None);
            ui.label(widgets::dim("SMART data is read with smartctl. Leave the path empty to search PATH and Program Files\\smartmontools."));
            ui.horizontal(|ui| {
                changed |= ui.add(egui::TextEdit::singleline(&mut cx.settings.smartctl_path).hint_text(r"C:\Program Files\smartmontools\bin\smartctl.exe").desired_width(420.0)).changed();
                if widgets::button(ui, "Re-read SMART").clicked() {
                    cx.settings.publish();
                    cx.reload_smart(ui.ctx());
                    cx.toast(Status::Info, "Reading SMART data again…");
                }
            });
            match crate::collect::smart::find_smartctl() {
                Some(p) => {
                    ui.label(widgets::colored(format!("✔ Found: {}", p.display()), crate::theme::p().ok));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.label(widgets::colored("✖ smartctl not found", crate::theme::p().warn));
                        if ui.link("smartmontools.org").clicked() {
                            crate::util::open("https://www.smartmontools.org/wiki/Download");
                        }
                    });
                }
            }
        });
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "📄", "Reports", None);
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Workshop name on reports"));
                changed |= ui.add(egui::TextEdit::singleline(&mut cx.settings.workshop_name).hint_text("optional").desired_width(300.0)).changed();
            });
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Data folder"));
                let d = crate::util::data_dir();
                if ui.link(d.display().to_string()).clicked() {
                    crate::util::open(&d.to_string_lossy());
                }
            });
        });
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "ℹ", "About", None);
            ui.label(widgets::strong(format!("Rigsight {}", env!("CARGO_PKG_VERSION"))));
            ui.label(widgets::dim(
                "An unofficial Rust re-implementation of SMD Win by Paul Chirilă (github.com/paulchirila2026/SMDWin). \
                 Diagnostic rules (SMART verdict, BSOD advice, benchmark scale, battery checks) are ported from the original. \
                 Free software under the GNU GPL v3.0 or later.",
            ));
            ui.label(widgets::dim("No telemetry. The internet is used only by buttons that say so (public IP, speed test)."));
            ui.label(widgets::dim(format!("Running as administrator: {}", if crate::util::is_elevated() { "yes" } else { "no" })));
        });
        if changed {
            *cx.settings_changed = true;
        }
    }
}
