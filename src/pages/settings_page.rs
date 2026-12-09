// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Settings, laid out like the original's: cards of rows with the explanation on the left and the control at the
//! right. Only settings Rigsight has are shown; changes are saved at once.

use super::{Cx, Page as PageTrait};
use crate::collect::cputemp::SensorDriver;
use crate::collect::pawnio::{self, InstallOutcome};
use crate::settings::{Accent, ThemeChoice, fmt_temp};
use crate::theme::{mix, p};
use crate::widgets::{self, Confirm, Status};
use egui::{Color32, CornerRadius, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Default)]
pub struct Page {
    confirm: Option<Confirm>,
    /// The sensor driver's installer while it runs: its outcome arrives here.
    installing: Option<Receiver<InstallOutcome>>,
}

const INSTALL_TAG: &str = "install-sensor-driver";

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let mut changed = false;
        ui.label(widgets::dim("Changes are saved automatically."));
        ui.add_space(6.0);
        // Two columns, filled one after the other (each needs the settings).
        let gap = 12.0;
        let w = ui.available_width();
        let lw = ((w - gap) / 2.0).floor();
        let spacing = ui.spacing().item_spacing;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = spacing;
                ui.set_width(lw);
                changed |= left_column(ui, cx);
                ui.add_space(10.0);
                self.sensors_card(ui, cx);
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = spacing;
                ui.set_width(w - gap - lw);
                changed |= right_column(ui, cx);
            });
        });
        if changed {
            *cx.settings_changed = true;
        }
        if widgets::confirm_dialog(ui.ctx(), &mut self.confirm).as_deref() == Some(INSTALL_TAG) {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(pawnio::install());
                ctx.request_repaint();
            });
            self.installing = Some(rx);
        }
        self.install_result(ui, cx);
    }
}

impl Page {
    /// Sensors: the PawnIO driver that reads the processor temperature: whether it works, and what to do when not.
    fn sensors_card(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let (sensor, tick, source) = {
            let live = cx.live.read();
            (live.cpu_sensor.clone(), live.tick, live.cpu_temp_source.clone())
        };
        let version = sensor.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("PawnIO {v}")).unwrap_or_else(|| "PawnIO".into());
        widgets::card(ui, |ui| {
            widgets::card_header_sub(ui, "developer_board", "Sensors", "Processor temperature through the PawnIO driver");
            let desc = match &sensor.driver {
                _ if tick == 0 => "Checking…".to_string(),
                SensorDriver::Reading => match sensor.package {
                    Some(t) => format!("Working: {version}, processor at {}", fmt_temp(Some(t))),
                    None => format!("Working: {version}, but it gave no processor temperature"),
                },
                SensorDriver::NotInstalled => "Not installed. Windows does not give the processor temperature; this signed, open-source \
                                               driver reads it from the processor. Comes with Rigsight."
                    .to_string(),
                SensorDriver::NeedsAdmin => format!("Installed ({version}). Reading it needs administrator rights."),
                SensorDriver::NotRunning(code) => format!("Installed ({version}) but {} (error {code}).", crate::sampler::not_running(*code)),
                SensorDriver::Unsupported(why) if sensor.version.is_some() => format!("Installed ({version}), but it cannot read this processor. {why}"),
                SensorDriver::Unsupported(why) => why.clone(),
            };
            widgets::setting_row(ui, true, "Sensor driver", &desc, |ui| {
                if self.installing.is_some() {
                    ui.label(widgets::dim("Installing…"));
                    widgets::spinner(ui);
                } else if tick > 0 {
                    match sensor.driver {
                        SensorDriver::NotInstalled => {
                            if widgets::primary_button(ui, "Install…").clicked() {
                                let mut c = Confirm::new(
                                    INSTALL_TAG,
                                    "Install the sensor driver?",
                                    format!(
                                        "Rigsight runs the PawnIO {} installer that comes with it. PawnIO is a signed, open-source driver \
                                         by namazso that lets Rigsight read the processor's temperature sensors. Windows asks for \
                                         administrator permission first.\n\nReading the temperatures also needs Rigsight to run as \
                                         administrator. PawnIO then appears in Windows' installed apps, where it can be removed.",
                                        pawnio::INSTALLER_VERSION
                                    ),
                                    "Install",
                                );
                                c.danger = false;
                                self.confirm = Some(c);
                            }
                        }
                        SensorDriver::NeedsAdmin => {
                            if widgets::button(ui, "🛡 Run as administrator").clicked() && crate::util::restart_elevated() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                        _ => {}
                    }
                }
            });
            let from = match source.as_str() {
                "" => "None readable".to_string(),
                "ACPI thermal zone" => "The ACPI thermal zone: a motherboard reading that is often not the processor's".to_string(),
                s => s.to_string(),
            };
            widgets::setting_row(ui, false, "Processor temperature from", &from, |_| {});
        });
    }

    /// Reports how the installer ended, once it has.
    fn install_result(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let Some(rx) = &self.installing else { return };
        let outcome = match rx.try_recv() {
            Ok(o) => o,
            Err(TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                return;
            }
            Err(TryRecvError::Disconnected) => InstallOutcome::Failed("the installer thread stopped".into()),
        };
        self.installing = None;
        if matches!(outcome, InstallOutcome::Installed | InstallOutcome::RestartNeeded) {
            crate::collect::cputemp::retry_soon();
        }
        match outcome {
            InstallOutcome::Installed if crate::util::is_elevated() => {
                cx.toast(Status::Ok, "Sensor driver installed. The processor temperature appears in a few seconds.")
            }
            InstallOutcome::Installed => cx.toast(Status::Ok, "Sensor driver installed. Run Rigsight as administrator to read the processor temperature."),
            InstallOutcome::RestartNeeded => cx.toast(Status::Warn, "Sensor driver installed. Restart Windows to start it."),
            InstallOutcome::Cancelled => cx.toast(Status::Info, "Sensor driver not installed: cancelled."),
            InstallOutcome::Failed(e) => cx.toast(Status::Crit, format!("Sensor driver not installed: {e}")),
        }
    }
}

/// General and Appearance. Returns true when a setting changed.
fn left_column(ui: &mut Ui, cx: &mut Cx) -> bool {
    let mut changed = false;
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "desktop", "General", "Units and data");
        widgets::setting_row(ui, true, "Temperature unit", "Applies to all readings and reports", |ui| {
            changed |= widgets::segmented(ui, &mut cx.settings.fahrenheit, &[(false, "°C"), (true, "°F")]);
        });
        widgets::setting_row(ui, false, "Data folder", "Settings, reports and benchmark results; next to the exe, so Rigsight can run from a USB stick", |ui| {
            if widgets::button(ui, "Open").clicked() {
                crate::util::open(&crate::util::data_dir().to_string_lossy());
            }
        });
    });
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "weather_moon", "Appearance", "Theme, colour and sidebar");
        widgets::setting_row(ui, true, "Theme", "", |ui| {
            // right-to-left: the last option is drawn first
            for (choice, label) in [(ThemeChoice::System, "System"), (ThemeChoice::Dark, "Dark"), (ThemeChoice::Light, "Light")] {
                if theme_tile(ui, choice, label, cx.settings.theme == choice).clicked() && cx.settings.theme != choice {
                    cx.settings.theme = choice;
                    changed = true;
                }
            }
        });
        widgets::setting_row(ui, false, "Accent colour", "The first dot follows the Windows accent colour", |ui| {
            for a in Accent::ALL.iter().rev() {
                if swatch(ui, *a, cx.settings.accent == *a).clicked() && cx.settings.accent != *a {
                    cx.settings.accent = *a;
                    changed = true;
                }
            }
        });
        widgets::setting_row(ui, false, "Icons-only sidebar", "Narrow sidebar without page names; the ≡ button at its top does the same", |ui| {
            changed |= widgets::toggle(ui, &mut cx.settings.sidebar_compact).changed();
        });
    });
    changed
}

/// Temperature alerts, drive health, reports and about. Returns true when a setting changed.
fn right_column(ui: &mut Ui, cx: &mut Cx) -> bool {
    let mut changed = false;
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "temperature", "Temperature alerts", "When the processor counts as warm or hot");
        widgets::setting_row(ui, true, "Warm from", "Processor temperature shown in orange", |ui| {
            changed |= ui.add(egui::Slider::new(&mut cx.settings.cpu_temp_warn, 60.0..=100.0).suffix(" °C").step_by(1.0)).changed();
        });
        widgets::setting_row(ui, false, "Hot from", "Processor temperature shown in red", |ui| {
            changed |= ui.add(egui::Slider::new(&mut cx.settings.cpu_temp_crit, 70.0..=110.0).suffix(" °C").step_by(1.0)).changed();
        });
    });
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "hard_drive", "Drive health", "SMART data through smartmontools");
        let found = crate::collect::smart::find_smartctl();
        let desc = match &found {
            Some(path) => format!("Found: {}", path.display()),
            None => "Not found. Leave empty to search PATH and Program Files\\smartmontools.".to_string(),
        };
        widgets::setting_row(ui, true, "smartctl path", &desc, |ui| {
            changed |= ui
                .add(egui::TextEdit::singleline(&mut cx.settings.smartctl_path).hint_text(r"C:\Program Files\smartmontools\bin\smartctl.exe").desired_width(260.0))
                .changed();
        });
        widgets::setting_row(ui, false, "Read SMART again", "After installing smartmontools or changing the path", |ui| {
            if widgets::button(ui, "Re-read").clicked() {
                cx.settings.publish();
                cx.reload_smart(ui.ctx());
                cx.toast(Status::Info, "Reading SMART data again…");
            }
            if found.is_none() && ui.link("smartmontools.org").clicked() {
                crate::util::open("https://www.smartmontools.org/wiki/Download");
            }
        });
    });
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "document", "Reports", "The Health Check report");
        widgets::setting_row(ui, true, "Workshop name", "Printed at the top of reports; optional", |ui| {
            changed |= ui.add(egui::TextEdit::singleline(&mut cx.settings.workshop_name).hint_text("optional").desired_width(220.0)).changed();
        });
    });
    ui.add_space(10.0);
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "info", "About", &format!("Rigsight {}", env!("CARGO_PKG_VERSION")));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(widgets::dim("Made by"));
            ui.hyperlink_to("Pixobit Solutions (pixobit.eu)", env!("CARGO_PKG_HOMEPAGE"));
            ui.label(widgets::dim("·"));
            ui.hyperlink_to("Source code on GitHub", env!("CARGO_PKG_REPOSITORY"));
        });
        ui.label(widgets::dim(
            "Based on SMD Win by Paul Chirilă (github.com/paulchirila2026/SMDWin), including its diagnostic rules \
             (SMART verdicts, BSOD advice, benchmark scale, battery checks); not affiliated with its author. \
             Free software under the GNU GPL v3.0 or later. Icons: Fluent UI System Icons © Microsoft (MIT). \
             Sensor driver: PawnIO by namazso (driver GPL-2.0, modules LGPL-2.1).",
        ));
        ui.label(widgets::dim("No telemetry. The internet is used only by buttons that say so (public IP, speed test)."));
        ui.label(widgets::dim(format!("Running as administrator: {}", if crate::util::is_elevated() { "yes" } else { "no" })));
    });
    changed
}

/// A theme choice as a small picture of the window, as in the original: sidebar, title and two cards.
fn theme_tile(ui: &mut Ui, choice: ThemeChoice, label: &str, selected: bool) -> egui::Response {
    let pal = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(84.0, 74.0), Sense::click());
    let painter = ui.painter();
    let frame_col = if selected { pal.accent } else if resp.hovered() { pal.text_faint } else { pal.border };
    painter.rect(rect, CornerRadius::same(8), pal.card_alt, Stroke::new(if selected { 2.0 } else { 1.0 }, frame_col), egui::StrokeKind::Inside);
    let pic = Rect::from_min_size(rect.min + vec2(10.0, 8.0), vec2(64.0, 40.0));
    let draw = |r: Rect, dark: bool| {
        let pp = if dark { crate::theme::DARK } else { crate::theme::LIGHT };
        painter.rect_filled(r, CornerRadius::same(3), pp.bg);
        let side = Rect::from_min_max(r.min, pos2(r.min.x + r.width() * 0.28, r.max.y)).intersect(r);
        painter.rect_filled(side, CornerRadius::same(3), pp.sidebar);
        let x0 = side.max.x + 4.0;
        painter.rect_filled(Rect::from_min_size(pos2(x0, r.min.y + 5.0), vec2((r.max.x - x0 - 4.0).max(0.0), 4.0)), CornerRadius::same(1), pal.accent);
        for i in 0..2 {
            let y = r.min.y + 13.0 + i as f32 * 12.0;
            painter.rect_filled(Rect::from_min_size(pos2(x0, y), vec2((r.max.x - x0 - 4.0).max(0.0), 9.0)), CornerRadius::same(2), pp.card);
        }
    };
    match choice {
        ThemeChoice::Light => draw(pic, false),
        ThemeChoice::Dark => draw(pic, true),
        ThemeChoice::System => {
            draw(pic, false);
            let half = Rect::from_min_max(pos2(pic.center().x, pic.min.y), pic.max);
            ui.painter().with_clip_rect(half).rect_filled(pic, CornerRadius::same(3), crate::theme::DARK.bg);
            let p2 = ui.painter().with_clip_rect(half);
            let pp = crate::theme::DARK;
            for i in 0..2 {
                let y = pic.min.y + 13.0 + i as f32 * 12.0;
                p2.rect_filled(Rect::from_min_size(pos2(pic.min.x + 22.0, y), vec2(38.0, 9.0)), CornerRadius::same(2), pp.card);
            }
            p2.rect_filled(Rect::from_min_size(pos2(pic.min.x + 22.0, pic.min.y + 5.0), vec2(38.0, 4.0)), CornerRadius::same(1), pal.accent);
        }
    }
    painter.text(
        pos2(rect.center().x, rect.max.y - 13.0),
        egui::Align2::CENTER_CENTER,
        label,
        if selected { crate::theme::bold(12.5) } else { crate::theme::regular(12.5) },
        pal.text,
    );
    resp.on_hover_text(match choice {
        ThemeChoice::System => "Follow the Windows app theme",
        ThemeChoice::Dark => "Dark",
        ThemeChoice::Light => "Light",
    })
}

/// An accent colour dot; the chosen one has a ring around it.
fn swatch(ui: &mut Ui, accent: Accent, selected: bool) -> egui::Response {
    let pal = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    let c = rect.center();
    let col = accent.color();
    if selected {
        ui.painter().circle_stroke(c, 12.0, Stroke::new(2.0, pal.text));
    } else if resp.hovered() {
        ui.painter().circle_stroke(c, 12.0, Stroke::new(1.0, mix(pal.card, pal.text, 0.4)));
    }
    ui.painter().circle_filled(c, 9.0, col);
    if accent == Accent::System {
        // a small white dot marks the one that follows Windows
        ui.painter().circle_filled(c, 2.5, Color32::from_white_alpha(220));
    }
    resp.on_hover_text(accent.name())
}
