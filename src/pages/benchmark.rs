// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Benchmark: processor (one thread / all threads), memory (bandwidth, latency) and disk (sequential, 4K random) measured
//! in about a minute, turned into 1–10 marks, a general mark and a performance class. Nothing runs until Start is
//! pressed; the run can be cancelled; results are saved as JSON in Data\Benchmark.

use super::stress::{clock_text, two_cols};
use super::{Cx, Page as PageTrait};
use crate::collect::bench::{self, BenchResult, Marks};
use crate::collect::diskbench;
use crate::logic::bench_score::{TIERS, tier_of, tier_position};
use crate::sampler::Live;
use crate::theme::{self, mix, p};
use crate::util::{Job, Loadable, fmt_bytes};
use crate::widgets::{self, Status, mark_color};
use egui::epaint::{PathShape, PathStroke};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Ui, pos2, vec2};
use std::time::{Duration, Instant};

const TOP_H: f32 = 268.0;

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

/// (status, text) of the conditions that make results lower than they should be.
fn pre_checks(live: &Live) -> Vec<(Status, String)> {
    let mut v = Vec::new();
    if live.battery.present && live.battery.on_ac == Some(false) {
        v.push((Status::Warn, "On battery — Windows slows the processor; plug in the charger".to_string()));
    }
    let recent = live.history.cpu_load.last_n(10);
    let avg = if recent.is_empty() { live.cpu_load } else { recent.iter().sum::<f32>() / recent.len() as f32 };
    if avg > 25.0 {
        v.push((Status::Warn, format!("Processor already busy ({avg:.0}%) — close other programs")));
    }
    let tmp = std::env::temp_dir();
    match diskbench::free_space(&tmp) {
        Some(f) if f < (1u64 << 30) => v.push((Status::Crit, format!("Only {} free on the system drive — the disk test needs 1 GB", fmt_bytes(f)))),
        Some(f) => v.push((Status::Ok, format!("{} free for the disk test", fmt_bytes(f)))),
        None => {}
    }
    v
}

/// A ring coloured by the mark (red → green), the mark in the middle.
fn mark_ring(ui: &mut Ui, size: f32, mark: Option<f64>, caption: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_mark_ring(ui, rect, mark, caption);
}

fn paint_mark_ring(ui: &Ui, rect: Rect, mark: Option<f64>, caption: &str) {
    let pal = p();
    let painter = ui.painter();
    let c = rect.center();
    let radius = rect.width().min(rect.height()) * 0.42;
    let thick = (radius * 0.16).max(4.0);
    let start = 135f32.to_radians();
    let sweep = 270f32.to_radians();
    let arc = |from: f32, to: f32| -> Vec<Pos2> {
        let n = 48;
        (0..=n).map(|k| {
            let a = start + sweep * (from + (to - from) * k as f32 / n as f32);
            c + vec2(a.cos(), a.sin()) * radius
        }).collect()
    };
    painter.add(PathShape::line(arc(0.0, 1.0), PathStroke::new(thick, pal.gauge_track)));
    let col = mark.map(mark_color).unwrap_or(pal.text_faint);
    if let Some(m) = mark {
        let f = (m / 10.0).clamp(0.02, 1.0) as f32;
        painter.add(PathShape::line(arc(0.0, f), PathStroke::new(thick, col)));
    }
    let txt = mark.map(|m| format!("{m:.1}")).unwrap_or_else(|| "—".into());
    painter.text(c - vec2(0.0, radius * 0.12), Align2::CENTER_CENTER, txt, theme::bold(radius * 0.62), if mark.is_some() { pal.text } else { pal.text_faint });
    painter.text(c + vec2(0.0, radius * 0.42), Align2::CENTER_CENTER, caption, theme::regular((radius * 0.24).max(10.5)), pal.text_dim);
}

/// Red → green bar of the six performance classes with a marker at the mark.
fn tier_bar(ui: &mut Ui, mark: Option<f64>) {
    let pal = p();
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
    let painter = ui.painter();
    let n = TIERS.len() as f32;
    let seg = w / n;
    let bar_y = rect.top() + 14.0;
    for (i, t) in TIERS.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * seg + 1.0, bar_y), vec2(seg - 2.0, 9.0));
        let current = mark.is_some_and(|m| tier_of(m).index == t.index);
        let col = mark_color((t.from + t.to) / 2.0);
        painter.rect_filled(r, CornerRadius::same(3), if current { col } else { col.gamma_multiply(0.45) });
        painter.text(
            pos2(r.center().x, r.bottom() + 6.0),
            Align2::CENTER_TOP,
            t.name,
            theme::regular(11.0),
            if current { pal.text } else { pal.text_faint },
        );
    }
    if let Some(m) = mark {
        let x = rect.left() + w * tier_position(m) as f32;
        let tip = pos2(x, bar_y - 1.0);
        painter.add(egui::Shape::convex_polygon(vec![tip, tip + vec2(-6.0, -9.0), tip + vec2(6.0, -9.0)], pal.text, egui::Stroke::NONE));
    }
}

/// One measured value: label, value, block bar, mark.
fn test_row(ui: &mut Ui, label: &str, value: &str, mark: Option<f64>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(p().text).size(13.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mt = mark.map(|m| format!("{m:.1}")).unwrap_or_else(|| "—".into());
            ui.add_sized([28.0, 18.0], egui::Label::new(RichText::new(mt).font(theme::bold(13.0)).color(mark.map(mark_color).unwrap_or(p().text_faint))));
            ui.label(RichText::new(value).color(p().text_dim).size(12.5));
        });
    });
    let w = ui.available_width();
    widgets::bar(ui, w, 5.0, mark.map(|m| (m / 10.0) as f32).unwrap_or(0.0), mark.map(mark_color).unwrap_or(p().text_faint));
    ui.add_space(4.0);
}

fn opt_fmt(v: Option<f64>, f: impl Fn(f64) -> String) -> String {
    v.map(f).unwrap_or_else(|| "—".into())
}

fn pts(v: Option<f64>) -> String {
    opt_fmt(v, |x| {
        let p = (x * 1000.0).round() as i64;
        if p >= 1000 { format!("{},{:03} pts", p / 1000, p % 1000) } else { format!("{p} pts") }
    })
}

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
        self.start_card(ui, cx, &checks);
        ui.add_space(8.0);
        match self.shown.clone() {
            Some(r) => results(ui, cx, &r),
            None => {
                widgets::card(ui, |ui| {
                    widgets::card_header(ui, "⏱", "No results yet", None);
                    ui.label(widgets::dim("Press Start to measure the processor, the memory and the system drive. Graphics is not measured in Rigsight."));
                });
            }
        }
        ui.add_space(8.0);
        self.history_card(ui);
    }
}

impl Page {
    fn start_card(&mut self, ui: &mut Ui, cx: &mut Cx, checks: &[(Status, String)]) {
        widgets::card(ui, |ui| {
            if let Some(j) = &self.job {
                let (frac, msg) = j.progress();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(if j.is_cancelled() { "Cancelling…" } else { "Benchmark running" }).font(theme::bold(15.0)).color(p().text));
                    if let Some(t) = self.started {
                        ui.label(widgets::dim(clock_text(t.elapsed())));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Cancel").clicked() {
                            j.cancel();
                        }
                    });
                });
                widgets::progress(ui, frac, &msg);
                ui.label(widgets::faint("Leave the PC alone until it finishes — anything else running lowers the marks."));
                return;
            }
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, "▶  Start benchmark").clicked() {
                    let cpu = cx.inv.map(|i| i.cpu.name.clone()).unwrap_or_default();
                    let sys = std::env::temp_dir().to_string_lossy().chars().take(2).collect::<String>().to_uppercase();
                    let model = cx.inv.and_then(|i| i.disks.iter().find(|d| d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(&sys))).map(|d| d.model.clone()));
                    let disk = match model {
                        Some(m) => format!("{sys} · {m}"),
                        None => sys,
                    };
                    let notes: Vec<String> = checks.iter().filter(|c| c.0 != Status::Ok).map(|c| c.1.clone()).collect();
                    self.started = Some(Instant::now());
                    self.job = Some(Job::spawn(ui.ctx(), move |jc| run_all(jc, cpu, disk, notes)));
                }
                ui.label(widgets::dim("About a minute · processor, memory and the system drive (a 512 MB temporary file, deleted at the end)."));
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (st, text) in checks {
                    widgets::pill(ui, *st, text);
                }
            });
        });
    }

    fn history_card(&mut self, ui: &mut Ui) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "↺", "Previous runs", None);
            if self.saved.is_loading() && self.saved.get().is_none() {
                widgets::loading(ui, "Reading saved results…");
                return;
            }
            let list = self.saved.get().cloned().unwrap_or_default();
            if list.is_empty() {
                ui.label(widgets::dim("—"));
                return;
            }
            egui::Grid::new("bench-history").num_columns(7).spacing([22.0, 6.0]).show(ui, |ui| {
                for h in ["Date", "General", "Processor", "Memory", "Storage", "Duration", ""] {
                    widgets::th(ui, h);
                }
                ui.end_row();
                for (i, r) in list.iter().enumerate() {
                    let m = r.marks();
                    let shown = self.shown.as_ref().is_some_and(|s| s.when == r.when && s.duration_secs == r.duration_secs);
                    ui.label(RichText::new(&r.when).color(p().text));
                    for v in [m.general, m.processor, m.memory, m.storage] {
                        ui.label(RichText::new(v.map(|x| format!("{x:.1}")).unwrap_or_else(|| "—".into())).font(theme::bold(13.0)).color(v.map(mark_color).unwrap_or(p().text_faint)));
                    }
                    ui.label(widgets::dim(clock_text(Duration::from_secs_f64(r.duration_secs))));
                    ui.push_id(i, |ui| {
                        if shown {
                            ui.label(widgets::faint("shown"));
                        } else if ui.small_button("Show").clicked() {
                            self.shown = Some(r.clone());
                        }
                    });
                    ui.end_row();
                }
            });
        });
    }
}

fn component_text(m: &Marks, r: &BenchResult) -> [(&'static str, Option<f64>, String); 4] {
    [
        ("Processor", m.processor, pts(r.cpu_multi())),
        ("Graphics", None, "not measured".into()),
        ("Memory", m.memory, opt_fmt(r.ram_gbps, |v| format!("{v:.1} GB/s"))),
        ("Storage", m.storage, opt_fmt(r.disk_read_mbps, |v| format!("{v:.0} MB/s"))),
    ]
}

fn results(ui: &mut Ui, cx: &mut Cx, r: &BenchResult) {
    let m = r.marks();
    // header
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("Test finished in {}", clock_text(Duration::from_secs_f64(r.duration_secs)))).font(theme::bold(17.0)).color(p().text));
            ui.label(widgets::dim(format!("· {}", r.when)));
            if !r.cpu_name.is_empty() {
                ui.label(widgets::dim(format!("· {} ({} threads)", r.cpu_name, r.threads)));
            }
            ui.add_space(8.0);
            if r.notes.is_empty() {
                widgets::pill(ui, Status::Ok, "Clean conditions");
            }
            for n in &r.notes {
                widgets::pill(ui, Status::Warn, n.split(" — ").next().unwrap_or(n));
            }
        });
        ui.label(widgets::faint("Marks from 1 to 10, where 6 is a decent desktop of a few years ago. Rigsight's test kernels differ from SMD Win's, so the marks are estimates."));
    });
    ui.add_space(8.0);
    two_cols(
        ui,
        0.56,
        |ui| {
            widgets::card_h(ui, TOP_H, |ui| {
                widgets::card_header(ui, "▣", "Components", None);
                let comps = component_text(&m, r);
                ui.columns(4, |cols| {
                    for (i, (name, mark, sub)) in comps.iter().enumerate() {
                        cols[i].vertical_centered(|ui| {
                            mark_ring(ui, 112.0, *mark, "of 10");
                            ui.label(RichText::new(*name).font(theme::bold(14.0)).color(p().text));
                            ui.label(widgets::small(sub.clone()));
                        });
                    }
                });
            });
        },
        |ui| {
            widgets::card_h(ui, TOP_H, |ui| {
                widgets::card_header(ui, "★", "General mark", None);
                ui.horizontal_top(|ui| {
                    mark_ring(ui, 132.0, m.general, "of 10");
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.add_space(14.0);
                        ui.label(widgets::small("PERFORMANCE CLASS"));
                        match m.general {
                            Some(g) => {
                                let t = tier_of(g);
                                ui.label(RichText::new(t.name).font(theme::bold(22.0)).color(mark_color(g)));
                                ui.label(widgets::dim(format!("Suitable for: {}", t.good_for)));
                            }
                            None => {
                                ui.label(widgets::big("—", 22.0));
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                tier_bar(ui, m.general);
            });
        },
    );
    ui.add_space(8.0);

    // per-component cards
    let present: Vec<(usize, f64)> = [m.processor, m.memory, m.storage].iter().enumerate().filter_map(|(i, v)| v.map(|x| (i, x))).collect();
    let weakest = if present.len() >= 2 {
        let (wi, wm) = present.iter().copied().fold((0, f64::MAX), |a, b| if b.1 < a.1 { b } else { a });
        m.general.filter(|g| g - wm >= 0.8).map(|_| wi)
    } else {
        None
    };
    let single_channel = cx.inv.is_some_and(|i| i.memory.modules.len() == 1);
    let is_hdd = cx.inv.is_some_and(|i| {
        let sys = std::env::temp_dir().to_string_lossy().chars().take(2).collect::<String>();
        i.disks.iter().any(|d| d.kind == "HDD" && d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(&sys)))
    });
    let h = 306.0;
    ui.columns(4, |cols| {
        widgets::card_h(&mut cols[0], h, |ui| {
            component_head(ui, "Processor", m.processor, &pts(r.cpu_multi()), weakest == Some(0));
            test_row(ui, "One core", &pts(r.cpu_single()), m.single);
            test_row(ui, "All cores", &pts(r.cpu_multi()), m.multi);
            ui.label(widgets::faint(format!(
                "Mandelbrot {} / {} Mpix/s · FFT {} / {} per s",
                opt_fmt(r.single_mpix, |v| format!("{v:.0}")),
                opt_fmt(r.multi_mpix, |v| format!("{v:.0}")),
                opt_fmt(r.single_fft, |v| format!("{v:.0}")),
                opt_fmt(r.multi_fft, |v| format!("{v:.0}"))
            )));
            advice(ui, match m.processor {
                Some(x) if x < 4.0 => "The processor limits heavy work (video, games, big spreadsheets). Only a faster processor fixes this.",
                Some(x) if x < 6.0 => "Fine for office work, browsing and light multitasking.",
                Some(_) => "A strong processor — it will not hold the PC back.",
                None => "Not measured.",
            });
        });
        widgets::card_h(&mut cols[1], h, |ui| {
            component_head(ui, "Memory", m.memory, &opt_fmt(r.ram_gbps, |v| format!("{v:.1} GB/s")), weakest == Some(1));
            test_row(ui, "Bandwidth", &opt_fmt(r.ram_gbps, |v| format!("{v:.1} GB/s")), m.bandwidth);
            test_row(ui, "Latency", &opt_fmt(r.ram_latency_ns, |v| format!("{v:.0} ns")), m.latency);
            advice(ui, match m.memory {
                Some(x) if x < 5.0 && single_channel => "Only one memory module: a second identical module enables dual channel and nearly doubles the bandwidth.",
                Some(x) if x < 5.0 => "Slow memory — check that the XMP / DOCP profile is enabled in the BIOS.",
                Some(_) => "Memory speed is fine.",
                None => "Not measured.",
            });
        });
        widgets::card_h(&mut cols[2], h, |ui| {
            component_head(ui, "Graphics", None, "—", false);
            ui.label(widgets::dim("Not measured in Rigsight."));
            ui.add_space(4.0);
            ui.label(widgets::faint("A graphics test needs a GPU compute or 3D workload; it is left out of Rigsight. The general mark uses the other three components."));
        });
        widgets::card_h(&mut cols[3], h, |ui| {
            component_head(ui, "Storage", m.storage, &opt_fmt(r.disk_read_mbps, |v| format!("{v:.0} MB/s")), weakest == Some(2));
            test_row(ui, "Sequential read", &opt_fmt(r.disk_read_mbps, |v| format!("{v:.0} MB/s")), m.seq_read);
            test_row(ui, "Sequential write", &opt_fmt(r.disk_write_mbps, |v| format!("{v:.0} MB/s")), m.seq_write);
            test_row(ui, "4K random read", &opt_fmt(r.disk_4k_mbps, |v| format!("{v:.1} MB/s")), m.rand_4k);
            if let Some(e) = &r.disk_error {
                ui.label(RichText::new(e).color(p().warn).size(12.0));
            } else if !r.disk_label.is_empty() {
                ui.label(widgets::faint(format!("Drive: {}", r.disk_label)));
            }
            advice(ui, match m.storage {
                Some(x) if x < 4.0 && is_hdd => "A hard disk is the slowest part: an SSD makes Windows and programs start several times faster.",
                Some(x) if x < 4.0 => "Slow storage — an NVMe SSD (if the board supports it) is the most noticeable upgrade.",
                Some(x) if x < 6.0 => "SATA-class speed — fine for everyday use.",
                Some(_) => "Fast storage.",
                None => "Not measured.",
            });
        });
    });
}

fn component_head(ui: &mut Ui, name: &str, mark: Option<f64>, headline: &str, weakest: bool) {
    ui.horizontal(|ui| {
        mark_ring(ui, 64.0, mark, "");
        ui.vertical(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new(name).font(theme::bold(16.0)).color(p().text));
            ui.label(RichText::new(headline).font(theme::bold(14.0)).color(p().text_dim));
        });
    });
    if weakest {
        let c = p().warn;
        egui::Frame::new().fill(mix(p().card, c, 0.15)).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
            ui.label(RichText::new("⚠ weakest component").color(c).size(12.0));
        });
    }
    ui.add_space(4.0);
}

fn advice(ui: &mut Ui, text: &str) {
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("💡").size(12.0).color(Color32::from_rgb(0xea, 0xb3, 0x08)));
        ui.label(RichText::new(text).size(12.0).color(p().text_dim));
    });
}
