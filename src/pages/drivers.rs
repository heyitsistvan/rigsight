// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Drivers: devices with problems first, then every installed driver grouped by class, with old ones flagged.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::{self, DeviceProblem, DriverInfo, web_search_url};
use crate::theme::p;
use crate::util::{self, Loadable};
use crate::widgets::{self, Status};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Old,
    ThirdParty,
}

pub struct Page {
    problems: Loadable<Vec<DeviceProblem>>,
    drivers: Loadable<Vec<DriverInfo>>,
    filter: Filter,
    search: String,
}

impl Default for Page {
    fn default() -> Self {
        Self { problems: Loadable::default(), drivers: Loadable::default(), filter: Filter::All, search: String::new() }
    }
}

fn is_microsoft(provider: &str) -> bool {
    provider.to_lowercase().contains("microsoft")
}

impl Page {
    fn problems_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            if let Some(e) = self.problems.error() {
                widgets::card_header(ui, "⚠", "Devices with problems", None);
                widgets::error_box(ui, e);
                return;
            }
            let Some(list) = self.problems.get() else {
                widgets::card_header(ui, "⚠", "Devices with problems", None);
                widgets::loading(ui, "Checking devices…");
                return;
            };
            let real = list.iter().filter(|d| d.error_code != 22).count();
            let status = match (real, list.len()) {
                (0, 0) => (Status::Ok, "All devices work".to_string()),
                (0, n) => (Status::Info, format!("{n} disabled")),
                (n, _) => (Status::Crit, format!("{n} with a problem")),
            };
            widgets::card_header(ui, "⚠", "Devices with problems", Some((status.0, &status.1)));
            if list.is_empty() {
                ui.label(widgets::dim("Windows reports no problem for any device."));
                return;
            }
            for d in list {
                let st = if d.error_code == 22 { Status::Info } else { Status::Crit };
                egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 4)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        widgets::dot(ui, st.color());
                        ui.add(egui::Label::new(widgets::strong(&d.name)).truncate());
                        widgets::pill(ui, st, &format!("Code {}", d.error_code));
                        if !d.class.is_empty() {
                            ui.label(widgets::small(&d.class));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::button(ui, "🔍 Search online").clicked() {
                                util::open(&web_search_url(&format!("{} driver code {}", d.name, d.error_code)));
                            }
                            if widgets::button(ui, "📋 ID").on_hover_text(&d.device_id).clicked() {
                                ui.ctx().copy_text(d.device_id.clone());
                            }
                        });
                    });
                    ui.label(RichText::new(&d.error_text).color(p().text));
                    ui.label(widgets::small(format!("What to do: {}", drivers::problem_hint(d.error_code))));
                });
                widgets::separator(ui);
            }
        });
    }

    fn drivers_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            if let Some(e) = self.drivers.error() {
                widgets::card_header(ui, "🔌", "Installed drivers", None);
                widgets::error_box(ui, e);
                return;
            }
            let Some(list) = self.drivers.get() else {
                widgets::card_header(ui, "🔌", "Installed drivers", None);
                widgets::loading(ui, "Reading the driver list (WMI can take 10–20 seconds)…");
                return;
            };
            let old = list.iter().filter(|d| d.old).count();
            let unsigned = list.iter().filter(|d| d.signed == Some(false)).count();
            let third = list.iter().filter(|d| !is_microsoft(&d.provider)).count();
            let status = if old > 0 { (Status::Warn, format!("{old} older than 5 years")) } else { (Status::Ok, "Up to date enough".to_string()) };
            widgets::card_header(ui, "🔌", "Installed drivers", Some((status.0, &status.1)));
            super::events::stat_row(
                ui,
                &[("Drivers", list.len().to_string()), ("Not from Microsoft", third.to_string()), ("Older than 5 years", old.to_string()), ("Unsigned", unsigned.to_string())],
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                widgets::segmented(ui, &mut self.filter, &[(Filter::All, "All"), (Filter::Old, "Old"), (Filter::ThirdParty, "Not Microsoft")]);
                widgets::search_field(ui, &mut self.search, "Search device, maker, INF", 240.0);
            });
            ui.add_space(4.0);
            let q = self.search.trim().to_lowercase();
            let mut by_class: BTreeMap<&str, Vec<&DriverInfo>> = BTreeMap::new();
            for d in list {
                let keep = match self.filter {
                    Filter::All => true,
                    Filter::Old => d.old,
                    Filter::ThirdParty => !is_microsoft(&d.provider),
                };
                let hit = q.is_empty() || format!("{} {} {} {} {}", d.device, d.provider, d.inf, d.class, d.version).to_lowercase().contains(&q);
                if keep && hit {
                    by_class.entry(d.class.as_str()).or_default().push(d);
                }
            }
            if by_class.is_empty() {
                ui.label(widgets::dim("No driver matches."));
                return;
            }
            let open_all = self.filter != Filter::All || !q.is_empty();
            for (class, items) in by_class {
                let n_old = items.iter().filter(|d| d.old).count();
                let title = if n_old > 0 { format!("{class}  ·  {}  ·  {n_old} old", items.len()) } else { format!("{class}  ·  {}", items.len()) };
                let id = ui.make_persistent_id(("drv_class", class, open_all));
                egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open_all || n_old > 0)
                    .show_header(ui, |ui| {
                        ui.label(RichText::new(title).font(crate::theme::bold(13.5)).color(if n_old > 0 { p().warn } else { p().text }));
                    })
                    .body(|ui| {
                        ui.scope(|ui| {
                            ui.style_mut().interaction.selectable_labels = false;
                            TableBuilder::new(ui)
                                .id_salt(("drv_table", class))
                                .striped(true)
                                .vscroll(false)
                                .auto_shrink([false, true])
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(Column::remainder().at_least(160.0).clip(true))
                                .column(Column::initial(180.0).clip(true))
                                .column(Column::exact(130.0))
                                .column(Column::exact(190.0))
                                .column(Column::exact(40.0))
                                .header(20.0, |mut h| {
                                    for t in ["Device", "Maker", "Version", "Date", ""] {
                                        h.col(|ui| widgets::th(ui, t));
                                    }
                                })
                                .body(|mut body| {
                                    for d in items {
                                        body.row(24.0, |mut row| {
                                            row.col(|ui| {
                                                ui.add(egui::Label::new(RichText::new(&d.device).color(p().text)).truncate())
                                                    .on_hover_text(format!("{}
INF: {}
{}", d.device, util::or_dash(&d.inf), d.device_id));
                                            });
                                            row.col(|ui| {
                                                ui.add(egui::Label::new(widgets::small(util::or_dash(&d.provider))).truncate());
                                            });
                                            row.col(|ui| {
                                                ui.add(egui::Label::new(widgets::small(util::or_dash(&d.version))).truncate());
                                            });
                                            row.col(|ui| {
                                                ui.label(widgets::small(d.date.map(|x| x.format("%Y-%m-%d").to_string()).unwrap_or_else(|| "—".into())));
                                                if d.old {
                                                    widgets::pill(ui, Status::Warn, "old");
                                                }
                                                if d.signed == Some(false) {
                                                    widgets::pill(ui, Status::Crit, "unsigned");
                                                }
                                            });
                                            row.col(|ui| {
                                                if ui.small_button("🔍").on_hover_text("Search online for a newer driver").clicked() {
                                                    util::open(&web_search_url(&format!("{} {} driver", d.provider, d.device)));
                                                }
                                            });
                                        });
                                    }
                                });
                        });
                    });
            }
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.problems.ensure(&ctx, drivers::problem_devices);
        self.drivers.ensure(&ctx, drivers::signed_drivers);
        ui.horizontal(|ui| {
            if self.problems.is_loading() || self.drivers.is_loading() {
                ui.spinner();
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.problems.reload(&ctx, drivers::problem_devices);
                self.drivers.reload(&ctx, drivers::signed_drivers);
            }
            if widgets::button(ui, "Device Manager").clicked() && !util::launch("devmgmt.msc", "") {
                cx.toast(Status::Warn, "Device Manager could not be opened.");
            }
            if widgets::button(ui, "Optional driver updates").on_hover_text("Windows Update → Advanced options → Optional updates").clicked() {
                util::open("ms-settings:windowsupdate-optionalupdates");
            }
        });
        ui.add_space(8.0);
        self.problems_card(ui);
        ui.add_space(8.0);
        self.drivers_card(ui);
    }
}
