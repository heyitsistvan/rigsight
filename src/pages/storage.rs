// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Storage: one card per drive (health verdict, temperature, partitions, live activity), and for the selected drive the
//! Overview, the SMART table, a speed test and "what takes the space". The speed test and the folder scan only run when
//! their button is pressed.

use super::stress::{chart_title, two_cols};
use super::{Cx, Page as PageTrait, PageId};
use crate::collect::diskbench::{self, DiskResult};
use crate::collect::smart::{DriveSmart, SmartScan, WinReliability};
use crate::collect::space::{self, SpaceScan};
use crate::inventory::DiskInfo;
use crate::logic::bench_score::{self as bs, mark};
use crate::logic::smart::{Level, Light, Verdict};
use crate::sampler::{DiskLive, Live, Ring};
use crate::settings::fmt_temp;
use crate::theme::{self, p};
use crate::util::{Job, fmt_bytes, fmt_rate, fmt_size_dec, or_dash};
use crate::widgets::{self, ChartOpts, Series, Status, mark_color};
use egui::epaint::{PathShape, PathStroke};
use egui::{Align, Align2, Color32, Layout, Pos2, RichText, Sense, Stroke, Ui, vec2};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

const WINDOW: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Overview,
    Smart,
    Speed,
    Space,
}

#[derive(Default)]
struct Activity {
    read: Ring,
    write: Ring,
    busy: Ring,
}

#[derive(Default)]
pub struct Page {
    selected: Option<u32>,
    tab: Tab,
    activity: HashMap<u32, Activity>,
    last_tick: u64,
    speed_job: Option<(u32, Job<DiskResult>)>,
    speed: HashMap<u32, DiskResult>,
    space_volume: String,
    space_job: Option<Job<SpaceScan>>,
    space: Option<SpaceScan>,
}

fn level_status(l: Level) -> Status {
    match l {
        Level::Good => Status::Ok,
        Level::Watch => Status::Warn,
        Level::Failing => Status::Crit,
        Level::Unknown => Status::Idle,
    }
}

fn light_color(l: Light) -> Color32 {
    match l {
        Light::Green => p().ok,
        Light::Amber => p().warn,
        Light::Red => p().crit,
        Light::Gray => p().text_faint,
    }
}

/// A 270° ring for the health percentage, coloured by the verdict.
fn health_ring(ui: &mut Ui, size: f32, v: Option<&Verdict>) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let pal = p();
    let painter = ui.painter();
    let c = rect.center();
    let radius = size * 0.42;
    let thick = (radius * 0.15).max(4.0);
    let start = 135f32.to_radians();
    let sweep = 270f32.to_radians();
    let arc = |to: f32| -> Vec<Pos2> {
        (0..=40).map(|k| {
            let a = start + sweep * to * k as f32 / 40.0;
            c + vec2(a.cos(), a.sin()) * radius
        }).collect()
    };
    painter.add(PathShape::line(arc(1.0), PathStroke::new(thick, pal.gauge_track)));
    let has = v.is_some_and(|v| v.has_data && v.percent > 0);
    if let Some(v) = v.filter(|_| has) {
        painter.add(PathShape::line(arc((v.percent as f32 / 100.0).clamp(0.02, 1.0)), PathStroke::new(thick, level_status(v.level).color())));
    }
    let text = v.map(|v| v.percent_text()).unwrap_or_else(|| "—".into());
    painter.text(c - vec2(0.0, radius * 0.1), Align2::CENTER_CENTER, text, theme::bold(radius * 0.5), if has { pal.text } else { pal.text_faint });
    let cap = match v {
        Some(v) if has && v.is_life_left => "life left",
        Some(v) if has => v.level.word(),
        _ => "no data",
    };
    painter.text(c + vec2(0.0, radius * 0.42), Align2::CENTER_CENTER, cap, theme::regular((radius * 0.24).max(10.0)), pal.text_dim);
}

fn hours(h: Option<i64>) -> String {
    h.map(|h| format!("{} h ({} days)", h, h / 24)).unwrap_or_else(|| "—".into())
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.poll_jobs(&ctx, cx);
        let shared = cx.live.clone();
        let live = shared.read();
        if live.tick != self.last_tick {
            self.last_tick = live.tick;
            for d in &live.disks {
                if let Some(i) = d.index {
                    let a = self.activity.entry(i).or_default();
                    a.read.push(d.read_bps as f32);
                    a.write.push(d.write_bps as f32);
                    a.busy.push(d.active_pct);
                }
            }
        }
        let Some(inv) = cx.inv else {
            widgets::card(ui, |ui| widgets::loading(ui, "Reading the drives…"));
            return;
        };
        let disks = inv.disks.clone();
        if disks.is_empty() {
            widgets::card(ui, |ui| {
                ui.label(widgets::dim("No drives were found."));
            });
            return;
        }
        if self.selected.is_none_or(|s| !disks.iter().any(|d| d.index == s)) {
            self.selected = Some(disks[0].index);
        }
        let smart = cx.smart.get().cloned();

        // drive cards
        let per_row = disks.len().clamp(1, 3);
        for row in disks.chunks(per_row) {
            ui.columns(per_row, |cols| {
                for (i, d) in row.iter().enumerate() {
                    cols[i].push_id(("drive", d.index), |ui| {
                        if self.drive_card(ui, d, smart.as_ref(), &live) {
                            self.selected = Some(d.index);
                        }
                    });
                }
            });
            ui.add_space(8.0);
        }

        let Some(disk) = disks.iter().find(|d| Some(d.index) == self.selected).cloned() else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("🖴 {}", or_dash(&disk.model))).font(theme::bold(16.0)).color(p().text));
            ui.add_space(10.0);
            widgets::segmented(ui, &mut self.tab, &[(Tab::Overview, "Overview"), (Tab::Smart, "SMART"), (Tab::Speed, "Speed test"), (Tab::Space, "Space")]);
        });
        ui.add_space(6.0);
        match self.tab {
            Tab::Overview => self.overview(ui, cx, &disk, smart.as_ref(), &live),
            Tab::Smart => smart_tab(ui, cx, &disk, smart.as_ref()),
            Tab::Speed => self.speed_tab(ui, &disk),
            Tab::Space => self.space_tab(ui, &disk),
        }
    }
}

impl Page {
    fn poll_jobs(&mut self, ctx: &egui::Context, cx: &mut Cx) {
        if let Some((idx, j)) = &self.speed_job {
            if let Some(r) = j.take() {
                if let Some(e) = &r.error {
                    cx.toast(Status::Warn, e.clone());
                } else if !r.cancelled {
                    cx.toast(Status::Ok, "Speed test finished");
                }
                self.speed.insert(*idx, r);
                self.speed_job = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if let Some(j) = &self.space_job {
            if let Some(r) = j.take() {
                self.space = Some(r);
                self.space_job = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    /// Returns true when the card was clicked.
    fn drive_card(&self, ui: &mut Ui, d: &DiskInfo, smart: Option<&SmartScan>, live: &Live) -> bool {
        let pal = p();
        let sel = self.selected == Some(d.index);
        let ds = smart.and_then(|s| s.for_disk(d.index));
        let verdict = ds.map(|x| &x.verdict);
        let temp = smart.and_then(|s| s.temperature(d.index));
        let dl: Option<&DiskLive> = live.disks.iter().find(|x| x.index == Some(d.index));
        let frame = widgets::card_frame().stroke(Stroke::new(if sel { 2.0 } else { 1.0 }, if sel { pal.accent } else { pal.border }));
        let resp = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (st, word) = match verdict {
                Some(v) if v.has_data => (level_status(v.level), v.level.word()),
                _ => match d.health_status.as_str() {
                    "Healthy" | "OK" => (Status::Ok, "Windows: OK"),
                    "" => (Status::Idle, "No health data"),
                    _ => (Status::Warn, "Windows: warning"),
                },
            };
            widgets::card_header(ui, "🖴", &or_dash(&d.model), Some((st, word)));
            ui.horizontal_top(|ui| {
                health_ring(ui, 96.0, verdict);
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    let bus = if d.bus.is_empty() { d.interface.clone() } else { d.bus.clone() };
                    ui.label(RichText::new(format!("{} · {} · {}", or_dash(&d.kind), fmt_size_dec(d.size), or_dash(&bus))).color(pal.text).size(13.0));
                    ui.label(RichText::new(format!("🌡 {}", fmt_temp(temp.map(|t| t as f32)))).color(pal.text_dim).size(13.0));
                    match dl {
                        Some(a) => {
                            ui.label(RichText::new(format!("R {} · W {} · {:.0}% busy", fmt_rate(a.read_bps), fmt_rate(a.write_bps), a.active_pct)).color(pal.text_dim).size(12.5));
                        }
                        None => {
                            ui.label(widgets::faint("activity —"));
                        }
                    }
                });
            });
            ui.add_space(4.0);
            if d.partitions.is_empty() {
                ui.label(widgets::faint("No partitions with a letter"));
            }
            for part in &d.partitions {
                let used = part.free.map(|f| part.size.saturating_sub(f));
                let frac = used.map(|u| u as f32 / part.size.max(1) as f32).unwrap_or(0.0);
                let left = format!("{} {}", part.letter, if part.label.is_empty() { part.fs.clone() } else { format!("{} ({})", part.label, part.fs) });
                let right = match part.free {
                    Some(f) => format!("{} free of {}", fmt_bytes(f), fmt_bytes(part.size)),
                    None => fmt_bytes(part.size),
                };
                widgets::usage_row(ui, &left, &right, frac, widgets::fill_color(frac));
            }
        });
        let r = resp.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        r.clicked()
    }

    fn overview(&mut self, ui: &mut Ui, cx: &mut Cx, d: &DiskInfo, smart: Option<&SmartScan>, live: &Live) {
        let ds = smart.and_then(|s| s.for_disk(d.index));
        let win = smart.and_then(|s| s.windows_for(d.index));
        let act = self.activity.get(&d.index);
        two_cols(
            ui,
            0.45,
            |ui| {
                widgets::card(ui, |ui| {
                    widgets::card_header(ui, "ℹ", "Details", None);
                    let rep = ds.map(|x| &x.report);
                    let nv = rep.and_then(|r| r.nvme.as_ref());
                    let poh = rep.and_then(|r| r.power_on_hours).or(win.and_then(|w| w.power_on_hours).map(|h| h as i64));
                    let cycles = rep.and_then(|r| r.power_cycles).or(win.and_then(|w| w.start_stop_cycles).map(|h| h as i64));
                    let rows = [
                        ("Model", or_dash(&d.model)),
                        ("Serial", or_dash(&d.serial)),
                        ("Firmware", or_dash(&d.firmware)),
                        ("Type", or_dash(&d.kind)),
                        ("Interface", or_dash(&if d.bus.is_empty() { d.interface.clone() } else { format!("{} ({})", d.bus, d.interface) })),
                        ("Capacity", format!("{} ({})", fmt_size_dec(d.size), fmt_bytes(d.size))),
                        ("Windows status", or_dash(&d.health_status)),
                        ("Temperature", fmt_temp(smart.and_then(|s| s.temperature(d.index)).map(|t| t as f32))),
                        ("Powered on", hours(poh)),
                        ("Times turned on", cycles.map(|c| c.to_string()).unwrap_or_else(|| "—".into())),
                        ("Data written", nv.and_then(|n| n.data_written_gb).map(|g| format!("{:.1} TB", g / 1000.0)).unwrap_or_else(|| "—".into())),
                        ("Data read", nv.and_then(|n| n.data_read_gb).map(|g| format!("{:.1} TB", g / 1000.0)).unwrap_or_else(|| "—".into())),
                    ];
                    widgets::kv_grid(ui, "storage-details", &rows);
                });
            },
            |ui| {
                widgets::card(ui, |ui| {
                    widgets::card_header(ui, "≋", "Activity", Some((Status::Idle, "last 60 s")));
                    let w = ui.available_width();
                    let dl = live.disks.iter().find(|x| x.index == Some(d.index));
                    let (read, write, busy) = match act {
                        Some(a) => (a.read.last_n(WINDOW), a.write.last_n(WINDOW), a.busy.last_n(WINDOW)),
                        None => (vec![], vec![], vec![]),
                    };
                    chart_title(ui, "Read / write", "", &dl.map(|a| format!("{} / {}", fmt_rate(a.read_bps), fmt_rate(a.write_bps))).unwrap_or_else(|| "—".into()));
                    widgets::chart(
                        ui,
                        vec2(w, 90.0),
                        &[Series { data: &read, color: p().chart_line, fill: true }, Series { data: &write, color: p().ok, fill: false }],
                        &ChartOpts { capacity: WINDOW, min: Some(0.0), fmt: |v| fmt_rate(v as f64), ..Default::default() },
                    );
                    ui.horizontal(|ui| {
                        widgets::dot(ui, p().chart_line);
                        ui.label(widgets::small("read"));
                        widgets::dot(ui, p().ok);
                        ui.label(widgets::small("write"));
                    });
                    chart_title(ui, "Busy", "", &dl.map(|a| format!("{:.0}%", a.active_pct)).unwrap_or_else(|| "—".into()));
                    widgets::chart(ui, vec2(w, 50.0), &[Series { data: &busy, color: p().warn, fill: true }], &ChartOpts { capacity: WINDOW, min: Some(0.0), max: Some(100.0), fmt: |v| format!("{v:.0}%"), ..Default::default() });
                    let peak = read.iter().chain(write.iter()).copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
                    widgets::footer_cells(
                        ui,
                        &[
                            ("Read", dl.map(|a| fmt_rate(a.read_bps)).unwrap_or_else(|| "—".into())),
                            ("Write", dl.map(|a| fmt_rate(a.write_bps)).unwrap_or_else(|| "—".into())),
                            ("Busy", dl.map(|a| format!("{:.0}%", a.active_pct)).unwrap_or_else(|| "—".into())),
                            ("Peak", if read.is_empty() { "—".into() } else { fmt_rate(peak as f64) }),
                        ],
                    );
                    if act.is_none_or(|a| a.read.len() < 5) {
                        ui.label(widgets::faint("The chart fills while this page is open."));
                    }
                });
            },
        );
        ui.add_space(8.0);
        widgets::card(ui, |ui| {
            let v = ds.map(|x| &x.verdict);
            let st = v.filter(|v| v.has_data).map(|v| (level_status(v.level), v.level.word()));
            widgets::card_header(ui, "♥", "Health", st);
            match v.filter(|v| v.has_data) {
                Some(v) => {
                    ui.horizontal_top(|ui| {
                        health_ring(ui, 110.0, Some(v));
                        ui.vertical(|ui| {
                            ui.add_space(8.0);
                            if v.problems.is_empty() {
                                widgets::status_text(ui, Status::Ok, "No problems found in the SMART data");
                            }
                            for pr in &v.problems {
                                widgets::status_text(ui, Status::Crit, pr);
                            }
                            for n in &v.notes {
                                ui.label(widgets::dim(n));
                            }
                        });
                    });
                }
                None => {
                    if let Some(w) = win {
                        ui.label(widgets::dim("From Windows' reliability counters (no SMART table):"));
                        win_counters(ui, w);
                        ui.add_space(4.0);
                    }
                    smart_missing(ui, cx, smart);
                }
            }
        });
    }

    fn speed_tab(&mut self, ui: &mut Ui, d: &DiskInfo) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "⏱", "Speed test", None);
            let Some(letter) = d.partitions.iter().map(|p| p.letter.clone()).find(|l| !l.is_empty()) else {
                ui.label(widgets::dim("This drive has no partition with a letter — there is nowhere to put the test file."));
                return;
            };
            let dir: PathBuf = diskbench::test_dir_for(&letter);
            let free = diskbench::free_space(&dir);
            if let Some((idx, j)) = &self.speed_job {
                let (frac, msg) = j.progress();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(if *idx == d.index { "Testing this drive" } else { "Testing another drive" }).font(theme::bold(14.0)).color(p().text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button(ui, "Cancel").clicked() {
                            j.cancel();
                        }
                    });
                });
                widgets::progress(ui, frac, &msg);
            } else {
                ui.horizontal(|ui| {
                    let enough = free.is_none_or(|f| f > (768u64 << 20));
                    if ui.add_enabled(enough, egui::Button::new(RichText::new("▶  Run speed test").color(Color32::WHITE).font(theme::bold(14.0))).fill(p().accent).min_size(vec2(0.0, 30.0))).clicked() {
                        let plan = diskbench::Plan::standard(dir.clone());
                        self.speed_job = Some((d.index, Job::spawn(ui.ctx(), move |jc| diskbench::run(&plan, &|| jc.cancelled(), &|f, s| jc.progress(f, s)))));
                    }
                    ui.label(widgets::dim(format!(
                        "Writes a 512 MB temporary file in {} (deleted at the end), reads it back, then reads 4 KB blocks at random for 4 s.",
                        dir.display()
                    )));
                });
                if let Some(f) = free {
                    ui.label(widgets::faint(format!("{} free on {letter}", fmt_bytes(f))));
                }
            }
            if let Some(r) = self.speed.get(&d.index) {
                ui.add_space(8.0);
                if let Some(e) = &r.error {
                    widgets::note(ui, Status::Warn, e);
                } else if r.cancelled {
                    widgets::note(ui, Status::Info, "Cancelled — the test file was deleted.");
                }
                let cells = [
                    ("Sequential read", r.read_mbps, bs::DISK_SEQ, "MB/s"),
                    ("Sequential write", r.write_mbps, bs::DISK_WRITE, "MB/s"),
                    ("4K random read (QD1)", r.rand4k_mbps, bs::DISK_4K, "MB/s"),
                ];
                ui.columns(3, |cols| {
                    for (i, (label, v, sc, unit)) in cells.iter().enumerate() {
                        let m = v.and_then(|x| mark(x, *sc));
                        cols[i].vertical(|ui| {
                            ui.label(widgets::small(*label));
                            ui.horizontal(|ui| {
                                ui.label(widgets::big(v.map(|x| if x >= 100.0 { format!("{x:.0}") } else { format!("{x:.1}") }).unwrap_or_else(|| "—".into()), 26.0));
                                ui.label(widgets::dim(*unit));
                            });
                            if let Some(m) = m {
                                ui.label(RichText::new(format!("mark {m:.1} of 10")).color(mark_color(m)).font(theme::bold(13.0)));
                            }
                        });
                    }
                });
                if let Some(iops) = r.rand4k_iops {
                    ui.label(widgets::faint(format!("{iops:.0} random reads per second. The marks use the benchmark scale (6 = a decent desktop of a few years ago) and are estimates.")));
                }
            }
        });
    }

    fn space_tab(&mut self, ui: &mut Ui, d: &DiskInfo) {
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "▥", "What takes the space", None);
            let letters: Vec<String> = d.partitions.iter().map(|p| p.letter.clone()).filter(|l| !l.is_empty()).collect();
            if letters.is_empty() {
                ui.label(widgets::dim("This drive has no partition with a letter."));
                return;
            }
            if !letters.contains(&self.space_volume) {
                self.space_volume = letters[0].clone();
            }
            let busy = self.space_job.is_some();
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Volume"));
                let opts: Vec<(&str, &str)> = letters.iter().map(|l| (l.as_str(), l.as_str())).collect();
                let mut cur = self.space_volume.as_str();
                ui.add_enabled_ui(!busy, |ui| {
                    widgets::segmented(ui, &mut cur, &opts);
                });
                let cur = cur.to_string();
                self.space_volume = cur;
                if let Some(j) = &self.space_job {
                    if widgets::button(ui, "Cancel").clicked() {
                        j.cancel();
                    }
                } else if widgets::primary_button(ui, "Scan folders").clicked() {
                    let root = PathBuf::from(format!("{}\\", self.space_volume.trim_end_matches('\\')));
                    self.space = None;
                    self.space_job = Some(Job::spawn(ui.ctx(), move |jc| space::scan(&root, &|| jc.cancelled(), &|f, s| jc.progress(f, s.to_string()))));
                }
            });
            ui.label(widgets::faint("Reads folder sizes only — nothing is changed. Folders without access and links (junctions) are skipped."));
            if let Some(j) = &self.space_job {
                let (frac, msg) = j.progress();
                widgets::progress(ui, frac, &format!("Scanning {msg}…"));
            }
            let Some(s) = &self.space else { return };
            ui.add_space(6.0);
            let counted = s.counted();
            if let (Some(t), Some(f)) = (s.total, s.free) {
                let used = t.saturating_sub(f);
                widgets::usage_row(ui, &format!("{} used of {}", fmt_bytes(used), fmt_bytes(t)), &format!("{} free", fmt_bytes(f)), used as f32 / t.max(1) as f32, widgets::fill_color(used as f32 / t.max(1) as f32));
            }
            ui.label(widgets::faint(format!(
                "{}: {} counted in {:.0} s{}{}",
                s.root.display(),
                fmt_bytes(counted),
                s.secs,
                if s.skipped > 0 { format!(" · {} folder(s) skipped (no access)", s.skipped) } else { String::new() },
                if s.cancelled { " · cancelled, partial result" } else { "" }
            )));
            ui.add_space(4.0);
            let maxb = s.folders.first().map(|f| f.bytes).unwrap_or(0).max(s.root_files_bytes).max(1);
            egui::Grid::new("space-grid").num_columns(4).spacing([14.0, 5.0]).show(ui, |ui| {
                for h in ["Folder", "", "Size", "Files"] {
                    widgets::th(ui, h);
                }
                ui.end_row();
                for (i, f) in s.folders.iter().take(25).enumerate() {
                    ui.push_id(i, |ui| {
                        let tip = if f.skipped > 0 { format!("Open in Explorer · {} subfolder(s) could not be read", f.skipped) } else { "Open in Explorer".to_string() };
                        if ui.link(RichText::new(&f.name).color(p().text)).on_hover_text(tip).clicked() {
                            crate::util::open(&f.path.to_string_lossy());
                        }
                    });
                    widgets::bar(ui, 260.0, 8.0, f.bytes as f32 / maxb as f32, p().accent);
                    ui.label(RichText::new(fmt_bytes(f.bytes)).color(p().text));
                    ui.label(widgets::dim(f.files.to_string()));
                    ui.end_row();
                }
                if s.root_files_bytes > 0 {
                    ui.label(widgets::dim("(files in the root)"));
                    widgets::bar(ui, 260.0, 8.0, s.root_files_bytes as f32 / maxb as f32, p().text_faint);
                    ui.label(RichText::new(fmt_bytes(s.root_files_bytes)).color(p().text));
                    ui.label("");
                    ui.end_row();
                }
            });
            if let (Some(t), Some(f)) = (s.total, s.free) {
                let hidden = t.saturating_sub(f).saturating_sub(counted);
                if hidden > (1u64 << 30) && !s.cancelled {
                    ui.label(widgets::faint(format!(
                        "{} is not in any readable folder — usually the page file, hibernation file, restore points and system folders (visible as administrator).",
                        fmt_bytes(hidden)
                    )));
                }
            }
        });
    }
}

fn win_counters(ui: &mut Ui, w: &WinReliability) {
    let o = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_else(|| "—".into());
    let rows = [
        ("Temperature", fmt_temp(w.temperature.map(|t| t as f32))),
        ("Highest temperature", fmt_temp(w.temperature_max.map(|t| t as f32))),
        ("Wear", w.wear.map(|t| format!("{t} %")).unwrap_or_else(|| "—".into())),
        ("Powered on", hours(w.power_on_hours.map(|h| h as i64))),
        ("Read errors (uncorrected)", o(w.read_errors_uncorrected)),
        ("Write errors (uncorrected)", o(w.write_errors_uncorrected)),
        ("Start / stop cycles", o(w.start_stop_cycles)),
    ];
    widgets::kv_grid(ui, &format!("win-rel-{}", w.disk_index), &rows);
}

/// Why there is no SMART table, and what to do about it.
fn smart_missing(ui: &mut Ui, cx: &mut Cx, smart: Option<&SmartScan>) {
    let elevated = cx.inv.map(|i| i.elevated).unwrap_or_else(crate::util::is_elevated);
    // from the last scan (no PATH search on the UI thread); unknown until a scan exists
    let have_ctl = smart.is_none_or(|s| s.smartctl.is_some());
    if !elevated {
        ui.horizontal_wrapped(|ui| {
            widgets::status_text(ui, Status::Warn, "SMART needs administrator rights.");
            if widgets::button(ui, "🛡 Run as administrator").clicked() && crate::util::restart_elevated() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
    if !have_ctl {
        ui.horizontal_wrapped(|ui| {
            widgets::status_text(ui, Status::Info, "smartctl was not found.");
            ui.label(widgets::dim("Install smartmontools from"));
            ui.hyperlink_to("smartmontools.org", "https://www.smartmontools.org/");
            ui.label(widgets::dim("or set its path in"));
            if ui.link("Settings → smartctl path").clicked() {
                *cx.nav = Some(PageId::Settings);
            }
        });
    }
    if let Some(s) = smart {
        // the "smartctl not found" message is already explained above
        for e in s.errors.iter().filter(|e| have_ctl || !e.contains("smartctl")).take(3) {
            ui.label(widgets::faint(e));
        }
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if cx.smart.is_loading() {
            widgets::loading(ui, "Reading SMART…");
        } else if widgets::button(ui, "↻ Re-read SMART").clicked() {
            cx.reload_smart(ui.ctx());
        }
    });
}

fn smart_tab(ui: &mut Ui, cx: &mut Cx, d: &DiskInfo, smart: Option<&SmartScan>) {
    widgets::card(ui, |ui| {
        let ds: Option<&DriveSmart> = smart.and_then(|s| s.for_disk(d.index)).filter(|x| x.report.has_data());
        let st = ds.map(|x| (level_status(x.verdict.level), x.verdict.level.word()));
        widgets::card_header(ui, "▤", "SMART", st);
        if smart.is_none() && cx.smart.is_loading() {
            widgets::loading(ui, "Reading SMART…");
            return;
        }
        match ds {
            Some(x) if x.report.is_nvme() && !x.nvme_rows.is_empty() => {
                egui::Grid::new(("nvme-grid", d.index)).num_columns(4).spacing([14.0, 5.0]).striped(true).show(ui, |ui| {
                    for h in ["", "Value", "Raw", "Meaning"] {
                        widgets::th(ui, h);
                    }
                    ui.end_row();
                    for r in &x.nvme_rows {
                        ui.horizontal(|ui| {
                            widgets::dot(ui, light_color(r.light));
                        });
                        ui.label(RichText::new(&r.name).color(p().text));
                        ui.label(RichText::new(&r.raw).color(p().text_dim));
                        ui.label(widgets::dim(&r.desc));
                        ui.end_row();
                    }
                });
            }
            Some(x) => {
                egui::Grid::new(("ata-grid", d.index)).num_columns(8).spacing([12.0, 5.0]).striped(true).show(ui, |ui| {
                    for h in ["", "ID", "Attribute", "Current", "Worst", "Threshold", "Raw", "Meaning"] {
                        widgets::th(ui, h);
                    }
                    ui.end_row();
                    for a in &x.report.attrs {
                        widgets::dot(ui, light_color(a.light()));
                        ui.label(widgets::dim(format!("{:02X}", a.id)));
                        ui.label(RichText::new(&a.name).color(p().text));
                        ui.label(a.current.to_string());
                        ui.label(widgets::dim(a.worst.to_string()));
                        ui.label(widgets::dim(a.threshold.to_string()));
                        ui.label(widgets::dim(&a.raw_str));
                        ui.label(RichText::new(a.friendly()).size(12.5).color(p().text_dim));
                        ui.end_row();
                    }
                });
            }
            None => {
                if let Some(w) = smart.and_then(|s| s.windows_for(d.index)) {
                    ui.label(widgets::dim("No SMART table — Windows' own reliability counters:"));
                    win_counters(ui, w);
                    ui.add_space(6.0);
                } else {
                    ui.label(widgets::dim("—"));
                }
                smart_missing(ui, cx, smart);
            }
        }
        if ds.is_some() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(widgets::faint("Green = fine · amber = watch · red = act now."));
                if !cx.smart.is_loading() && widgets::button(ui, "↻ Re-read SMART").clicked() {
                    cx.reload_smart(ui.ctx());
                }
            });
        }
    });
}
