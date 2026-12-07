// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (tools page) © Paul Chirilă — unofficial Rust port.
//
//! Tools: shortcuts to the built-in Windows tools, the repair commands (each in a visible administrator console,
//! only after a confirmation) and the temporary-file clean-up (files older than 24 hours, after a confirmation).

use std::path::PathBuf;

use egui::{Align, Layout, RichText, Ui, vec2};

use super::{Cx, Page as PageTrait};
use crate::collect::cleanup::{self, CleanResult, DirScan};
use crate::theme::{self, p};
use crate::util::{self, Job, Loadable, fmt_bytes};
use crate::widgets::{self, Confirm, Status};

/// (icon, title, hint, program, parameters)
const LAUNCHERS: &[(&str, &str, &str, &str, &str)] = &[
    ("🔌", "Device Manager", "Hardware and drivers", "devmgmt.msc", ""),
    ("🖴", "Disk Management", "Partitions and volumes", "diskmgmt.msc", ""),
    ("📋", "Event Viewer", "Windows logs", "eventvwr.msc", ""),
    ("⚙", "Services", "Background services", "services.msc", ""),
    ("📈", "Task Manager", "Processes and performance", "taskmgr.exe", ""),
    ("🚀", "System Configuration", "msconfig — boot options", "msconfig.exe", ""),
    ("🖥", "System Information", "msinfo32 — full report", "msinfo32.exe", ""),
    ("⏱", "Reliability Monitor", "Crashes and updates by day", "perfmon.exe", "/rel"),
    ("🎮", "DirectX Diagnostic", "dxdiag — graphics and sound", "dxdiag.exe", ""),
    ("⟳", "Windows Update", "Check for updates", "ms-settings:windowsupdate", ""),
    ("📦", "Programs and Features", "Uninstall programs", "control.exe", "appwiz.cpl"),
    ("▦", "Memory Diagnostic", "Tests RAM at the next restart", "mdsched.exe", ""),
];

/// (tag, title, what it does, command line for cmd /k, duration hint)
const REPAIRS: &[(&str, &str, &str, &str, &str)] = &[
    ("sfc", "Check system files (SFC)", "Finds and replaces damaged Windows files.", "sfc /scannow", "10–30 minutes"),
    ("dism", "Repair the Windows image (DISM)", "Downloads clean copies of damaged components from Windows Update. Run it before SFC when SFC cannot fix everything.", "DISM /Online /Cleanup-Image /RestoreHealth", "15–45 minutes, needs internet"),
    ("chkdsk", "Check the disk (CHKDSK)", "Scans the system drive's file system for errors without taking it offline.", "chkdsk {drive} /scan", "a few minutes"),
    ("flushdns", "Flush the DNS cache", "Forgets cached name lookups — helps when a site moved or will not load.", "ipconfig /flushdns", "a second"),
];

#[derive(Default)]
pub struct Page {
    confirm: Option<Confirm>,
    scan: Loadable<Vec<DirScan>>,
    clean_job: Option<Job<CleanResult>>,
    clean_result: Option<CleanResult>,
    elevated: Option<bool>,
}

fn system_drive() -> String {
    std::env::var("SystemDrive").ok().filter(|d| d.len() == 2 && d.ends_with(':')).unwrap_or_else(|| "C:".into())
}

fn repair_command(tag: &str) -> Option<String> {
    REPAIRS.iter().find(|r| r.0 == tag).map(|r| r.3.replace("{drive}", &system_drive()))
}

/// Runs a shell action on its own thread with COM initialised (protocol handlers such as ms-settings: need it,
/// and ShellExecute "runas" waits for the UAC prompt, so it must stay off the UI thread).
fn shell_thread(f: impl FnOnce() -> bool + Send + 'static) {
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        f();
        if com {
            unsafe { CoUninitialize() };
        }
    });
}

fn scan_now() -> Result<Vec<DirScan>, String> {
    Ok(cleanup::scan(&cleanup::targets(), &|| false))
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.scan.ensure(&ctx, scan_now);
        let elevated = *self.elevated.get_or_insert_with(util::is_elevated);
        if let Some(r) = self.clean_job.as_ref().and_then(|j| j.take()) {
            self.clean_job = None;
            cx.toast(Status::Ok, format!("Freed {}", fmt_bytes(r.freed)));
            self.clean_result = Some(r);
            self.scan.reload(&ctx, scan_now);
        }

        self.launchers_card(ui, cx);
        ui.add_space(8.0);
        if ui.available_width() > 980.0 {
            ui.columns(2, |cols| {
                self.repair_card(&mut cols[0]);
                self.cleanup_card(&mut cols[1], elevated);
            });
        } else {
            self.repair_card(ui);
            ui.add_space(8.0);
            self.cleanup_card(ui, elevated);
        }

        if let Some(tag) = widgets::confirm_dialog(&ctx, &mut self.confirm) {
            if tag == "clean" {
                self.start_clean(&ctx);
            } else if let Some(cmd) = repair_command(&tag) {
                let params = format!("/k {cmd}");
                let title = REPAIRS.iter().find(|r| r.0 == tag).map(|r| r.1).unwrap_or_default();
                cx.toast(Status::Info, format!("{title}: confirm the administrator prompt"));
                shell_thread(move || util::run_elevated("cmd.exe", &params));
            }
        }
    }
}

impl Page {
    fn launchers_card(&mut self, ui: &mut Ui, cx: &mut Cx) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🔧", "Windows tools", None);
            let cols = if ui.available_width() > 900.0 { 4 } else if ui.available_width() > 560.0 { 3 } else { 2 };
            let gap = 8.0;
            let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
            for row in LAUNCHERS.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &(icon, title, hint, prog, params) in row {
                        let text = egui::text::LayoutJob::default();
                        let mut job = text;
                        job.append(&format!("{icon}  "), 0.0, egui::TextFormat { font_id: egui::FontId::proportional(16.0), color: p().accent, ..Default::default() });
                        job.append(title, 0.0, egui::TextFormat { font_id: theme::bold(13.5), color: p().text, ..Default::default() });
                        job.append(&format!("\n{hint}"), 0.0, egui::TextFormat { font_id: theme::regular(12.0), color: p().text_dim, ..Default::default() });
                        let b = egui::Button::new(job).min_size(vec2(w, 52.0)).corner_radius(8).fill(p().card_alt);
                        if ui.add_sized(vec2(w, 52.0), b).on_hover_text(format!("{prog} {params}").trim().to_string()).clicked() {
                            let (prog, params) = (prog.to_string(), params.to_string());
                            cx.toast(Status::Info, format!("Opening {title}…"));
                            shell_thread(move || if prog.starts_with("ms-settings:") { util::open(&prog) } else { util::launch(&prog, &params) });
                        }
                    }
                });
                ui.add_space(gap - 4.0);
            }
        });
    }

    fn repair_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "🛠", "Repair Windows", None);
            ui.label(widgets::dim("Each command opens in its own administrator console so you can follow it. Close the console when it finishes."));
            ui.add_space(6.0);
            for (i, &(tag, title, what, _, time)) in REPAIRS.iter().enumerate() {
                if i > 0 {
                    widgets::separator(ui);
                }
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 90.0).max(120.0));
                        ui.label(widgets::strong(title));
                        ui.add(egui::Label::new(widgets::dim(what)).wrap());
                        ui.label(widgets::faint(format!("Takes {time}")));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Run…").clicked() {
                            let cmd = repair_command(tag).unwrap_or_default();
                            let mut c = Confirm::new(tag, title, format!("{what}\n\nThis opens an administrator console (Windows will ask for permission) and runs:\n{cmd}\n\nTakes {time}. You can keep working meanwhile."), "Run");
                            c.danger = false;
                            self.confirm = Some(c);
                        }
                    });
                });
            }
        });
    }

    fn start_clean(&mut self, ctx: &egui::Context) {
        if self.clean_job.is_some() {
            return;
        }
        let folders: Vec<PathBuf> = self.scan.get().map(|l| l.iter().filter(|s| s.old_files > 0).map(|s| s.path.clone()).collect()).unwrap_or_default();
        if folders.is_empty() {
            return;
        }
        self.clean_result = None;
        self.clean_job = Some(Job::spawn(ctx, move |jc| {
            cleanup::clean(&folders, cleanup::MIN_AGE, &|| jc.cancelled(), &|n, b| jc.progress(0.5, format!("Deleted {n} files ({})", fmt_bytes(b))))
        }));
    }

    fn cleanup_card(&mut self, ui: &mut Ui, elevated: bool) {
        let ctx = ui.ctx().clone();
        widgets::card(ui, |ui| {
            let total_old: u64 = self.scan.get().map(|l| l.iter().map(|s| s.old_bytes).sum()).unwrap_or(0);
            let old_files: u64 = self.scan.get().map(|l| l.iter().map(|s| s.old_files).sum()).unwrap_or(0);
            let status = self.scan.get().map(|_| if total_old > 0 { (Status::Info, format!("{} to clean", fmt_bytes(total_old))) } else { (Status::Ok, "Nothing to clean".to_string()) });
            widgets::card_header(ui, "♻", "Temporary files", status.as_ref().map(|(s, t)| (*s, t.as_str())));
            ui.label(widgets::dim("Only files older than 24 hours are deleted. Files in use are skipped."));
            ui.add_space(6.0);
            match self.scan.get() {
                None => match self.scan.error() {
                    Some(e) => widgets::error_box(ui, e),
                    None => widgets::loading(ui, "Measuring the temporary folders…"),
                },
                Some(list) => {
                    for (i, s) in list.iter().enumerate() {
                        if i > 0 {
                            widgets::separator(ui);
                        }
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width((ui.available_width() - 190.0).max(120.0));
                                ui.label(RichText::new(s.label).color(p().text).strong());
                                ui.add(egui::Label::new(widgets::faint(s.path.to_string_lossy())).truncate());
                            });
                            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                match &s.error {
                                    Some(_) => {
                                        ui.label(widgets::dim("not found"));
                                    }
                                    None => {
                                        let old = if s.old_files > 0 { format!("{} · {} files", fmt_bytes(s.old_bytes), s.old_files) } else { "nothing old".into() };
                                        ui.label(RichText::new(old).color(p().text));
                                        ui.label(widgets::faint(format!("of {} in {} files", fmt_bytes(s.bytes), s.files)));
                                    }
                                }
                            });
                        });
                    }
                    if !elevated && list.iter().any(|s| s.admin && s.old_files > 0) {
                        ui.add_space(4.0);
                        ui.label(widgets::faint("The Windows folders need administrator rights — without them most of those files will be skipped."));
                    }
                }
            }
            if self.scan.get().is_none() {
                return;
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if let Some(j) = &self.clean_job {
                    let (_, msg) = j.progress();
                    ui.spinner();
                    ui.label(widgets::dim(if msg.is_empty() { "Deleting…".to_string() } else { msg }));
                    if widgets::button(ui, "Stop").clicked() {
                        j.cancel();
                    }
                } else {
                    let can = total_old > 0 && !self.scan.is_loading();
                    if ui.add_enabled(can, egui::Button::new(RichText::new("Clean…").color(egui::Color32::WHITE).font(theme::bold(14.0))).fill(p().crit).corner_radius(6).min_size(vec2(0.0, 30.0))).clicked() {
                        let folders: Vec<String> = self.scan.get().map(|l| l.iter().filter(|s| s.old_files > 0).map(|s| format!("• {}", s.path.to_string_lossy())).collect()).unwrap_or_default();
                        self.confirm = Some(Confirm::new(
                            "clean",
                            "Delete temporary files?",
                            format!("Delete {old_files} files ({}) older than 24 hours from:\n{}\n\nFiles in use or protected are skipped. Deleted files do not go to the Recycle Bin.", fmt_bytes(total_old), folders.join("\n")),
                            "Delete",
                        ));
                    }
                    if self.scan.is_loading() {
                        ui.spinner();
                    } else if widgets::button(ui, "⟳ Measure again").clicked() {
                        self.scan.reload(&ctx, scan_now);
                    }
                }
            });
            if let Some(r) = &self.clean_result {
                ui.add_space(6.0);
                let mut msg = format!("Deleted {} files and freed {}.", r.deleted, fmt_bytes(r.freed));
                if r.skipped > 0 {
                    msg.push_str(&format!(" Skipped {} (in use or protected).", r.skipped));
                }
                widgets::note(ui, if r.deleted > 0 { Status::Ok } else { Status::Info }, &msg);
            }
        });
    }
}
