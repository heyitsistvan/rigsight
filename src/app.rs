// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The application shell: sidebar navigation, page header, toasts, and the page router.

use crate::collect::smart::SmartScan;
use crate::inventory::Inventory;
use crate::pages::{self, Cx, Page, PageId};
use crate::sampler::Shared;
use crate::settings::{Settings, ThemeChoice};
use crate::theme::{self, p};
use crate::util::Loadable;
use crate::widgets::{self, Status};
use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, vec2};
use std::time::{Duration, Instant};

pub struct Screenshot {
    pub path: std::path::PathBuf,
    pub after: Duration,
    pub requested: bool,
    pub done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub struct Pages {
    pub dashboard: pages::dashboard::Page,
    pub sysinfo: pages::sysinfo::Page,
    pub stress: pages::stress::Page,
    pub benchmark: pages::benchmark::Page,
    pub storage: pages::storage::Page,
    pub ram: pages::ram::Page,
    pub power: pages::power::Page,
    pub network: pages::network::Page,
    pub apps: pages::apps::Page,
    pub services: pages::services::Page,
    pub processes: pages::processes::Page,
    pub startup: pages::startup::Page,
    pub tools: pages::tools::Page,
    pub health: pages::health::Page,
    pub events: pages::events::Page,
    pub crashes: pages::crashes::Page,
    pub drivers: pages::drivers::Page,
    pub settings: pages::settings_page::Page,
}

impl Default for Pages {
    fn default() -> Self {
        Self {
            dashboard: Default::default(),
            sysinfo: Default::default(),
            stress: Default::default(),
            benchmark: Default::default(),
            storage: Default::default(),
            ram: Default::default(),
            power: Default::default(),
            network: Default::default(),
            apps: Default::default(),
            services: Default::default(),
            processes: Default::default(),
            startup: Default::default(),
            tools: Default::default(),
            health: Default::default(),
            events: Default::default(),
            crashes: Default::default(),
            drivers: Default::default(),
            settings: Default::default(),
        }
    }
}

impl Pages {
    fn get(&mut self, id: PageId) -> &mut dyn Page {
        match id {
            PageId::Dashboard => &mut self.dashboard,
            PageId::SystemInfo => &mut self.sysinfo,
            PageId::TempStress => &mut self.stress,
            PageId::Benchmark => &mut self.benchmark,
            PageId::Storage => &mut self.storage,
            PageId::Ram => &mut self.ram,
            PageId::Power => &mut self.power,
            PageId::Network => &mut self.network,
            PageId::Apps => &mut self.apps,
            PageId::Services => &mut self.services,
            PageId::Processes => &mut self.processes,
            PageId::Startup => &mut self.startup,
            PageId::Tools => &mut self.tools,
            PageId::Health => &mut self.health,
            PageId::Events => &mut self.events,
            PageId::Crashes => &mut self.crashes,
            PageId::Drivers => &mut self.drivers,
            PageId::Settings => &mut self.settings,
        }
    }
}

pub struct App {
    page: PageId,
    pages: Pages,
    live: Shared,
    inv: Loadable<Inventory>,
    smart: Loadable<SmartScan>,
    smart_started: bool,
    settings: Settings,
    toasts: Vec<(Status, String, Instant)>,
    screenshot: Option<Screenshot>,
    started: Instant,
    elevated: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start_page: PageId, screenshot: Option<Screenshot>, force_light: Option<bool>) -> Self {
        let mut settings = Settings::load();
        if let Some(light) = force_light {
            settings.theme = if light { ThemeChoice::Light } else { ThemeChoice::Dark };
        }
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, settings.theme == ThemeChoice::Dark);
        let live = crate::sampler::start(cc.egui_ctx.clone());
        let mut inv = Loadable::default();
        inv.ensure(&cc.egui_ctx, || Ok(crate::inventory::collect()));
        Self {
            page: start_page,
            pages: Pages::default(),
            live,
            inv,
            smart: Loadable::default(),
            smart_started: false,
            settings,
            toasts: Vec::new(),
            screenshot,
            started: Instant::now(),
            elevated: crate::util::is_elevated(),
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let pal = p();
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            crate::app::logo(ui, 26.0);
            ui.label(RichText::new("Rigsight").font(theme::bold(17.0)).color(pal.text));
        });
        ui.add_space(14.0);
        let groups: [(&str, &[PageId]); 4] = [
            ("MAIN", &[PageId::Dashboard, PageId::SystemInfo, PageId::TempStress, PageId::Benchmark]),
            ("HARDWARE", &[PageId::Storage, PageId::Ram, PageId::Power, PageId::Network]),
            ("SOFTWARE", &[PageId::Apps, PageId::Services, PageId::Processes, PageId::Startup, PageId::Tools]),
            ("DIAGNOSTICS", &[PageId::Health, PageId::Events, PageId::Crashes, PageId::Drivers]),
        ];
        egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 50.0).show(ui, |ui| {
            for (title, items) in groups {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(title).size(11.0).color(pal.text_faint));
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width() - 12.0, 10.0), Sense::hover());
                    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, pal.border));
                });
                for &id in items {
                    self.nav_item(ui, id);
                }
                ui.add_space(6.0);
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(10.0);
            self.nav_item(ui, PageId::Settings);
        });
    }

    fn nav_item(&mut self, ui: &mut egui::Ui, id: PageId) {
        let pal = p();
        let selected = self.page == id;
        let w = ui.available_width() - 16.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w + 16.0, 34.0), Sense::click());
        let r = egui::Rect::from_min_size(rect.min + vec2(8.0, 1.0), vec2(w, 32.0));
        if selected {
            ui.painter().rect_filled(r, CornerRadius::same(6), pal.selection);
            ui.painter().rect_filled(egui::Rect::from_min_size(r.min + vec2(0.0, 8.0), vec2(3.0, 16.0)), CornerRadius::same(2), pal.accent);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(6), pal.selection.gamma_multiply(0.6));
        }
        let ic = if selected { pal.accent } else { pal.text_dim };
        ui.painter().text(r.left_center() + vec2(22.0, 0.0), egui::Align2::CENTER_CENTER, id.icon(), theme::regular(16.0), ic);
        ui.painter().text(
            r.left_center() + vec2(44.0, 0.0),
            egui::Align2::LEFT_CENTER,
            id.title(),
            if selected { theme::bold(14.0) } else { theme::regular(14.0) },
            pal.text,
        );
        if resp.clicked() {
            self.page = id;
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let pal = p();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let title = if self.page == PageId::Dashboard {
                    self.inv.get().map(|i| i.title()).unwrap_or_else(|| "Dashboard".into())
                } else {
                    self.page.title().to_string()
                };
                ui.label(RichText::new(title).font(theme::bold(24.0)).color(pal.text));
                let sub = if self.page == PageId::Dashboard {
                    match self.inv.get() {
                        Some(i) => {
                            let mut s = i.os.caption.clone();
                            if !i.os.display_version.is_empty() {
                                s.push_str(&format!(" {}", i.os.display_version));
                            }
                            s
                        }
                        None => "Reading the hardware…".into(),
                    }
                } else {
                    self.page.subtitle().to_string()
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(sub).size(12.5).color(pal.text_dim));
                    if self.page == PageId::Dashboard {
                        ui.label(RichText::new("● LIVE").size(11.5).color(pal.ok).font(theme::bold(11.5)));
                    }
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dark = self.settings.theme == ThemeChoice::Dark;
                if ui.add(egui::Button::new(if dark { "☀" } else { "🌙" }).frame(false)).on_hover_text("Switch light / dark theme").clicked() {
                    self.settings.theme = if dark { ThemeChoice::Light } else { ThemeChoice::Dark };
                    theme::apply(ui.ctx(), !dark);
                    self.settings.save();
                }
                if !self.elevated {
                    let b = ui.add(egui::Button::new(RichText::new("🛡 Run as administrator").size(12.5).color(pal.warn)).frame(false));
                    if b.on_hover_text("SMART data, some sensors and some Windows settings need administrator rights. Restarts the app elevated.").clicked() {
                        if crate::util::restart_elevated() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
                if ui.add(egui::Button::new(RichText::new("♥ Health").size(12.5)).frame(false)).clicked() {
                    self.page = PageId::Health;
                }
            });
        });
        ui.add_space(10.0);
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.2.elapsed() < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::unique("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, vec2(-16.0, -16.0)).show(ctx, |ui| {
            for (st, msg, _) in &self.toasts {
                Frame::new()
                    .fill(p().card)
                    .stroke(Stroke::new(1.0, st.color()))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(st.icon()).color(st.color()));
                            ui.label(RichText::new(msg).color(p().text));
                        });
                    });
                ui.add_space(6.0);
            }
        });
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.screenshot else { return };
        ctx.request_repaint_after(Duration::from_millis(200));
        if s.done.load(std::sync::atomic::Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !s.requested && self.started.elapsed() >= s.after {
            s.requested = true;
            let path = s.path.clone();
            let done = s.done.clone();
            let ctx2 = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let (w, h) = (img.resolution()[0] as u32, img.resolution()[1] as u32);
                let mut bytes = Vec::with_capacity((w * h * 4) as usize);
                for c in img.pixels() {
                    let [r, g, b, a] = c.to_srgba_unmultiplied();
                    bytes.extend_from_slice(&[r, g, b, a]);
                }
                if let Some(buf) = image::RgbaImage::from_raw(w, h, bytes) {
                    if let Err(e) = buf.save(&path) {
                        eprintln!("screenshot save failed: {e}");
                    }
                }
                done.store(true, std::sync::atomic::Ordering::Release);
                ctx2.request_repaint();
            })));
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.inv.poll();
        self.smart.poll();
        if !self.smart_started {
            if let Some(inv) = self.inv.get() {
                self.smart_started = true;
                let disks = inv.disks.clone();
                self.smart.reload(ctx, move || Ok(crate::collect::smart::scan(&disks)));
            }
        }
        self.handle_screenshot(ctx);
        // charts move every second even without input
        ctx.request_repaint_after(Duration::from_millis(1000));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let pal = p();
        let ctx = ui.ctx().clone();
        egui::Panel::left("sidebar")
            .resizable(false)
            .exact_size(232.0)
            .frame(Frame::new().fill(pal.sidebar).stroke(Stroke::new(1.0, pal.border)))
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default().frame(Frame::new().fill(pal.bg).inner_margin(Margin { left: 22, right: 22, top: 16, bottom: 10 })).show(ui, |ui| {
            self.header(ui);
            let mut nav = None;
            let mut toasts: Vec<(Status, String)> = Vec::new();
            let mut settings_changed = false;
            let page = self.page;
            let inv_ref = self.inv.get();
            if inv_ref.is_none() && matches!(page, PageId::SystemInfo) {
                widgets::loading(ui, "Reading the hardware (WMI)…");
            }
            let mut cx = Cx {
                live: &self.live,
                inv: inv_ref,
                smart: &mut self.smart,
                settings: &mut self.settings,
                nav: &mut nav,
                toasts: &mut toasts,
                settings_changed: &mut settings_changed,
            };
            egui::ScrollArea::vertical().id_salt(("page", page.slug())).auto_shrink([false, false]).show(ui, |ui| {
                self.pages.get(page).ui(ui, &mut cx);
                ui.add_space(12.0);
            });
            if let Some(n) = nav {
                self.page = n;
            }
            for (s, m) in toasts {
                self.toasts.push((s, m, Instant::now()));
            }
            if settings_changed {
                self.settings.save();
                theme::apply(&ctx, self.settings.theme == ThemeChoice::Dark);
            }
        });
        self.toasts_ui(&ctx);
    }
}

/// The app mark: a small segmented ring.
pub fn logo(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let c = rect.center();
    let pal = p();
    let colors = [pal.accent, Color32::from_rgb(0x81, 0x6c, 0xf3), pal.ok, pal.warn, pal.crit];
    let n = 10;
    for i in 0..n {
        let a0 = std::f32::consts::PI * 0.75 + i as f32 * (std::f32::consts::PI * 1.5 / n as f32);
        let a1 = a0 + std::f32::consts::PI * 1.5 / n as f32 * 0.7;
        let pts: Vec<egui::Pos2> = (0..=4).map(|k| {
            let a = a0 + (a1 - a0) * k as f32 / 4.0;
            c + vec2(a.cos(), a.sin()) * size * 0.4
        }).collect();
        ui.painter().add(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(size * 0.13, colors[i * colors.len() / n])));
    }
    ui.painter().circle_filled(c, size * 0.08, pal.text);
}
