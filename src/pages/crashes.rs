// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! BSOD / Crash: blue screens from the dump files and the System log, with the likely cause and what to do next.

use super::{Cx, Page as PageTrait, PageId};
use crate::collect::crashes::{self, CrashEntry, CrashScan};
use crate::collect::events;
use crate::logic::bsod;
use crate::theme::p;
use crate::util::{self, Loadable};
use crate::widgets::{self, Status};
use chrono::{DateTime, Local};
use egui::{RichText, Ui};

#[derive(Default)]
pub struct Page {
    scan: Loadable<CrashScan>,
    shutdowns: Loadable<Vec<DateTime<Local>>>,
    selected: usize,
}

fn nav_target(p: bsod::Page) -> PageId {
    match p {
        bsod::Page::Stress => PageId::TempStress,
        bsod::Page::Ram => PageId::Ram,
        bsod::Page::Storage => PageId::Storage,
        bsod::Page::Drivers => PageId::Drivers,
        bsod::Page::Power => PageId::Power,
        bsod::Page::Tools => PageId::Tools,
    }
}

impl Page {
    fn reload(&mut self, ctx: &egui::Context) {
        self.scan.reload(ctx, || Ok(crashes::scan()));
        self.shutdowns.reload(ctx, || events::unexpected_shutdowns(30));
    }

    fn summary(&self, ui: &mut Ui, scan: &CrashScan) {
        let now = Local::now();
        let last30 = scan.entries.iter().filter(|e| (now - e.time).num_days() < 30).count();
        let status = match last30 {
            0 if scan.entries.is_empty() => (Status::Ok, "No blue screens".to_string()),
            0 => (Status::Ok, "None in 30 days".to_string()),
            1 => (Status::Warn, "1 in 30 days".to_string()),
            n => (Status::Crit, format!("{n} in 30 days")),
        };
        let shutdowns = match (self.shutdowns.get(), self.shutdowns.error()) {
            (Some(v), _) => v.len().to_string(),
            (None, Some(_)) => "—".into(),
            _ => "…".into(),
        };
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "dismiss_circle", "Blue screens", Some((status.0, &status.1)));
            super::events::stat_row(
                ui,
                &[
                    ("Recorded", scan.entries.len().to_string()),
                    ("Last 30 days", last30.to_string()),
                    ("Last one", scan.entries.first().map(|e| e.time.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|| "—".into())),
                    ("Unexpected restarts (30 days)", shutdowns),
                ],
            );
            ui.add_space(4.0);
            let s = &scan.settings;
            widgets::kv_grid(
                ui,
                "dump_settings",
                &[
                    ("Dump setting", s.kind_label().to_string()),
                    ("Minidump folder", s.minidump_dir.display().to_string()),
                    ("Memory dump file", s.dump_file.display().to_string()),
                    ("Restart after a crash", util::opt(s.auto_reboot.map(|b| if b { "Yes" } else { "No" }))),
                    ("Dump files read", scan.dumps_read.to_string()),
                ],
            );
            if s.enabled == Some(0) {
                ui.add_space(4.0);
                widgets::note(ui, Status::Warn, "Windows is set to write no crash dump, so the cause of a future blue screen cannot be read. Turn on \"Small memory dump\" in System Properties → Advanced → Startup and Recovery.");
            }
        });
    }

    fn list(&mut self, ui: &mut Ui, scan: &CrashScan) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "list", "Crashes", Some((Status::Info, "newest first")));
            egui::Grid::new("crash_list").num_columns(5).spacing([16.0, 6.0]).striped(true).show(ui, |ui| {
                for t in ["Time", "Code", "Name", "Source", ""] {
                    widgets::th(ui, t);
                }
                ui.end_row();
                for (i, e) in scan.entries.iter().enumerate() {
                    let sel = i == self.selected;
                    let name_text = if sel { RichText::new(&e.bugcheck_name).font(crate::theme::bold(13.5)).color(p().accent) } else { RichText::new(&e.bugcheck_name).color(p().text) };
                    ui.label(RichText::new(e.time.format("%Y-%m-%d %H:%M").to_string()).color(p().text));
                    ui.label(RichText::new(e.code_hex()).monospace().color(p().text_dim));
                    if ui.add(egui::Label::new(name_text).sense(egui::Sense::click()).selectable(false)).clicked() {
                        self.selected = i;
                    }
                    ui.label(widgets::small(&e.source));
                    if !sel && widgets::button(ui, "Details").clicked() {
                        self.selected = i;
                    } else if sel {
                        ui.label(widgets::faint("shown below"));
                    }
                    ui.end_row();
                }
            });
        });
    }

    fn detail(&self, ui: &mut Ui, e: &CrashEntry, cx: &mut Cx) {
        let (_, meaning) = e.bugcheck_code.map(bsod::describe_bugcheck).unwrap_or_else(|| ("Unknown".into(), "The stop code was not recorded."));
        let culprit_kind = e.culprit.as_deref().map(|c| bsod::driver_kind(c).label());
        let advice = bsod::advise(&format!("{} {}", e.bugcheck_name, e.code_hex()), culprit_kind, e.culprit.as_deref(), false);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "error_circle", &e.bugcheck_name, Some((Status::Crit, &e.code_hex())));
            ui.label(RichText::new(meaning).color(p().text));
            ui.add_space(6.0);
            let file = match &e.file {
                Some(f) => match std::fs::metadata(f) {
                    Ok(_) => f.display().to_string(),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => format!("{} (no longer on disk)", f.display()),
                    Err(_) => format!("{} (needs administrator rights)", f.display()),
                },
                None => "—".into(),
            };
            let params = e.params.map(|p| p.iter().map(|v| format!("0x{v:X}")).collect::<Vec<_>>().join(", ")).unwrap_or_else(|| "—".into());
            widgets::kv_grid(
                ui,
                "crash_detail",
                &[
                    ("When", e.time.format("%Y-%m-%d %H:%M:%S").to_string()),
                    ("Stop code", e.code_hex()),
                    ("Parameters", params),
                    ("Suspected driver", util::opt(e.culprit.as_deref())),
                    ("Recorded by", e.source.clone()),
                    ("Dump file", file),
                    ("Dump type", util::opt(e.dump_kind.as_deref())),
                ],
            );
        });
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "wrench", "Likely cause and what to do", Some((Status::Info, advice.area)));
            ui.label(RichText::new(&advice.summary).color(p().text));
            ui.add_space(4.0);
            for (n, s) in advice.steps.iter().enumerate() {
                ui.label(RichText::new(format!("{}. {s}", n + 1)).color(p().text));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if let Some(pg) = advice.page.map(nav_target) {
                    if widgets::primary_button(ui, &format!("Open {} ›", pg.title())).clicked() {
                        *cx.nav = Some(pg);
                    }
                }
                if let Some(f) = e.file.as_ref().filter(|f| f.exists()) {
                    if widgets::button(ui, "Show dump file").clicked() {
                        util::launch("explorer.exe", &format!("/select,\"{}\"", f.display()));
                    }
                }
                if widgets::button(ui, "📋 Copy").clicked() {
                    let text = format!("{} — {} ({})\n{}\n{}", e.time.format("%Y-%m-%d %H:%M"), e.bugcheck_name, e.code_hex(), meaning, advice.steps.join("\n"));
                    ui.ctx().copy_text(text);
                    cx.toast(Status::Ok, "Crash details copied to the clipboard.");
                }
            });
        });
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.scan.ensure(&ctx, || Ok(crashes::scan()));
        self.shutdowns.ensure(&ctx, || events::unexpected_shutdowns(30));
        self.shutdowns.poll();

        ui.horizontal(|ui| {
            if self.scan.is_loading() {
                widgets::spinner(ui);
            } else if widgets::button(ui, "⟳ Refresh").clicked() {
                self.reload(&ctx);
            }
            let dir = self.scan.get().map(|s| s.settings.minidump_dir.clone());
            if let Some(d) = dir {
                if widgets::button(ui, "📁 Open Minidump folder").clicked() && !util::open(&d.display().to_string()) {
                    cx.toast(Status::Warn, "The Minidump folder does not exist yet or cannot be opened.");
                }
            }
            if widgets::button(ui, "Reliability history").on_hover_text("Windows Reliability Monitor").clicked() {
                util::launch("perfmon.exe", "/rel");
            }
            if !util::is_elevated() {
                ui.label(widgets::faint("Run as administrator to read the dump files themselves."));
            }
        });
        ui.add_space(8.0);

        if let Some(e) = self.scan.error() {
            widgets::error_box(ui, e);
            return;
        }
        let Some(scan) = self.scan.get().cloned() else {
            widgets::loading(ui, "Reading dump files and the System log…");
            return;
        };
        for n in &scan.notes {
            widgets::note(ui, Status::Info, n);
        }
        if !scan.notes.is_empty() {
            ui.add_space(6.0);
        }
        self.summary(ui, &scan);
        ui.add_space(8.0);
        if scan.entries.is_empty() {
            widgets::note(
                ui,
                Status::Ok,
                "No blue screen is recorded on this PC. Sudden restarts without a blue screen (power loss, overheating, a held power button) are counted above as unexpected restarts — the Event Viewer page shows them.",
            );
            return;
        }
        self.selected = self.selected.min(scan.entries.len() - 1);
        self.list(ui, &scan);
        ui.add_space(8.0);
        let e = scan.entries[self.selected].clone();
        self.detail(ui, &e, cx);
    }
}
