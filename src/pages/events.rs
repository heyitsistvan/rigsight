// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Event Viewer: recent errors and warnings from the System and Application logs, with plain-language explanations.

use super::{Cx, Page as PageTrait, PageId};
use crate::collect::drivers::web_search_url;
use crate::collect::events::{self, EventItem, EventScan, Severity};
use crate::theme::p;
use crate::util::{self, Job, Loadable};
use crate::widgets::{self, Status};
use chrono::{DateTime, Local};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LogSel {
    Both,
    System,
    Application,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LevelSel {
    Critical,
    Errors,
    Warnings,
}

/// Events with the same source and ID, for the "most frequent" list.
struct Group {
    provider: String,
    id: u32,
    count: usize,
    last: DateTime<Local>,
    first_index: usize,
}

pub struct Page {
    log: LogSel,
    level: LevelSel,
    days: u32,
    job: Option<Job<EventScan>>,
    scan: Option<EventScan>,
    shutdowns: Loadable<Vec<DateTime<Local>>>,
    /// Uncapped totals (errors, warnings) in System + Application.
    totals: Loadable<(usize, usize)>,
    /// Blue screens on record, for the link to the BSOD page.
    crashes: Loadable<usize>,
    search: String,
    /// Index into `scan.items`.
    selected: Option<usize>,
    /// Show only one source + ID.
    group: Option<(String, u32)>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            log: LogSel::Both,
            level: LevelSel::Warnings,
            days: 7,
            job: None,
            scan: None,
            shutdowns: Loadable::default(),
            totals: Loadable::default(),
            crashes: Loadable::default(),
            search: String::new(),
            selected: None,
            group: None,
        }
    }
}

pub fn severity_status(s: Severity) -> (Status, &'static str) {
    match s {
        Severity::Serious => (Status::Crit, "Serious"),
        Severity::Watch => (Status::Warn, "Worth a look"),
        Severity::Routine => (Status::Ok, "Usually harmless"),
    }
}

fn level_status(level: u8) -> Status {
    match level {
        1 | 2 => Status::Crit,
        3 => Status::Warn,
        _ => Status::Info,
    }
}

fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

impl Page {
    fn start(&mut self, ctx: &egui::Context) {
        if let Some(j) = self.job.take() {
            j.cancel();
        }
        let logs: Vec<&'static str> = match self.log {
            LogSel::Both => vec!["System", "Application"],
            LogSel::System => vec!["System"],
            LogSel::Application => vec!["Application"],
        };
        let level = match self.level {
            LevelSel::Critical => 1,
            LevelSel::Errors => 2,
            LevelSel::Warnings => 3,
        };
        let days = self.days;
        self.job = Some(Job::spawn(ctx, move |jc| events::recent(&logs, days, level, 1500, &|f, m| jc.progress(f, m), &|| jc.cancelled())));
        self.shutdowns = Loadable::default();
        self.shutdowns.ensure(ctx, move || events::unexpected_shutdowns(days));
        self.totals = Loadable::default();
        self.totals.ensure(ctx, move || events::recent_counts(days));
        self.crashes.ensure(ctx, || crate::collect::crashes::list().map(|v| v.len()));
        self.selected = None;
        self.group = None;
    }

    fn controls(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            let mut changed = widgets::segmented(ui, &mut self.log, &[(LogSel::Both, "All logs"), (LogSel::System, "System"), (LogSel::Application, "Application")]);
            changed |= widgets::segmented(ui, &mut self.level, &[(LevelSel::Critical, "Critical"), (LevelSel::Errors, "Errors"), (LevelSel::Warnings, "Errors + warnings")]);
            changed |= widgets::segmented(ui, &mut self.days, &[(1, "24 hours"), (7, "7 days"), (30, "30 days")]);
            if changed {
                self.start(&ctx);
            }
            if self.job.is_some() {
                widgets::spinner(ui);
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.start(&ctx);
            }
            if widgets::button(ui, "Open Windows Event Viewer").clicked() {
                util::launch("eventvwr.msc", "");
            }
        });
    }

    fn summary(&mut self, ui: &mut Ui, scan: &EventScan, nav: &mut Option<PageId>) {
        let items = &scan.items;
        let crit = items.iter().filter(|e| e.level == 1).count();
        let errs = items.iter().filter(|e| e.level == 2).count();
        let warns = items.iter().filter(|e| e.level == 3).count();
        let explained = items.iter().filter(|e| e.known.is_some()).count();
        let serious = items.iter().filter(|e| e.known.is_some_and(|k| k.severity == Severity::Serious)).count();
        let shutdowns = match (self.shutdowns.get(), self.shutdowns.error()) {
            (Some(v), _) => v.len().to_string(),
            (None, Some(_)) => "—".into(),
            _ => "…".into(),
        };
        let status = if serious > 0 {
            (Status::Crit, format!("{serious} serious"))
        } else if crit + errs > 0 {
            (Status::Warn, format!("{} errors", crit + errs))
        } else {
            (Status::Ok, "No errors".to_string())
        };
        let period = match scan.days {
            1 => "the last 24 hours".to_string(),
            d => format!("the last {d} days"),
        };
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "document_text", &format!("Events in {period}"), Some((status.0, &status.1)));
            stat_row(
                ui,
                &[
                    ("Critical", crit.to_string()),
                    ("Errors", errs.to_string()),
                    ("Warnings", warns.to_string()),
                    ("Explained", format!("{explained} of {}", items.len())),
                    ("Unexpected shutdowns", shutdowns),
                ],
            );
            if let Some(last) = self.shutdowns.get().and_then(|v| v.first()) {
                ui.label(widgets::faint(format!("Last unexpected shutdown: {} — see the BSOD / Crash page for blue screens.", last.format("%Y-%m-%d %H:%M"))));
            }
            if let Some((e, w)) = self.totals.get() {
                ui.label(widgets::faint(format!("System + Application logs in this period: {e} errors, {w} warnings in total.")));
            }
            if scan.truncated {
                ui.label(widgets::faint("Only the newest 1500 events per log are listed."));
            }
            if let Some(n) = self.crashes.get().copied().filter(|n| *n > 0) {
                ui.horizontal(|ui| {
                    widgets::status_text(ui, Status::Crit, &format!("{n} blue screen(s) on record"));
                    if ui.link("Open BSOD / Crash ›").clicked() {
                        *nav = Some(PageId::Crashes);
                    }
                });
            }
        });
    }

    fn groups(&mut self, ui: &mut Ui, scan: &EventScan) {
        let mut map: HashMap<(String, u32), Group> = HashMap::new();
        for (i, e) in scan.items.iter().enumerate() {
            let g = map.entry((e.provider.clone(), e.id)).or_insert(Group { provider: e.provider.clone(), id: e.id, count: 0, last: e.time, first_index: i });
            g.count += 1;
        }
        let mut groups: Vec<Group> = map.into_values().collect();
        let serious = |g: &Group| scan.items[g.first_index].known.is_some_and(|k| k.severity == Severity::Serious);
        groups.sort_by(|a, b| serious(b).cmp(&serious(a)).then(b.count.cmp(&a.count)));
        if groups.is_empty() {
            return;
        }
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "list", "Most frequent", Some((Status::Info, &format!("{} kinds", groups.len()))));
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("ev_groups")
                    .vscroll(false)
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(128.0))
                    .column(Column::remainder().clip(true))
                    .column(Column::exact(64.0))
                    .column(Column::exact(104.0))
                    .column(Column::exact(64.0))
                    .body(|mut body| {
                        for g in groups.iter().take(8) {
                            let it = &scan.items[g.first_index];
                            body.row(40.0, |mut row| {
                                row.col(|ui| {
                                    let (st, t) = it.known.map(|k| severity_status(k.severity)).unwrap_or((Status::Idle, "Not explained"));
                                    widgets::pill(ui, st, t);
                                });
                                row.col(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        cell(ui, widgets::strong(it.summary()));
                                        cell(ui, widgets::faint(format!("{} · ID {}", g.provider, g.id)));
                                    });
                                });
                                row.col(|ui| cell(ui, RichText::new(format!("× {}", g.count)).font(crate::theme::bold(13.0)).color(p().text)));
                                row.col(|ui| cell(ui, widgets::small(format!("last {}", g.last.format("%m-%d %H:%M")))));
                                row.col(|ui| {
                                    if widgets::button(ui, "Show").on_hover_text("List only these events").clicked() {
                                        self.group = Some((g.provider.clone(), g.id));
                                        self.selected = Some(g.first_index);
                                    }
                                });
                            });
                        }
                    });
            });
        });
    }

    fn table(&mut self, ui: &mut Ui, scan: &EventScan) {
        let q = self.search.trim().to_lowercase();
        let rows: Vec<usize> = scan
            .items
            .iter()
            .enumerate()
            .filter(|(_, e)| self.group.as_ref().is_none_or(|(p, id)| &e.provider == p && e.id == *id))
            .filter(|(_, e)| q.is_empty() || e.hay.contains(&q))
            .map(|(i, _)| i)
            .collect();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Events").font(crate::theme::bold(16.0)).color(p().text));
                ui.label(widgets::small(format!("{} shown", rows.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::search_field(ui, &mut self.search, "Search source, ID, text", 240.0);
                    if let Some((prov, id)) = self.group.clone() {
                        if widgets::button(ui, &format!("✖ {prov} {id}")).on_hover_text("Show all events again").clicked() {
                            self.group = None;
                        }
                    }
                });
            });
            ui.add_space(4.0);
            if rows.is_empty() {
                ui.label(widgets::dim("No events match."));
                return;
            }
            let height = (ui.ctx().content_rect().height() - 380.0).clamp(220.0, 520.0);
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("events_table")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .vscroll(true)
                    .max_scroll_height(height)
                    .min_scrolled_height(height.min(200.0))
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(118.0))
                    .column(Column::exact(86.0))
                    .column(Column::initial(190.0).at_least(80.0).clip(true).resizable(true))
                    .column(Column::exact(56.0))
                    .column(Column::remainder().clip(true))
                    .header(22.0, |mut h| {
                        for t in ["Time", "Level", "Source", "ID", "Summary"] {
                            h.col(|ui| widgets::th(ui, t));
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, rows.len(), |mut row| {
                            let i = rows[row.index()];
                            let e = &scan.items[i];
                            row.set_selected(self.selected == Some(i));
                            row.col(|ui| cell(ui, widgets::small(e.time.format("%Y-%m-%d %H:%M").to_string())));
                            row.col(|ui| {
                                let st = level_status(e.level);
                                cell(ui, RichText::new(format!("{} {}", st.icon(), e.level_name())).color(st.color()).size(12.5));
                            });
                            row.col(|ui| cell(ui, RichText::new(short_provider(&e.provider)).color(p().text)));
                            row.col(|ui| cell(ui, RichText::new(e.id.to_string()).color(p().text_dim)));
                            row.col(|ui| {
                                if let Some(k) = e.known {
                                    let (st, _) = severity_status(k.severity);
                                    widgets::dot(ui, st.color());
                                }
                                cell(ui, RichText::new(e.summary()).color(p().text));
                            });
                            if row.response().clicked() {
                                self.selected = if self.selected == Some(i) { None } else { Some(i) };
                            }
                        });
                    });
            });
        });
    }

    fn detail(&mut self, ui: &mut Ui, e: &EventItem, cx: &mut Cx) {
        widgets::card(ui, |ui| {
            let st = level_status(e.level);
            widgets::card_header(ui, st.icon(), &e.summary(), Some((st, e.level_name())));
            widgets::kv_grid(
                ui,
                "ev_detail",
                &[
                    ("Time", e.time.format("%Y-%m-%d %H:%M:%S").to_string()),
                    ("Log", e.log.clone()),
                    ("Source", e.provider.clone()),
                    ("Event ID", e.id.to_string()),
                ],
            );
            ui.add_space(6.0);
            match e.known {
                Some(k) => {
                    let (sst, stext) = severity_status(k.severity);
                    ui.horizontal(|ui| {
                        ui.label(widgets::strong("What it means"));
                        widgets::pill(ui, sst, stext);
                    });
                    ui.label(RichText::new(k.meaning).color(p().text));
                    if !k.steps.is_empty() {
                        ui.add_space(4.0);
                        ui.label(widgets::strong("What to do"));
                        for (n, s) in k.steps.iter().enumerate() {
                            ui.label(RichText::new(format!("{}. {s}", n + 1)).color(p().text));
                        }
                    }
                    if let Some(pg) = k.page.and_then(PageId::from_slug) {
                        ui.add_space(4.0);
                        if widgets::primary_button(ui, &format!("Open {} ›", pg.title())).clicked() {
                            *cx.nav = Some(pg);
                        }
                    }
                }
                None => widgets::note(ui, Status::Info, "There is no plain-language explanation for this event yet. The message below is the one Windows records."),
            }
            ui.add_space(6.0);
            ui.label(widgets::strong("Message"));
            let text = if !e.message.is_empty() {
                e.message.clone()
            } else if !e.data.is_empty() {
                e.data.join("\n")
            } else {
                "—".to_string()
            };
            egui::ScrollArea::vertical().id_salt("ev_msg").max_height(180.0).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&text).color(p().text).size(13.0)).wrap());
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, "📋 Copy").clicked() {
                    let copy = format!("{} | {} | {} | ID {}\n{}", e.time.format("%Y-%m-%d %H:%M:%S"), e.level_name(), e.provider, e.id, text);
                    ui.ctx().copy_text(copy);
                    cx.toast(Status::Ok, "Event copied to the clipboard.");
                }
                if widgets::button(ui, "🔍 Search online").on_hover_text("Opens a web search for this source and event ID").clicked() {
                    util::open(&web_search_url(&format!("{} event {}", e.provider, e.id)));
                }
            });
        });
    }
}

/// A row of label / value cells under a card header (like `widgets::footer_cells`, but laid out with columns so it
/// stays inside the page's scroll area).
pub(super) fn stat_row(ui: &mut Ui, cells: &[(&str, String)]) {
    widgets::separator(ui);
    ui.columns(cells.len().max(1), |cols| {
        for (col, (label, value)) in cols.iter_mut().zip(cells) {
            widgets::stat(col, label, value);
        }
    });
}

/// "Microsoft-Windows-Kernel-Power" → "Kernel-Power" (the full name is in the details).
fn short_provider(p: &str) -> &str {
    p.strip_prefix("Microsoft-Windows-").unwrap_or(p)
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        if self.job.is_none() && self.scan.is_none() {
            self.start(&ctx);
        }
        if let Some(r) = self.job.as_ref().and_then(|j| j.take()) {
            self.scan = Some(r);
            self.job = None;
        }
        self.shutdowns.poll();
        self.totals.poll();
        self.crashes.poll();

        self.controls(ui);
        ui.add_space(8.0);

        let Some(scan) = self.scan.take() else {
            if let Some(j) = &self.job {
                let (f, m) = j.progress();
                widgets::progress(ui, f, if m.is_empty() { "Reading the event logs…" } else { &m });
            }
            return;
        };
        for e in &scan.errors {
            widgets::note(ui, Status::Warn, &format!("Could not read {e}"));
        }
        self.summary(ui, &scan, cx.nav);
        ui.add_space(8.0);
        self.groups(ui, &scan);
        ui.add_space(8.0);
        self.table(ui, &scan);
        if let Some(e) = self.selected.and_then(|i| scan.items.get(i)) {
            ui.add_space(8.0);
            self.detail(ui, e, cx);
        } else if !scan.items.is_empty() {
            ui.add_space(4.0);
            ui.label(widgets::faint("Click an event for its explanation and full message."));
        }
        self.scan = Some(scan);
    }
}
