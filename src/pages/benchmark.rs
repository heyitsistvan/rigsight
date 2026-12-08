// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Benchmark, laid out like the original's page: a banner (what is tested and the checks before a run, the progress
//! while it runs, the conditions after it), this computer drawn in lines with a callout per component next to the
//! general mark and the performance class, one card per component, then the saved runs. Processor (one thread / all
//! threads), memory (bandwidth, latency) and disk (sequential, 4K random, write) are measured in about a minute and
//! turned into 1–10 marks. Nothing runs until Start is pressed; the run can be cancelled; results are saved as JSON in
//! Data\Benchmark.

use super::stress::clock_text;
use super::{Cx, Page as PageTrait};
use crate::collect::bench::{self, BenchResult, Marks};
use crate::collect::diskbench;
use crate::inventory::Inventory;
use crate::logic::bench_score::{TIERS, tier_of, tier_position};
use crate::logic::device_sketch::{self as sketch, CPU, GRAPHICS, Hardware, MEMORY, Model, SCENE_H, SCENE_W, STORAGE, Sty};
use crate::sampler::Live;
use crate::theme::{self, mix, p};
use crate::util::{Job, Loadable, fmt_bytes};
use crate::widgets::{self, Status, mark_color};
use egui::epaint::{PathShape, PathStroke};
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Frame, Galley, Layout, Margin, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::sync::Arc;
use std::time::{Duration, Instant};

const GAP: f32 = 12.0;
/// The component cards all have this height, so their rows line up.
const CARD_H: f32 = 336.0;
/// The drawing takes the height the banner and the cards leave, within these limits (the original: 240–540 for the
/// drawing alone).
const HERO_MIN: f32 = 420.0;
const HERO_MAX: f32 = 560.0;
/// Room kept at the right of the banner for its buttons.
const BANNER_BUTTONS_W: f32 = 300.0;

/// The original's colours for the parts of the drawing that are not theme colours.
const HOT: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x3D);
const COPPER: Color32 = Color32::from_rgb(0x8A, 0x6A, 0x52);
const LED: Color32 = Color32::from_rgb(0x3C, 0xCF, 0x7A);
const POWER: Color32 = Color32::from_rgb(0x4F, 0x86, 0xFF);

/// The callout column of the drawing, in scene units (DeviceSketch.cs).
const RING_X: f32 = 474.0;
const TEXT_X: f32 = 504.0;
const LEAD_END_X: f32 = 450.0;
const ROW_Y: [f32; 4] = [84.0, 164.0, 244.0, 324.0];

/// The run's steps as the banner shows them while it runs.
const STEPS: [&str; 3] = ["Processor", "Memory", "Storage"];

#[derive(Default)]
pub struct Page {
    job: Option<Job<BenchResult>>,
    started: Option<Instant>,
    shown: Option<BenchResult>,
    saved: Loadable<Vec<BenchResult>>,
}

/// The run itself (on the job thread); the sequence lives in `collect::bench::run`.
fn run_all(jc: &crate::util::JobCtx<BenchResult>, cpu_name: String, disk_label: String, notes: Vec<String>) -> BenchResult {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let cancel = || jc.cancelled();
    let mut r = bench::run(&bench::RunPlan::standard(), threads, &cancel, &|f, s| jc.progress(f, s));
    r.cpu_name = cpu_name;
    r.disk_label = disk_label;
    r.notes = notes;
    r
}

/// One check before a run. The text of a check that is not Ok is saved with the result as a note; " — " separates
/// what was found from what to do.
struct Check {
    status: Status,
    icon: &'static str,
    text: String,
}

/// The conditions that make results lower than they should be, and the ones that are fine.
fn pre_checks(live: &Live) -> Vec<Check> {
    let check = |status, icon, text: String| Check { status, icon, text };
    let mut v = Vec::new();
    if live.battery.present {
        match live.battery.on_ac {
            Some(false) => v.push(check(Status::Warn, "plug_disconnected", "On battery — Windows slows the processor; plug in the charger".to_string())),
            Some(true) => v.push(check(Status::Ok, "plug_connected", "Plugged in — charger connected".to_string())),
            None => {}
        }
    }
    let recent = live.history.cpu_load.last_n(10);
    let avg = if recent.is_empty() { live.cpu_load } else { recent.iter().sum::<f32>() / recent.len() as f32 };
    if avg > 25.0 {
        v.push(check(Status::Warn, "pulse", format!("Processor already busy ({avg:.0}%) — close other programs")));
    } else {
        v.push(check(Status::Ok, "pulse", format!("Processor not busy — {avg:.0}% in use")));
    }
    let tmp = std::env::temp_dir();
    match diskbench::free_space(&tmp) {
        Some(f) if f < (1u64 << 30) => v.push(check(Status::Crit, "hard_drive", format!("Only {} free on the system drive — the disk test needs 1 GB", fmt_bytes(f)))),
        Some(f) => v.push(check(Status::Ok, "hard_drive", format!("{} free — enough for the disk test", fmt_bytes(f)))),
        None => {}
    }
    v
}

// ───────────────────────────── formatting ─────────────────────────────

fn opt_fmt(v: Option<f64>, f: impl Fn(f64) -> String) -> String {
    v.map(f).unwrap_or_else(|| "—".into())
}

fn pts(v: Option<f64>) -> String {
    opt_fmt(v, |x| {
        let p = (x * 1000.0).round() as i64;
        if p >= 1000 { format!("{},{:03} pts", p / 1000, p % 1000) } else { format!("{p} pts") }
    })
}

fn mark_text(m: Option<f64>) -> String {
    m.map(|x| format!("{x:.1}")).unwrap_or_else(|| "—".into())
}

/// A mark's colour for text: on white the yellow / light-green part of the scale is unreadable, so the light theme
/// takes the same hue 40 % darker (MainWindow.BenchmarkPage.cs, ScaleTextBrush).
fn mark_ink(m: f64) -> Color32 {
    let c = mark_color(m);
    if p().dark { c } else { Color32::from_rgb((c.r() as f32 * 0.6) as u8, (c.g() as f32 * 0.6) as u8, (c.b() as f32 * 0.6) as u8) }
}

fn with_alpha(c: Color32, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn clean(name: &str) -> String {
    let mut s = name.to_string();
    for mark in ["(R)", "(r)", "(TM)", "(tm)", "®", "™"] {
        s = s.replace(mark, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// "Intel(R) Core(TM) i7-6700HQ CPU @ 2.60GHz" → "Intel Core i7-6700HQ": the full name does not fit a card or a callout.
fn short_cpu(name: &str) -> String {
    let mut s = clean(name);
    if let Some(at) = s.find('@') {
        s.truncate(at);
    }
    s.split_whitespace().filter(|w| *w != "CPU").collect::<Vec<_>>().join(" ")
}

/// The drive the disk test writes to: the temp folder's ("C:").
fn system_letter() -> String {
    std::env::temp_dir().to_string_lossy().chars().take(2).collect::<String>().to_uppercase()
}

/// "C: · Samsung SSD 870" — saved with the result as the tested drive.
fn system_drive_label(inv: Option<&Inventory>) -> String {
    let sys = system_letter();
    let model = inv.and_then(|i| i.disks.iter().find(|d| d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(&sys))).map(|d| d.model.clone()));
    match model {
        Some(m) => format!("{sys} · {m}"),
        None => sys,
    }
}

/// "16 GB DDR4-2666 · 2 modules".
fn ram_text(inv: &Inventory) -> String {
    let mods = &inv.memory.modules;
    let installed: u64 = mods.iter().map(|m| m.capacity).sum();
    let total = if installed > 0 { installed } else { inv.memory.total };
    if total == 0 {
        return String::new();
    }
    let mut s = format!("{:.0} GB", total as f64 / 1_073_741_824.0);
    let mhz = mods.iter().filter_map(|m| m.configured_mhz.or(m.speed_mhz)).max();
    let kind = mods.iter().map(|m| m.kind.trim()).find(|k| !k.is_empty() && *k != "Unknown");
    match (kind, mhz) {
        (Some(k), Some(f)) => s.push_str(&format!(" {k}-{f}")),
        (Some(k), None) => s.push_str(&format!(" {k}")),
        (None, Some(f)) => s.push_str(&format!(" {f} MHz")),
        (None, None) => {}
    }
    match mods.len() {
        0 => {}
        1 => s.push_str(" · 1 module"),
        n => s.push_str(&format!(" · {n} modules")),
    }
    s
}

/// The component a progress message of `bench::run` is about ("Memory · latency" → memory) and the step within it.
fn step_of(msg: &str) -> Option<(usize, &str)> {
    let (head, rest) = msg.split_once(" · ").unwrap_or((msg, ""));
    let i = match head {
        "Warming up the processor" | "Processor" => 0,
        "Memory" => 1,
        "Disk" => 2,
        _ => return None,
    };
    Some((i, if rest.is_empty() { head } else { rest }))
}

/// How far step `i` is (0–1) at the run's progress `frac`. The bounds are the progress values `bench::run` reports when
/// the memory test (0.40) and the disk test (0.60) start.
fn step_share(frac: f32, i: usize) -> f32 {
    const BOUNDS: [f32; 4] = [0.0, 0.40, 0.60, 1.0];
    ((frac - BOUNDS[i]) / (BOUNDS[i + 1] - BOUNDS[i])).clamp(0.0, 1.0)
}

/// The mark at a point of the class bar (0–1), the inverse of `tier_position`: each class takes the same width.
fn mark_at(pos: f64) -> f64 {
    let n = TIERS.len() as f64;
    let i = ((pos.clamp(0.0, 1.0) * n).floor() as usize).min(TIERS.len() - 1);
    let t = TIERS[i];
    t.from + (pos.clamp(0.0, 1.0) * n - i as f64).clamp(0.0, 1.0) * (t.to - t.from)
}

// ───────────────────────────── text helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w`.
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

/// Text wrapped at `max_w` on at most `rows` rows (the last one cut with "…").
fn wrapped(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32, rows: usize, halign: Align) -> Arc<Galley> {
    let mut job = LayoutJob::simple(s.to_owned(), font, color, max_w.max(8.0));
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    job.halign = halign;
    ui.painter().layout_job(job)
}

fn hover(ui: &Ui, rect: Rect, key: impl std::hash::Hash + std::fmt::Debug, tip: &str) {
    ui.interact(rect, ui.make_persistent_id(key), Sense::hover()).on_hover_text(tip);
}

// ───────────────────────────── what each component shows ─────────────────────────────

/// The hardware lines of the components: the measured run's processor and drive when one is shown, the inventory
/// otherwise.
struct Devices {
    cpu: String,
    ram: String,
    disk: String,
    gpu: String,
}

impl Devices {
    fn of(inv: Option<&Inventory>, r: Option<&BenchResult>) -> Devices {
        let cpu = r.map(|r| r.cpu_name.as_str()).filter(|s| !s.is_empty()).or(inv.map(|i| i.cpu.name.as_str())).unwrap_or("");
        let disk = r.map(|r| r.disk_label.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| system_drive_label(inv));
        Devices {
            cpu: short_cpu(cpu),
            ram: inv.map(ram_text).unwrap_or_default(),
            disk,
            gpu: inv.and_then(sketch::main_gpu).map(|g| clean(&g.name)).unwrap_or_default(),
        }
    }

    fn of_part(&self, part: usize) -> &str {
        match part {
            CPU => &self.cpu,
            MEMORY => &self.ram,
            STORAGE => &self.disk,
            _ => &self.gpu,
        }
    }
}

const NAMES: [&str; 4] = ["Processor", "Memory", "Storage", "Graphics card"];

fn part_mark(m: Option<&Marks>, part: usize) -> Option<f64> {
    m.and_then(|m| match part {
        CPU => m.processor,
        MEMORY => m.memory,
        STORAGE => m.storage,
        _ => None,
    })
}

/// The value shown big for a component and the test it comes from.
fn main_value(r: Option<&BenchResult>, part: usize) -> (Option<String>, &'static str) {
    match part {
        CPU => (r.and_then(|r| r.cpu_multi()).map(|v| pts(Some(v))), "All cores"),
        MEMORY => (r.and_then(|r| r.ram_gbps).map(|v| format!("{v:.1} GB/s")), "Speed"),
        STORAGE => (r.and_then(|r| r.disk_read_mbps).map(|v| format!("{v:.0} MB/s")), "Sequential"),
        _ => (None, ""),
    }
}

struct TestRow {
    label: &'static str,
    tip: &'static str,
    value: String,
    mark: Option<f64>,
}

fn test_rows(r: Option<&BenchResult>, m: Option<&Marks>, part: usize) -> Vec<TestRow> {
    let row = |label, tip, value, mark| TestRow { label, tip, value, mark };
    let val = |f: &dyn Fn(&BenchResult) -> Option<f64>, fmt: &dyn Fn(f64) -> String| opt_fmt(r.and_then(f), fmt);
    let mk = |f: &dyn Fn(&Marks) -> Option<f64>| m.and_then(f);
    match part {
        CPU => vec![
            row("One core", "Calculations on a single thread (Mandelbrot and FFT)", pts(r.and_then(|r| r.cpu_single())), mk(&|m| m.single)),
            row("All cores", "The same calculations on all threads at once", pts(r.and_then(|r| r.cpu_multi())), mk(&|m| m.multi)),
        ],
        MEMORY => vec![
            row("Speed", "How fast the memory is read, in a long row", val(&|r| r.ram_gbps, &|v| format!("{v:.1} GB/s")), mk(&|m| m.bandwidth)),
            row("Latency", "How long one random access takes — lower is better", val(&|r| r.ram_latency_ns, &|v| format!("{v:.0} ns")), mk(&|m| m.latency)),
        ],
        STORAGE => vec![
            row("Sequential", "Reading a large file in one go", val(&|r| r.disk_read_mbps, &|v| format!("{v:.0} MB/s")), mk(&|m| m.seq_read)),
            row("4K random", "Small reads one at a time — how responsive the system feels", val(&|r| r.disk_4k_mbps, &|v| format!("{v:.1} MB/s")), mk(&|m| m.rand_4k)),
            row("Write", "Writing a large file — cheap SSDs slow down a lot here", val(&|r| r.disk_write_mbps, &|v| format!("{v:.0} MB/s")), mk(&|m| m.seq_write)),
        ],
        _ => Vec::new(),
    }
}

/// The component well below the others (by 0.8 or more under the general mark), when at least two were measured.
fn weakest(m: &Marks) -> Option<usize> {
    let present: Vec<(usize, f64)> = [(CPU, m.processor), (MEMORY, m.memory), (STORAGE, m.storage)].iter().filter_map(|(i, v)| v.map(|x| (*i, x))).collect();
    if present.len() < 2 {
        return None;
    }
    let (wi, wm) = present.iter().copied().fold((0, f64::MAX), |a, b| if b.1 < a.1 { b } else { a });
    m.general.filter(|g| g - wm >= 0.8).map(|_| wi)
}

/// What a technician would say about a measured component.
fn advice(part: usize, mark: Option<f64>, single_channel: bool, is_hdd: bool) -> &'static str {
    match part {
        CPU => match mark {
            Some(x) if x < 4.0 => "The processor limits heavy work (video, games, big spreadsheets). Only a faster processor fixes this.",
            Some(x) if x < 6.0 => "Fine for office work, browsing and light multitasking.",
            Some(_) => "A strong processor — it will not hold the PC back.",
            None => "Not measured.",
        },
        MEMORY => match mark {
            Some(x) if x < 5.0 && single_channel => "Only one memory module: a second identical module enables dual channel and nearly doubles the bandwidth.",
            Some(x) if x < 5.0 => "Slow memory — check that the XMP / DOCP profile is enabled in the BIOS.",
            Some(_) => "Memory speed is fine.",
            None => "Not measured.",
        },
        _ => match mark {
            Some(x) if x < 4.0 && is_hdd => "A hard disk is the slowest part: an SSD makes Windows and programs start several times faster.",
            Some(x) if x < 4.0 => "Slow storage — an NVMe SSD (if the board supports it) is the most noticeable upgrade.",
            Some(x) if x < 6.0 => "SATA-class speed — fine for everyday use.",
            Some(_) => "Fast storage.",
            None => "Not measured.",
        },
    }
}

/// The results as plain text (Copy results).
fn summary_text(r: &BenchResult, dev: &Devices) -> String {
    let m = r.marks();
    let mut s = format!("Rigsight · Benchmark · {}\n", r.when);
    if !r.cpu_name.is_empty() {
        s.push_str(&format!("{} ({} threads)\n", r.cpu_name, r.threads));
    }
    if let Some(g) = m.general {
        s.push_str(&format!("General mark: {g:.1} / 10 · Performance class: {}\n", tier_of(g).name));
    }
    s.push('\n');
    for part in [CPU, MEMORY, STORAGE] {
        let device = dev.of_part(part);
        let device = if device.is_empty() { String::new() } else { format!("  ({device})") };
        s.push_str(&format!("{}: {} / 10{device}\n", NAMES[part], mark_text(part_mark(Some(&m), part))));
        for t in test_rows(Some(r), Some(&m), part) {
            let mk = t.mark.map(|x| format!("  → {x:.1}")).unwrap_or_default();
            s.push_str(&format!("   {}: {}{mk}\n", t.label, t.value));
        }
    }
    s.push_str("Graphics card: not measured in Rigsight\n\n");
    if r.notes.is_empty() {
        s.push_str("Clean conditions\n");
    }
    for n in &r.notes {
        s.push_str(&format!("{n}\n"));
    }
    s.push_str(&format!("Test finished in {}\n", clock_text(Duration::from_secs_f64(r.duration_secs))));
    s
}

// ───────────────────────────── the page ─────────────────────────────

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.saved.ensure(&ctx, || Ok(bench::load_saved()));
        self.saved.poll();
        if let Some(j) = &self.job {
            if let Some(r) = j.take() {
                self.job = None;
                if r.cancelled {
                    cx.toast(Status::Info, "Benchmark cancelled — nothing was saved");
                } else {
                    match r.save() {
                        Ok(_) => cx.toast(Status::Ok, "Benchmark saved"),
                        Err(e) => cx.toast(Status::Warn, format!("Could not save the result: {e}")),
                    }
                    self.shown = Some(r);
                    self.saved.reload(&ctx, || Ok(bench::load_saved()));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if self.shown.is_none() {
            if let Some(last) = self.saved.get().and_then(|v| v.first()) {
                self.shown = Some(last.clone());
            }
        }

        let checks = {
            let live = cx.live.read();
            pre_checks(&live)
        };
        let shown = self.shown.clone();
        let r = shown.as_ref();
        let marks = r.map(BenchResult::marks);
        let dev = Devices::of(cx.inv, r);
        let space = GAP - ui.spacing().item_spacing.y;

        // the page fills the window: the drawing takes the height the banner and the cards leave
        let view_h = ui.max_rect().height();
        let top = ui.cursor().top();
        self.banner(ui, cx, &checks, &dev);
        ui.add_space(space);
        let used = ui.cursor().top() - top;
        let hero_h = (view_h - used - CARD_H - GAP - 14.0).clamp(HERO_MIN, HERO_MAX);
        hero(ui, cx.inv, r, marks.as_ref(), &dev, hero_h);
        ui.add_space(space);
        component_cards(ui, cx.inv, r, marks.as_ref(), &dev);
        ui.add_space(space);
        self.history_card(ui);
    }
}

impl Page {
    fn start(&mut self, ui: &Ui, cx: &Cx, checks: &[Check]) {
        let cpu = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_default();
        let disk = system_drive_label(cx.inv);
        let notes: Vec<String> = checks.iter().filter(|c| c.status != Status::Ok).map(|c| c.text.clone()).collect();
        self.started = Some(Instant::now());
        self.job = Some(Job::spawn(ui.ctx(), move |jc| run_all(jc, cpu, disk, notes)));
    }

    fn banner(&mut self, ui: &mut Ui, cx: &mut Cx, checks: &[Check], dev: &Devices) {
        widgets::card(ui, |ui| {
            if let Some(j) = &self.job {
                running_banner(ui, j, self.started);
                return;
            }
            let full = ui.available_width();
            let shown = self.shown.clone();
            let left = ui
                .allocate_ui_with_layout(vec2((full - BANNER_BUTTONS_W).max(200.0), 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_height(34.0);
                    match &shown {
                        Some(r) => done_lines(ui, r, checks),
                        None => idle_lines(ui, checks),
                    }
                })
                .response
                .rect;
            let buttons = Rect::from_min_max(pos2(left.right(), left.center().y - 17.0), pos2(left.left() + full, left.center().y + 17.0));
            let mut row = ui.new_child(egui::UiBuilder::new().max_rect(buttons).layout(Layout::right_to_left(Align::Center)));
            let start = widgets::primary_button(&mut row, if shown.is_some() { "▶  Run again" } else { "▶  Start" });
            if start.on_hover_text("About a minute · processor, memory and the system drive (a 512 MB temporary file, deleted at the end).").clicked() {
                self.start(ui, cx, checks);
            }
            if let Some(r) = &shown {
                if widgets::button(&mut row, "📋 Copy results").on_hover_text("Copies the marks and values as text").clicked() {
                    ui.ctx().copy_text(summary_text(r, dev));
                    cx.toast(Status::Ok, "Results copied");
                }
            }
        });
    }

    fn history_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "history", "Previous runs", None);
            if self.saved.is_loading() && self.saved.get().is_none() {
                widgets::loading(ui, "Reading saved results…");
                return;
            }
            let list = self.saved.get().cloned().unwrap_or_default();
            if list.is_empty() {
                ui.label(widgets::dim("—"));
                return;
            }
            const COLS: [(&str, f32); 7] = [("Date", 160.0), ("General", 90.0), ("Processor", 90.0), ("Memory", 90.0), ("Storage", 90.0), ("Duration", 90.0), ("", 80.0)];
            let cell = |ui: &mut Ui, col: usize, add: &mut dyn FnMut(&mut Ui)| {
                ui.allocate_ui_with_layout(vec2(COLS[col].1, 24.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_width(COLS[col].1);
                    add(ui);
                });
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (i, (h, _)) in COLS.iter().enumerate() {
                    cell(ui, i, &mut |ui| widgets::th(ui, h));
                }
            });
            for (i, r) in list.iter().enumerate() {
                let m = r.marks();
                let is_shown = self.shown.as_ref().is_some_and(|s| s.when == r.when && s.duration_secs == r.duration_secs);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    cell(ui, 0, &mut |ui| {
                        ui.label(RichText::new(&r.when).color(p().text));
                    });
                    for (col, v) in [m.general, m.processor, m.memory, m.storage].into_iter().enumerate() {
                        cell(ui, col + 1, &mut |ui| {
                            ui.label(RichText::new(mark_text(v)).font(theme::bold(13.0)).color(v.map(mark_ink).unwrap_or(p().text_faint)));
                        });
                    }
                    cell(ui, 5, &mut |ui| {
                        ui.label(widgets::dim(clock_text(Duration::from_secs_f64(r.duration_secs))));
                    });
                    ui.push_id(i, |ui| {
                        cell(ui, 6, &mut |ui| {
                            if is_shown {
                                ui.label(widgets::faint("shown"));
                            } else if ui.small_button("Show").clicked() {
                                self.shown = Some(r.clone());
                            }
                        });
                    });
                });
            }
        });
    }
}

// ───────────────────────────── banner ─────────────────────────────

/// Before the first run: what is measured, and the checks as tiles.
fn idle_lines(ui: &mut Ui, checks: &[Check]) {
    let pal = p();
    ui.label(RichText::new("Marks from 1 to 10 for the processor, memory and storage · about a minute").font(theme::bold(15.0)).color(pal.text));
    ui.label(RichText::new("Close other programs during the test. The disk test writes a 512 MB temporary file to the system drive and deletes it at the end.").size(12.5).color(pal.text_dim));
    ui.add_space(6.0);
    // tops aligned: a centred wrapping row would place its first tile higher than the others
    ui.with_layout(Layout::left_to_right(Align::Min).with_main_wrap(true), |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        for c in checks {
            check_tile(ui, c);
        }
    });
}

/// After a run: how long it took and on what, the conditions it ran in, and the checks for the next run.
fn done_lines(ui: &mut Ui, r: &BenchResult, checks: &[Check]) {
    let pal = p();
    ui.horizontal_wrapped(|ui| {
        crate::icons::show(ui, "checkmark", 18.0, pal.text);
        ui.label(RichText::new(format!("Test finished in {}", clock_text(Duration::from_secs_f64(r.duration_secs)))).font(theme::bold(16.0)).color(pal.text));
        ui.add_space(6.0);
        let mut facts = r.when.clone();
        if !r.cpu_name.is_empty() {
            facts.push_str(&format!("   ·   {} ({} threads)", short_cpu(&r.cpu_name), r.threads));
        }
        ui.label(RichText::new(facts).size(12.5).color(pal.text_dim));
    });
    ui.add_space(4.0);
    ui.with_layout(Layout::left_to_right(Align::Min).with_main_wrap(true), |ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
        if r.notes.is_empty() {
            soft_pill(ui, Status::Ok, "Clean conditions", None);
        }
        for n in &r.notes {
            soft_pill(ui, Status::Warn, n.split(" — ").next().unwrap_or(n), Some(n));
        }
        ui.add_space(10.0);
        // the pills' margins, so the label sits on their text line
        Frame::new().inner_margin(Margin { left: 0, right: 0, top: 3, bottom: 4 }).show(ui, |ui| {
            ui.label(RichText::new("Now:").size(12.5).color(pal.text_faint)).on_hover_text("The checks for the next run");
        });
        for c in checks {
            let short = c.text.split(" — ").next().unwrap_or(&c.text);
            soft_pill(ui, c.status, short, (c.status != Status::Ok).then_some(c.text.as_str()));
        }
    });
}

/// The width a label needs on one line.
fn text_width(ui: &Ui, text: &RichText) -> f32 {
    egui::WidgetText::from(text.clone()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x
}

/// Puts a tile of the given width into a wrapping row. A `Frame` on its own takes whatever is left of the row and
/// wraps its text inside, a letter or two per line; asking for the width first makes the row start a new line instead.
fn wrapping_tile<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let row = ui.max_rect().width();
    ui.allocate_ui_with_layout(vec2(width.min(row), 0.0), Layout::left_to_right(Align::Min), |ui| {
        if width <= row {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        }
        add(ui)
    })
    .inner
}

/// A soft pill: a tinted background, a dot and the text in the status colour (the original's BenchPill).
fn soft_pill(ui: &mut Ui, st: Status, text: &str, tip: Option<&str>) {
    let c = st.color();
    let label = RichText::new(text).font(theme::bold(12.5)).color(c);
    // margins 9 + 11, dot 6, spacing 6, and a point to spare for rounding
    let width = 9.0 + 6.0 + 6.0 + text_width(ui, &label) + 11.0 + 1.0;
    let resp = wrapping_tile(ui, width, |ui| {
        Frame::new()
            .fill(mix(p().card, c, 0.13))
            .corner_radius(CornerRadius::same(11))
            .inner_margin(Margin { left: 9, right: 11, top: 3, bottom: 4 })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (dot, _) = ui.allocate_exact_size(vec2(6.0, 6.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.0, c);
                    ui.label(label);
                });
            })
            .response
    });
    if let Some(t) = tip {
        resp.on_hover_text(t);
    }
}

/// One check before the run as the original's tile: a tinted square with the icon, what was found in the status
/// colour and what to do under it.
fn check_tile(ui: &mut Ui, c: &Check) {
    let pal = p();
    let col = c.status.color();
    let (title, hint) = c.text.split_once(" — ").unwrap_or((&c.text, ""));
    let mut hint_chars = hint.chars();
    let hint: String = hint_chars.next().map(|f| f.to_uppercase().chain(hint_chars).collect()).unwrap_or_default();
    let title = RichText::new(title).font(theme::bold(12.5)).color(col);
    let hint = (!hint.is_empty()).then(|| RichText::new(&hint).size(11.5).color(pal.text_dim));
    let text_w = text_width(ui, &title).max(hint.as_ref().map_or(0.0, |h| text_width(ui, h)));
    // margins 8 + 12, icon 26, spacing 9, and a point to spare for rounding
    let width = 8.0 + 26.0 + 9.0 + text_w + 12.0 + 1.0;
    let resp = wrapping_tile(ui, width, |ui| {
        Frame::new()
            .fill(mix(pal.card, col, 0.10))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin { left: 8, right: 12, top: 6, bottom: 6 })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 9.0;
                    let (r, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    ui.painter().rect_filled(r, CornerRadius::same(7), mix(pal.card, col, 0.18));
                    crate::icons::paint(ui, Rect::from_center_size(r.center(), vec2(15.0, 15.0)), c.icon, col);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(title);
                        if let Some(h) = hint {
                            ui.label(h);
                        }
                    });
                });
            })
            .response
    });
    if c.status != Status::Ok {
        resp.on_hover_text(&c.text);
    }
}

/// While the run goes on: the step, the elapsed time, Stop, the progress and the three parts.
fn running_banner(ui: &mut Ui, j: &Job<BenchResult>, started: Option<Instant>) {
    let pal = p();
    let (frac, msg) = j.progress();
    let step = step_of(&msg);
    let cancelling = j.is_cancelled();
    ui.horizontal(|ui| {
        widgets::spinner(ui);
        let title = match step {
            _ if cancelling => "Cancelling…".to_string(),
            Some((i, _)) => format!("Now: {}", STEPS[i]),
            None => "Benchmark running".to_string(),
        };
        ui.label(RichText::new(title).font(theme::bold(18.0)).color(pal.text));
        if let Some((_, sub)) = step.filter(|_| !cancelling) {
            ui.label(RichText::new(sub).size(13.5).color(pal.accent));
        }
        if let Some(t) = started {
            ui.label(widgets::dim(clock_text(t.elapsed())));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::button(ui, "■  Stop").clicked() {
                j.cancel();
            }
        });
    });
    ui.add_space(2.0);
    widgets::progress(ui, frac, &format!("{:.0}%", frac * 100.0));
    ui.add_space(4.0);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
    let sw = (w - 16.0) / 3.0;
    for (i, name) in STEPS.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * (sw + 8.0), rect.top()), vec2(sw, 52.0));
        let (state, col, line) = match step {
            Some((n, _)) if i < n => ("done", pal.ok, pal.border),
            Some((n, sub)) if i == n => (sub, pal.accent, pal.accent),
            _ => ("next", pal.text_dim, pal.border),
        };
        ui.painter().rect(r, CornerRadius::same(6), Color32::TRANSPARENT, Stroke::new(1.0, line), StrokeKind::Inside);
        ui.painter().galley(r.min + vec2(10.0, 6.0), text(ui, name, theme::bold(12.5), pal.text, sw - 20.0), pal.text);
        ui.painter().galley(r.min + vec2(10.0, 24.0), text(ui, state, theme::regular(11.5), col, sw - 20.0), col);
        let track = Rect::from_min_size(r.min + vec2(10.0, 41.0), vec2(sw - 20.0, 4.0));
        ui.painter().rect_filled(track, CornerRadius::same(2), pal.gauge_track);
        let done = step_share(frac, i);
        if done > 0.0 {
            let fill = if done >= 1.0 { pal.ok } else { pal.accent };
            ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(track.width() * done, 4.0)), CornerRadius::same(2), fill);
        }
    }
    ui.add_space(2.0);
    ui.label(widgets::faint("Leave the PC alone until it finishes — anything else running lowers the marks."));
}

// ───────────────────────────── hero: the drawing and the general mark ─────────────────────────────

/// One callout of the drawing.
struct Callout {
    hardware: String,
    value: String,
    mark: Option<f64>,
    /// Rigsight does not measure graphics: that callout has no ring.
    measured: bool,
}

fn callouts(r: Option<&BenchResult>, m: Option<&Marks>, dev: &Devices) -> [Callout; 4] {
    let call = |part: usize| {
        let mark = part_mark(m, part);
        let (main, test) = main_value(r, part);
        let value = match (mark, main) {
            (Some(_), Some(v)) => format!("{v} · {test}"),
            _ => String::new(),
        };
        Callout { hardware: dev.of_part(part).to_string(), value, mark, measured: true }
    };
    [call(CPU), call(MEMORY), call(STORAGE), Callout { hardware: dev.gpu.clone(), value: "not measured in Rigsight".into(), mark: None, measured: false }]
}

fn hero(ui: &mut Ui, inv: Option<&Inventory>, r: Option<&BenchResult>, m: Option<&Marks>, dev: &Devices, h: f32) {
    let pal = p();
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    ui.painter().rect(rect, CornerRadius::same(10), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let inner = Rect::from_min_max(rect.min + vec2(12.0, 10.0), rect.max - vec2(20.0, 10.0));
    let right_w = (inner.width() / 2.9).max(300.0);
    let split = inner.right() - right_w;
    ui.painter().vline(split, inner.y_range(), Stroke::new(1.0, pal.border));
    let left = Rect::from_min_max(inner.min, pos2(split - 8.0, inner.bottom()));
    let drawing = inv.and_then(|i| {
        let kind = sketch::kind_for(&i.system.chassis, i.system.is_laptop || i.battery.present, &format!("{} {}", i.system.manufacturer, i.system.model))?;
        let hw = Hardware::of(i, &system_letter());
        let dgpu = hw.dedicated_gpu;
        Some((sketch::build(kind, &hw), dgpu))
    });
    let calls = callouts(r, m, dev);
    paint_sketch(ui, left, drawing.as_ref().map(|(model, dgpu)| (model, *dgpu && model.can_dgpu)), &calls);
    general_panel(ui, Rect::from_min_max(pos2(split + 20.0, inner.top() + 6.0), pos2(inner.right(), inner.bottom() - 6.0)), m.and_then(|m| m.general));
}

/// Scene units → screen.
struct Scene {
    origin: Pos2,
    k: f32,
}

impl Scene {
    fn at(&self, q: Pos2) -> Pos2 {
        self.origin + q.to_vec2() * self.k
    }
}

/// The computer and its callouts, scaled to `area` and aligned left (a wider area gives the texts more room).
fn paint_sketch(ui: &Ui, area: Rect, drawing: Option<(&Model, bool)>, calls: &[Callout; 4]) {
    let pal = p();
    let k = (area.width() / SCENE_W).min(area.height() / SCENE_H);
    let sc = Scene { origin: pos2(area.left(), area.top() + (area.height() - SCENE_H * k) / 2.0), k };
    let painter = ui.painter().with_clip_rect(area);
    let line_col = with_alpha(pal.text_dim, if pal.dark { 0.42 } else { 0.5 });
    let (order, ring_x, text_x) = match drawing {
        Some((model, dgpu)) => {
            paint_ops(&painter, &sc, model, dgpu, false, calls);
            let anchor_of = |part: usize| if part == GRAPHICS && !dgpu { CPU } else { part };
            let base = |ap: usize| model.lane[ap].unwrap_or(model.anchor[ap].y) * model.scale + model.offset.y;
            // graphics drawn as part of the processor: its line runs just under the processor's
            let lane_y = |part: usize| if anchor_of(part) != part { base(CPU) + 9.0 } else { base(part) };
            let rank = |part: usize| if part == GRAPHICS { 0.5 } else { part as f32 };
            let mut order = [CPU, MEMORY, STORAGE, GRAPHICS];
            order.sort_by(|a, b| lane_y(*a).total_cmp(&lane_y(*b)).then(rank(*a).total_cmp(&rank(*b))));
            // each line goes from its part (up or down to its lane), right past the drawing, then to its row: the rows
            // follow the lanes, so the lines never cross
            let x0 = (model.right() + 10.0).min(LEAD_END_X - 34.0);
            for (row, &part) in order.iter().enumerate() {
                let y = ROW_Y[row];
                let a = model.map(model.anchor[anchor_of(part)]);
                let ly = lane_y(part);
                let mut route = vec![a];
                if (ly - a.y).abs() > 0.5 {
                    route.push(pos2(a.x, ly));
                }
                if (ly - y).abs() > 3.0 {
                    route.push(pos2(x0, ly));
                    route.push(pos2(LEAD_END_X - 6.0, y));
                }
                // a callout without a ring: the line runs on to its text
                route.push(pos2(if calls[part].measured { LEAD_END_X } else { TEXT_X - 10.0 }, y));
                painter.add(PathShape::line(route.iter().map(|q| sc.at(*q)).collect(), Stroke::new(k, line_col)));
                painter.circle_filled(sc.at(a), 2.2 * k, HOT);
            }
            paint_ops(&painter, &sc, model, dgpu, true, calls);
            (order, RING_X, TEXT_X)
        }
        // without a drawing the callouts stand alone at the left
        None => ([CPU, MEMORY, GRAPHICS, STORAGE], 30.0, 60.0),
    };
    let tk = (0.95 / k).clamp(1.0, 1.6);
    let text_right = area.right() - 6.0;
    for (row, &part) in order.iter().enumerate() {
        let y = ROW_Y[row];
        let c = &calls[part];
        if c.measured {
            paint_ring(&painter, sc.at(pos2(ring_x, y)), 20.0 * k, 5.0 * k, c.mark, 13.5 * k);
        }
        let x = sc.at(pos2(text_x, 0.0)).x;
        let max_w = text_right - x;
        // the original places these lines by their baselines; the UI font's ascent is about 1.08 em
        let baseline = y - 4.0 - 2.0 * tk;
        let line = |s: &str, base: f32, size: f32, font: FontId, color: Color32| {
            if !s.is_empty() {
                let g = text(ui, s, font, color, max_w);
                painter.galley(pos2(x, sc.at(pos2(0.0, base - 1.08 * size)).y), g, color);
            }
        };
        line(NAMES[part], baseline, 13.0 * tk, theme::bold(13.0 * tk * k), pal.text);
        line(&c.hardware, baseline + 16.0 * tk, 11.5 * tk, theme::regular(11.5 * tk * k), pal.text_dim);
        let value_col = if c.measured { with_alpha(pal.text, 0.85) } else { pal.text_faint };
        line(&c.value, baseline + 32.0 * tk, 12.0 * tk, theme::regular(12.0 * tk * k), value_col);
    }
}

/// The shapes of the drawing (the ones drawn before or over the callout lines); a measured part takes its mark's colour.
fn paint_ops(painter: &Painter, sc: &Scene, model: &Model, dgpu: bool, front: bool, calls: &[Callout; 4]) {
    let pal = p();
    let s = model.scale * sc.k;
    let pt = |q: Pos2| sc.at(model.map(q));
    let tone = |dark: f32, light: f32| with_alpha(pal.text_dim, if pal.dark { dark } else { light });
    let case_fill = mix(pal.card, pal.text, if pal.dark { 0.04 } else { 0.025 });
    for op in model.ops.iter().filter(|o| o.front == front && (dgpu || !o.dgpu)) {
        let (col, width) = match op.style {
            Sty::Thin => (tone(0.38, 0.45), 0.95),
            Sty::Faint => (tone(0.27, 0.32), 0.8),
            Sty::Line | Sty::Filled | Sty::Case => (tone(0.62, 0.75), 1.5),
        };
        let mut stroke = Stroke::new(op.width.unwrap_or(width) * s, col);
        let mut fill = match op.style {
            Sty::Filled => pal.card,
            Sty::Case => case_fill,
            _ => Color32::TRANSPARENT,
        };
        let mark = op.part.and_then(|i| calls[i].mark);
        if let Some(mk) = mark {
            stroke = Stroke::new(1.6 * s, with_alpha(mark_color(mk), 0.62));
            fill = with_alpha(mark_color(mk), 0.05);
        }
        let poly = |points: &[Pos2]| points.iter().map(|q| pt(*q)).collect::<Vec<Pos2>>();
        match &op.shape {
            sketch::Shape::Shadow { center, radius } => {
                painter.add(egui::Shape::ellipse_filled(pt(*center), *radius * s, with_alpha(Color32::BLACK, if pal.dark { 0.35 } else { 0.08 })));
            }
            sketch::Shape::Rect { rect, corner } => {
                painter.rect(Rect::from_min_max(pt(rect.min), pt(rect.max)), CornerRadius::same((corner * s).round() as u8), fill, stroke, StrokeKind::Middle);
            }
            sketch::Shape::Circle { center, radius } => {
                painter.circle(pt(*center), radius * s, fill, stroke);
            }
            sketch::Shape::Poly { points, closed } => {
                let pts = poly(points);
                if *closed && fill != Color32::TRANSPARENT {
                    painter.add(PathShape::convex_polygon(pts, fill, stroke));
                } else if *closed {
                    painter.add(PathShape::closed_line(pts, stroke));
                } else {
                    painter.add(PathShape::line(pts, stroke));
                }
            }
            sketch::Shape::Fan { center, radius } => {
                painter.circle_stroke(pt(*center), radius * s, Stroke::new(1.5 * s, tone(0.62, 0.75)));
                let blade = mark.map(mark_color).unwrap_or(tone(0.85, 0.95));
                // seven thin curved blades from the hub to the rim
                for i in 0..7 {
                    let a = i as f32 * std::f32::consts::TAU / 7.0;
                    let at = |rr: f32, da: f32| *center + vec2((a + da).cos(), (a + da).sin()) * rr * *radius;
                    let start = at(0.2, 0.0);
                    let mut pts = vec![pt(start)];
                    pts.extend(sketch::quad(start, at(0.62, 0.18), at(0.9, 0.62), 8).into_iter().map(pt));
                    painter.add(PathShape::line(pts, Stroke::new(1.3 * s, blade)));
                }
                painter.circle_filled(pt(*center), (radius * 0.14).max(3.0) * s, blade);
            }
            sketch::Shape::EdgeFan { from, to } => {
                let (a, b) = (pt(*from), pt(*to));
                let len = (b - a).length();
                let dir = (b - a) / len.max(0.01);
                let edge = Stroke::new(5.0 * s, tone(0.5, 0.55));
                let mut d = 0.0;
                while d < len {
                    painter.line_segment([a + dir * d, a + dir * (d + 4.0 * s).min(len)], edge);
                    d += 9.0 * s;
                }
            }
            sketch::Shape::Pipe { points } => {
                painter.add(PathShape::line(poly(points), PathStroke::new(3.0 * s, with_alpha(COPPER, 0.6))));
            }
            sketch::Shape::Led { center } => {
                painter.circle_filled(pt(*center), 2.0 * s, LED);
            }
            sketch::Shape::Dot { center, radius } => {
                painter.circle_filled(pt(*center), radius * s, POWER);
            }
            sketch::Shape::Sheen { points } => {
                let c = if pal.dark { Color32::from_rgba_unmultiplied(255, 255, 255, 7) } else { Color32::from_rgba_unmultiplied(0x30, 0x50, 0x80, 6) };
                painter.add(PathShape::convex_polygon(poly(points), c, Stroke::NONE));
            }
        }
    }
}

/// A mark ring (MarkRing / the callout ring): the track, the mark's share of a full turn in its colour and the mark
/// inside; a short dash when there is no mark.
fn paint_ring(painter: &Painter, c: Pos2, r: f32, th: f32, mark: Option<f64>, font: f32) {
    let pal = p();
    painter.circle_stroke(c, r, Stroke::new(th, pal.gauge_track));
    match mark {
        Some(m) => {
            let sweep = (m.clamp(0.0, 10.0) / 10.0) as f32 * 359.5;
            if sweep > 0.5 {
                let col = mark_color(m);
                let n = ((sweep / 4.0) as usize).max(8);
                let pts: Vec<Pos2> = (0..=n)
                    .map(|i| {
                        let a = (-90.0 + sweep * i as f32 / n as f32).to_radians();
                        c + vec2(a.cos(), a.sin()) * r
                    })
                    .collect();
                // round ends, as the original's pen
                painter.circle_filled(pts[0], th / 2.0, col);
                painter.circle_filled(pts[n], th / 2.0, col);
                painter.add(PathShape::line(pts, Stroke::new(th, col)));
            }
            painter.text(c, Align2::CENTER_CENTER, format!("{m:.1}"), theme::bold(font), pal.text);
        }
        None => {
            painter.line_segment([c - vec2(r * 0.25, 0.0), c + vec2(r * 0.25, 0.0)], Stroke::new(1.5, with_alpha(pal.text_dim, 0.6)));
        }
    }
}

/// The general mark: its dial, the performance class with what it suits, the class bar and how to read the marks.
fn general_panel(ui: &Ui, area: Rect, general: Option<f64>) {
    let pal = p();
    let painter = ui.painter();
    let w = area.width();
    let cx = area.center().x;
    let caption = |s: &str| text(ui, s, theme::bold(11.5), pal.text_dim, w);
    let c1 = caption("GENERAL MARK");
    let c2 = caption("PERFORMANCE CLASS");
    let tier = general.map(tier_of);
    let name = text(ui, tier.map_or("—", |t| t.name), theme::bold(22.0), pal.text, w);
    let desc = tier.map_or_else(|| "worked out after the test".to_string(), |t| format!("Suitable for: {}", t.good_for));
    let desc = wrapped(ui, &desc, theme::regular(12.5), pal.text_dim, w, 2, Align::Center);
    let note = wrapped(
        ui,
        "Marks from 1 to 10, where 6 is a decent desktop of a few years ago. Treat them as estimates.",
        theme::regular(11.5),
        pal.text_faint,
        w,
        3,
        Align::Center,
    );
    let scale_h = 94.0;
    let rest = c1.size().y + 4.0 + 10.0 + c2.size().y + 4.0 + name.size().y + 2.0 + desc.size().y + 12.0 + scale_h + 12.0 + note.size().y;
    // in a low window the dial gives up height first, so the note under the bar stays inside the card
    let dial_h = (area.height() - rest).clamp(84.0, 122.0);
    let dial = vec2(dial_h * 1.15, dial_h);
    let total = rest + dial.y;
    let mut y = (area.center().y - total / 2.0).max(area.top());
    let centred = |g: Arc<Galley>, y: f32, color: Color32| painter.galley(pos2(cx - g.size().x / 2.0, y), g, color);
    let h = c1.size().y;
    centred(c1, y, pal.text_dim);
    y += h + 4.0;
    paint_dial(ui, Rect::from_min_size(pos2(cx - dial.x / 2.0, y), dial), general);
    y += dial.y + 10.0;
    let h = c2.size().y;
    centred(c2, y, pal.text_dim);
    y += h + 4.0;
    let h = name.size().y;
    centred(name, y, pal.text);
    y += h + 2.0;
    let h = desc.size().y;
    painter.galley(pos2(cx, y), desc, pal.text_dim);
    y += h + 12.0;
    paint_class_bar(ui, Rect::from_min_size(pos2(area.left(), y), vec2(w, scale_h)), general);
    y += scale_h + 12.0;
    painter.galley(pos2(cx, y), note, pal.text_faint);
}

/// The general mark's dial: the 270° block ring of the dashboard dials in 20 blocks, lit up to the mark in its colour.
fn paint_dial(ui: &Ui, rect: Rect, general: Option<f64>) {
    let pal = p();
    let painter = ui.painter();
    let big_r = rect.width().min(rect.height() * 1.06) / 2.0 - 2.0;
    let c = pos2(rect.center().x, rect.center().y + big_r * 0.06);
    let th = if big_r >= 40.0 { (big_r * 0.15).max(7.0) } else { (big_r * 0.24).max(4.0) };
    let r_in = big_r - th;
    let mid = big_r - th / 2.0;
    let n = 20;
    let seg = 270.0 / n as f32;
    let gap = (seg * 0.3).min(2.6);
    let lit = general.map_or(0.0, |g| (g.clamp(0.0, 10.0) / 10.0) as f32 * n as f32);
    let on = general.map_or(pal.accent, mark_color);
    for i in 0..n {
        let a0 = 135.0 + i as f32 * seg + gap / 2.0;
        let a1 = a0 + seg - gap;
        let pts: Vec<Pos2> = (0..=6)
            .map(|k| {
                let a = (a0 + (a1 - a0) * k as f32 / 6.0).to_radians();
                c + vec2(a.cos(), a.sin()) * mid
            })
            .collect();
        if lit >= i as f32 + 1.0 {
            painter.add(PathShape::line(pts, Stroke::new(th, on)));
        } else {
            painter.add(PathShape::line(pts.clone(), Stroke::new(th, pal.gauge_track)));
            // the block the mark ends in, lit as far as the mark goes into it
            if lit > i as f32 {
                painter.add(PathShape::line(pts, Stroke::new(th, on.gamma_multiply(0.3 + 0.7 * (lit - i as f32)))));
            }
        }
    }
    let value = general.map_or_else(|| "—".to_string(), |g| format!("{g:.1}"));
    let size = (r_in * 0.62).max(14.0);
    let g = painter.layout_no_wrap(value, theme::bold(size), pal.text);
    let vh = g.size().y;
    painter.galley(pos2(c.x - g.size().x / 2.0, c.y - vh * 0.62), g, pal.text);
    let caption = if general.is_some() { "of 10" } else { "not tested yet" };
    painter.text(pos2(c.x, c.y + vh * 0.42), Align2::CENTER_TOP, caption, theme::regular((r_in * 0.2).max(10.5)), pal.text_dim);
}

/// The red → green bar of the performance classes, one equal part per class, with ticks where a class ends, the class
/// names (two lines when a name is wider than its part) and a pin at the mark.
fn paint_class_bar(ui: &Ui, rect: Rect, general: Option<f64>) {
    let pal = p();
    let painter = ui.painter();
    let w = rect.width();
    let bar = Rect::from_min_size(pos2(rect.left(), rect.top() + 34.0), vec2(w, 14.0));
    let cy = bar.center().y;
    let rad = bar.height() / 2.0;
    painter.circle_filled(pos2(bar.left() + rad, cy), rad, mark_color(mark_at(0.0)));
    painter.circle_filled(pos2(bar.right() - rad, cy), rad, mark_color(mark_at(1.0)));
    let mut mesh = egui::Mesh::default();
    let (x0, x1) = (bar.left() + rad, bar.right() - rad);
    let steps = ((x1 - x0) / 2.0).max(1.0) as usize;
    for i in 0..=steps {
        let x = x0 + (x1 - x0) * i as f32 / steps as f32;
        let col = mark_color(mark_at(((x - bar.left()) / w) as f64));
        mesh.colored_vertex(pos2(x, bar.top()), col);
        mesh.colored_vertex(pos2(x, bar.bottom()), col);
        if i > 0 {
            let v = (i * 2) as u32;
            mesh.add_triangle(v - 2, v - 1, v);
            mesh.add_triangle(v - 1, v, v + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    let n = TIERS.len();
    let part = w / n as f32;
    let current = general.map(|g| tier_of(g).index);
    for (i, t) in TIERS.iter().enumerate() {
        if i > 0 {
            let x = bar.left() + part * i as f32;
            painter.rect_filled(Rect::from_min_size(pos2(x, bar.bottom() + 2.0), vec2(1.0, 6.0)), CornerRadius::ZERO, with_alpha(pal.text_dim, 0.6));
        }
        let on = current == Some(t.index);
        let font = if on { theme::bold(12.0) } else { theme::regular(12.0) };
        let col = if on { pal.text } else { pal.text_dim };
        // a name never breaks inside a word
        let word = t.name.split(' ').map(|wd| painter.layout_no_wrap(wd.to_string(), font.clone(), col).size().x).fold(0.0, f32::max);
        let g = wrapped(ui, t.name, font, col, (part - 4.0).max(word + 1.0), 2, Align::Center);
        let center = bar.left() + part * (i as f32 + 0.5);
        let gw = g.size().x;
        let gx = center.clamp(bar.left() + gw / 2.0, bar.right() - gw / 2.0);
        let top = bar.bottom() + 10.0;
        hover(ui, Rect::from_center_size(pos2(gx, top + g.size().y / 2.0), g.size()), ("bench-class", i), &format!("{}\nSuitable for: {}", t.name, t.good_for));
        painter.galley(pos2(gx, top), g, col);
    }
    if let Some(g) = general {
        let x = (bar.left() + w * tier_position(g) as f32).clamp(bar.left(), bar.right());
        let label = painter.layout_no_wrap(format!("{g:.1}"), theme::bold(12.5), pal.card);
        let size = label.size() + vec2(16.0, 3.0);
        let bubble = Rect::from_min_size(pos2((x - size.x / 2.0).clamp(rect.left(), rect.right() - size.x), rect.top()), size);
        painter.rect_filled(Rect::from_min_max(pos2(x - 1.0, bubble.bottom() - 1.0), pos2(x + 1.0, cy)), CornerRadius::ZERO, pal.text);
        painter.rect_filled(bubble, CornerRadius::same(6), pal.text);
        painter.galley(bubble.min + vec2(8.0, 1.0), label, pal.card);
        painter.circle(pos2(x, cy), 7.0, pal.card, Stroke::new(3.0, pal.text));
    }
}

// ───────────────────────────── component cards ─────────────────────────────

fn component_cards(ui: &mut Ui, inv: Option<&Inventory>, r: Option<&BenchResult>, m: Option<&Marks>, dev: &Devices) {
    let pal = p();
    let w = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(w, CARD_H), Sense::hover());
    let cw = (w - 3.0 * GAP) / 4.0;
    let weak = m.and_then(weakest);
    let single_channel = inv.is_some_and(|i| i.memory.modules.len() == 1);
    let is_hdd = inv.is_some_and(|i| {
        let sys = system_letter();
        i.disks.iter().any(|d| d.kind == "HDD" && d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(&sys)))
    });
    // the original's order: the parts of the drawing from top to bottom
    for (col, part) in [CPU, MEMORY, GRAPHICS, STORAGE].into_iter().enumerate() {
        let rect = Rect::from_min_size(pos2(row.left() + col as f32 * (cw + GAP), row.top()), vec2(cw, CARD_H));
        let is_weak = weak == Some(part);
        let edge = if is_weak { mix(pal.card, pal.warn, 0.5) } else { pal.border };
        ui.painter().rect(rect, CornerRadius::same(10), pal.card, Stroke::new(1.0, edge), StrokeKind::Inside);
        let inner = rect.shrink(16.0);
        if part == GRAPHICS {
            graphics_card(ui, inner, dev);
            continue;
        }
        let mark = part_mark(m, part);
        let note = r.map(|_| advice(part, mark, single_channel, is_hdd));
        let footer = r.and_then(|r| match part {
            CPU => Some((
                format!(
                    "Mandelbrot {} / {} Mpix/s · FFT {} / {} per s",
                    opt_fmt(r.single_mpix, |v| format!("{v:.0}")),
                    opt_fmt(r.multi_mpix, |v| format!("{v:.0}")),
                    opt_fmt(r.single_fft, |v| format!("{v:.0}")),
                    opt_fmt(r.multi_fft, |v| format!("{v:.0}"))
                ),
                pal.text_faint,
            )),
            STORAGE => match &r.disk_error {
                Some(e) => Some((e.clone(), pal.warn)),
                None if !r.disk_label.is_empty() => Some((format!("Drive: {}", r.disk_label), pal.text_faint)),
                None => None,
            },
            _ => None,
        });
        component_card(ui, inner, r, m, Card { part, device: dev.of_part(part), is_weak, note, footer });
    }
}

/// What a component card says besides the measured values.
struct Card<'a> {
    part: usize,
    device: &'a str,
    is_weak: bool,
    note: Option<&'static str>,
    footer: Option<(String, Color32)>,
}

/// The header of a card: the name, the hardware under it and (for a measured component) its mark ring at the right.
fn card_header(ui: &Ui, inner: Rect, part: usize, device: &str, mark: Option<Option<f64>>) {
    let pal = p();
    let painter = ui.painter();
    let ring = if mark.is_some() { 54.0 } else { 0.0 };
    let tw = inner.width() - ring;
    painter.galley(inner.min, text(ui, NAMES[part], theme::bold(15.0), pal.text, tw), pal.text);
    if !device.is_empty() {
        let g = text(ui, device, theme::regular(12.5), pal.text_dim, tw);
        let r = Rect::from_min_size(inner.min + vec2(0.0, 21.0), g.size());
        if g.elided {
            hover(ui, r, ("bench-device", part), device);
        }
        painter.galley(r.min, g, pal.text_dim);
    }
    if let Some(m) = mark {
        paint_ring(painter, pos2(inner.right() - 23.0, inner.top() + 21.0), 19.5, 5.0, m, 14.0);
    }
}

fn component_card(ui: &Ui, inner: Rect, r: Option<&BenchResult>, m: Option<&Marks>, card: Card) {
    let pal = p();
    let painter = ui.painter();
    let w = inner.width();
    let x = inner.left();
    let Card { part, device, is_weak, note, footer } = card;
    card_header(ui, inner, part, device, Some(part_mark(m, part)));
    let mut y = inner.top() + 54.0;
    // the main value and the test it comes from; "—  not tested yet" before a run
    let (main, test) = main_value(r, part);
    let caption = match (&main, r) {
        (Some(_), _) => test,
        (None, Some(_)) => "not measured",
        (None, None) => "not tested yet",
    };
    let big = text(ui, main.as_deref().unwrap_or("—"), theme::bold(24.0), pal.text, w * 0.7);
    let cap = text(ui, caption, theme::regular(12.5), pal.text_dim, w - big.size().x - 8.0);
    let bh = big.size().y;
    painter.galley(pos2(x + big.size().x + 8.0, y + bh - cap.size().y - 3.0), cap, pal.text_dim);
    painter.galley(pos2(x, y), big, pal.text);
    y += bh + 6.0;
    if is_weak {
        let g = text(ui, "▲ weakest component", theme::bold(12.0), pal.warn, w);
        let h = g.size().y;
        painter.galley(pos2(x, y), g, pal.warn);
        y += h + 2.0;
    }
    if let Some(n) = note {
        let g = wrapped(ui, n, theme::regular(12.5), pal.text, w, 2, Align::Min);
        let rect = Rect::from_min_size(pos2(x, y), g.size());
        if g.elided {
            hover(ui, rect, ("bench-advice", part), n);
        }
        painter.galley(rect.min, g, pal.text);
        y += rect.height();
    }
    y += 6.0;
    painter.hline(inner.x_range(), y, Stroke::new(1.0, pal.border));
    y += 9.0;
    for (i, t) in test_rows(r, m, part).iter().enumerate() {
        let mark_w = 34.0;
        let mk = text(ui, &mark_text(t.mark).replace('—', ""), theme::bold(12.5), t.mark.map(mark_ink).unwrap_or(pal.text_faint), mark_w);
        let val = text(ui, &t.value, theme::bold(12.5), pal.text, w * 0.55);
        let label = text(ui, t.label, theme::regular(12.5), pal.text_dim, w - mark_w - val.size().x - 16.0);
        let lh = label.size().y;
        hover(ui, Rect::from_min_size(pos2(x, y), label.size()), ("bench-test", part, i), t.tip);
        painter.galley(pos2(x, y), label, pal.text_dim);
        painter.galley(pos2(inner.right() - mark_w - 8.0 - val.size().x, y), val, pal.text);
        painter.galley(pos2(inner.right() - mk.size().x, y), mk, pal.text);
        y += lh + 4.0;
        // ten blocks, lit up to the mark in its colour
        let bw = (w - 9.0 * 2.0) / 10.0;
        let lit = t.mark.map_or(0, |v| v.round() as usize);
        for b in 0..10 {
            let col = match t.mark {
                Some(v) if b < lit => mark_color(v),
                _ => pal.gauge_track,
            };
            painter.rect_filled(Rect::from_min_size(pos2(x + b as f32 * (bw + 2.0), y), vec2(bw, 5.0)), CornerRadius::same(2), col);
        }
        y += 5.0 + 10.0;
    }
    if let Some((s, col)) = footer {
        let g = wrapped(ui, &s, theme::regular(12.0), col, w, 2, Align::Min);
        let rect = Rect::from_min_size(pos2(x, y), g.size());
        if g.elided {
            hover(ui, rect, ("bench-footer", part), &s);
        }
        painter.galley(rect.min, g, col);
    }
}

/// Rigsight measures no graphics: the card says so, with the adapter it would be.
fn graphics_card(ui: &Ui, inner: Rect, dev: &Devices) {
    let pal = p();
    card_header(ui, inner, GRAPHICS, &dev.gpu, None);
    let y = inner.top() + 54.0;
    let g = text(ui, "Not measured in Rigsight.", theme::regular(13.5), pal.text_dim, inner.width());
    let h = g.size().y;
    ui.painter().galley(pos2(inner.left(), y + 8.0), g, pal.text_dim);
    let body = wrapped(
        ui,
        "A graphics test needs a GPU compute or 3D workload; it is left out of Rigsight. The general mark uses the other three components.",
        theme::regular(12.0),
        pal.text_faint,
        inner.width(),
        6,
        Align::Min,
    );
    ui.painter().galley(pos2(inner.left(), y + 8.0 + h + 8.0), body, pal.text_faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_messages_name_their_component() {
        assert_eq!(step_of("Warming up the processor"), Some((0, "Warming up the processor")));
        assert_eq!(step_of("Processor · all threads · FFT"), Some((0, "all threads · FFT")));
        assert_eq!(step_of("Memory · latency"), Some((1, "latency")));
        assert_eq!(step_of("Disk · 4k random"), Some((2, "4k random")));
        assert_eq!(step_of("Done"), None);
        assert_eq!(step_of(""), None);
        assert_eq!(step_share(0.20, 0), 0.5);
        assert_eq!(step_share(0.20, 1), 0.0);
        assert_eq!(step_share(0.60, 1), 1.0);
        assert_eq!(step_share(1.0, 2), 1.0);
    }

    #[test]
    fn class_bar_position_round_trips() {
        for m in [1.0, 2.0, 3.3, 4.0, 5.4, 6.9, 7.0, 8.5, 9.9] {
            let back = mark_at(tier_position(m));
            assert!((back - m).abs() < 1e-9, "{m} → {back}");
        }
        assert_eq!(mark_at(0.0), 0.0);
        assert_eq!(mark_at(1.0), 10.0);
    }

    #[test]
    fn processor_names_are_shortened_for_display() {
        assert_eq!(short_cpu("Intel(R) Core(TM) i7-6700HQ CPU @ 2.60GHz"), "Intel Core i7-6700HQ");
        assert_eq!(short_cpu("AMD Ryzen 7 3700X 8-Core Processor"), "AMD Ryzen 7 3700X 8-Core Processor");
        assert_eq!(short_cpu(""), "");
    }

    #[test]
    fn weakest_needs_a_clear_gap() {
        let m = |p: Option<f64>, mem: Option<f64>, s: Option<f64>, g: Option<f64>| Marks {
            single: None,
            multi: None,
            processor: p,
            bandwidth: None,
            latency: None,
            memory: mem,
            seq_read: None,
            seq_write: None,
            rand_4k: None,
            storage: s,
            general: g,
        };
        assert_eq!(weakest(&m(Some(6.0), Some(6.0), Some(3.0), Some(5.0))), Some(STORAGE));
        assert_eq!(weakest(&m(Some(6.0), Some(5.8), Some(5.5), Some(5.8))), None);
        assert_eq!(weakest(&m(Some(6.0), None, None, Some(6.0))), None);
    }

    #[test]
    fn memory_line() {
        let mut inv = Inventory::default();
        assert_eq!(ram_text(&inv), "");
        let module = crate::inventory::RamModule { capacity: 8 << 30, kind: "DDR4".into(), configured_mhz: Some(2666), ..Default::default() };
        inv.memory.modules = vec![module.clone(), module];
        assert_eq!(ram_text(&inv), "16 GB DDR4-2666 · 2 modules");
    }
}
