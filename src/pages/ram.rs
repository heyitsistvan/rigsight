// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! RAM Memory, laid out like the original's page: a grid of cards that fills the visible height. On the left the live
//! use (gauge, in-use and committed charts, a footer of counters), the modules (one tile per slot, the module drawn in
//! its socket) and the diagnostics (a memory test inside Windows, `collect::ramtest`, that only runs when asked, and
//! Windows Memory Diagnostic); on the right the configuration and the processes that use the most memory.

use super::{Cx, Page as PageTrait};
use crate::collect::memstat::{self, MemFacts, PageReads};
use crate::collect::processes::{Monitor, ProcRow};
use crate::collect::ramtest::{self, PATTERNS, RamTestResult};
use crate::inventory::{MemoryInfo, RamModule};
use crate::sampler::{Live, ProcLive, Ring};
use crate::theme::{self, mix, p};
use crate::util::{Job, Loadable, fmt_bytes};
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, FontId, Galley, Layout, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Seconds of history in the two charts; `WINDOW_TEXT` says the same in words.
const WINDOW: usize = 300;
const WINDOW_TEXT: &str = "Last 5 minutes";
const GB: f64 = 1_073_741_824.0;
const GAP: f32 = 12.0;
const PAD: f32 = 18.0;
const RADIUS: u8 = 8;
/// From a card's top edge to the bottom of its title row.
const HEAD_H: f32 = 16.0 + 22.0;
const FOOT_H: f32 = 52.0;
/// Below this width the cards stack in one column.
const NARROW: f32 = 1000.0;
/// The gauge and the two charts need this much height.
const USAGE_MIN: f32 = 300.0;
const TILE_H: f32 = 206.0;
/// Narrower than this, a tile cuts its size line ("16 GB  DDR4 · 3200 MHz").
const TILE_MIN_W: f32 = 210.0;
const PIC_H: f32 = 74.0;
/// A laptop module is about 2.3 times as long as it is tall, much shorter than a desktop one.
const COMPACT_W: f32 = 170.0;
const PROC_PITCH: f32 = 27.0;
/// The most process rows the card can list (the original's limit); the stacked layout shows fewer.
const MAX_PROCS: usize = 30;
const NARROW_PROCS: usize = 12;
/// Space the app adds under every page: the grid stops above it, so a page that fits does not scroll.
const PAGE_BOTTOM: f32 = 12.0;
const HARD_FAULTS_TIP: &str =
    "Times per second Windows had to read memory back from the disk. A few are normal; hundreds for a long time mean the RAM is too small for the current load.";
const TEST_DESC: &str = "Writes patterns (walking ones, checkerboard, address in address, random) into free memory on every processor thread and reads them back.";

pub struct Page {
    test_mb: u32,
    passes: u32,
    job: Option<Job<RamTestResult>>,
    result: Option<RamTestResult>,
    /// Committed memory in GB, one value per sampler tick while the page is drawn: the sampler keeps no history of it.
    commit: Ring,
    last_tick: Option<u64>,
    perf: Option<Perf>,
    page_reads: Loadable<PageReads>,
    hard_faults: Option<f64>,
    facts: Loadable<MemFacts>,
    procs: Monitor,
    /// What the configuration and diagnostics cards needed on the last frame. Their text wraps, so they are measured
    /// while drawn and the grid follows on the next frame.
    config_need: f32,
    diag_need: f32,
}

impl Default for Page {
    fn default() -> Self {
        Page {
            test_mb: 1024,
            passes: 1,
            job: None,
            result: None,
            commit: Ring::default(),
            last_tick: None,
            perf: None,
            page_reads: Loadable::default(),
            hard_faults: None,
            facts: Loadable::default(),
            procs: Monitor::default(),
            config_need: 300.0,
            diag_need: 240.0,
        }
    }
}

/// The counters of GetPerformanceInfo, in bytes.
#[derive(Clone, Copy)]
struct Perf {
    commit: u64,
    limit: u64,
    /// The most ever committed since Windows started.
    peak: u64,
    cache: u64,
    physical: u64,
}

fn perf_info() -> Option<Perf> {
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut pi = PERFORMANCE_INFORMATION::default();
    unsafe { GetPerformanceInfo(&mut pi, std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32).ok()? };
    let page = pi.PageSize as u64;
    Some(Perf {
        commit: pi.CommitTotal as u64 * page,
        limit: pi.CommitLimit as u64 * page,
        peak: pi.CommitPeak as u64 * page,
        cache: pi.SystemCache as u64 * page,
        physical: pi.PhysicalTotal as u64 * page,
    })
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        if let Some(j) = &self.job {
            if let Some(r) = j.take() {
                let st = if r.errors > 0 { Status::Crit } else if r.cancelled { Status::Info } else { Status::Ok };
                let msg = if r.errors > 0 { format!("Memory test: {} error(s) found", r.errors) } else if r.cancelled { "Memory test cancelled".into() } else { "Memory test passed — no errors".into() };
                cx.toast(st, msg);
                self.result = Some(r);
                self.job = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
        }
        let ctx = ui.ctx().clone();
        self.page_reads.ensure(&ctx, || PageReads::open().ok_or_else(|| "Windows has no page-read counter here.".to_string()));
        self.facts.ensure(&ctx, || Ok(memstat::facts()));
        self.procs.keep_alive(&ctx);
        let shared = cx.live.clone();
        let live = shared.read();
        self.sample(&live);
        let mem = cx.inv.map(|i| &i.memory);
        let laptop = cx.inv.is_some_and(|i| i.system.is_laptop || i.battery.present);
        let procs = top_processes(&self.procs.snapshot().rows, &live);
        let avail = live.mem_total.saturating_sub(live.mem_used);
        let tiles = mem.map(|m| (m.slots.unwrap_or(0) as usize).max(m.modules.len())).unwrap_or(0);
        let w = ui.available_width();

        let (config_need, diag_need) = if w >= NARROW {
            // the original's grid: two parts for the left cards to 0.72 for the right column, which keeps 300 px
            let lw = ((w - GAP) * 2.0 / 2.72).floor().min(w - GAP - 300.0);
            let rw = w - GAP - lw;
            let cols = tile_cols(tiles, lw);
            let need = [USAGE_MIN.max(self.config_need), modules_height(mem.is_some(), tiles, cols), self.diag_need];
            let rows = fit_rows(need, [1.25, 1.0, 1.05], ui.available_height() - PAGE_BOTTOM - 2.0 * GAP);
            let (area, _) = ui.allocate_exact_size(vec2(w, rows.iter().sum::<f32>() + 2.0 * GAP), Sense::hover());
            let x2 = area.left() + lw + GAP;
            let y1 = area.top() + rows[0] + GAP;
            let y2 = y1 + rows[1] + GAP;
            self.usage_card(ui, Rect::from_min_size(area.min, vec2(lw, rows[0])), &live, mem);
            let config = self.config_card(ui, Rect::from_min_size(pos2(x2, area.top()), vec2(rw, rows[0])), mem);
            modules_card(ui, Rect::from_min_size(pos2(area.left(), y1), vec2(lw, rows[1])), mem, laptop, cols);
            let diag = self.diag_card(ui, Rect::from_min_size(pos2(area.left(), y2), vec2(lw, rows[2])), avail);
            procs_card(ui, Rect::from_min_max(pos2(x2, y1), pos2(area.right(), y2 + rows[2])), &procs, &live);
            (config, diag)
        } else {
            let shown = procs.len().clamp(1, NARROW_PROCS);
            let cols = tile_cols(tiles, w);
            let heights = [USAGE_MIN, self.config_need, modules_height(mem.is_some(), tiles, cols), self.diag_need, HEAD_H + 12.0 + shown as f32 * PROC_PITCH + 12.0];
            let (area, _) = ui.allocate_exact_size(vec2(w, heights.iter().sum::<f32>() + 4.0 * GAP), Sense::hover());
            let mut y = area.top();
            let mut next = |h: f32| {
                let r = Rect::from_min_size(pos2(area.left(), y), vec2(w, h));
                y += h + GAP;
                r
            };
            let (r_usage, r_config, r_modules, r_diag, r_procs) = (next(heights[0]), next(heights[1]), next(heights[2]), next(heights[3]), next(heights[4]));
            self.usage_card(ui, r_usage, &live, mem);
            let config = self.config_card(ui, r_config, mem);
            modules_card(ui, r_modules, mem, laptop, cols);
            let diag = self.diag_card(ui, r_diag, avail);
            procs_card(ui, r_procs, &procs[..shown.min(procs.len())], &live);
            (config, diag)
        };
        if (config_need - self.config_need).abs() > 0.5 || (diag_need - self.diag_need).abs() > 0.5 {
            self.config_need = config_need;
            self.diag_need = diag_need;
            ui.ctx().request_repaint();
        }
    }
}

impl Page {
    /// Once per sampler tick: the counters, the committed history and the hard-fault rate.
    fn sample(&mut self, live: &Live) {
        if self.last_tick == Some(live.tick) {
            return;
        }
        // ticks missed while another page was open are gaps in the chart, not a straight line across them
        if let Some(prev) = self.last_tick {
            for _ in 1..live.tick.saturating_sub(prev).min(WINDOW as u64) {
                self.commit.push(f32::NAN);
            }
        }
        self.last_tick = Some(live.tick);
        self.perf = perf_info();
        if let Some(pf) = self.perf {
            self.commit.push((pf.commit as f64 / GB) as f32);
        }
        self.hard_faults = self.page_reads.get().and_then(PageReads::rate);
    }

    fn usage_card(&self, ui: &mut Ui, r: Rect, live: &Live, mem: Option<&MemoryInfo>) {
        let pal = p();
        paint_box(ui, r);
        let pct = live.mem_pct();
        let (st, word) = if pct >= 90.0 {
            (Status::Crit, "Almost full")
        } else if pct >= 80.0 {
            (Status::Warn, "High")
        } else {
            (Status::Ok, "OK")
        };
        let installed: u64 = mem.map(|m| m.modules.iter().map(|x| x.capacity).sum::<u64>()).filter(|v| *v > 0).or(mem.map(|m| m.total)).unwrap_or(0);
        let title = if installed > 0 { format!("{:.0} GB installed · {} usable", installed as f64 / GB, gb(live.mem_total)) } else { format!("{} usable", gb(live.mem_total)) };
        paint_head(ui, r, "memory", &title, "", Right::Status(st, word));

        // the footer: four counters across the whole card
        let perf = self.perf;
        let page_file = match perf.map(|pf| pf.limit.saturating_sub(pf.physical)) {
            Some(b) if b as f64 >= 0.05 * GB => gb(b),
            Some(_) => "none".into(),
            None => "—".into(),
        };
        let cells = [
            ("Available", gb(live.mem_total.saturating_sub(live.mem_used))),
            ("Cached", perf.map(|pf| gb(pf.cache)).unwrap_or_else(|| "—".into())),
            ("Page file", page_file),
            ("Hard faults", self.hard_faults.map(|v| format!("{v:.0} /s")).unwrap_or_else(|| "—".into())),
        ];
        let foot = Rect::from_min_max(pos2(r.left(), r.bottom() - FOOT_H), r.max);
        let painter = ui.painter();
        painter.hline((foot.left() + 1.0)..=(foot.right() - 1.0), foot.top(), Stroke::new(1.0, pal.border));
        let cw = foot.width() / cells.len() as f32;
        for (i, (label, value)) in cells.iter().enumerate() {
            let x = foot.left() + i as f32 * cw;
            if i > 0 {
                painter.vline(x, (foot.top() + 9.0)..=(foot.bottom() - 9.0), Stroke::new(1.0, pal.border));
            }
            painter.text(pos2(x + PAD, foot.top() + 9.0), Align2::LEFT_TOP, *label, theme::regular(12.5), pal.text_dim);
            painter.galley(pos2(x + PAD, foot.top() + 26.0), text(ui, value, theme::bold(13.5), pal.text, cw - PAD - 8.0), pal.text);
        }
        hover(ui, Rect::from_min_size(pos2(foot.left() + 3.0 * cw, foot.top()), vec2(cw, FOOT_H)), "ram-faults", HARD_FAULTS_TIP);

        // the gauge in the first third, the two charts in the rest
        let body = Rect::from_min_max(pos2(r.left() + PAD, r.top() + HEAD_H + 10.0), pos2(r.right() - PAD, foot.top() - 12.0));
        let third = body.width() / 3.0;
        let size = (third - 20.0).min(body.height()).clamp(110.0, 180.0);
        let gauge = Rect::from_center_size(pos2(body.left() + third / 2.0, body.center().y), vec2(size, size));
        widgets::paint_ring(ui, gauge, Some(pct / 100.0), &format!("{pct:.0}"), "%", "in use", 0.85);

        let left = body.left() + third + 8.0;
        let col_w = (body.right() - left - 16.0) / 2.0;
        let total_gb = (live.mem_total as f64 / GB) as f32;
        let used: Vec<f32> = live.history.mem_pct.last_n(WINDOW).iter().map(|v| v / 100.0 * total_gb).collect();
        let highest = used.iter().copied().filter(|v| v.is_finite()).fold((live.mem_used as f64 / GB) as f32, f32::max);
        chart_column(
            ui,
            Rect::from_min_size(pos2(left, body.top()), vec2(col_w, body.height())),
            Column { label: "In use", value: gb(live.mem_used), color: pal.text, tip: None, data: &used, max: total_gb, note: format!("{WINDOW_TEXT} · highest {}", gb_f(highest as f64)), hint: None },
        );
        let commit = self.commit.last_n(WINDOW);
        let (value, color, max, note) = match perf {
            Some(pf) => {
                let f = pf.commit as f32 / pf.limit.max(1) as f32;
                (
                    format!("{:.1} / {:.1} GB", pf.commit as f64 / GB, pf.limit as f64 / GB),
                    if f >= 0.75 { widgets::fill_color(f) } else { pal.text },
                    (pf.limit as f64 / GB) as f32,
                    format!("RAM + page file · highest {}", gb(pf.peak)),
                )
            }
            None => ("—".into(), pal.text, 1.0, "RAM + page file".into()),
        };
        let filling = commit.iter().filter(|v| v.is_finite()).count() < 3;
        chart_column(
            ui,
            Rect::from_min_size(pos2(left + col_w + 16.0, body.top()), vec2(col_w, body.height())),
            Column {
                label: "Committed",
                value,
                color,
                tip: Some("Memory promised to programs, out of the most Windows can promise (RAM + page file)."),
                data: &commit,
                max,
                note,
                hint: filling.then_some("The chart fills while this page is open."),
            },
        );
    }

    /// Returns the height the card needs.
    fn config_card(&self, ui: &mut Ui, r: Rect, mem: Option<&MemoryInfo>) -> f32 {
        let pal = p();
        paint_box(ui, r);
        paint_head(ui, r, "settings", "Configuration", "", Right::Nothing);
        let top = r.top() + HEAD_H + 14.0;
        let Some(m) = mem else {
            let mut cu = child_ui(ui, Rect::from_min_max(pos2(r.left() + PAD, top), pos2(r.right() - PAD, r.bottom())), Layout::top_down(Align::Min));
            widgets::loading(&mut cu, "Reading the memory modules…");
            return top - r.top() + 40.0;
        };
        let facts = self.facts.get();
        let rows = config_facts(m, facts, self.facts.is_loading());
        let painter = ui.painter();
        let cw = (r.width() - 2.0 * PAD) / 2.0;
        let mut y = top;
        for (i, pair) in rows.chunks(2).enumerate() {
            let tall = pair.iter().any(|f| !f.sub.is_empty());
            for (j, f) in pair.iter().enumerate() {
                let x = r.left() + PAD + j as f32 * cw;
                painter.text(pos2(x, y), Align2::LEFT_TOP, f.label, theme::regular(12.5), pal.text_dim);
                let elided = paint_pair(ui, pos2(x, y + 17.0), (&f.value, theme::bold(14.5), f.color), (&f.suffix, theme::regular(14.0), pal.text_dim), cw - 14.0);
                if !f.sub.is_empty() {
                    painter.text(pos2(x, y + 38.0), Align2::LEFT_TOP, &f.sub, theme::regular(11.5), pal.text_faint);
                }
                if let Some(t) = f.tip.clone().or_else(|| elided.then(|| format!("{}{}", f.value, f.suffix))) {
                    hover(ui, Rect::from_min_size(pos2(x, y), vec2(cw - 14.0, if tall { 52.0 } else { 38.0 })), ("ram-cfg", i, j), &t);
                }
            }
            y += if tall { 62.0 } else { 48.0 };
        }

        // what is worth knowing, as chips that explain themselves on hover
        let found = findings(&m.modules, facts);
        if !found.is_empty() {
            let (l, rr) = (r.left() + PAD, r.right() - PAD);
            let mut x = l;
            for (k, f) in found.iter().enumerate() {
                let c = f.status.color();
                let g = text(ui, &f.text, theme::bold(12.0), c, rr - l - 18.0);
                let w = g.size().x + 18.0;
                if x > l && x + w > rr {
                    x = l;
                    y += 28.0;
                }
                let pill = Rect::from_min_size(pos2(x, y), vec2(w, 22.0));
                painter.rect_filled(pill, CornerRadius::same(11), mix(pal.card, c, 0.16));
                painter.galley(pos2(x + 9.0, pill.center().y - g.size().y / 2.0), g, c);
                hover(ui, pill, ("ram-finding", k), &f.tip);
                x += w + 6.0;
            }
            y += 30.0;
        }
        let note = if facts.and_then(|f| f.ecc).is_some() { "Timings are not reported by Windows." } else { "Timings and ECC are not reported by Windows." };
        painter.text(pos2(r.left() + PAD, y), Align2::LEFT_TOP, note, theme::regular(12.0), pal.text_faint);
        y += 18.0;

        // the channel advice sits in a band at the bottom, as in the original
        let mut band_h = 0.0;
        if let Some(advice) = channel_advice(&m.modules, m.slots.unwrap_or(0) as usize) {
            let g = wrapped(ui, advice, theme::regular(12.5), pal.text_dim, r.width() - 2.0 * PAD - 16.0);
            band_h = g.size().y + 20.0;
            let band = Rect::from_min_max(pos2(r.left(), r.bottom() - band_h), r.max);
            painter.hline((band.left() + 1.0)..=(band.right() - 1.0), band.top(), Stroke::new(1.0, pal.border));
            painter.circle_filled(pos2(band.left() + PAD + 4.0, band.top() + 18.0), 4.0, pal.warn);
            painter.galley(pos2(band.left() + PAD + 16.0, band.top() + 10.0), g, pal.text_dim);
        }
        y - r.top() + 16.0 + band_h
    }

    /// Returns the height the card needs.
    fn diag_card(&mut self, ui: &mut Ui, r: Rect, avail: u64) -> f32 {
        let pal = p();
        paint_box(ui, r);
        let st = match &self.result {
            Some(r) if r.errors > 0 => Right::Status(Status::Crit, "Errors found"),
            Some(r) if r.cancelled => Right::Status(Status::Info, "Cancelled"),
            Some(r) if r.error.is_some() => Right::Status(Status::Warn, "Incomplete"),
            Some(_) => Right::Status(Status::Ok, "Passed"),
            None => Right::Nothing,
        };
        paint_head(ui, r, "beaker", "Diagnostics", "", st);
        let inner = Rect::from_min_max(pos2(r.left() + PAD, r.top() + HEAD_H + 12.0), pos2(r.right() - PAD, r.bottom() - 12.0));
        let mut cu = child_ui(ui, inner, Layout::top_down(Align::Min));
        let ctx = cu.ctx().clone();
        // the test keeps 1 GB free for Windows and takes whole quarters of a gigabyte
        let max_mb = ((avail as i64 - (1i64 << 30)) / (1 << 20)).max(0) as u32 / 256 * 256;
        if max_mb >= 256 {
            self.test_mb = self.test_mb.clamp(256, max_mb);
        }
        let start = widgets::setting_row(&mut cu, true, "Memory test", TEST_DESC, |ui| match &self.job {
            Some(j) => {
                if widgets::button(ui, "Cancel").clicked() {
                    j.cancel();
                }
                false
            }
            None => max_mb >= 256 && widgets::primary_button(ui, "▶  Run test").clicked(),
        });
        if start {
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
            let cfg = ramtest::Config { bytes: (self.test_mb as usize) << 20, threads, passes: self.passes };
            self.result = None;
            self.job = Some(Job::spawn(&ctx, move |jc| ramtest::run(&cfg, &|| jc.cancelled(), &|f, m| jc.progress(f, m))));
        }
        if let Some(j) = &self.job {
            let (frac, msg) = j.progress();
            cu.horizontal(|ui| {
                widgets::spinner(ui);
                ui.label(RichText::new(if j.is_cancelled() { "Cancelling…" } else { "Testing memory" }).font(theme::bold(14.0)).color(pal.text));
            });
            widgets::progress(&mut cu, frac, &msg);
        } else if max_mb < 256 {
            widgets::note(&mut cu, Status::Warn, "Not enough free memory for a test (it keeps 1 GB free for Windows). Close some programs first.");
        } else {
            cu.horizontal(|ui| {
                ui.label(widgets::dim("Size"));
                ui.spacing_mut().slider_width = 200.0;
                ui.add(egui::Slider::new(&mut self.test_mb, 256..=max_mb).step_by(256.0).custom_formatter(|v, _| fmt_bytes((v as u64) << 20)));
                ui.add_space(10.0);
                ui.label(widgets::dim("Passes"));
                widgets::segmented(ui, &mut self.passes, &[(1, "1"), (2, "2"), (4, "4")]);
            });
        }
        if self.job.is_none()
            && let Some(res) = &self.result
        {
            cu.add_space(6.0);
            let (st, msg) = if let Some(e) = &res.error {
                (Status::Warn, format!("The test could not run completely: {e}"))
            } else if res.errors > 0 {
                (Status::Crit, format!("{} wrong value(s) read back — a memory module, its slot or the memory settings (XMP, voltage) are faulty.", res.errors))
            } else if res.cancelled {
                (Status::Info, format!("Cancelled after {} — no errors until then.", clock_text(Duration::from_secs_f64(res.secs))))
            } else {
                (Status::Ok, format!("No errors — {} pass(es) over {} in {}.", res.passes_done, fmt_bytes(res.bytes_tested), clock_text(Duration::from_secs_f64(res.secs))))
            };
            widgets::note(&mut cu, st, &msg);
            cu.add_space(4.0);
            pattern_cells(&mut cu, res);
            for f in &res.first_errors {
                cu.label(RichText::new(f).size(12.0).color(pal.crit));
            }
        }
        cu.add_space(8.0);
        widgets::setting_row(&mut cu, false, "Windows Memory Diagnostic", "Tests all of the memory at the next restart, before Windows starts.", |ui| {
            if widgets::button(ui, "Open…").on_hover_text("Tests all memory at the next restart (mdsched.exe asks before restarting)").clicked() {
                crate::util::launch("mdsched.exe", "");
            }
        });
        cu.label(widgets::faint("Only memory that Windows gives to this program is tested; Windows Memory Diagnostic tests the rest at boot."));
        HEAD_H + 12.0 + cu.min_rect().height() + 14.0
    }
}

// ───────────────────────────── layout ─────────────────────────────

/// Heights of rows that share `total`: in proportion to `weights`, but never below what a row needs. When the needs
/// alone are more than `total`, every row gets its need and the page scrolls.
fn fit_rows<const N: usize>(need: [f32; N], weights: [f32; N], total: f32) -> [f32; N] {
    let mut fixed = [false; N];
    loop {
        let free_w: f32 = (0..N).filter(|&i| !fixed[i]).map(|i| weights[i]).sum();
        let free_h = total - (0..N).filter(|&i| fixed[i]).map(|i| need[i]).sum::<f32>();
        if free_w <= 0.0 {
            return need;
        }
        let unit = free_h / free_w;
        let mut changed = false;
        for i in 0..N {
            if !fixed[i] && weights[i] * unit < need[i] {
                fixed[i] = true;
                changed = true;
            }
        }
        if !changed {
            let mut out = need;
            for i in 0..N {
                if !fixed[i] {
                    out[i] = (weights[i] * unit).floor();
                }
            }
            return out;
        }
    }
}

/// Tiles per row in a card `width` wide: as many as fit (two to four), spread evenly over the rows so four slots
/// that do not fit in one row make two rows of two rather than three and one.
fn tile_cols(tiles: usize, width: f32) -> usize {
    let fit = (((width - 2.0 * PAD + GAP) / (TILE_MIN_W + GAP)).floor().max(0.0) as usize).clamp(2, 4);
    let tiles = tiles.max(1);
    tiles.div_ceil(tiles.div_ceil(fit)).max(2)
}

fn modules_height(loaded: bool, tiles: usize, cols: usize) -> f32 {
    if !loaded || tiles == 0 {
        return HEAD_H + 60.0;
    }
    let rows = tiles.div_ceil(cols.max(1)) as f32;
    HEAD_H + 12.0 + rows * TILE_H + (rows - 1.0) * GAP + 16.0
}

// ───────────────────────────── drawing helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w` (`Galley::elided` says whether it was).
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

fn wrapped(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    ui.painter().layout(s.to_owned(), font, color, max_w.max(8.0))
}

/// How far below a one-line galley's top its letters stand.
fn baseline(g: &Galley) -> f32 {
    g.rows.first().and_then(|r| r.row.glyphs.first().map(|gl| r.pos.y + gl.pos.y)).unwrap_or(g.size().y)
}

/// Two texts on one baseline ("16 GB  DDR4 · 3200 MHz"). egui lines up mixed fonts by the bottom of their lines,
/// which sets a smaller or lighter font lower than the other's letters. Returns whether either text was cut.
fn paint_pair(ui: &Ui, pos: Pos2, first: (&str, FontId, Color32), second: (&str, FontId, Color32), max_w: f32) -> bool {
    let a = text(ui, first.0, first.1, first.2, max_w);
    let (aw, base, cut) = (a.size().x, pos.y + baseline(&a), a.elided);
    ui.painter().galley(pos, a, first.2);
    if second.0.is_empty() {
        return cut;
    }
    if max_w - aw < 16.0 {
        return true;
    }
    let b = text(ui, second.0, second.1, second.2, max_w - aw);
    let cut = cut || b.elided;
    let y = base - baseline(&b);
    ui.painter().galley(pos2(pos.x + aw, y), b, second.2);
    cut
}

fn hover(ui: &Ui, rect: Rect, key: impl std::hash::Hash + std::fmt::Debug, tip: &str) {
    ui.interact(rect, ui.make_persistent_id(key), Sense::hover()).on_hover_text(tip);
}

fn paint_box(ui: &Ui, rect: Rect) {
    let pal = p();
    ui.painter().rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
}

/// The Windows-style mark: a tick, "!" or "i" in a filled circle.
fn paint_mark(ui: &Ui, center: Pos2, size: f32, st: Status) {
    let name = match st {
        Status::Ok => "checkmark_circle_filled",
        Status::Info | Status::Idle => "info_filled",
        Status::Warn | Status::Crit => "error_circle_filled",
    };
    crate::icons::paint(ui, Rect::from_center_size(center, vec2(size, size)), name, st.color());
}

/// A child Ui confined to `r`, for real widgets inside a painted card.
fn child_ui(ui: &mut Ui, r: Rect, layout: Layout) -> Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(layout));
    child.set_clip_rect(r.intersect(ui.clip_rect()));
    child
}

/// What a card's title row shows at its right.
enum Right<'a> {
    Nothing,
    /// The mark and the word; the word keeps the text colour while all is well, as the original's.
    Status(Status, &'a str),
    Note(&'a str),
}

/// A card's title row: the icon, the title, a dim note right after it, and something at the right.
fn paint_head(ui: &Ui, r: Rect, icon: &str, title: &str, sub: &str, right: Right) {
    let pal = p();
    let painter = ui.painter();
    let cy = r.top() + 16.0 + 11.0;
    let x = r.left() + PAD;
    crate::icons::paint(ui, Rect::from_center_size(pos2(x + 9.0, cy), vec2(18.0, 18.0)), icon, pal.accent);
    let mut right_x = r.right() - PAD;
    match right {
        Right::Nothing => {}
        Right::Status(st, word) => {
            let color = if st == Status::Ok { pal.text } else { st.color() };
            let g = text(ui, word, theme::bold(13.0), color, 200.0);
            let gx = right_x - g.size().x;
            painter.galley(pos2(gx, cy - g.size().y / 2.0), g, color);
            paint_mark(ui, pos2(gx - 12.0, cy), 14.0, st);
            right_x = gx - 30.0;
        }
        Right::Note(s) => {
            let g = text(ui, s, theme::regular(12.5), pal.text_dim, (r.width() * 0.4).max(60.0));
            right_x -= g.size().x;
            painter.galley(pos2(right_x, cy - g.size().y / 2.0), g, pal.text_dim);
            right_x -= 16.0;
        }
    }
    let tx = x + 18.0 + 11.0;
    let max_w = right_x - tx;
    let tg = text(ui, title, theme::bold(15.5), pal.text, max_w);
    let tw = tg.size().x;
    if tg.elided {
        hover(ui, Rect::from_min_size(pos2(tx, cy - 10.0), vec2(tw, 20.0)), ("ram-head", title), title);
    }
    painter.galley(pos2(tx, cy - tg.size().y / 2.0), tg, pal.text);
    if !sub.is_empty() && max_w - tw > 40.0 {
        let sg = text(ui, sub, theme::regular(13.0), pal.text_dim, max_w - tw - 10.0);
        painter.galley(pos2(tx + tw + 10.0, cy - sg.size().y / 2.0 + 1.0), sg, pal.text_dim);
    }
}

// ───────────────────────────── formatting ─────────────────────────────

fn gb(bytes: u64) -> String {
    gb_f(bytes as f64 / GB)
}

fn gb_f(g: f64) -> String {
    if g >= 10.0 { format!("{g:.1} GB") } else { format!("{g:.2} GB") }
}

/// 2.0 → "2", 2.45 → "2.5" (the original's "0.#").
fn one_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// "m:ss" or "h:mm:ss".
fn clock_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// A value Windows filled in: not empty and not "Unknown".
fn known(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && !t.eq_ignore_ascii_case("unknown")
}

fn join_known(parts: &[&str], sep: &str) -> String {
    parts.iter().map(|s| s.trim()).filter(|s| known(s)).collect::<Vec<_>>().join(sep)
}

// ───────────────────────────── the usage card ─────────────────────────────

struct Column<'a> {
    label: &'a str,
    value: String,
    color: Color32,
    tip: Option<&'a str>,
    data: &'a [f32],
    max: f32,
    note: String,
    hint: Option<&'a str>,
}

/// A chart with its label and value above and a note below.
fn chart_column(ui: &mut Ui, r: Rect, c: Column) {
    let pal = p();
    let head_y = r.top() + 24.0;
    let vg = text(ui, &c.value, theme::bold(18.0), c.color, r.width() * 0.7);
    let vx = r.right() - vg.size().x;
    let lg = text(ui, c.label, theme::regular(12.5), pal.text_dim, vx - r.left() - 8.0);
    ui.painter().galley(pos2(r.left(), head_y - lg.size().y - 1.0), lg, pal.text_dim);
    ui.painter().galley(pos2(vx, head_y - vg.size().y + 2.0), vg, c.color);
    if let Some(t) = c.tip {
        hover(ui, Rect::from_min_max(r.min, pos2(r.right(), head_y + 2.0)), ("ram-chart", c.label), t);
    }
    let chart = Rect::from_min_max(pos2(r.left(), head_y + 6.0), pos2(r.right(), r.bottom() - 20.0));
    {
        let mut cu = child_ui(ui, chart, Layout::top_down(Align::Min));
        widgets::chart(
            &mut cu,
            chart.size(),
            &[Series { data: c.data, color: pal.chart_line, fill: true }],
            &ChartOpts { capacity: WINDOW, min: Some(0.0), max: Some(c.max), y_labels: false, fmt: |v| format!("{v:.2} GB"), ..Default::default() },
        );
    }
    if let Some(h) = c.hint {
        ui.painter().text(chart.center(), Align2::CENTER_CENTER, h, theme::regular(12.0), pal.text_faint);
    }
    ui.painter().text(pos2(r.left() + 2.0, r.bottom()), Align2::LEFT_BOTTOM, &c.note, theme::regular(11.5), pal.text_dim);
}

// ───────────────────────────── the configuration card ─────────────────────────────

struct Fact {
    label: &'static str,
    value: String,
    /// Dim text after the value ("· DDR4").
    suffix: String,
    /// A small line under the value ("rated 3600 MHz").
    sub: String,
    color: Color32,
    tip: Option<String>,
}

/// The facts on two columns, in the original's order where it has them.
fn config_facts(m: &MemoryInfo, facts: Option<&MemFacts>, loading: bool) -> Vec<Fact> {
    let pal = p();
    let first = m.modules.first();
    let fact = |label: &'static str, value: String| Fact { label, value, suffix: String::new(), sub: String::new(), color: pal.text, tip: None };
    let total = m.modules.iter().map(|x| x.capacity).sum::<u64>().max(m.total);

    let mut max = fact("Max capacity", m.max_capacity.filter(|c| *c > 0).map(|c| format!("{:.0} GB", c as f64 / GB)).unwrap_or_else(|| "—".into()));
    max.tip = Some("The most memory the board takes, as its firmware reports it.".into());

    let channels = channel_text(&m.modules);
    let mut channel = fact("Channel", channels.clone());
    if channels == "Single channel" {
        channel.color = pal.warn;
    } else if channels == "Dual channel (likely)" {
        channel.tip = Some("The firmware does not say which channel each module uses; identical modules in pairs run in dual channel.".into());
    }

    let kind = first.map(|x| x.kind.trim()).unwrap_or("");
    let (configured, rated) = (first.and_then(|x| x.configured_mhz), first.and_then(|x| x.speed_mhz));
    let mut speed = match configured.or(rated) {
        Some(s) => {
            let mut f = fact("Speed", format!("{s} MHz"));
            if !kind.is_empty() {
                f.suffix = format!(" · {kind}");
            }
            f
        }
        None => fact("Speed", crate::util::or_dash(kind)),
    };
    if let (Some(c), Some(s)) = (configured, rated)
        && c != s
    {
        speed.sub = format!("rated {s} MHz");
        speed.tip = Some(format!("Runs at {c} MHz · the module reports {s} MHz"));
    }

    let mut voltage = fact("Voltage", first.and_then(|x| x.voltage_mv).filter(|v| *v > 0).map(|v| format!("{:.2} V", v as f64 / 1000.0)).unwrap_or_else(|| "—".into()));
    if voltage.value == "—" {
        voltage.tip = Some("Not reported by the firmware.".into());
    }

    let mut ecc = match facts.and_then(|f| f.ecc) {
        Some(true) => Fact { color: pal.ok, ..fact("ECC", "ECC".into()) },
        Some(false) => Fact { color: pal.text_dim, ..fact("ECC", "Non-ECC".into()) },
        None if loading => fact("ECC", "…".into()),
        None => fact("ECC", "—".into()),
    };
    ecc.tip = Some("Error-correcting memory: modules with ECC carry check bits beside the data (72 bits instead of 64).".into());

    let slots = match m.slots {
        Some(s) => format!("{} of {s} used", m.modules.len()),
        None => format!("{} used", m.modules.len()),
    };
    vec![
        fact("Total", format!("{} GB", one_decimal(total as f64 / GB))),
        max,
        channel,
        speed,
        fact("Form factor", first.map(|x| crate::util::or_dash(&x.form_factor)).unwrap_or_else(|| "—".into())),
        voltage,
        ecc,
        fact("Slots", slots),
    ]
}

/// The channel letter in a slot / bank label: "P0 CHANNEL A" → 'A', "ChannelB-DIMM0" → 'B'.
fn channel_of(label: &str) -> Option<char> {
    let u = label.to_ascii_uppercase();
    let i = u.find("CHANNEL")?;
    u[i + 7..].chars().find(|c| !matches!(c, ' ' | '-' | '_')).filter(|c| c.is_ascii_alphanumeric())
}

/// "Dual channel", "Single channel", "Dual channel (likely)" …
fn channel_text(modules: &[RamModule]) -> String {
    if modules.is_empty() {
        return "—".into();
    }
    let mut chans: Vec<char> = modules.iter().filter_map(|m| channel_of(&m.bank).or_else(|| channel_of(&m.slot))).collect();
    chans.sort_unstable();
    chans.dedup();
    let word = |n: usize| match n {
        1 => "Single channel",
        2 => "Dual channel",
        3 => "Triple channel",
        _ => "Quad channel",
    };
    if !chans.is_empty() {
        return word(chans.len()).to_string();
    }
    match modules.len() {
        1 => "Single channel".into(),
        n if n % 2 == 0 && modules.iter().all(|m| m.capacity == modules[0].capacity) => "Dual channel (likely)".into(),
        _ => "Unknown".into(),
    }
}

/// What to do about single channel, in the original's words; None when there is nothing to do.
fn channel_advice(modules: &[RamModule], slots: usize) -> Option<&'static str> {
    if channel_text(modules) != "Single channel" {
        return None;
    }
    if modules.len() == 1 {
        (slots >= 2).then_some("A second matching module would turn on dual channel: up to twice the memory transfer speed.")
    } else {
        Some("Moving one module to the other channel would double the memory speed. Check the motherboard manual for the slot order.")
    }
}

/// Modules that differ: the original's "different modules" check.
fn mixed_modules(modules: &[RamModule]) -> Option<(Status, &'static str, &'static str)> {
    fn differ<T: PartialEq>(v: Vec<T>) -> bool {
        v.windows(2).any(|w| w[0] != w[1])
    }
    if modules.len() < 2 {
        return None;
    }
    let size = differ(modules.iter().map(|m| m.capacity).collect());
    let speed = differ(modules.iter().filter_map(|m| m.speed_mhz).collect());
    let part = differ(modules.iter().map(|m| m.part_number.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect());
    if size || speed {
        Some((
            Status::Warn,
            "Different modules mixed",
            "The modules differ in size or speed. All of them run at the speed of the slowest, and with different sizes only part of the memory works in dual channel. Identical modules are best.",
        ))
    } else if part {
        Some((Status::Info, "Modules of different models", "Same size and speed, but different models. Usually fine; if the PC freezes or crashes, test with one module at a time."))
    } else {
        None
    }
}

struct Finding {
    status: Status,
    text: String,
    tip: String,
}

fn findings(modules: &[RamModule], facts: Option<&MemFacts>) -> Vec<Finding> {
    let mut out = Vec::new();
    if let Some((status, text, tip)) = mixed_modules(modules) {
        out.push(Finding { status, text: text.into(), tip: tip.into() });
    }
    let Some(f) = facts else { return out };
    if let Some((when, errors)) = f.last_diagnostic {
        let date = when.format("%d %b %Y");
        out.push(if errors {
            Finding {
                status: Status::Crit,
                text: "Windows memory test: errors".into(),
                tip: format!("The Windows Memory Diagnostic of {date} found errors. A module is faulty: test them one at a time to find it, then replace it."),
            }
        } else {
            Finding { status: Status::Info, text: "Windows memory test: OK".into(), tip: format!("The Windows Memory Diagnostic of {date} found no errors.") }
        });
    }
    if let Some(n) = f.corrected_errors.filter(|n| *n > 0) {
        out.push(Finding {
            status: if n >= 10 { Status::Crit } else { Status::Warn },
            text: format!("{n} corrected memory errors"),
            tip: format!("In the last 30 days the hardware corrected {n} memory errors (ECC). Nothing was lost yet, but a module is starting to fail — plan to replace it."),
        });
    }
    out
}

// ───────────────────────────── the modules card ─────────────────────────────

fn modules_card(ui: &mut Ui, r: Rect, mem: Option<&MemoryInfo>, laptop: bool, cols: usize) {
    let pal = p();
    paint_box(ui, r);
    let Some(m) = mem else {
        paint_head(ui, r, "memory", "Modules", "", Right::Nothing);
        let mut cu = child_ui(ui, Rect::from_min_max(pos2(r.left() + PAD, r.top() + HEAD_H + 14.0), pos2(r.right() - PAD, r.bottom())), Layout::top_down(Align::Min));
        widgets::loading(&mut cu, "Reading the memory modules…");
        return;
    };
    let n = m.modules.len();
    let total = (m.slots.unwrap_or(0) as usize).max(n);
    let first = m.modules.first();
    let kind = first.map(|x| x.kind.trim()).unwrap_or("");
    let ff = first.map(|x| x.form_factor.trim()).unwrap_or("");
    paint_head(ui, r, "memory", "Modules", &format!("{n} of {total} slots populated"), Right::Note(&join_known(&[kind, ff], " · ")));
    if total == 0 {
        ui.painter().text(pos2(r.left() + PAD, r.top() + HEAD_H + 14.0), Align2::LEFT_TOP, "Windows reports no memory modules.", theme::regular(13.0), pal.text_dim);
        return;
    }
    let compact = is_compact(ff, kind, laptop);
    let area = Rect::from_min_max(pos2(r.left() + PAD, r.top() + HEAD_H + 12.0), pos2(r.right() - PAD, r.bottom() - 16.0));
    let cols = cols.max(1);
    let rows = total.div_ceil(cols);
    let tw = (area.width() - GAP * (cols - 1) as f32) / cols as f32;
    let th = ((area.height() - GAP * (rows - 1) as f32) / rows as f32).max(TILE_H);
    for i in 0..total {
        let tile = Rect::from_min_size(pos2(area.left() + (i % cols) as f32 * (tw + GAP), area.top() + (i / cols) as f32 * (th + GAP)), vec2(tw, th));
        module_tile(ui, tile, i + 1, m.modules.get(i), kind, ff, compact);
    }
}

/// The slot and the bank, since boards often give two slots the same name ("DIMM 0" on channels A and B).
fn slot_place(m: &RamModule) -> String {
    [m.slot.trim(), m.bank.trim()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

fn module_tip(slot_no: usize, m: &RamModule) -> String {
    let mut lines = vec![format!("Slot {slot_no}: {} GB {}", one_decimal(m.capacity as f64 / GB), join_known(&[&m.kind, &m.form_factor], " "))];
    match (m.speed_mhz, m.configured_mhz) {
        (Some(s), Some(c)) => lines.push(format!("Rated {s} MHz · configured {c} MHz")),
        (Some(s), None) => lines.push(format!("Rated {s} MHz")),
        (None, Some(c)) => lines.push(format!("Configured {c} MHz")),
        (None, None) => {}
    }
    if let Some(v) = m.voltage_mv.filter(|v| *v > 0) {
        lines.push(format!("Voltage {:.2} V", v as f64 / 1000.0));
    }
    let place = slot_place(m);
    if !place.is_empty() {
        lines.push(place);
    }
    lines.join("\n")
}

/// One slot. Windows often gives every module the same locator ("DIMM 0" twice, one per channel), so the tile is
/// titled by its position and the locator and bank go on the right, as in the original.
fn module_tile(ui: &Ui, r: Rect, slot_no: usize, m: Option<&RamModule>, kind: &str, ff: &str, compact: bool) {
    let pal = p();
    let painter = ui.painter();
    painter.rect(r, CornerRadius::same(6), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let x = r.left() + 14.0;
    let iw = r.width() - 28.0;
    let mut y = r.top() + 12.0;
    let title = text(ui, &format!("Slot {slot_no}"), theme::bold(12.5), pal.text_dim, iw);
    let title_w = title.size().x;
    painter.galley(pos2(x, y), title, pal.text_dim);
    if let Some(place) = m.map(slot_place).filter(|s| !s.is_empty()) {
        let g = text(ui, &place, theme::regular(11.5), pal.text_faint, iw - title_w - 12.0);
        painter.galley(pos2(x + iw - g.size().x, y + 1.0), g, pal.text_faint);
    }
    y += 28.0;
    // a free slot is drawn for the kind of module the others are
    let module_kind = m.map(|x| x.kind.trim()).unwrap_or(kind);
    let pic = Rect::from_min_size(pos2(x, y), vec2(if compact { iw.min(COMPACT_W) } else { iw }, PIC_H));
    if is_soldered(module_kind) {
        paint_soldered(painter, pic, module_kind);
    } else {
        paint_socket(painter, pic, module_kind, compact, m.is_some(), pal.card);
    }
    y += PIC_H + 12.0;
    match m {
        Some(m) => {
            let speed = m.configured_mhz.or(m.speed_mhz).map(|s| format!("{s} MHz")).unwrap_or_default();
            let detail = join_known(&[&m.kind, &speed], " · ");
            let size = format!("{} GB", one_decimal(m.capacity as f64 / GB));
            let detail = if detail.is_empty() { String::new() } else { format!("  {detail}") };
            paint_pair(ui, pos2(x, y), (&size, theme::bold(22.0), pal.text), (&detail, theme::regular(13.5), pal.text_dim), iw);
            y += 32.0;
            let maker = join_known(&[&m.manufacturer, &m.form_factor], " · ");
            painter.galley(pos2(x, y), text(ui, &crate::util::or_dash(&maker), theme::regular(12.5), pal.text_dim, iw), pal.text_dim);
            y += 18.0;
            if known(&m.part_number) {
                painter.galley(pos2(x, y), text(ui, m.part_number.trim(), theme::regular(12.0), pal.text_faint, iw), pal.text_faint);
            }
            hover(ui, r, ("ram-tile", slot_no), &module_tip(slot_no, m));
        }
        None => {
            painter.text(pos2(x, y), Align2::LEFT_TOP, "Free", theme::bold(22.0), pal.text_dim);
            y += 32.0;
            let what = join_known(&[ff, kind], " ");
            let line = if what.is_empty() { "Free slot".to_string() } else { format!("Takes a {what} module") };
            painter.galley(pos2(x, y), text(ui, &line, theme::regular(12.5), pal.text_faint, iw), pal.text_faint);
            hover(ui, r, ("ram-tile", slot_no), "Empty slot — a memory module can be added here.");
        }
    }
}

// ───────────────────────────── the module drawing ─────────────────────────────
// Ported from the original's DimmPicture / DimmSocketPicture. The materials are the same in both themes.

const PIN: Color32 = Color32::from_rgb(0xD6, 0xA9, 0x4A);
const SOCKET: Color32 = Color32::from_rgb(0x6B, 0x73, 0x80);
const SOCKET_BODY: Color32 = Color32::from_rgb(0x2B, 0x2F, 0x37);
const GROOVE: Color32 = Color32::from_rgb(0x0E, 0x10, 0x14);
const PCB: Color32 = Color32::from_rgb(0x1C, 0x35, 0x32);
const PCB_EDGE: Color32 = Color32::from_rgb(0x12, 0x26, 0x22);
const CHIP: Color32 = Color32::from_rgb(0x21, 0x26, 0x2E);
const CHIP_MARK: Color32 = Color32::from_rgb(0x5A, 0x60, 0x6A);
const STICKER_INK: Color32 = Color32::from_rgb(0x1B, 0x22, 0x30);

fn white(alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
}

/// A rectangle at (x, y) from the top left of `r`.
fn at(r: Rect, x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(r.left() + x, r.top() + y), vec2(w, h))
}

fn is_soldered(kind: &str) -> bool {
    kind.trim().to_ascii_uppercase().starts_with("LPDDR")
}

/// A laptop-size module (SO-DIMM, or memory soldered on the board). When the firmware does not say, a PC with a
/// battery is taken for a laptop.
fn is_compact(form_factor: &str, kind: &str, laptop: bool) -> bool {
    let f = form_factor.replace(['-', ' '], "").to_ascii_uppercase();
    if f.contains("SODIMM") || is_soldered(kind) {
        return true;
    }
    if !f.is_empty() && f != "OTHER" && f != "UNKNOWN" {
        return false;
    }
    laptop
}

/// Where the notch between the contacts sits, as a share of the width: each generation has its own place, so a module
/// cannot go into the wrong socket.
fn notch_position(kind: &str, so_dimm: bool) -> f32 {
    let t = kind.trim().to_ascii_uppercase();
    match (so_dimm, t.as_str()) {
        (true, "DDR5") => 0.50,
        (true, "DDR4") => 0.56,
        (true, "DDR3") => 0.36,
        (true, "DDR2") => 0.20,
        (true, _) => 0.50,
        (false, "DDR5") => 0.46,
        (false, "DDR4") => 0.49,
        (false, "DDR2") => 0.55,
        (false, _) => 0.40,
    }
}

/// The left edge of the notch, in whole pixels.
fn notch_left(width: i32, margin: i32, notch_w: i32, position: f32) -> i32 {
    margin + ((width - 2 * margin - notch_w).max(0) as f32 * position.clamp(0.0, 1.0)).round() as i32
}

/// Left edges of the contacts, in whole pixels so they are all equal: from the notch towards the ends at a constant
/// pitch; what is left at the ends (less than one pitch) is board.
fn pin_starts(width: i32, margin: i32, notch_left: i32, notch_w: i32, pitch: i32, pin_w: i32) -> Vec<i32> {
    let mut starts = Vec::new();
    if pitch <= 0 || pin_w <= 0 || pin_w > pitch || width <= 2 * margin {
        return starts;
    }
    let gap = pitch - pin_w;
    let mut x = notch_left - gap - pin_w;
    while x >= margin {
        starts.push(x);
        x -= pitch;
    }
    starts.reverse();
    let mut x = notch_left + notch_w + gap;
    while x + pin_w <= width - margin {
        starts.push(x);
        x += pitch;
    }
    starts
}

/// The module: green board, the chips, the SPD chip and a sticker with the memory type, the gold contacts with the
/// notch, and the side cut-outs for the clips (painted in `cut`, the colour behind the picture).
fn paint_module(painter: &Painter, r: Rect, kind: &str, so_dimm: bool, cut: Color32) {
    const MARGIN: f32 = 9.0;
    const PIN_AREA: f32 = 11.0;
    const TRACES: f32 = 4.0;
    let p = painter.with_clip_rect(r.intersect(painter.clip_rect()));
    let (w, h) = (r.width(), r.height());
    let pin_top = h - PIN_AREA + 1.0;
    let traces_top = h - PIN_AREA - TRACES;
    p.rect_filled(r, CornerRadius::same(3), PCB);
    p.rect_filled(at(r, 3.0, 0.4, w - 6.0, 0.8), CornerRadius::ZERO, white(0x29));
    let trace = Stroke::new(0.6, Color32::from_rgba_unmultiplied(0x3F, 0xD0, 0xA0, 0x24));
    let ty = traces_top - 3.0;
    let pt = |x: f32, y: f32| pos2(r.left() + x, r.top() + y);
    p.line_segment([pt(MARGIN, ty), pt(w * 0.28, ty)], trace);
    p.line_segment([pt(w * 0.28, ty), pt(w * 0.28 + 5.0, ty - 4.0)], trace);
    p.line_segment([pt(w * 0.28 + 5.0, ty - 4.0), pt(w * 0.46, ty - 4.0)], trace);
    p.line_segment([pt(w * 0.6, ty), pt(w - MARGIN, ty)], trace);

    // two groups of chips; between them the sticker with the memory type, and above it the SPD chip (DDR5: the PMIC)
    let (chip_top, chip_bottom, mid) = (7.0, traces_top - 5.0, w / 2.0);
    let mid_half = if so_dimm { 15.0 } else { 19.0 };
    let per_group = if so_dimm { 2 } else { 4 };
    for (from, to) in [(MARGIN, mid - mid_half), (mid + mid_half, w - MARGIN)] {
        let cw = (to - from - 3.0 * (per_group - 1) as f32) / per_group as f32;
        for i in 0..per_group {
            let c = at(r, from + i as f32 * (cw + 3.0), chip_top, cw, chip_bottom - chip_top);
            if c.width() >= 4.0 && c.height() >= 6.0 {
                p.rect_filled(c, CornerRadius::same(2), CHIP);
                p.rect_filled(Rect::from_min_size(c.min + vec2(2.0, 2.0), vec2((c.width() - 4.0).max(1.0), 1.4)), CornerRadius::same(1), white(0x17));
                p.circle_filled(pos2(c.left() + 3.2, c.bottom() - 3.2), 1.0, white(0x38));
            }
        }
    }
    let label = if kind.trim().is_empty() { "RAM" } else { kind.trim() };
    let g = p.layout_no_wrap(label.to_string(), theme::bold(7.5), STICKER_INK);
    let (sw, sh) = ((mid_half * 2.0 - 4.0).min((g.size().x + 6.0).max(22.0)), 11.0);
    let sy = chip_bottom - sh;
    if kind.to_ascii_uppercase().contains("DDR5") {
        p.rect_filled(at(r, mid - 7.0, chip_top + 1.0, 14.0, 9.0), CornerRadius::same(2), CHIP);
    } else {
        p.rect_filled(at(r, mid - 4.5, chip_top + 2.0, 9.0, 6.0), CornerRadius::same(1), CHIP);
    }
    let sticker = at(r, mid - sw / 2.0, sy, sw, sh);
    p.rect_filled(sticker, CornerRadius::same(2), Color32::from_rgba_unmultiplied(0xE8, 0xEC, 0xF2, 0xE0));
    p.galley(sticker.center() - g.size() / 2.0, g, STICKER_INK);
    p.rect_filled(at(r, 0.0, traces_top, w, TRACES), CornerRadius::ZERO, Color32::from_rgba_unmultiplied(0, 0, 0, 0x40));

    let (margin, notch_w, pitch, pin_w) = (MARGIN as i32, 7, 6, 4);
    let notch = notch_left(w.floor() as i32, margin, notch_w, notch_position(kind, so_dimm));
    for x in pin_starts(w.floor() as i32, margin, notch, notch_w, pitch, pin_w) {
        p.rect_filled(at(r, x as f32, pin_top, pin_w as f32, h - pin_top), CornerRadius::ZERO, PIN);
    }
    p.rect_filled(at(r, notch as f32, h - 12.0, notch_w as f32, 15.0), CornerRadius::same(3), cut);
    let cut_h = if so_dimm { 8.0 } else { 10.0 };
    let cut_y = if so_dimm { traces_top - cut_h - 1.0 } else { (h - cut_h) / 2.0 - 3.0 };
    p.rect_filled(at(r, -4.0, cut_y, 8.0, cut_h), CornerRadius::same(4), cut);
    p.rect_filled(at(r, w - 4.0, cut_y, 8.0, cut_h), CornerRadius::same(4), cut);
}

/// The corners of `r` turned by `degrees` (clockwise on screen) around `pivot`.
fn rotated(r: Rect, pivot: Pos2, degrees: f32) -> Vec<Pos2> {
    let (s, c) = degrees.to_radians().sin_cos();
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()]
        .iter()
        .map(|q| {
            let d = *q - pivot;
            pos2(pivot.x + d.x * c - d.y * s, pivot.y + d.x * s + d.y * c)
        })
        .collect()
}

/// The slot on the board: the socket and the clips at its ends. Occupied: the module seated in it, clips closed.
/// Empty: the groove with the contacts and the key, open clips, and the dotted outline of the module that would fit.
fn paint_socket(painter: &Painter, r: Rect, kind: &str, so_dimm: bool, installed: bool, cut: Color32) {
    const LATCH_W: f32 = 6.0;
    const HOUSING_H: f32 = 15.0;
    let (w, h) = (r.width(), r.height());
    let (hx, hw, hy) = (LATCH_W + 1.0, w - 2.0 * (LATCH_W + 1.0), h - HOUSING_H);
    let housing = at(r, hx, hy, hw, HOUSING_H);
    if installed {
        // the module is a little narrower than the socket, its contacts inside it
        paint_module(painter, at(r, (hx + 3.0).round(), 0.0, hw - 6.0, hy + 7.0), kind, so_dimm, cut);
        painter.rect(housing, CornerRadius::same(3), SOCKET_BODY, Stroke::new(1.0, SOCKET), StrokeKind::Inside);
        for left in [true, false] {
            let x = if left { 0.5 } else { w - LATCH_W - 0.5 };
            painter.rect_filled(at(r, x, h - 30.0, LATCH_W, 30.0), CornerRadius::same(2), SOCKET);
            painter.rect_filled(at(r, if left { x + LATCH_W - 2.0 } else { x - 2.0 }, h - 30.0, 4.0, 5.0), CornerRadius::same(2), SOCKET);
        }
        return;
    }
    let o = at(r, hx + 0.6, 0.6, hw - 1.2, hy - 3.0);
    painter.extend(Shape::dashed_line(&[o.left_top(), o.right_top(), o.right_bottom(), o.left_bottom(), o.left_top()], Stroke::new(1.2, SOCKET.gamma_multiply(0.75)), 3.0, 2.5));
    painter.rect(housing, CornerRadius::same(3), SOCKET_BODY, Stroke::new(1.0, SOCKET), StrokeKind::Inside);

    let (margin, notch_w, pitch, pin_w) = (3, 7, 6, 3);
    let width = hw.floor() as i32;
    let notch = notch_left(width, margin, notch_w, notch_position(kind, so_dimm));
    let (slot_y, nx) = (hy + 5.0, hx + notch as f32);
    painter.rect_filled(at(r, hx + 4.0, slot_y, nx - hx - 5.0, 5.0), CornerRadius::same(2), GROOVE);
    painter.rect_filled(at(r, nx + notch_w as f32 + 1.0, slot_y, hx + hw - 4.0 - (nx + notch_w as f32 + 1.0), 5.0), CornerRadius::same(2), GROOVE);
    for x in pin_starts(width, margin, notch, notch_w, pitch, pin_w) {
        let xx = hx + x as f32;
        if xx >= hx + 5.0 && xx <= hx + hw - 6.0 {
            painter.rect_filled(at(r, xx, slot_y + 1.5, pin_w as f32, 2.0), CornerRadius::ZERO, PIN.gamma_multiply(0.85));
        }
    }
    for left in [true, false] {
        let x = if left { 0.5 } else { w - LATCH_W - 0.5 };
        let pivot = pos2(r.left() + if left { x + LATCH_W } else { x }, r.bottom());
        painter.add(Shape::convex_polygon(rotated(at(r, x, h - 24.0, LATCH_W, 24.0), pivot, if left { -10.0 } else { 10.0 }), SOCKET, Stroke::NONE));
    }
}

/// Memory soldered on the board (LPDDR): a piece of the board with two memory chips and the traces between them. No
/// module, no contacts and no socket: there is nothing to take out.
fn paint_soldered(painter: &Painter, r: Rect, kind: &str) {
    let (w, h) = (r.width(), r.height());
    painter.rect_filled(r, CornerRadius::same(6), PCB);
    let o = r.shrink(0.5);
    painter.extend(Shape::dashed_line(&[o.left_top(), o.right_top(), o.right_bottom(), o.left_bottom(), o.left_top()], Stroke::new(1.0, PCB_EDGE), 3.0, 2.0));
    for i in 0..4 {
        painter.rect_filled(at(r, 6.0, h * (0.30 + i as f32 * 0.13), w - 12.0, 1.2), CornerRadius::ZERO, PCB_EDGE);
    }
    let size = (h - 22.0).min((w - 30.0) / 2.0);
    let (top, gap) = ((h - size) / 2.0 + 5.0, w - 2.0 * size - 24.0);
    for i in 0..2 {
        let c = at(r, 12.0 + i as f32 * (size + gap), top, size, size);
        painter.rect_filled(c, CornerRadius::same(2), CHIP);
        painter.circle_filled(c.min + vec2(5.0, 5.0), 1.6, CHIP_MARK);
        painter.rect_filled(at(c, 6.0, c.height() * 0.52, c.width() - 12.0, 1.5), CornerRadius::same(1), CHIP_MARK);
        painter.rect_filled(at(c, 6.0, c.height() * 0.52 + 5.0, (c.width() - 12.0) * 0.6, 1.5), CornerRadius::same(1), CHIP_MARK);
    }
    painter.text(pos2(r.center().x, r.top() + 4.0), Align2::CENTER_TOP, kind.trim(), theme::bold(8.5), white(204));
}

// ───────────────────────────── the diagnostics card ─────────────────────────────

/// Errors per pattern on equal columns.
fn pattern_cells(ui: &mut Ui, r: &RamTestResult) {
    let pal = p();
    let cw = ui.available_width() / PATTERNS.len() as f32;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, pat) in PATTERNS.iter().enumerate() {
            let e = r.per_pattern[i];
            ui.allocate_ui_with_layout(vec2(cw, 38.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width((cw - 12.0).max(20.0));
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(widgets::small(pat.name())).truncate());
                let (t, c) = if e == 0 { ("0 errors".to_string(), pal.ok) } else { (format!("{e} errors"), pal.crit) };
                ui.label(RichText::new(t).font(theme::bold(13.5)).color(c));
            });
        }
    });
}

// ───────────────────────────── the processes card ─────────────────────────────

/// The processes by memory, the instances of one program added up. This page's own process sampler lists them all, so
/// the card can fill its height; until its first sample, the live sampler's ten.
fn top_processes(rows: &[ProcRow], live: &Live) -> Vec<ProcLive> {
    if rows.is_empty() { live.top_mem.clone() } else { group_by_name(rows) }
}

fn group_by_name(rows: &[ProcRow]) -> Vec<ProcLive> {
    let mut by_name: HashMap<String, ProcLive> = HashMap::new();
    for r in rows {
        let name = r.name.trim_end_matches(".exe");
        if name.is_empty() || name == "System Idle Process" || name == "Idle" {
            continue;
        }
        let e = by_name.entry(name.to_string()).or_insert_with(|| ProcLive { name: name.to_string(), ..Default::default() });
        e.count += 1;
        e.cpu += r.cpu;
        e.mem += r.mem;
    }
    let mut v: Vec<ProcLive> = by_name.into_values().collect();
    v.sort_by(|a, b| b.mem.cmp(&a.mem).then_with(|| a.name.cmp(&b.name)));
    v.truncate(MAX_PROCS);
    v
}

/// "1.23 GB" from a gigabyte up, "254 MB" below.
fn proc_mem_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 { format!("{:.2} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

/// One row per program: the name (and how many instances), twelve blocks against the biggest one, the memory.
fn procs_card(ui: &Ui, r: Rect, procs: &[ProcLive], live: &Live) {
    let pal = p();
    paint_box(ui, r);
    let count = (live.process_count > 0).then(|| format!("{} running", live.process_count));
    paint_head(ui, r, "pulse", "Top processes", "", count.as_deref().map(Right::Note).unwrap_or(Right::Nothing));
    let painter = ui.painter();
    let top = r.top() + HEAD_H + 12.0;
    let Some(biggest) = procs.first() else {
        painter.text(pos2(r.left() + PAD, top), Align2::LEFT_TOP, "—", theme::regular(13.0), pal.text_dim);
        return;
    };
    let fit = ((r.bottom() - 12.0 - top) / PROC_PITCH).floor().max(0.0) as usize;
    let max = biggest.mem.max(1) as f32;
    let ram = live.mem_total.max(1) as f64;
    let (value_w, bar_w) = (70.0, 96.0);
    let bar_x = r.right() - PAD - value_w - bar_w;
    let block_w = (bar_w - 11.0 * 2.0) / 12.0;
    for (i, pr) in procs.iter().take(fit).enumerate() {
        let cy = top + i as f32 * PROC_PITCH + 9.0;
        let name = if pr.count > 1 { format!("{} · {}", pr.name, pr.count) } else { pr.name.clone() };
        let g = text(ui, &name, theme::regular(14.0), pal.text, bar_x - r.left() - PAD - 12.0);
        painter.galley(pos2(r.left() + PAD, cy - g.size().y / 2.0), g, pal.text);
        let lit = ((pr.mem as f32 / max * 12.0).round() as usize).clamp(1, 12);
        for k in 0..12 {
            let b = Rect::from_min_size(pos2(bar_x + k as f32 * (block_w + 2.0), cy - 3.5), vec2(block_w, 7.0));
            painter.rect_filled(b, CornerRadius::same(1), if k < lit { pal.accent } else { mix(pal.card, pal.text_dim, 0.22) });
        }
        painter.text(pos2(r.right() - PAD, cy), Align2::RIGHT_CENTER, proc_mem_text(pr.mem), theme::bold(14.5), pal.text);
        let row = Rect::from_min_max(pos2(r.left() + PAD, cy - 11.0), pos2(r.right() - PAD, cy + 11.0));
        let instances = if pr.count > 1 { format!(" ({} processes)", pr.count) } else { String::new() };
        hover(ui, row, ("ram-proc", i), &format!("{}{instances}: {} · {:.1}% of the RAM", pr.name, fmt_bytes(pr.mem), pr.mem as f64 / ram * 100.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(slot: &str, bank: &str, gb: u64) -> RamModule {
        RamModule { slot: slot.into(), bank: bank.into(), capacity: gb << 30, ..Default::default() }
    }

    #[test]
    fn channels_from_labels() {
        assert_eq!(channel_of("P0 CHANNEL A"), Some('A'));
        assert_eq!(channel_of("ChannelB-DIMM0"), Some('B'));
        assert_eq!(channel_of("BANK 0"), None);
        assert_eq!(channel_text(&[m("DIMM 0", "P0 CHANNEL A", 16), m("DIMM 0", "P0 CHANNEL B", 16)]), "Dual channel");
        assert_eq!(channel_text(&[m("DIMM 0", "P0 CHANNEL A", 8), m("DIMM 1", "P0 CHANNEL A", 8)]), "Single channel");
        assert_eq!(channel_text(&[m("DIMM1", "BANK 0", 8), m("DIMM2", "BANK 1", 8)]), "Dual channel (likely)");
        assert_eq!(channel_text(&[m("DIMM1", "BANK 0", 8)]), "Single channel");
        assert_eq!(channel_text(&[]), "—");
    }

    #[test]
    fn advice_only_for_single_channel() {
        assert!(channel_advice(&[m("DIMM1", "BANK 0", 8)], 2).is_some_and(|a| a.contains("second matching module")));
        assert_eq!(channel_advice(&[m("DIMM1", "BANK 0", 8)], 1), None);
        assert!(channel_advice(&[m("DIMM 0", "P0 CHANNEL A", 8), m("DIMM 1", "P0 CHANNEL A", 8)], 4).is_some_and(|a| a.contains("other channel")));
        assert_eq!(channel_advice(&[m("DIMM 0", "P0 CHANNEL A", 16), m("DIMM 0", "P0 CHANNEL B", 16)], 2), None);
        assert_eq!(channel_advice(&[], 2), None);
    }

    #[test]
    fn mixed_modules_are_found() {
        let a = RamModule { speed_mhz: Some(3200), part_number: "AAA".into(), ..m("A", "", 8) };
        assert_eq!(mixed_modules(std::slice::from_ref(&a)), None);
        assert_eq!(mixed_modules(&[a.clone(), a.clone()]), None);
        assert_eq!(mixed_modules(&[a.clone(), RamModule { capacity: 16 << 30, ..a.clone() }]).map(|x| x.0), Some(Status::Warn));
        assert_eq!(mixed_modules(&[a.clone(), RamModule { speed_mhz: Some(2666), ..a.clone() }]).map(|x| x.0), Some(Status::Warn));
        assert_eq!(mixed_modules(&[a.clone(), RamModule { part_number: "bbb ".into(), ..a.clone() }]).map(|x| x.0), Some(Status::Info));
        assert_eq!(mixed_modules(&[a.clone(), RamModule { part_number: " aaa".into(), ..a }]), None);
    }

    #[test]
    fn rows_fill_the_height_in_proportion() {
        assert_eq!(fit_rows([100.0, 100.0], [1.0, 1.0], 600.0), [300.0, 300.0]);
        assert_eq!(fit_rows([100.0, 100.0, 100.0], [1.25, 1.0, 0.75], 600.0), [250.0, 200.0, 150.0]);
        // a row that needs more than its share keeps its need; the others share the rest
        assert_eq!(fit_rows([400.0, 100.0, 100.0], [1.0, 1.0, 1.0], 600.0), [400.0, 100.0, 100.0]);
        assert_eq!(fit_rows([350.0, 100.0, 100.0], [1.0, 1.0, 1.0], 650.0), [350.0, 150.0, 150.0]);
        // not enough room: every row gets what it needs
        assert_eq!(fit_rows([300.0, 300.0], [1.0, 1.0], 400.0), [300.0, 300.0]);
    }

    #[test]
    fn module_tiles_rows() {
        assert_eq!(modules_height(false, 4, 4), HEAD_H + 60.0);
        assert_eq!(modules_height(true, 0, 2), HEAD_H + 60.0);
        assert_eq!(modules_height(true, 2, 2), HEAD_H + 12.0 + TILE_H + 16.0);
        assert_eq!(modules_height(true, 8, 4), HEAD_H + 12.0 + 2.0 * TILE_H + GAP + 16.0);
        // the tightest wide layout leaves the modules card about 690 points
        assert_eq!(tile_cols(2, 690.0), 2);
        assert_eq!(tile_cols(4, 690.0), 2);
        assert_eq!(tile_cols(1, 1200.0), 2);
        assert_eq!(tile_cols(4, 1200.0), 4);
        assert_eq!(tile_cols(6, 1200.0), 3);
        assert_eq!(tile_cols(8, 1200.0), 4);
        assert_eq!(tile_cols(4, 0.0), 2);
    }

    #[test]
    fn processes_are_grouped_by_program() {
        let row = |name: &str, mem: u64| ProcRow { name: name.into(), mem, ..Default::default() };
        let v = group_by_name(&[row("msedge.exe", 100), row("msedge.exe", 50), row("dwm.exe", 120), row("System Idle Process", 8), row("Registry", 10)]);
        assert_eq!(v.iter().map(|p| (p.name.as_str(), p.count, p.mem)).collect::<Vec<_>>(), [("msedge", 2, 150), ("dwm", 1, 120), ("Registry", 1, 10)]);
        let many: Vec<ProcRow> = (0..40).map(|i| row(&format!("p{i}.exe"), i)).collect();
        assert_eq!(group_by_name(&many).len(), MAX_PROCS);
    }

    #[test]
    fn memory_texts() {
        assert_eq!(gb(8 << 30), "8.00 GB");
        assert_eq!(gb(32 << 30), "32.0 GB");
        assert_eq!(one_decimal(16.0), "16");
        assert_eq!(one_decimal(7.94), "7.9");
        assert_eq!(proc_mem_text(254 << 20), "254 MB");
        assert_eq!(proc_mem_text((1.23 * 1024.0) as u64 * 1_048_576), "1.23 GB");
        assert_eq!(clock_text(Duration::from_secs(75)), "1:15");
        assert_eq!(clock_text(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn laptop_modules() {
        assert!(is_compact("SO-DIMM", "DDR4", false));
        assert!(is_compact("", "LPDDR5", false));
        assert!(!is_compact("DIMM", "DDR4", true));
        assert!(is_compact("", "DDR4", true));
        assert!(!is_compact("", "DDR4", false));
        assert!(is_soldered("lpddr4"));
        assert!(!is_soldered("DDR4"));
    }

    #[test]
    fn contacts_are_equal_at_every_width() {
        let (margin, notch_w, pitch, pin_w) = (9, 7, 6, 4);
        for width in 120..=520 {
            for pos in [0.36, 0.49, 0.56] {
                let notch = notch_left(width, margin, notch_w, pos);
                let pins = pin_starts(width, margin, notch, notch_w, pitch, pin_w);
                assert!(pins.len() > 10, "width {width}");
                let (left, right): (Vec<i32>, Vec<i32>) = pins.iter().partition(|x| **x < notch);
                assert!(left.windows(2).all(|w| w[1] - w[0] == pitch), "width {width}");
                assert!(right.windows(2).all(|w| w[1] - w[0] == pitch), "width {width}");
                assert!(pins.iter().all(|x| x + pin_w <= notch || *x >= notch + notch_w), "width {width}");
                assert!(pins.iter().all(|x| *x >= margin && x + pin_w <= width - margin), "width {width}");
                assert_eq!(notch - (left[left.len() - 1] + pin_w), right[0] - (notch + notch_w));
            }
        }
        assert!(pin_starts(10, 9, 9, 7, 6, 4).is_empty());
        assert!(pin_starts(300, 9, 150, 7, 0, 4).is_empty());
        assert_ne!(notch_position("DDR4", false), notch_position("DDR5", false));
        assert_ne!(notch_position("DDR4", false), notch_position("DDR4", true));
    }
}
