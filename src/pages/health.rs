// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Health Check: real problems only, each with what to do and a link to the page that shows it. Also the HTML report.

use std::time::{Duration, Instant};

use egui::{Align, Layout, RichText};

use super::Cx;
use crate::logic::health::{self, BatteryIn, CrashIn, DeviceIn, DriveIn, Finding, Inputs, VolumeIn};
use crate::collect::smart::SmartScan;
use crate::inventory::Inventory;
use crate::logic::smart::Level;
use crate::sampler::Live;
use crate::settings::fmt_temp;
use crate::theme::{self, p};
use crate::util::{self, Loadable, fmt_bytes, fmt_duration};
use crate::widgets::{self, Status};

/// What is slow to read (event log, crash dumps, devices, free space) — read in the background.
struct Slow {
    crashes: Result<Vec<CrashIn>, String>,
    devices: Result<Vec<DeviceIn>, String>,
    shutdowns: Result<usize, String>,
    counts_7d: Option<(usize, usize)>,
    volumes: Vec<VolumeIn>,
}

pub struct Page {
    slow: Loadable<Slow>,
    findings: Vec<Finding>,
    inputs: Inputs,
    last_eval: Option<Instant>,
    stuck_since: Option<Instant>,
    elevated: bool,
    last_report: Option<std::path::PathBuf>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            slow: Loadable::default(),
            findings: Vec::new(),
            inputs: Inputs::default(),
            last_eval: None,
            stuck_since: None,
            elevated: util::is_elevated(),
            last_report: None,
        }
    }
}

fn free_space(letter: &str) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = windows::core::HSTRING::from(format!("{}\\", letter.trim_end_matches('\\')));
    let mut free = 0u64;
    let mut total = 0u64;
    unsafe { GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((free, total))
}

fn load_slow(letters: Vec<String>) -> Slow {
    let now = chrono::Local::now();
    let raw_crashes = crate::collect::crashes::list();
    let crash_times: Vec<chrono::DateTime<chrono::Local>> = raw_crashes.as_ref().map(|v| v.iter().map(|c| c.time).collect()).unwrap_or_default();
    let crashes = raw_crashes.map(|v| {
        v.into_iter().map(|c| CrashIn { days_ago: (now - c.time).num_days(), name: c.bugcheck_name.clone(), culprit: c.culprit.clone() }).collect()
    });
    let devices = crate::collect::drivers::problem_devices()
        .map(|v| v.into_iter().map(|d| DeviceIn { name: d.name.clone(), code: d.error_code, text: d.error_text.clone() }).collect());
    // a blue screen also ends in an unexpected restart: count only the shutdowns that were not a crash
    let shutdowns = crate::collect::events::unexpected_shutdowns(30)
        .map(|v| v.into_iter().filter(|t| !crash_times.iter().any(|c| (*c - *t).num_minutes().abs() <= 30)).count());
    let counts_7d = crate::collect::events::recent_counts(7).ok();
    let volumes = letters
        .into_iter()
        .filter_map(|l| free_space(&l).map(|(free, size)| VolumeIn { letter: l, free, size }))
        .collect();
    Slow { crashes, devices, shutdowns, counts_7d, volumes }
}

fn mean_last(r: &crate::sampler::Ring, n: usize) -> Option<f32> {
    let v: Vec<f32> = r.last_n(n).into_iter().filter(|x| x.is_finite()).collect();
    if v.is_empty() { None } else { Some(v.iter().sum::<f32>() / v.len() as f32) }
}

fn days_since(date: &str) -> Option<i64> {
    let d = chrono::NaiveDate::parse_from_str(date.get(..10)?, "%Y-%m-%d").ok()?;
    Some((chrono::Local::now().date_naive() - d).num_days())
}

struct Sources<'a> {
    live: &'a Live,
    inv: Option<&'a Inventory>,
    smart: Option<&'a SmartScan>,
    slow: Option<&'a Slow>,
    warn: f32,
    crit: f32,
    elevated: bool,
    battery_confirmed: bool,
}

fn gather_inputs(s: &Sources) -> Inputs {
    let l = s.live;
    let mut i = Inputs { cpu_temp_warn: s.warn, cpu_temp_crit: s.crit, elevated: s.elevated, ..Default::default() };
    // sustained heat (30 s average), not a one-second turbo spike
    i.cpu_temp_max = mean_last(&l.history.cpu_temp, 30).or(l.cpu_temp);
    i.gpu_temp_max = mean_last(&l.history.gpu_temp, 30).or(l.primary_gpu().and_then(|g| g.temp));
    if l.mem_total > 0 {
        i.mem_pct = mean_last(&l.history.mem_pct, 30).or(Some(l.mem_pct()));
        i.mem_total_gb = Some(l.mem_total as f64 / 1_073_741_824.0);
    }
    if l.uptime_secs > 0 {
        i.uptime_days = Some(l.uptime_secs as f64 / 86_400.0);
    }
    let b = &l.battery;
    if let (true, Some(pc)) = (b.present, b.percent) {
        let inv_b = s.inv.map(|x| &x.battery);
        i.battery = Some(BatteryIn {
            percent: pc as i32,
            on_ac: b.on_ac.unwrap_or(false),
            charging: b.charging,
            voltage_v: b.voltage_v.unwrap_or(0.0),
            design_voltage_v: inv_b.and_then(|x| x.design_voltage_mv).map(|v| v as f64 / 1000.0).unwrap_or(0.0),
            health_pct: inv_b.and_then(|x| x.health_pct()),
            cycles: inv_b.and_then(|x| x.cycles),
            confirmed: s.battery_confirmed,
        });
    }
    if let Some(inv) = s.inv {
        i.license = Some(inv.os.license.clone());
        i.days_since_update = days_since(&inv.os.last_update);
    }
    if let Some(scan) = s.smart {
        let mut drives = Vec::new();
        for d in &scan.drives {
            if !d.verdict.has_data {
                continue;
            }
            let name = s
                .inv
                .and_then(|inv| d.disk_index.and_then(|ix| inv.disks.iter().find(|x| x.index == ix)))
                .map(|x| x.model.clone())
                .unwrap_or_else(|| if d.report.model.is_empty() { d.device.clone() } else { d.report.model.clone() });
            drives.push(DriveIn { name, level: Some(d.verdict.level), percent_text: d.verdict.percent_text(), problems: d.verdict.problems.clone() });
        }
        if drives.is_empty() {
            i.smart_note = Some(if scan.smartctl.is_none() {
                "smartctl (smartmontools) was not found, so drive health could not be read. Install smartmontools or set the path of smartctl.exe in Settings; run as administrator.".into()
            } else if !s.elevated {
                "smartctl needs administrator rights to read the drives. Use \"Run as administrator\" at the top.".into()
            } else {
                "No drive returned SMART data.".into()
            });
        }
        i.drives = Some(drives);
    }
    if let Some(sl) = s.slow {
        i.crashes = sl.crashes.as_ref().ok().cloned();
        i.devices = sl.devices.as_ref().ok().cloned();
        i.shutdowns_30d = sl.shutdowns.as_ref().ok().copied();
        i.volumes = sl.volumes.clone();
    } else if let Some(inv) = s.inv {
        // until the fresh numbers arrive, the inventory's
        i.volumes = inv
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .filter(|p| !p.letter.is_empty())
            .filter_map(|p| p.free.map(|free| VolumeIn { letter: p.letter.clone(), free, size: p.size }))
            .collect();
    }
    i
}

fn letters_of(inv: &Inventory) -> Vec<String> {
    let mut v: Vec<String> = inv.disks.iter().flat_map(|d| d.partitions.iter()).filter(|p| !p.letter.is_empty()).map(|p| p.letter.clone()).collect();
    v.sort();
    v.dedup();
    v
}

/// `--report [file.html]`: the same check and report without the window (output to a file, or into Data\Reports).
pub fn report_cli(out: Option<String>) -> Result<std::path::PathBuf, String> {
    let settings = crate::settings::Settings::load();
    settings.publish();
    let inv = std::thread::spawn(crate::inventory::collect).join().map_err(|_| "inventory failed".to_string())?;
    let disks = inv.disks.clone();
    let smart_t = std::thread::spawn(move || crate::collect::smart::scan(&disks));
    let letters = letters_of(&inv);
    let slow_t = std::thread::spawn(move || load_slow(letters));
    let live = crate::sampler::sample_once();
    let smart = smart_t.join().unwrap_or_default();
    let slow = slow_t.join().map_err(|_| "event log / devices failed".to_string())?;
    let inputs = gather_inputs(&Sources {
        live: &live,
        inv: Some(&inv),
        smart: Some(&smart),
        slow: Some(&slow),
        warn: settings.cpu_temp_warn as f32,
        crit: settings.cpu_temp_crit as f32,
        elevated: util::is_elevated(),
        battery_confirmed: false,
    });
    let findings = health::evaluate(&inputs);
    let html = crate::report::html(&crate::report::ReportInput {
        inv: &inv,
        live: &live,
        smart: Some(&smart),
        findings: &findings,
        score: health::score(&findings),
        overall: health::overall(&findings),
        workshop: &settings.workshop_name,
        fahrenheit: settings.fahrenheit,
    });
    match out {
        Some(p) => std::fs::write(&p, &html).map(|_| std::path::PathBuf::from(p)).map_err(|e| e.to_string()),
        None => crate::report::save(&inv, &html).map_err(|e| e.to_string()),
    }
}

impl Page {
    fn letters(cx: &Cx) -> Vec<String> {
        cx.inv.map(letters_of).unwrap_or_default()
    }

    fn gather(&mut self, cx: &Cx) -> Inputs {
        let l = cx.live.read();
        let b = &l.battery;
        let stuck = b.present && b.on_ac.unwrap_or(false) && !b.charging && b.percent.is_some_and(|pc| pc as i32 <= crate::logic::battery::STUCK_BELOW_PERCENT);
        if stuck {
            self.stuck_since.get_or_insert_with(Instant::now);
        } else {
            self.stuck_since = None;
        }
        gather_inputs(&Sources {
            live: &l,
            inv: cx.inv,
            smart: cx.smart.get(),
            slow: self.slow.get(),
            warn: cx.settings.cpu_temp_warn as f32,
            crit: cx.settings.cpu_temp_crit as f32,
            elevated: self.elevated,
            battery_confirmed: self.stuck_since.is_some_and(|t| t.elapsed() > Duration::from_secs(5)),
        })
    }

    fn save_report(&mut self, cx: &mut Cx) {
        let Some(inv) = cx.inv else {
            cx.toast(Status::Warn, "The system information is still loading — try again in a moment.");
            return;
        };
        let html = {
            let l = cx.live.read();
            crate::report::html(&crate::report::ReportInput {
                inv,
                live: &l,
                smart: cx.smart.get(),
                findings: &self.findings,
                score: health::score(&self.findings),
                overall: health::overall(&self.findings),
                workshop: &cx.settings.workshop_name,
                fahrenheit: cx.settings.fahrenheit,
            })
        };
        match crate::report::save(inv, &html) {
            Ok(path) => {
                cx.toast(Status::Ok, format!("Report saved: {}", path.display()));
                util::open(&path.to_string_lossy());
                self.last_report = Some(path);
            }
            Err(e) => cx.toast(Status::Crit, format!("Could not save the report: {e}")),
        }
    }

    fn summary_card(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        let score = health::score(&self.findings);
        let overall = health::overall(&self.findings);
        let crit = self.findings.iter().filter(|f| f.status == Status::Crit).count();
        let warn = self.findings.iter().filter(|f| f.status == Status::Warn).count();
        let busy = self.slow.is_loading() || cx.smart.is_loading() || cx.inv.is_none();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                let c = overall.color();
                ui.allocate_ui_with_layout(egui::vec2(150.0, 120.0), Layout::top_down(Align::Center), |ui| {
                    widgets::card_frame().fill(theme::mix(p().card, c, 0.12)).stroke(egui::Stroke::new(1.0, theme::mix(p().card, c, 0.4))).show(ui, |ui| {
                        ui.set_width(116.0);
                        ui.set_min_height(96.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(score.to_string()).font(theme::bold(46.0)).color(c));
                            ui.label(widgets::dim("health score"));
                        });
                    });
                });
                ui.add_space(18.0);
                ui.vertical(|ui| {
                    let head = match (crit, warn) {
                        (0, 0) => "No problems found".to_string(),
                        (0, w) => format!("{w} thing(s) need attention"),
                        (c, 0) => format!("{c} problem(s) found"),
                        (c, w) => format!("{c} problem(s) and {w} warning(s) found"),
                    };
                    ui.label(RichText::new(head).font(theme::bold(22.0)).color(p().text));
                    ui.label(widgets::dim("Checked: temperatures, drive health, free space, memory, blue screens, unexpected shutdowns, devices, battery and Windows."));
                    if busy {
                        widgets::loading(ui, "Still reading the event log, crash dumps, devices and SMART…");
                    } else if let Some(t) = self.slow.loaded_at {
                        ui.label(widgets::faint(format!("Checked {} ago", fmt_duration(t.elapsed().as_secs()))));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if widgets::primary_button(ui, "💾  Save HTML report").on_hover_text("A single HTML file in the Data\\Reports folder, opened in your browser").clicked() {
                            self.save_report(cx);
                        }
                        if widgets::button(ui, "↻  Check again").clicked() {
                            let letters = Self::letters(cx);
                            self.slow.reload(ui.ctx(), move || Ok(load_slow(letters)));
                            cx.reload_smart(ui.ctx());
                            self.last_eval = None;
                        }
                        if widgets::button(ui, "📁  Reports folder").clicked() {
                            let dir = util::data_subdir("Reports");
                            let _ = std::fs::create_dir_all(&dir);
                            util::open(&dir.to_string_lossy());
                        }
                    });
                    if let Some(r) = &self.last_report {
                        ui.label(widgets::faint(format!("Last report: {}", r.display())));
                    }
                });
            });
        });
    }

    fn findings_ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        let real = self.findings.iter().any(|f| matches!(f.status, Status::Crit | Status::Warn));
        if !real {
            widgets::note(ui, Status::Ok, "Nothing to fix. Everything that could be checked on this PC looks fine.");
            ui.add_space(8.0);
        }
        for f in &self.findings {
            let c = f.status.color();
            egui::Frame::new()
                .fill(p().card)
                .stroke(egui::Stroke::new(1.0, theme::mix(p().card, c, 0.45)))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(f.status.icon()).size(20.0).color(c));
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.set_width((ui.available_width() - 110.0).max(200.0));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(f.area).small().color(p().text_dim));
                            });
                            ui.add(egui::Label::new(RichText::new(&f.title).font(theme::bold(15.0)).color(p().text)).wrap());
                            if !f.detail.is_empty() {
                                ui.add(egui::Label::new(RichText::new(&f.detail).color(p().text_dim)).wrap());
                            }
                        });
                        if let Some(pg) = f.page {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::button(ui, &format!("{} ›", pg.title())).clicked() {
                                    *cx.nav = Some(pg);
                                }
                            });
                        }
                    });
                });
            ui.add_space(6.0);
        }
    }

    fn checked_ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        let i = &self.inputs;
        let mut rows: Vec<(Status, &str, String)> = Vec::new();
        let temp_line = match (i.cpu_temp_max, i.gpu_temp_max) {
            (None, None) => (Status::Idle, "No temperature sensor readable (see Settings → Sensors)".to_string()),
            (c, g) => {
                let st = if c.is_some_and(|t| t >= i.cpu_temp_warn) || g.is_some_and(|t| t >= 82.0) { Status::Warn } else { Status::Ok };
                (st, format!("Processor {} · graphics {}", fmt_temp(c), fmt_temp(g)))
            }
        };
        rows.push((temp_line.0, "Temperatures", temp_line.1));
        rows.push(match (&i.drives, cx.smart.is_loading()) {
            (_, true) => (Status::Idle, "Drive health", "reading…".into()),
            (None, _) => (Status::Idle, "Drive health", "not read".into()),
            (Some(d), _) if d.is_empty() => (Status::Idle, "Drive health", "no SMART data (see Storage)".into()),
            (Some(d), _) => {
                let worst = d.iter().filter_map(|x| x.level).max_by_key(|l| match l {
                    Level::Failing => 3,
                    Level::Watch => 2,
                    Level::Good => 1,
                    Level::Unknown => 0,
                });
                let st = match worst {
                    Some(Level::Failing) => Status::Crit,
                    Some(Level::Watch) => Status::Warn,
                    _ => Status::Ok,
                };
                (st, "Drive health", d.iter().map(|x| format!("{}: {} {}", x.name, x.level.map(|l| l.word()).unwrap_or("—"), x.percent_text)).collect::<Vec<_>>().join(" · "))
            }
        });
        if !i.volumes.is_empty() {
            let low = i.volumes.iter().any(|v| v.size > 0 && ((v.free as f64 / v.size as f64) < 0.10 || v.free < 15 * 1_073_741_824));
            rows.push((
                if low { Status::Warn } else { Status::Ok },
                "Free space",
                i.volumes
                    .iter()
                    .map(|v| format!("{} {} free ({:.0} %)", v.letter, fmt_bytes(v.free), if v.size > 0 { v.free as f64 * 100.0 / v.size as f64 } else { 0.0 }))
                    .collect::<Vec<_>>()
                    .join(" · "),
            ));
        }
        if let Some(m) = i.mem_pct {
            rows.push((if m >= 92.0 { Status::Warn } else { Status::Ok }, "Memory", format!("{m:.0} % in use of {:.0} GB", i.mem_total_gb.unwrap_or(0.0))));
        }
        match self.slow.get() {
            None => rows.push((Status::Idle, "Event log & crashes", "reading…".into())),
            Some(s) => {
                rows.push(match &s.crashes {
                    Ok(v) => {
                        let n = v.iter().filter(|c| c.days_ago <= 30).count();
                        (if n > 0 { Status::Warn } else { Status::Ok }, "Blue screens", if n == 0 { if v.is_empty() { "none recorded".to_string() } else { format!("none in the last 30 days ({} older)", v.len()) } } else { format!("{n} in the last 30 days") })
                    }
                    Err(e) => (Status::Idle, "Blue screens", format!("not read: {e}")),
                });
                rows.push(match &s.shutdowns {
                    Ok(0) => (Status::Ok, "Unexpected shutdowns", "none in the last 30 days".into()),
                    Ok(n) => (Status::Warn, "Unexpected shutdowns", format!("{n} in the last 30 days")),
                    Err(e) => (Status::Idle, "Unexpected shutdowns", format!("not read: {e}")),
                });
                rows.push(match &s.devices {
                    Ok(v) if v.is_empty() => (Status::Ok, "Devices", "all devices have a working driver".into()),
                    Ok(v) => {
                        let disabled = v.iter().filter(|d| d.code == 22).count();
                        let bad = v.len() - disabled;
                        let mut t = if bad > 0 { format!("{bad} device(s) with a problem") } else { "all enabled devices work".to_string() };
                        if disabled > 0 {
                            t.push_str(&format!(" · {disabled} disabled"));
                        }
                        (if bad > 0 { Status::Warn } else { Status::Ok }, "Devices", t)
                    }
                    Err(e) => (Status::Idle, "Devices", format!("not read: {e}")),
                });
                if let Some((err, warn)) = s.counts_7d {
                    rows.push((Status::Info, "Event log (7 days)", format!("{err} errors, {warn} warnings — most are harmless; see Event Viewer")));
                }
            }
        }
        if let Some(b) = &i.battery {
            let h = b.health_pct.map(|h| format!("health {h:.0} %")).unwrap_or_else(|| "health not reported".into());
            let worn = b.health_pct.is_some_and(|h| h < 80.0);
            rows.push((if worn { Status::Warn } else { Status::Ok }, "Battery", format!("{h}{}", b.cycles.map(|c| format!(" · {c} cycles")).unwrap_or_default())));
        }
        if let Some(inv) = cx.inv {
            let lic = &inv.os.license;
            let lic_ok = lic.starts_with("Licensed");
            let upd = i.days_since_update.map(|d| format!("last update {d} days ago")).unwrap_or_else(|| "last update unknown".into());
            rows.push((
                if lic_ok && i.days_since_update.is_none_or(|d| d <= 90) { Status::Ok } else { Status::Warn },
                "Windows",
                format!("{} · {upd} · up {}", if lic.is_empty() { "activation unknown" } else { lic }, fmt_duration(cx.live.read().uptime_secs)),
            ));
        }

        widgets::card(ui, |ui| {
            widgets::card_header(ui, "task_list_ltr", "What was checked", None);
            egui::Grid::new("health-checked").num_columns(3).spacing([12.0, 7.0]).show(ui, |ui| {
                for (st, k, v) in &rows {
                    ui.label(RichText::new(st.icon()).color(st.color()));
                    ui.label(widgets::dim(*k));
                    ui.add(egui::Label::new(RichText::new(v).color(p().text)).wrap());
                    ui.end_row();
                }
            });
        });
    }
}

impl super::Page for Page {
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        if cx.inv.is_some() {
            let letters = Self::letters(cx);
            self.slow.ensure(ui.ctx(), move || Ok(load_slow(letters)));
        }
        self.slow.poll();
        if self.last_eval.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.inputs = self.gather(cx);
            self.findings = health::evaluate(&self.inputs);
            self.last_eval = Some(Instant::now());
        }

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            self.summary_card(ui, cx);
            ui.add_space(12.0);
            let wide = ui.available_width() > 1100.0;
            if wide {
                ui.columns(2, |cols| {
                    widgets::section(&mut cols[0], "Findings");
                    self.findings_ui(&mut cols[0], cx);
                    widgets::section(&mut cols[1], "Details");
                    self.checked_ui(&mut cols[1], cx);
                });
            } else {
                widgets::section(ui, "Findings");
                self.findings_ui(ui, cx);
                ui.add_space(8.0);
                self.checked_ui(ui, cx);
            }
            ui.add_space(16.0);
        });
    }
}
