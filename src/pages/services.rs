// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Windows Services: every service with its state and start type; automatic services that stopped with an error are
//! listed first. Start / stop / restart only behind a confirmation.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::web_search_url;
use crate::collect::services::{self, Action, ServiceInfo};
use crate::theme::p;
use crate::util::{self, Job, Loadable};
use crate::widgets::{self, Confirm, Status};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Running,
    Stopped,
    Auto,
    Problems,
}

pub struct Page {
    list: Loadable<Vec<ServiceInfo>>,
    filter: Filter,
    search: String,
    /// Selected service name.
    selected: Option<String>,
    confirm: Option<Confirm>,
    pending: Option<(String, String, Action)>,
    job: Option<(Job<Result<(), String>>, String, Action)>,
}

impl Default for Page {
    fn default() -> Self {
        Self { list: Loadable::default(), filter: Filter::All, search: String::new(), selected: None, confirm: None, pending: None, job: None }
    }
}

fn state_status(s: &ServiceInfo) -> Status {
    if s.is_problem() {
        Status::Crit
    } else if s.running() {
        Status::Ok
    } else if s.stopped() {
        Status::Idle
    } else {
        Status::Warn
    }
}

fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

impl Page {
    fn ask(&mut self, s: &ServiceInfo, action: Action) {
        let body = match action {
            Action::Stop => format!(
                "Stop \"{}\" ({})?\n\nPrograms and Windows features that depend on it may stop working until it is started again or the PC restarts.",
                s.display, s.name
            ),
            Action::Start => format!("Start \"{}\" ({})?", s.display, s.name),
            Action::Restart => format!("Restart \"{}\" ({})?\n\nIt is stopped and started again; whatever uses it is interrupted briefly.", s.display, s.name),
        };
        let mut c = Confirm::new(action.verb(), format!("{} service", action.verb()), body, action.verb());
        c.danger = action != Action::Start;
        self.confirm = Some(c);
        self.pending = Some((s.name.clone(), s.display.clone(), action));
    }

    fn poll_job(&mut self, cx: &mut Cx, ctx: &egui::Context) {
        let done = self.job.as_ref().and_then(|(j, _, _)| j.take());
        if let Some(r) = done {
            let (_, display, action) = self.job.take().expect("job present");
            match r {
                Ok(()) => cx.toast(Status::Ok, format!("{} — {} done.", display, action.verb().to_lowercase())),
                Err(e) => cx.toast(Status::Crit, format!("{display}: {e}")),
            }
            self.list.reload(ctx, services::all);
        }
    }

    fn table(&mut self, ui: &mut Ui, list: &[ServiceInfo]) {
        let q = self.search.trim().to_lowercase();
        let rows: Vec<&ServiceInfo> = list
            .iter()
            .filter(|s| match self.filter {
                Filter::All => true,
                Filter::Running => s.running(),
                Filter::Stopped => s.stopped(),
                Filter::Auto => s.start_mode.eq_ignore_ascii_case("Auto"),
                Filter::Problems => s.is_problem(),
            })
            .filter(|s| q.is_empty() || format!("{} {} {}", s.display, s.name, s.description).to_lowercase().contains(&q))
            .collect();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::segmented(
                    ui,
                    &mut self.filter,
                    &[(Filter::All, "All"), (Filter::Running, "Running"), (Filter::Stopped, "Stopped"), (Filter::Auto, "Automatic"), (Filter::Problems, "Problems")],
                );
                ui.label(widgets::small(format!("{} shown", rows.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::search_field(ui, &mut self.search, "Search name or description", 240.0);
                });
            });
            ui.add_space(4.0);
            if rows.is_empty() {
                ui.label(widgets::dim("No service matches."));
                return;
            }
            let height = (ui.ctx().content_rect().height() - 420.0).clamp(220.0, 560.0);
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("services_table")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .vscroll(true)
                    .max_scroll_height(height)
                    .min_scrolled_height(height.min(200.0))
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::remainder().at_least(180.0).clip(true))
                    .column(Column::initial(170.0).clip(true).resizable(true))
                    .column(Column::exact(110.0))
                    .column(Column::exact(150.0))
                    .column(Column::exact(64.0))
                    .header(22.0, |mut h| {
                        for t in ["Service", "Name", "State", "Start type", "PID"] {
                            h.col(|ui| widgets::th(ui, t));
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, rows.len(), |mut row| {
                            let s = rows[row.index()];
                            row.set_selected(self.selected.as_deref() == Some(s.name.as_str()));
                            row.col(|ui| cell(ui, RichText::new(&s.display).color(p().text)));
                            row.col(|ui| cell(ui, widgets::small(&s.name)));
                            row.col(|ui| {
                                let st = state_status(s);
                                widgets::dot(ui, st.color());
                                cell(ui, RichText::new(if s.is_problem() { "Failed" } else { s.state.as_str() }).color(st.color()).size(12.5));
                            });
                            row.col(|ui| cell(ui, widgets::small(s.start_label())));
                            row.col(|ui| cell(ui, widgets::small(if s.pid > 0 { s.pid.to_string() } else { "—".into() })));
                            if row.response().clicked() {
                                self.selected = if self.selected.as_deref() == Some(s.name.as_str()) { None } else { Some(s.name.clone()) };
                            }
                        });
                    });
            });
        });
    }

    fn detail(&mut self, ui: &mut Ui, s: &ServiceInfo) {
        widgets::card(ui, |ui| {
            let st = state_status(s);
            widgets::card_header(ui, "⚙", &s.display, Some((st, if s.is_problem() { "Failed" } else { s.state.as_str() })));
            if !s.description.trim().is_empty() {
                ui.label(RichText::new(s.description.trim()).color(p().text));
                ui.add_space(4.0);
            }
            widgets::kv_grid(
                ui,
                "svc_detail",
                &[
                    ("Service name", s.name.clone()),
                    ("Start type", s.start_label()),
                    ("State", s.state.clone()),
                    ("Process ID", if s.pid > 0 { s.pid.to_string() } else { "—".into() }),
                    ("Runs as", util::or_dash(&s.account)),
                    ("Last exit", s.exit_text()),
                    ("Program", util::or_dash(&s.path)),
                ],
            );
            ui.add_space(8.0);
            let busy = self.job.is_some();
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                    ui.label(widgets::dim("Working…"));
                    return;
                }
                if !s.running() && !s.start_mode.eq_ignore_ascii_case("Disabled") && widgets::primary_button(ui, "▶ Start").clicked() {
                    self.ask(s, Action::Start);
                }
                if s.running() {
                    if widgets::danger_button(ui, "■ Stop").clicked() {
                        self.ask(s, Action::Stop);
                    }
                    if widgets::button(ui, "⟳ Restart").clicked() {
                        self.ask(s, Action::Restart);
                    }
                }
                if widgets::button(ui, "🔍 Search online").clicked() {
                    util::open(&web_search_url(&format!("Windows service {} {}", s.name, s.display)));
                }
            });
            if s.start_mode.eq_ignore_ascii_case("Disabled") {
                ui.label(widgets::faint("Disabled services cannot be started; change the start type in services.msc first."));
            }
            if !util::is_elevated() {
                ui.label(widgets::faint("Starting and stopping services needs administrator rights."));
            }
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.list.ensure(&ctx, services::all);
        self.poll_job(cx, &ctx);

        if let Some(tag) = widgets::confirm_dialog(&ctx, &mut self.confirm) {
            if let Some((name, display, action)) = self.pending.take().filter(|(_, _, a)| a.verb() == tag) {
                let n = name.clone();
                self.job = Some((Job::spawn(&ctx, move |_| services::control(&n, action)), display, action));
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        ui.horizontal(|ui| {
            if self.list.is_loading() {
                ui.spinner();
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.list.reload(&ctx, services::all);
            }
            if widgets::button(ui, "Open services.msc").clicked() {
                util::launch("services.msc", "");
            }
        });
        ui.add_space(8.0);

        if let Some(e) = self.list.error() {
            widgets::error_box(ui, e);
            return;
        }
        let Some(list) = self.list.get().cloned() else {
            widgets::loading(ui, "Reading services…");
            return;
        };

        let running = list.iter().filter(|s| s.running()).count();
        let auto = list.iter().filter(|s| s.start_mode.eq_ignore_ascii_case("Auto")).count();
        let problems: Vec<&ServiceInfo> = list.iter().filter(|s| s.is_problem()).collect();
        let status = if problems.is_empty() { (Status::Ok, "No failed services".to_string()) } else { (Status::Warn, format!("{} failed", problems.len())) };
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "⚙", "Services", Some((status.0, &status.1)));
            super::events::stat_row(
                ui,
                &[
                    ("Total", list.len().to_string()),
                    ("Running", running.to_string()),
                    ("Automatic", auto.to_string()),
                    ("Disabled", list.iter().filter(|s| s.start_mode.eq_ignore_ascii_case("Disabled")).count().to_string()),
                    ("Failed", problems.len().to_string()),
                ],
            );
            if !problems.is_empty() {
                ui.add_space(6.0);
                ui.label(widgets::strong("Automatic services that stopped with an error"));
                for s in problems.iter().take(8) {
                    ui.horizontal(|ui| {
                        widgets::dot(ui, Status::Crit.color());
                        if ui.add(egui::Label::new(RichText::new(&s.display).color(p().text)).sense(egui::Sense::click())).on_hover_text("Show details").clicked() {
                            self.selected = Some(s.name.clone());
                        }
                        ui.label(widgets::small(s.exit_text()));
                    });
                }
                ui.label(widgets::faint("Some services stop on their own when they have nothing to do; a failed one matters when a feature that needs it is broken."));
            }
        });
        ui.add_space(8.0);
        self.table(ui, &list);
        if let Some(s) = self.selected.as_ref().and_then(|n| list.iter().find(|s| &s.name == n)).cloned() {
            ui.add_space(8.0);
            self.detail(ui, &s);
        }
    }
}
