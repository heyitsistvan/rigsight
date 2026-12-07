// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! RAM Memory: live use, configuration (type, speed, channels), modules and free slots, the processes that use the most
//! memory, and a memory test inside Windows (`collect::ramtest`) that only runs when asked.

use super::stress::{chart_title, clock_text, process_rows, two_cols};
use super::{Cx, Page as PageTrait};
use crate::collect::ramtest::{self, PATTERNS, RamTestResult};
use crate::inventory::{MemoryInfo, RamModule};
use crate::sampler::{Live, ProcLive};
use crate::theme::{self, p};
use crate::util::{Job, fmt_bytes};
use crate::widgets::{self, ChartOpts, Series, Status};
use egui::{Align, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui, vec2};
use std::time::Duration;

const WINDOW: usize = 300;
const GB: f64 = 1_073_741_824.0;

pub struct Page {
    test_mb: u32,
    passes: u32,
    job: Option<Job<RamTestResult>>,
    result: Option<RamTestResult>,
}

impl Default for Page {
    fn default() -> Self {
        Page { test_mb: 1024, passes: 1, job: None, result: None }
    }
}

/// Committed bytes, commit limit and file-cache bytes from GetPerformanceInfo.
fn perf_info() -> Option<(u64, u64, u64)> {
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut pi = PERFORMANCE_INFORMATION::default();
    unsafe { GetPerformanceInfo(&mut pi, std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32).ok()? };
    let page = pi.PageSize as u64;
    Some((pi.CommitTotal as u64 * page, pi.CommitLimit as u64 * page, pi.SystemCache as u64 * page))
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

fn gb(b: u64) -> String {
    let g = b as f64 / GB;
    if g >= 10.0 { format!("{g:.1} GB") } else { format!("{g:.2} GB") }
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
        let shared = cx.live.clone();
        let live = shared.read();
        let mem = cx.inv.map(|i| i.memory.clone());
        let wide = ui.available_width() > 1000.0;
        if wide {
            two_cols(ui, 0.6, |ui| usage_card(ui, &live, mem.as_ref()), |ui| config_card(ui, mem.as_ref()));
        } else {
            usage_card(ui, &live, mem.as_ref());
            ui.add_space(8.0);
            config_card(ui, mem.as_ref());
        }
        ui.add_space(8.0);
        modules_card(ui, mem.as_ref());
        ui.add_space(8.0);
        let avail = live.mem_total.saturating_sub(live.mem_used);
        if wide {
            two_cols(ui, 0.55, |ui| self.test_card(ui, avail), |ui| procs_card(ui, &live));
        } else {
            self.test_card(ui, avail);
            ui.add_space(8.0);
            procs_card(ui, &live);
        }
    }
}

fn usage_card(ui: &mut Ui, live: &Live, mem: Option<&MemoryInfo>) {
    let pct = live.mem_pct();
    let st = if pct >= 90.0 { (Status::Crit, "Almost full") } else if pct >= 80.0 { (Status::Warn, "High") } else { (Status::Ok, "OK") };
    let installed: u64 = mem.map(|m| m.modules.iter().map(|x| x.capacity).sum::<u64>()).filter(|v| *v > 0).or(mem.map(|m| m.total)).unwrap_or(0);
    let title = if installed > 0 {
        format!("{:.0} GB installed · {} usable", installed as f64 / GB, gb(live.mem_total))
    } else {
        format!("{} usable", gb(live.mem_total))
    };
    let perf = perf_info();
    widgets::card(ui, |ui| {
        widgets::card_header(ui, "▦", &title, Some(st));
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(170.0, 170.0), Layout::top_down(Align::Center), |ui| {
                ui.add_space(6.0);
                widgets::ring_gauge(ui, 150.0, Some(pct / 100.0), &format!("{pct:.0}"), "%", "in use", 0.85);
            });
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                let w = ui.available_width();
                let hi = live.history.mem_pct.max_last(WINDOW).unwrap_or(pct);
                chart_title(ui, "In use", &format!("highest {hi:.0}%"), &gb(live.mem_used));
                let data = live.history.mem_pct.last_n(WINDOW);
                widgets::chart(
                    ui,
                    vec2(w, 96.0),
                    &[Series { data: &data, color: p().chart_line, fill: true }],
                    &ChartOpts { capacity: WINDOW, min: Some(0.0), max: Some(100.0), fmt: |v| format!("{v:.0}%"), ..Default::default() },
                );
                ui.add_space(4.0);
                match perf {
                    Some((commit, limit, _)) => {
                        let f = commit as f32 / limit.max(1) as f32;
                        widgets::usage_row(ui, "Committed (RAM + page file promised to programs)", &format!("{} / {}", gb(commit), gb(limit)), f, widgets::fill_color(f));
                    }
                    None => {
                        ui.label(widgets::dim("Committed: —"));
                    }
                }
            });
        });
        widgets::footer_cells(
            ui,
            &[
                ("In use", gb(live.mem_used)),
                ("Available", gb(live.mem_total.saturating_sub(live.mem_used))),
                ("Cached", perf.map(|p| gb(p.2)).unwrap_or_else(|| "—".into())),
                ("Processes", live.process_count.to_string()),
            ],
        );
    });
}

fn config_card(ui: &mut Ui, mem: Option<&MemoryInfo>) {
    widgets::card(ui, |ui| {
        widgets::card_header(ui, "⚙", "Configuration", None);
        let Some(m) = mem else {
            widgets::loading(ui, "Reading the memory modules…");
            return;
        };
        let first = m.modules.first();
        let speed = first
            .map(|x| match (x.configured_mhz, x.speed_mhz) {
                (Some(c), Some(s)) if c != s => format!("{c} MHz (rated {s} MHz)"),
                (Some(c), _) => format!("{c} MHz"),
                (None, Some(s)) => format!("{s} MHz"),
                _ => "—".into(),
            })
            .unwrap_or_else(|| "—".into());
        let slots = match m.slots {
            Some(s) => format!("{} of {s} used", m.modules.len()),
            None => format!("{} used", m.modules.len()),
        };
        let rows = [
            ("Total", gb(m.modules.iter().map(|x| x.capacity).sum::<u64>().max(m.total))),
            ("Type", first.map(|x| crate::util::or_dash(&x.kind)).unwrap_or_else(|| "—".into())),
            ("Speed", speed),
            ("Channels", channel_text(&m.modules)),
            ("Form factor", first.map(|x| crate::util::or_dash(&x.form_factor)).unwrap_or_else(|| "—".into())),
            ("Voltage", first.and_then(|x| x.voltage_mv).filter(|v| *v > 0).map(|v| format!("{:.2} V", v as f64 / 1000.0)).unwrap_or_else(|| "—".into())),
            ("Slots", slots),
            ("Maximum supported", m.max_capacity.filter(|c| *c > 0).map(|c| format!("{:.0} GB", c as f64 / GB)).unwrap_or_else(|| "—".into())),
        ];
        widgets::kv_grid(ui, "ram-config", &rows);
        ui.add_space(4.0);
        ui.label(widgets::faint("Timings and ECC are not reported by Windows."));
    });
}

fn modules_card(ui: &mut Ui, mem: Option<&MemoryInfo>) {
    widgets::card(ui, |ui| {
        let Some(m) = mem else {
            widgets::card_header(ui, "▤", "Modules", None);
            widgets::loading(ui, "Reading the memory modules…");
            return;
        };
        let n = m.modules.len();
        let total_slots = m.slots.map(|s| s as usize).unwrap_or(n).max(n);
        let head = format!("{n} of {total_slots} slots populated");
        widgets::card_header(ui, "▤", "Modules", Some((Status::Idle, &head)));
        let kind = m.modules.first().map(|x| x.kind.clone()).unwrap_or_default();
        let ff = m.modules.first().map(|x| x.form_factor.clone()).unwrap_or_default();
        let tile_w = ((ui.available_width() - 12.0 * 3.0) / 4.0).clamp(220.0, 300.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
            for (i, x) in m.modules.iter().enumerate() {
                ui.push_id(("module", i), |ui| module_tile(ui, tile_w, Some(x), &kind, &ff));
            }
            for i in n..total_slots {
                ui.push_id(("free", i), |ui| module_tile(ui, tile_w, None, &kind, &ff));
            }
        });
    });
}

fn module_tile(ui: &mut Ui, w: f32, m: Option<&RamModule>, kind: &str, ff: &str) {
    let pal = p();
    Frame::new()
        .fill(pal.card_alt)
        .stroke(Stroke::new(1.0, if m.is_some() { pal.border } else { pal.border.gamma_multiply(0.6) }))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(w - 24.0);
            ui.set_min_height(92.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| match m {
                Some(m) => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(crate::util::or_dash(&m.slot)).font(theme::bold(13.0)).color(pal.text_dim));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(widgets::faint(crate::util::or_dash(&m.bank)));
                        });
                    });
                    ui.label(RichText::new(format!("{:.0} GB", m.capacity as f64 / GB)).font(theme::bold(20.0)).color(pal.text));
                    let speed = m.configured_mhz.or(m.speed_mhz).map(|s| format!("{s} MHz")).unwrap_or_else(|| "—".into());
                    ui.label(RichText::new(format!("{} · {} · {}", crate::util::or_dash(&m.kind), speed, crate::util::or_dash(&m.form_factor))).color(pal.text).size(12.5));
                    let maker = [m.manufacturer.trim(), m.part_number.trim()].iter().filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown")).copied().collect::<Vec<_>>().join(" · ");
                    ui.add(egui::Label::new(widgets::faint(crate::util::or_dash(&maker))).truncate());
                }
                None => {
                    ui.label(RichText::new("Free slot").font(theme::bold(13.0)).color(pal.text_faint));
                    ui.label(RichText::new("Free").font(theme::bold(20.0)).color(pal.text_faint));
                    let what = [ff.trim(), kind.trim()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
                    let what = if what.is_empty() { "a memory".to_string() } else { format!("a {what}") };
                    ui.label(widgets::faint(format!("Takes {what} module")));
                }
            });
        });
}

impl Page {
    fn test_card(&mut self, ui: &mut Ui, avail: u64) {
        widgets::card(ui, |ui| {
            let st = match &self.result {
                Some(r) if r.errors > 0 => Some((Status::Crit, "Errors found")),
                Some(r) if r.cancelled => Some((Status::Info, "Cancelled")),
                Some(r) if r.error.is_some() => Some((Status::Warn, "Incomplete")),
                Some(_) => Some((Status::Ok, "Passed")),
                None => None,
            };
            widgets::card_header(ui, "✚", "Memory test", st);
            let max_mb = ((avail as i64 - (1i64 << 30)) / (1 << 20)).max(0) as u32 / 256 * 256;
            if let Some(j) = &self.job {
                let (frac, msg) = j.progress();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(if j.is_cancelled() { "Cancelling…" } else { "Testing memory" }).font(theme::bold(14.0)).color(p().text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Cancel").clicked() {
                            j.cancel();
                        }
                    });
                });
                widgets::progress(ui, frac, &msg);
                return;
            }
            ui.label(widgets::dim("Writes patterns (walking ones, checkerboard, address in address, random) into free memory on every processor thread and reads them back."));
            ui.add_space(4.0);
            if max_mb < 256 {
                widgets::note(ui, Status::Warn, "Not enough free memory for a test (it keeps 1 GB free for Windows). Close some programs first.");
            } else {
                self.test_mb = self.test_mb.clamp(256, max_mb);
                ui.horizontal(|ui| {
                    ui.label(widgets::dim("Size"));
                    ui.spacing_mut().slider_width = 200.0;
                    ui.add(egui::Slider::new(&mut self.test_mb, 256..=max_mb).step_by(256.0).custom_formatter(|v, _| fmt_bytes((v as u64) << 20)));
                    ui.add_space(10.0);
                    ui.label(widgets::dim("Passes"));
                    widgets::segmented(ui, &mut self.passes, &[(1, "1"), (2, "2"), (4, "4")]);
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, "▶  Run test").clicked() {
                        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
                        let cfg = ramtest::Config { bytes: (self.test_mb as usize) << 20, threads, passes: self.passes };
                        self.result = None;
                        self.job = Some(Job::spawn(ui.ctx(), move |jc| ramtest::run(&cfg, &|| jc.cancelled(), &|f, m| jc.progress(f, m))));
                    }
                    if widgets::button(ui, "Windows Memory Diagnostic…").on_hover_text("Tests all memory at the next restart (mdsched.exe asks before restarting)").clicked() {
                        crate::util::launch("mdsched.exe", "");
                    }
                });
            }
            if let Some(r) = &self.result {
                ui.add_space(6.0);
                let summary = if let Some(e) = &r.error {
                    (Status::Warn, format!("The test could not run completely: {e}"))
                } else if r.errors > 0 {
                    (Status::Crit, format!("{} wrong value(s) read back — a memory module, its slot or the memory settings (XMP, voltage) are faulty.", r.errors))
                } else if r.cancelled {
                    (Status::Info, format!("Cancelled after {} — no errors until then.", clock_text(Duration::from_secs_f64(r.secs))))
                } else {
                    (Status::Ok, format!("No errors — {} pass(es) over {} in {}.", r.passes_done, fmt_bytes(r.bytes_tested), clock_text(Duration::from_secs_f64(r.secs))))
                };
                widgets::note(ui, summary.0, &summary.1);
                egui::Grid::new("ramtest-patterns").num_columns(2).spacing([18.0, 3.0]).show(ui, |ui| {
                    for (i, pat) in PATTERNS.iter().enumerate() {
                        ui.label(widgets::dim(pat.name()));
                        let e = r.per_pattern[i];
                        ui.label(RichText::new(if e == 0 { "0 errors".to_string() } else { format!("{e} errors") }).color(if e == 0 { p().ok } else { p().crit }));
                        ui.end_row();
                    }
                });
                for f in &r.first_errors {
                    ui.label(RichText::new(f).size(12.0).color(p().crit));
                }
            }
            ui.add_space(4.0);
            ui.label(widgets::faint("Only memory that Windows gives to this program is tested; Windows Memory Diagnostic tests the rest at boot."));
        });
    }
}

fn procs_card(ui: &mut Ui, live: &Live) {
    widgets::card(ui, |ui| {
        widgets::card_header(ui, "≡", "Top processes", Some((Status::Idle, "by memory")));
        let procs: Vec<ProcLive> = live.top_mem.iter().take(9).cloned().collect();
        let total = live.mem_total.max(1) as f32;
        process_rows(ui, "ram-procs", &procs, |pr| (pr.mem as f32 / total * 4.0, fmt_bytes(pr.mem)));
        ui.label(widgets::faint("Bar: share of the memory (full bar = a quarter of the RAM)."));
    });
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
}
