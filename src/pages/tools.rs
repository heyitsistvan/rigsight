// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (tools page) © Paul Chirilă — unofficial Rust port.
//
//! Tools, laid out like the original's page: cards of rows (icon, what it does, one button) grouped by what has to be
//! done — repair Windows, clean up, tests and reports — and Windows' own tools across the full width below them.
//! The repair commands each run in a visible administrator console, only after a confirmation; the temporary-file
//! clean-up deletes files older than 24 hours, after a confirmation.

use std::path::PathBuf;

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2};

use super::{Cx, Page as PageTrait};
use crate::collect::cleanup::{self, CleanResult, DirScan};
use crate::theme::{self, p};
use crate::util::{self, Job, Loadable, fmt_bytes};
use crate::widgets::{self, Confirm, Status};

/// Space between the cards.
const GAP: f32 = 12.0;
/// The inner margin of `widgets::card_frame`, so the columns of a full-width card line up with the cards above it.
const CARD_PAD: f32 = 16.0;
/// Width of a row's icon column, as in the original.
const ICON_COL: f32 = 30.0;
const ROW_PAD: f32 = 10.0;
/// Content width from which the cards go three to a row (the original switches near the same page width); below it
/// two to a row, which the window's minimum width always leaves room for.
const WIDE: f32 = 1120.0;

/// A shortcut to one of Windows' own tools.
struct Launcher {
    icon: &'static str,
    title: &'static str,
    sub: &'static str,
    button: &'static str,
    program: &'static str,
    params: &'static str,
}

const fn open(icon: &'static str, title: &'static str, sub: &'static str, program: &'static str, params: &'static str) -> Launcher {
    Launcher { icon, title, sub, button: "Open", program, params }
}

const TESTS: &[Launcher] = &[
    // The original's button says "Schedule" too: Windows Memory Diagnostic itself asks when to restart and test.
    Launcher { icon: "memory", title: "Memory test", sub: "Windows Memory Diagnostic · runs at the next restart", button: "Schedule", program: "mdsched.exe", params: "" },
    open("info", "System Information", "msinfo32 · the full report", "msinfo32.exe", ""),
    open("history", "Reliability Monitor", "Crashes and updates by day", "perfmon.exe", "/rel"),
    open("gpu", "DirectX Diagnostic", "dxdiag · graphics and sound", "dxdiag.exe", ""),
];

const WINDOWS_TOOLS: &[Launcher] = &[
    open("plug_connected", "Device Manager", "Hardware and drivers", "devmgmt.msc", ""),
    open("storage", "Disk Management", "Partitions and volumes", "diskmgmt.msc", ""),
    open("document_text", "Event Viewer", "Windows logs", "eventvwr.msc", ""),
    open("layer", "Services", "Background services", "services.msc", ""),
    open("pulse", "Task Manager", "Processes and performance", "taskmgr.exe", ""),
    open("settings", "System Configuration", "msconfig · boot options", "msconfig.exe", ""),
    open("arrow_sync", "Windows Update", "Check for updates", "ms-settings:windowsupdate", ""),
    open("apps_list", "Programs and Features", "Uninstall programs", "control.exe", "appwiz.cpl"),
];

struct Repair {
    tag: &'static str,
    /// Title of the confirmation and of the toast.
    title: &'static str,
    what: &'static str,
    /// Command line for `cmd /k`; `{drive}` is the system drive.
    command: &'static str,
    time: &'static str,
    icon: &'static str,
    /// The row's title and the command as the row names it (`{drive}` too); the row adds `time`, so it can never
    /// promise a different duration than the confirmation.
    name: &'static str,
    short: &'static str,
    button: &'static str,
}

const REPAIRS: &[Repair] = &[
    Repair {
        tag: "sfc",
        title: "Check system files (SFC)",
        what: "Finds and replaces damaged Windows files.",
        command: "sfc /scannow",
        time: "10–30 minutes",
        icon: "document",
        name: "Check system files",
        short: "sfc /scannow",
        button: "Run SFC",
    },
    Repair {
        tag: "dism",
        title: "Repair the Windows image (DISM)",
        what: "Downloads clean copies of damaged components from Windows Update. Run it before SFC when SFC cannot fix everything.",
        command: "DISM /Online /Cleanup-Image /RestoreHealth",
        time: "15–45 minutes, needs internet",
        icon: "box",
        name: "Repair Windows image",
        short: "DISM RestoreHealth",
        button: "Run DISM",
    },
    Repair {
        tag: "chkdsk",
        title: "Check the disk (CHKDSK)",
        what: "Scans the system drive's file system for errors without taking it offline.",
        command: "chkdsk {drive} /scan",
        time: "a few minutes",
        icon: "hard_drive",
        name: "Check disk",
        short: "chkdsk {drive} /scan",
        button: "Scan",
    },
    Repair {
        tag: "flushdns",
        title: "Flush the DNS cache",
        what: "Forgets cached name lookups — helps when a site moved or will not load.",
        command: "ipconfig /flushdns",
        time: "a second",
        icon: "globe",
        name: "Flush DNS cache",
        short: "ipconfig /flushdns",
        button: "Flush",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Card {
    Repair,
    Cleanup,
    Tests,
    Windows,
}

/// How the cards are placed at a content width.
struct Arrangement {
    /// The cards side by side at the top, equal in height.
    top: &'static [Card],
    /// The cards below, each across the full width with its rows in `columns` columns.
    below: &'static [Card],
    columns: usize,
}

fn arrangement(width: f32) -> Arrangement {
    if width >= WIDE {
        Arrangement { top: &[Card::Repair, Card::Cleanup, Card::Tests], below: &[Card::Windows], columns: 3 }
    } else {
        Arrangement { top: &[Card::Repair, Card::Cleanup], below: &[Card::Tests, Card::Windows], columns: 2 }
    }
}

#[derive(Default)]
pub struct Page {
    confirm: Option<Confirm>,
    scan: Loadable<Vec<DirScan>>,
    clean_job: Option<Job<CleanResult>>,
    clean_result: Option<CleanResult>,
    elevated: Option<bool>,
    /// The tallest content of the top cards in the last frame; every top card is made this tall.
    top_height: f32,
}

fn system_drive() -> String {
    std::env::var("SystemDrive").ok().filter(|d| d.len() == 2 && d.ends_with(':')).unwrap_or_else(|| "C:".into())
}

fn repair_command(tag: &str) -> Option<String> {
    REPAIRS.iter().find(|r| r.tag == tag).map(|r| r.command.replace("{drive}", &system_drive()))
}

fn repair_line(r: &Repair) -> String {
    format!("{} · {}", r.short.replace("{drive}", &system_drive()), r.time)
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

// ───────────────────────────── rows ─────────────────────────────

/// One line under a row's title, in parts with their own font and colour ("To clean: **1.2 GB** in 340 files").
type Line = Vec<(String, FontId, Color32)>;

fn sub_font() -> FontId {
    theme::regular(12.5)
}

fn dim_line(s: impl Into<String>) -> Line {
    vec![(s.into(), sub_font(), p().text_dim)]
}

fn line_job(parts: &Line, wrap: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (s, font, color) in parts {
        job.append(s, 0.0, TextFormat::simple(font.clone(), *color));
    }
    job.wrap.max_width = wrap;
    job
}

/// One row of a card as in the original: a line above, the icon, the title with its lines under it, and one button at
/// the right, centred on the text. Painted at a height known before the button is placed, so the button is centred on
/// the first frame too. Returns the button's response.
fn tool_row(ui: &mut Ui, icon: &str, title: &str, lines: &[Line], button: &str, enabled: bool) -> egui::Response {
    let pal = p();
    let w = ui.available_width();
    // widgets::button: its label in regular 14 between the style's button padding
    let button_w = ui.painter().layout_no_wrap(button.to_owned(), theme::regular(14.0), pal.text).size().x + 2.0 * ui.spacing().button_padding.x;
    let text_w = (w - ICON_COL - 10.0 - button_w).max(40.0);
    let title_g = ui.painter().layout(title.to_owned(), theme::bold(14.0), pal.text, text_w);
    let line_gs: Vec<_> = lines.iter().map(|l| ui.painter().layout_job(line_job(l, text_w))).collect();
    let text_h = title_g.size().y + line_gs.iter().map(|g| 1.0 + g.size().y).sum::<f32>();
    let (rect, _) = ui.allocate_exact_size(vec2(w, ROW_PAD * 2.0 + text_h.max(ui.spacing().interact_size.y)), Sense::hover());

    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, pal.border));
    crate::icons::paint(ui, Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), vec2(18.0, 18.0)), icon, pal.text_dim);
    let x = rect.left() + ICON_COL;
    let mut y = rect.center().y - text_h / 2.0;
    let title_h = title_g.size().y;
    ui.painter().galley(pos2(x, y), title_g, pal.text);
    y += title_h;
    for g in line_gs {
        y += 1.0;
        let h = g.size().y;
        ui.painter().galley(pos2(x, y), g, pal.text);
        y += h;
    }

    let mut child = ui.new_child(UiBuilder::new().id_salt(("tool-row", title)).max_rect(rect).layout(Layout::right_to_left(Align::Center)));
    child.add_enabled_ui(enabled, |ui| widgets::button(ui, button)).inner
}

/// Rows in `cols` columns filled row by row; between the columns the space of the card gap and two card margins, so
/// in a full-width card they sit exactly under the cards above.
fn rows_in_columns<T>(ui: &mut Ui, cols: usize, items: &[T], mut row: impl FnMut(&mut Ui, &T)) {
    let cols = cols.max(1);
    let gap = GAP + 2.0 * CARD_PAD;
    let cw = ((ui.available_width() - gap * (cols - 1) as f32) / cols as f32).max(80.0);
    ui.scope(|ui| {
        // the rows draw their own line above, so they follow each other without a gap
        ui.spacing_mut().item_spacing.y = 0.0;
        for chunk in items.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for item in chunk {
                    ui.allocate_ui_with_layout(vec2(cw, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(cw);
                        row(ui, item);
                    });
                }
            });
        }
    });
}

fn launchers_card(ui: &mut Ui, cx: &mut Cx, icon: &str, title: &str, list: &[Launcher], cols: usize) {
    widgets::card_header(ui, icon, title, None);
    rows_in_columns(ui, cols, list, |ui, l| {
        let tip = format!("{} {}", l.program, l.params).trim().to_string();
        if tool_row(ui, l.icon, l.title, &[dim_line(l.sub)], l.button, true).on_hover_text(tip).clicked() {
            let (prog, params) = (l.program.to_string(), l.params.to_string());
            cx.toast(Status::Info, format!("Opening {}…", l.title));
            shell_thread(move || if prog.starts_with("ms-settings:") { util::open(&prog) } else { util::launch(&prog, &params) });
        }
    });
}

// ───────────────────────────── page ─────────────────────────────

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

        let layout = arrangement(ui.available_width());
        self.top_row(ui, cx, layout.top, elevated);
        for &card in layout.below {
            ui.add_space(GAP);
            widgets::card(ui, |ui| self.card(ui, cx, card, layout.columns, elevated));
        }

        if let Some(tag) = widgets::confirm_dialog(&ctx, &mut self.confirm) {
            if tag == "clean" {
                self.start_clean(&ctx);
            } else if let Some(cmd) = repair_command(&tag) {
                let params = format!("/k {cmd}");
                let title = REPAIRS.iter().find(|r| r.tag == tag).map(|r| r.title).unwrap_or_default();
                cx.toast(Status::Info, format!("{title}: confirm the administrator prompt"));
                shell_thread(move || util::run_elevated("cmd.exe", &params));
            }
        }
    }
}

impl Page {
    /// Cards side by side, as tall as the tallest one was in the last frame (the original's grid rows are equal).
    fn top_row(&mut self, ui: &mut Ui, cx: &mut Cx, cards: &[Card], elevated: bool) {
        let n = cards.len() as f32;
        let w = (ui.available_width() - GAP * (n - 1.0)) / n;
        let target = self.top_height;
        let mut tallest = 0.0_f32;
        ui.horizontal_top(|ui| {
            let spacing = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = GAP;
            for &card in cards {
                ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    ui.set_width(w);
                    widgets::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        // set before the content: egui adds a minimum height set later below the cursor
                        ui.set_min_height(target);
                        // the content's own height, without that minimum, or the cards could never shrink again
                        let natural = ui.scope(|ui| self.card(ui, cx, card, 1, elevated)).response.rect.height();
                        tallest = tallest.max(natural);
                    });
                });
            }
        });
        if (tallest - target).abs() > 0.5 {
            self.top_height = tallest;
            ui.ctx().request_repaint();
        }
    }

    fn card(&mut self, ui: &mut Ui, cx: &mut Cx, card: Card, cols: usize, elevated: bool) {
        match card {
            Card::Repair => self.repair_card(ui, cols),
            Card::Cleanup => self.cleanup_card(ui, elevated),
            Card::Tests => launchers_card(ui, cx, "beaker", "Tests & reports", TESTS, cols),
            Card::Windows => launchers_card(ui, cx, "wrench_screwdriver", "Windows tools", WINDOWS_TOOLS, cols),
        }
    }

    fn repair_card(&mut self, ui: &mut Ui, cols: usize) {
        widgets::card_header(ui, "shield", "Repair Windows", None);
        rows_in_columns(ui, cols, REPAIRS, |ui, r| {
            if tool_row(ui, r.icon, r.name, &[dim_line(repair_line(r))], r.button, true).on_hover_text(r.what).clicked() {
                let cmd = repair_command(r.tag).unwrap_or_default();
                let (what, time) = (r.what, r.time);
                let mut c = Confirm::new(r.tag, r.title, format!("{what}\n\nThis opens an administrator console (Windows will ask for permission) and runs:\n{cmd}\n\nTakes {time}. You can keep working meanwhile."), "Run");
                c.danger = false;
                self.confirm = Some(c);
            }
        });
        ui.add_space(8.0);
        ui.add(egui::Label::new(widgets::faint("Each command opens in its own administrator console so you can follow it. Close the console when it finishes.")).wrap());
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

    /// The "Clear temporary files" row, then what it would delete folder by folder, the progress while it deletes and
    /// the result — in the place of the original's output panel under a row.
    fn cleanup_card(&mut self, ui: &mut Ui, elevated: bool) {
        let ctx = ui.ctx().clone();
        let pal = p();
        widgets::card_header(ui, "broom", "Clean up", None);
        let total_old: u64 = self.scan.get().map(|l| l.iter().map(|s| s.old_bytes).sum()).unwrap_or(0);
        let old_files: u64 = self.scan.get().map(|l| l.iter().map(|s| s.old_files).sum()).unwrap_or(0);
        let label = |s: &str| (s.to_string(), sub_font(), pal.text_dim);
        let value = |s: String| (s, theme::bold(12.5), pal.text);
        let status: Line = match self.scan.get() {
            None if self.scan.error().is_some() => vec![label("To clean: "), value("could not measure".into())],
            None => vec![label("To clean: measuring…")],
            Some(_) if total_old > 0 => vec![label("To clean: "), value(fmt_bytes(total_old)), label(&format!(" in {old_files} files"))],
            Some(_) => vec![label("To clean: "), value("nothing".into())],
        };
        let can = total_old > 0 && !self.scan.is_loading() && self.clean_job.is_none();
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let lines = [dim_line("Only files older than 24 hours are deleted. Files in use are skipped."), status];
            if tool_row(ui, "delete", "Clear temporary files", &lines, "Clear", can).clicked() {
                let folders: Vec<String> = self.scan.get().map(|l| l.iter().filter(|s| s.old_files > 0).map(|s| format!("• {}", s.path.to_string_lossy())).collect()).unwrap_or_default();
                self.confirm = Some(Confirm::new(
                    "clean",
                    "Delete temporary files?",
                    format!("Delete {old_files} files ({}) older than 24 hours from:\n{}\n\nFiles in use or protected are skipped. Deleted files do not go to the Recycle Bin.", fmt_bytes(total_old), folders.join("\n")),
                    "Delete",
                ));
            }
        });
        ui.add_space(2.0);
        Frame::new().fill(pal.card_alt).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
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
                        folder_row(ui, s);
                    }
                }
            }
        });
        let Some(list) = self.scan.get() else { return };
        if !elevated && list.iter().any(|s| s.admin && s.old_files > 0) {
            ui.add_space(4.0);
            ui.add(egui::Label::new(widgets::faint("The Windows folders need administrator rights — without them most of those files will be skipped.")).wrap());
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if let Some(j) = &self.clean_job {
                let (_, msg) = j.progress();
                widgets::spinner(ui);
                ui.label(widgets::dim(if msg.is_empty() { "Deleting…".to_string() } else { msg }));
                if widgets::button(ui, "Stop").clicked() {
                    j.cancel();
                }
            } else if self.scan.is_loading() {
                widgets::spinner(ui);
            } else if widgets::button(ui, "⟳ Measure again").clicked() {
                self.scan.reload(&ctx, scan_now);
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
    }
}

/// A temporary folder: its name and path, and what is old in it out of everything in it.
fn folder_row(ui: &mut Ui, s: &DirScan) {
    let pal = p();
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.set_width((ui.available_width() - 170.0).max(100.0));
            ui.label(RichText::new(s.label).color(pal.text).strong());
            ui.add(egui::Label::new(widgets::faint(s.path.to_string_lossy())).truncate());
        });
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            match &s.error {
                Some(_) => {
                    ui.label(widgets::dim("not found"));
                }
                None => {
                    let old = if s.old_files > 0 { format!("{} · {} files", fmt_bytes(s.old_bytes), s.old_files) } else { "nothing old".into() };
                    ui.label(RichText::new(old).color(pal.text));
                    ui.label(widgets::faint(format!("of {} in {} files", fmt_bytes(s.bytes), s.files)));
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_still_offered_with_an_existing_icon() {
        let launchers: Vec<&Launcher> = TESTS.iter().chain(WINDOWS_TOOLS).collect();
        let mut programs: Vec<String> = launchers.iter().map(|l| format!("{} {}", l.program, l.params).trim().to_string()).collect();
        programs.sort();
        let mut expected = vec![
            "devmgmt.msc", "diskmgmt.msc", "eventvwr.msc", "services.msc", "taskmgr.exe", "msconfig.exe", "msinfo32.exe", "perfmon.exe /rel", "dxdiag.exe",
            "ms-settings:windowsupdate", "control.exe appwiz.cpl", "mdsched.exe",
        ];
        expected.sort();
        assert_eq!(programs, expected);
        let repairs: Vec<&str> = REPAIRS.iter().map(|r| r.tag).collect();
        assert_eq!(repairs, ["sfc", "dism", "chkdsk", "flushdns"]);
        let icons = launchers.iter().map(|l| l.icon).chain(REPAIRS.iter().map(|r| r.icon)).chain(["delete", "shield", "broom", "beaker", "wrench_screwdriver"]);
        for icon in icons {
            assert!(crate::icons::has(icon), "{icon}");
        }
    }

    #[test]
    fn repair_rows_name_the_same_command_and_time_as_their_confirmation() {
        let drive = system_drive();
        assert_eq!(repair_command("chkdsk"), Some(format!("chkdsk {drive} /scan")));
        assert_eq!(repair_command("sfc").as_deref(), Some("sfc /scannow"));
        assert_eq!(repair_command("nope"), None);
        for r in REPAIRS {
            let line = repair_line(r);
            assert!(line.ends_with(r.time), "{line}");
            assert!(!line.contains("{drive}"), "{line}");
        }
    }

    #[test]
    fn cards_go_three_or_two_to_a_row() {
        let wide = arrangement(1500.0);
        assert_eq!((wide.top.len(), wide.below, wide.columns), (3, &[Card::Windows][..], 3));
        let narrow = arrangement(700.0);
        assert_eq!((narrow.top, narrow.below, narrow.columns), (&[Card::Repair, Card::Cleanup][..], &[Card::Tests, Card::Windows][..], 2));
        for a in [wide, narrow] {
            for card in [Card::Repair, Card::Cleanup, Card::Tests, Card::Windows] {
                assert_eq!(a.top.iter().chain(a.below).filter(|&&c| c == card).count(), 1, "{card:?} exactly once");
            }
        }
    }
}
