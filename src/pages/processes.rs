// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Process Monitor: what is running now, refreshed every 2 s while the page is open; ending a process only behind a
//! confirmation and never for the processes Windows needs.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::web_search_url;
use crate::collect::processes::{self, Monitor, ProcRow};
use crate::theme::p;
use crate::util::{self, Job, fmt_bytes, fmt_duration, fmt_rate};
use crate::widgets::{self, Confirm, Status};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Cpu,
    Memory,
    Disk,
    Name,
}

pub struct Page {
    monitor: Monitor,
    sort: Sort,
    search: String,
    /// Selected (pid, name).
    selected: Option<(u32, String)>,
    confirm: Option<Confirm>,
    pending: Option<(u32, String)>,
    job: Option<(Job<Result<(), String>>, String)>,
}

impl Default for Page {
    fn default() -> Self {
        Self { monitor: Monitor::default(), sort: Sort::Cpu, search: String::new(), selected: None, confirm: None, pending: None, job: None }
    }
}

fn cell(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

fn cpu_color(v: f32) -> egui::Color32 {
    match Status::from_level(v, 25.0, 60.0) {
        Status::Ok => p().text_dim,
        s => s.color(),
    }
}

impl Page {
    fn poll_job(&mut self, cx: &mut Cx) {
        let done = self.job.as_ref().and_then(|(j, _)| j.take());
        if let Some(r) = done {
            let (_, name) = self.job.take().expect("job present");
            match r {
                Ok(()) => {
                    cx.toast(Status::Ok, format!("{name} was ended."));
                    self.selected = None;
                }
                Err(e) => cx.toast(Status::Crit, format!("{name}: {e}")),
            }
        }
    }

    fn table(&mut self, ui: &mut Ui, rows_all: &[ProcRow]) {
        let q = self.search.trim().to_lowercase();
        let mut rows: Vec<&ProcRow> = rows_all.iter().filter(|r| q.is_empty() || format!("{} {} {}", r.name, r.pid, r.exe).to_lowercase().contains(&q)).collect();
        match self.sort {
            Sort::Cpu => rows.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem))),
            Sort::Memory => rows.sort_by(|a, b| b.mem.cmp(&a.mem)),
            Sort::Disk => rows.sort_by(|a, b| (b.read_rate + b.write_rate).total_cmp(&(a.read_rate + a.write_rate))),
            Sort::Name => rows.sort_by_key(|r| r.name.to_lowercase()),
        }
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::segmented(ui, &mut self.sort, &[(Sort::Cpu, "CPU"), (Sort::Memory, "Memory"), (Sort::Disk, "Disk"), (Sort::Name, "Name")]);
                ui.label(widgets::small(format!("{} shown · updates every 2 s", rows.len())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::search_field(ui, &mut self.search, "Search name, PID, path", 240.0);
                });
            });
            ui.add_space(4.0);
            if rows.is_empty() {
                ui.label(widgets::dim("No process matches."));
                return;
            }
            let height = (ui.ctx().content_rect().height() - 400.0).clamp(220.0, 600.0);
            ui.scope(|ui| {
                ui.style_mut().interaction.selectable_labels = false;
                TableBuilder::new(ui)
                    .id_salt("proc_table")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .vscroll(true)
                    .max_scroll_height(height)
                    .min_scrolled_height(height.min(200.0))
                    .auto_shrink([false, true])
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(220.0).at_least(120.0).clip(true).resizable(true))
                    .column(Column::exact(64.0))
                    .column(Column::exact(120.0))
                    .column(Column::exact(96.0))
                    .column(Column::exact(110.0))
                    .column(Column::remainder().clip(true))
                    .header(22.0, |mut h| {
                        for t in ["Name", "PID", "CPU", "Memory", "Disk", "Path"] {
                            h.col(|ui| widgets::th(ui, t));
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, rows.len(), |mut row| {
                            let r = rows[row.index()];
                            row.set_selected(self.selected.as_ref().is_some_and(|(pid, _)| *pid == r.pid));
                            row.col(|ui| cell(ui, RichText::new(&r.name).color(p().text)));
                            row.col(|ui| cell(ui, widgets::small(r.pid.to_string())));
                            row.col(|ui| {
                                widgets::bar(ui, 46.0, 6.0, r.cpu / 100.0, cpu_color(r.cpu).gamma_multiply(if r.cpu < 1.0 { 0.5 } else { 1.0 }));
                                cell(ui, RichText::new(format!("{:.1} %", r.cpu)).size(12.5).color(cpu_color(r.cpu)));
                            });
                            row.col(|ui| cell(ui, RichText::new(fmt_bytes(r.mem)).size(12.5).color(if r.mem >= 1 << 30 { p().warn } else { p().text_dim })));
                            row.col(|ui| {
                                let d = r.read_rate + r.write_rate;
                                cell(ui, widgets::small(if d < 1.0 { "0 B/s".to_string() } else { fmt_rate(d) }));
                            });
                            row.col(|ui| cell(ui, widgets::faint(if r.exe.is_empty() { "—".to_string() } else { r.exe.clone() })));
                            if row.response().clicked() {
                                let k = (r.pid, r.name.clone());
                                self.selected = if self.selected.as_ref() == Some(&k) { None } else { Some(k) };
                            }
                        });
                    });
            });
        });
    }

    fn detail(&mut self, ui: &mut Ui, r: &ProcRow) {
        widgets::card(ui, |ui| {
            let protected = processes::is_protected(&r.name);
            widgets::card_header(ui, "app_generic", &r.name, Some(if protected { (Status::Info, "Windows process") } else { (Status::Ok, "Running") }));
            widgets::kv_grid(
                ui,
                "proc_detail",
                &[
                    ("Process ID", r.pid.to_string()),
                    ("Parent ID", util::opt(r.parent)),
                    ("Program", util::or_dash(&r.exe)),
                    ("Running for", fmt_duration(r.run_secs)),
                    ("CPU", format!("{:.1} %", r.cpu)),
                    ("Memory", fmt_bytes(r.mem)),
                    ("Disk read / write", format!("{} / {}", fmt_rate(r.read_rate), fmt_rate(r.write_rate))),
                ],
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if self.job.is_some() {
                    widgets::spinner(ui);
                } else if !protected && widgets::danger_button(ui, "End process…").clicked() {
                    self.confirm = Some(Confirm::new(
                        "kill",
                        "End process",
                        format!("End {} (PID {})?\n\nUnsaved work in it is lost. Programs usually restart cleanly the next time you open them.", r.name, r.pid),
                        "End process",
                    ));
                    self.pending = Some((r.pid, r.name.clone()));
                }
                if !r.exe.is_empty() && widgets::button(ui, "📁 Show file").clicked() {
                    util::launch("explorer.exe", &format!("/select,\"{}\"", r.exe));
                }
                if widgets::button(ui, "🔍 Search online").clicked() {
                    util::open(&web_search_url(&format!("{} process", r.name)));
                }
            });
            if protected {
                ui.label(widgets::faint("Windows needs this process; it cannot be ended from here."));
            }
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.monitor.keep_alive(&ctx);
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
        self.poll_job(cx);

        if widgets::confirm_dialog(&ctx, &mut self.confirm).as_deref() == Some("kill") {
            if let Some((pid, name)) = self.pending.take() {
                let n = name.clone();
                self.job = Some((Job::spawn(&ctx, move |_| processes::kill(pid, &n)), name));
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        let snap = self.monitor.snapshot();
        if let Some(e) = &snap.error {
            widgets::error_box(ui, e);
            return;
        }
        if snap.taken.is_none() {
            widgets::loading(ui, "Measuring processes…");
            return;
        }
        let total_cpu: f32 = snap.rows.iter().map(|r| r.cpu).sum::<f32>().min(100.0);
        let top = snap.rows.iter().max_by(|a, b| a.cpu.total_cmp(&b.cpu));
        let heavy = snap.rows.iter().max_by_key(|r| r.mem);
        widgets::card(ui, |ui| {
            let st = Status::from_level(total_cpu, 60.0, 90.0);
            widgets::card_header(ui, "pulse", "Running now", Some((st, &format!("CPU {total_cpu:.0} %"))));
            super::events::stat_row(
                ui,
                &[
                    ("Processes", snap.rows.len().to_string()),
                    ("Processor use", format!("{total_cpu:.0} %")),
                    ("Memory in use", if snap.total_mem > 0 { format!("{} of {}", fmt_bytes(snap.used_mem), fmt_bytes(snap.total_mem)) } else { "—".into() }),
                    ("Busiest", top.filter(|r| r.cpu >= 0.5).map(|r| format!("{} ({:.0} %)", r.name, r.cpu)).unwrap_or_else(|| "—".into())),
                    ("Most memory", heavy.map(|r| format!("{} ({})", r.name, fmt_bytes(r.mem))).unwrap_or_else(|| "—".into())),
                ],
            );
        });
        ui.add_space(8.0);
        self.table(ui, &snap.rows);
        let sel = self.selected.as_ref().and_then(|(pid, name)| snap.rows.iter().find(|r| r.pid == *pid && &r.name == name)).cloned();
        if let Some(r) = sel {
            ui.add_space(8.0);
            self.detail(ui, &r);
        } else if self.selected.is_some() && self.job.is_none() {
            ui.add_space(8.0);
            ui.label(widgets::dim("The selected process has ended."));
        }
    }
}
