// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Startup Manager: what starts with Windows, with publisher and location; enable / disable (the same switch as
//! Task Manager's Startup tab) only behind a confirmation.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::web_search_url;
use crate::collect::startup::{self, StartupItem};
use crate::theme::p;
use crate::util::{self, Loadable};
use crate::widgets::{self, Confirm, Status};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

#[derive(Default)]
pub struct Page {
    list: Loadable<Vec<StartupItem>>,
    search: String,
    /// Selected item: (source, name).
    selected: Option<(String, String)>,
    confirm: Option<Confirm>,
    pending: Option<(StartupItem, bool)>,
}

fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

fn key(i: &StartupItem) -> (String, String) {
    (i.source.clone(), i.name.clone())
}

impl Page {
    fn ask(&mut self, it: &StartupItem, enable: bool) {
        let (title, body, action) = if enable {
            ("Enable startup item", format!("Let \"{}\" start with Windows again?\n\nTakes effect at the next sign-in.", it.name), "Enable")
        } else {
            (
                "Disable startup item",
                format!(
                    "Stop \"{}\" from starting with Windows?\n\nNothing is deleted: it can be enabled again here or in Task Manager. Takes effect at the next sign-in.",
                    it.name
                ),
                "Disable",
            )
        };
        let mut c = Confirm::new("toggle", title, body, action);
        c.danger = !enable;
        self.confirm = Some(c);
        self.pending = Some((it.clone(), enable));
    }

    fn table(&mut self, ui: &mut Ui, list: &[StartupItem]) {
        let q = self.search.trim().to_lowercase();
        let rows: Vec<&StartupItem> = list.iter().filter(|i| q.is_empty() || format!("{} {} {} {}", i.name, i.publisher, i.command, i.location).to_lowercase().contains(&q)).collect();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Startup items").font(crate::theme::bold(16.0)).color(p().text));
                ui.label(widgets::small(format!("{} shown", rows.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::search_field(ui, &mut self.search, "Search name, publisher, command", 260.0);
                });
            });
            ui.add_space(4.0);
            if rows.is_empty() {
                ui.label(widgets::dim(if list.is_empty() { "Nothing starts with Windows from the Run keys or Startup folders." } else { "No item matches." }));
                return;
            }
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("startup_table")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .vscroll(true)
                    .max_scroll_height(420.0)
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(96.0))
                    .column(Column::initial(220.0).at_least(120.0).clip(true).resizable(true))
                    .column(Column::initial(200.0).clip(true).resizable(true))
                    .column(Column::remainder().clip(true))
                    .column(Column::exact(210.0))
                    .header(22.0, |mut h| {
                        for t in ["State", "Name", "Publisher", "Command", "Location"] {
                            h.col(|ui| widgets::th(ui, t));
                        }
                    })
                    .body(|body| {
                        body.rows(26.0, rows.len(), |mut row| {
                            let it = rows[row.index()];
                            row.set_selected(self.selected.as_ref() == Some(&key(it)));
                            row.col(|ui| {
                                let (st, t) = if it.enabled { (Status::Ok, "Enabled") } else { (Status::Idle, "Disabled") };
                                widgets::dot(ui, st.color());
                                cell(ui, RichText::new(t).color(st.color()).size(12.5));
                            });
                            row.col(|ui| {
                                cell(ui, RichText::new(&it.name).color(p().text));
                                if !it.target_exists {
                                    widgets::pill(ui, Status::Warn, "file missing");
                                }
                            });
                            row.col(|ui| cell(ui, widgets::small(if it.publisher.is_empty() { "Unknown publisher".to_string() } else { it.publisher.clone() })));
                            row.col(|ui| cell(ui, widgets::small(&it.command)));
                            row.col(|ui| cell(ui, widgets::small(it.location)));
                            if row.response().clicked() {
                                let k = key(it);
                                self.selected = if self.selected.as_ref() == Some(&k) { None } else { Some(k) };
                            }
                        });
                    });
            });
        });
    }

    fn detail(&mut self, ui: &mut Ui, it: &StartupItem) {
        widgets::card(ui, |ui| {
            let st = if it.enabled { (Status::Ok, "Enabled") } else { (Status::Idle, "Disabled") };
            widgets::card_header(ui, "rocket", &it.name, Some(st));
            widgets::kv_grid(
                ui,
                "startup_detail",
                &[
                    ("Publisher", util::or_dash(&it.publisher)),
                    ("Program", if it.target_exists { it.target.clone() } else { format!("{} (not found)", it.target) }),
                    ("Command", util::or_dash(&it.command)),
                    ("Location", it.location.to_string()),
                    ("Comes from", it.source.clone()),
                ],
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if it.enabled {
                    if widgets::danger_button(ui, "Disable…").clicked() {
                        self.ask(it, false);
                    }
                } else if widgets::primary_button(ui, "Enable…").clicked() {
                    self.ask(it, true);
                }
                if it.target_exists && widgets::button(ui, "📁 Show file").clicked() {
                    util::launch("explorer.exe", &format!("/select,\"{}\"", it.target));
                }
                if widgets::button(ui, "🔍 Search online").clicked() {
                    let file = std::path::Path::new(&it.target).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                    util::open(&web_search_url(&format!("{} {} startup", it.name, file)));
                }
            });
            if it.approved.machine && !util::is_elevated() {
                ui.label(widgets::faint("This item is for all users: changing it needs administrator rights."));
            }
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.list.ensure(&ctx, startup::items);

        if widgets::confirm_dialog(&ctx, &mut self.confirm).as_deref() == Some("toggle") {
            if let Some((it, enable)) = self.pending.take() {
                match startup::set_enabled(&it.approved, enable) {
                    Ok(()) => cx.toast(Status::Ok, format!("{} {}.", it.name, if enable { "will start with Windows" } else { "will no longer start with Windows" })),
                    Err(e) => cx.toast(Status::Crit, format!("{}: {e}", it.name)),
                }
                self.list.reload(&ctx, startup::items);
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        ui.horizontal(|ui| {
            if self.list.is_loading() {
                widgets::spinner(ui);
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.list.reload(&ctx, startup::items);
            }
            if widgets::button(ui, "Task Manager").clicked() {
                util::launch("taskmgr.exe", "/0 /startup");
            }
            if widgets::button(ui, "Startup apps settings").clicked() {
                util::open("ms-settings:startupapps");
            }
        });
        ui.add_space(8.0);

        if let Some(e) = self.list.error() {
            widgets::error_box(ui, e);
            return;
        }
        let Some(list) = self.list.get().cloned() else {
            widgets::loading(ui, "Reading startup items…");
            return;
        };

        let enabled = list.iter().filter(|i| i.enabled).count();
        let unknown = list.iter().filter(|i| i.enabled && i.publisher.is_empty()).count();
        let missing = list.iter().filter(|i| !i.target_exists).count();
        let status = match enabled {
            0..=8 => (Status::Ok, format!("{enabled} enabled")),
            9..=15 => (Status::Warn, format!("{enabled} enabled — quite a lot")),
            _ => (Status::Crit, format!("{enabled} enabled — slows start-up")),
        };
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "rocket", "Starts with Windows", Some((status.0, &status.1)));
            super::events::stat_row(
                ui,
                &[
                    ("Items", list.len().to_string()),
                    ("Enabled", enabled.to_string()),
                    ("Disabled", (list.len() - enabled).to_string()),
                    ("Unknown publisher", unknown.to_string()),
                    ("File missing", missing.to_string()),
                ],
            );
            ui.label(widgets::faint("Covers the Run keys and Startup folders (what Task Manager lists). Scheduled tasks are not listed; services that start at boot are on the Windows Services page."));
        });
        ui.add_space(8.0);
        self.table(ui, &list);
        if let Some(it) = self.selected.as_ref().and_then(|k| list.iter().find(|i| &key(i) == k)).cloned() {
            ui.add_space(8.0);
            self.detail(ui, &it);
        } else if !list.is_empty() {
            ui.add_space(4.0);
            ui.label(widgets::faint("Click an item to enable or disable it."));
        }
    }
}
