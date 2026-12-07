// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Applications: installed programs with size, age and publisher; uninstall only behind a confirmation.

use super::{Cx, Page as PageTrait};
use crate::collect::apps::{self, AppInfo};
use crate::collect::drivers::web_search_url;
use crate::theme::p;
use crate::util::{self, Loadable, fmt_bytes};
use crate::widgets::{self, Confirm, Status};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Name,
    Size,
    Newest,
    Oldest,
}

pub struct Page {
    list: Loadable<Vec<AppInfo>>,
    sort: Sort,
    search: String,
    /// Selected registry key path.
    selected: Option<String>,
    confirm: Option<Confirm>,
    pending: Option<AppInfo>,
}

impl Default for Page {
    fn default() -> Self {
        Self { list: Loadable::default(), sort: Sort::Name, search: String::new(), selected: None, confirm: None, pending: None }
    }
}

fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

fn date_text(a: &AppInfo) -> String {
    a.install_date.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_else(|| "—".into())
}

fn size_text(a: &AppInfo) -> String {
    a.size_bytes.map(fmt_bytes).unwrap_or_else(|| "—".into())
}

impl Page {
    fn uninstall(&mut self, cx: &mut Cx, a: &AppInfo) {
        let (prog, params) = apps::split_command(&a.uninstall);
        if prog.is_empty() || !util::launch(&prog, &params) {
            cx.toast(Status::Crit, format!("The uninstaller of {} could not be started.", a.name));
        } else {
            cx.toast(Status::Info, format!("The uninstaller of {} was started — follow its window. Press Refresh afterwards.", a.name));
        }
    }

    fn table(&mut self, ui: &mut Ui, list: &[AppInfo]) {
        let q = self.search.trim().to_lowercase();
        let mut rows: Vec<&AppInfo> = list.iter().filter(|a| q.is_empty() || format!("{} {} {}", a.name, a.publisher, a.version).to_lowercase().contains(&q)).collect();
        match self.sort {
            Sort::Name => {}
            Sort::Size => rows.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes)),
            Sort::Newest => rows.sort_by(|a, b| b.install_date.cmp(&a.install_date)),
            Sort::Oldest => rows.sort_by_key(|a| a.install_date.unwrap_or(chrono::NaiveDate::MAX)),
        }
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::segmented(ui, &mut self.sort, &[(Sort::Name, "Name"), (Sort::Size, "Largest"), (Sort::Newest, "Newest"), (Sort::Oldest, "Oldest")]);
                ui.label(widgets::small(format!("{} shown", rows.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::search_field(ui, &mut self.search, "Search name, publisher", 240.0);
                });
            });
            ui.add_space(4.0);
            if rows.is_empty() {
                ui.label(widgets::dim("No application matches."));
                return;
            }
            let height = (ui.ctx().content_rect().height() - 400.0).clamp(220.0, 600.0);
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("apps_table")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .vscroll(true)
                    .max_scroll_height(height)
                    .min_scrolled_height(height.min(200.0))
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::remainder().at_least(200.0).clip(true))
                    .column(Column::initial(220.0).clip(true).resizable(true))
                    .column(Column::exact(130.0))
                    .column(Column::exact(96.0))
                    .column(Column::exact(84.0))
                    .header(22.0, |mut h| {
                        for t in ["Name", "Publisher", "Version", "Installed", "Size"] {
                            h.col(|ui| widgets::th(ui, t));
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, rows.len(), |mut row| {
                            let a = rows[row.index()];
                            row.set_selected(self.selected.as_deref() == Some(a.key_path.as_str()));
                            row.col(|ui| cell(ui, RichText::new(&a.name).color(p().text)));
                            row.col(|ui| cell(ui, widgets::small(util::or_dash(&a.publisher))));
                            row.col(|ui| cell(ui, widgets::small(util::or_dash(&a.version))));
                            row.col(|ui| cell(ui, widgets::small(date_text(a))));
                            row.col(|ui| {
                                let big = a.size_bytes.unwrap_or(0) >= 1 << 30;
                                cell(ui, RichText::new(size_text(a)).size(12.5).color(if big { p().warn } else { p().text_dim }));
                            });
                            if row.response().clicked() {
                                self.selected = if self.selected.as_deref() == Some(a.key_path.as_str()) { None } else { Some(a.key_path.clone()) };
                            }
                        });
                    });
            });
        });
    }

    fn detail(&mut self, ui: &mut Ui, a: &AppInfo, cx: &mut Cx) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "📦", &a.name, Some((Status::Info, a.scope)));
            widgets::kv_grid(
                ui,
                "app_detail",
                &[
                    ("Publisher", util::or_dash(&a.publisher)),
                    ("Version", util::or_dash(&a.version)),
                    ("Installed", date_text(a)),
                    ("Size (as reported)", size_text(a)),
                    ("Folder", util::or_dash(&a.install_location)),
                    ("Uninstall command", util::or_dash(&a.uninstall)),
                    ("Installed for", if a.hive == "HKLM" { "All users".into() } else { "This user".into() }),
                    ("Registry", a.key_path.clone()),
                ],
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if !a.uninstall.is_empty() {
                    if widgets::danger_button(ui, "🗑 Uninstall…").clicked() {
                        self.confirm = Some(Confirm::new(
                            "uninstall",
                            "Uninstall application",
                            format!("Start the uninstaller of \"{}\"?\n\nThe program's own uninstaller opens; it may ask for administrator rights and remove the program's files and settings.", a.name),
                            "Uninstall",
                        ));
                        self.pending = Some(a.clone());
                    }
                } else {
                    ui.label(widgets::faint("No uninstaller registered."));
                }
                if !a.install_location.is_empty() && std::path::Path::new(&a.install_location).is_dir() && widgets::button(ui, "📁 Open folder").clicked() {
                    util::open(&a.install_location);
                }
                if widgets::button(ui, "🔍 Search online").clicked() {
                    util::open(&web_search_url(&format!("{} {}", a.name, a.publisher)));
                }
                if widgets::button(ui, "📋 Copy").clicked() {
                    ui.ctx().copy_text(format!("{} {} — {}", a.name, a.version, a.publisher));
                    cx.toast(Status::Ok, "Copied.");
                }
            });
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.list.ensure(&ctx, apps::installed);

        if widgets::confirm_dialog(&ctx, &mut self.confirm).as_deref() == Some("uninstall") {
            if let Some(a) = self.pending.take() {
                self.uninstall(cx, &a);
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        ui.horizontal(|ui| {
            if self.list.is_loading() {
                ui.spinner();
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.list.reload(&ctx, apps::installed);
            }
            if widgets::button(ui, "Apps & features").clicked() {
                util::open("ms-settings:appsfeatures");
            }
            if widgets::button(ui, "Programs and Features").clicked() {
                util::launch("control.exe", "appwiz.cpl");
            }
        });
        ui.add_space(8.0);

        if let Some(e) = self.list.error() {
            widgets::error_box(ui, e);
            return;
        }
        let Some(list) = self.list.get().cloned() else {
            widgets::loading(ui, "Reading installed applications…");
            return;
        };

        let total: u64 = list.iter().filter_map(|a| a.size_bytes).sum();
        let today = chrono::Local::now().date_naive();
        let recent = list.iter().filter(|a| a.install_date.is_some_and(|d| (today - d).num_days() <= 30)).count();
        let publishers = list.iter().map(|a| a.publisher.to_lowercase()).filter(|s| !s.is_empty()).collect::<std::collections::HashSet<_>>().len();
        let largest = list.iter().max_by_key(|a| a.size_bytes.unwrap_or(0)).filter(|a| a.size_bytes.is_some());
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "📦", "Installed applications", Some((Status::Info, &format!("{} programs", list.len()))));
            super::events::stat_row(
                ui,
                &[
                    ("Programs", list.len().to_string()),
                    ("Total size (reported)", fmt_bytes(total)),
                    ("Installed in 30 days", recent.to_string()),
                    ("Publishers", publishers.to_string()),
                    ("Largest", largest.map(|a| format!("{} ({})", a.name, size_text(a))).unwrap_or_else(|| "—".into())),
                ],
            );
            ui.label(widgets::faint("Sizes are what each installer reported; some programs report none."));
        });
        ui.add_space(8.0);
        self.table(ui, &list);
        if let Some(a) = self.selected.as_ref().and_then(|k| list.iter().find(|a| &a.key_path == k)).cloned() {
            ui.add_space(8.0);
            self.detail(ui, &a, cx);
        }
    }
}
