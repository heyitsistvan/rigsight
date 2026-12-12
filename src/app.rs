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
    /// window size in physical pixels (`--size 1780x1120`), to compare with other screenshots at the same size
    pub size_px: Option<egui::Vec2>,
    /// pixels per point (`--ppp 1`), e.g. to render at 100 % on a 150 % display
    pub ppp: Option<f32>,
    pub geometry_done: bool,
}

pub struct Pages {
    pub dashboard: pages::dashboard::Page,
    pub sysinfo: pages::sysinfo::Page,
    pub stress: pages::stress::Page,
    pub benchmark: pages::benchmark::Page,
    pub overlay: pages::overlay_page::Page,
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
            overlay: Default::default(),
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
            PageId::Overlay => &mut self.overlay,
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
    /// The native title bar, kept in the theme's colours (None where the platform has no such thing).
    caption: Option<crate::caption::Caption>,
    /// (dark, accent) last given to `theme::apply`.
    applied_look: Option<(bool, Color32)>,
    /// Text in the sidebar's search box.
    nav_filter: String,
    /// Settings › Appearance › Zoom; None when a screenshot's `--ppp` sets the zoom.
    zoom: Option<ZoomSync>,
    /// The overlay window, its frame-rate reader and its shortcut.
    overlay: crate::overlay::Overlay,
    /// The notification-area icon, shown while the window is hidden there for the overlay.
    tray: crate::tray::Tray,
}

/// Keeps egui's zoom and the zoom setting in step. A change made in Settings is given to egui; one made with Ctrl +,
/// Ctrl − or Ctrl 0 (egui's own shortcuts) is kept in range and handed back to be saved. egui applies a zoom at the
/// start of the pass after the one that asked for it.
pub struct ZoomSync {
    /// The zoom last given to egui, or taken from it.
    applied: f32,
}

impl ZoomSync {
    pub fn start(ctx: &egui::Context, zoom: f32) -> Self {
        ctx.set_zoom_factor(zoom);
        Self { applied: zoom }
    }

    /// Call once in each pass, not from `App::logic`, which also runs without a pass (window minimized): there a zoom
    /// asked for is not applied yet and would look like one a shortcut set. Returns true when a shortcut changed
    /// `zoom`, which then needs saving.
    pub fn sync(&mut self, ctx: &egui::Context, zoom: &mut f32) -> bool {
        let now = ctx.zoom_factor();
        if (now - self.applied).abs() > 1e-3 {
            let z = crate::settings::clamp_zoom(now);
            if z != now {
                ctx.set_zoom_factor(z);
            }
            self.applied = z;
            *zoom = z;
            return true;
        }
        if (*zoom - self.applied).abs() > 1e-3 {
            ctx.set_zoom_factor(*zoom);
            self.applied = *zoom;
        }
        false
    }
}

/// (dark, accent) for the settings: "System" follows the system's app theme (as egui reports it, else the registry).
fn resolve_theme(settings: &Settings, ctx: &egui::Context) -> (bool, Color32) {
    let dark = match settings.theme {
        ThemeChoice::Dark => true,
        ThemeChoice::Light => false,
        ThemeChoice::System => match ctx.system_theme() {
            Some(t) => t == egui::Theme::Dark,
            None => crate::util::system_dark().unwrap_or(true),
        },
    };
    (dark, settings.accent.color())
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start_page: PageId, screenshot: Option<Screenshot>, force_light: Option<bool>) -> Self {
        let mut settings = Settings::load();
        if let Some(light) = force_light {
            settings.theme = if light { ThemeChoice::Light } else { ThemeChoice::Dark };
        }
        theme::install_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx); // the SVG loader draws the icons
        let look = resolve_theme(&settings, &cc.egui_ctx);
        theme::apply(&cc.egui_ctx, look.0, look.1);
        let live = crate::sampler::start(cc.egui_ctx.clone());
        let mut inv = Loadable::default();
        inv.ensure(&cc.egui_ctx, || Ok(crate::inventory::collect()));
        // a screenshot's `--ppp` sets the zoom itself
        let zoom = (!screenshot.as_ref().is_some_and(|s| s.ppp.is_some())).then(|| ZoomSync::start(&cc.egui_ctx, settings.zoom));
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
            caption: crate::caption::Caption::new(cc),
            applied_look: Some(look),
            nav_filter: String::new(),
            overlay: Default::default(),
            tray: Default::default(),
            zoom,
        }
    }

    /// The close button (or Alt+F4) with the overlay on hides the window in the notification area, and the overlay
    /// stays; the icon there opens it again or ends Rigsight. Runs in `logic`, which also runs with the window hidden.
    fn handle_tray(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand;
        let keep_running = self.settings.overlay.enabled && self.screenshot.is_none() && crate::tray::available();
        if keep_running && !crate::tray::quitting() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.tray.show(ctx);
        }
        match self.tray.take_action() {
            Some(crate::tray::Action::Open) => {
                self.tray.hide();
                ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                if ctx.input(|i| i.viewport().minimized) == Some(true) {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                }
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            Some(crate::tray::Action::Exit) => {
                self.tray.hide();
                crate::tray::quit(ctx);
            }
            None => {}
        }
    }

    /// Applies the theme and accent when the setting, or the system's theme or accent it follows, changed.
    fn sync_theme(&mut self, ctx: &egui::Context) {
        let look = resolve_theme(&self.settings, ctx);
        if self.applied_look != Some(look) {
            theme::apply(ctx, look.0, look.1);
            self.applied_look = Some(look);
        }
    }

    /// The sidebar as in the original: logo, a menu button that narrows it to icons, a search box over the page
    /// names, the page groups, and Settings at the bottom.
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let pal = p();
        let compact = self.settings.sidebar_compact;
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.add_space(if compact { 19.0 } else { 14.0 });
            crate::app::logo(ui, 26.0);
            if !compact {
                ui.label(RichText::new("Rigsight").font(theme::bold(17.0)).color(pal.text));
            }
        });
        ui.add_space(10.0);
        let mut go_first = false;
        ui.horizontal(|ui| {
            ui.add_space(if compact { 16.0 } else { 10.0 });
            let (r, resp) = ui.allocate_exact_size(vec2(32.0, 30.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(6), pal.selection);
            }
            crate::icons::paint(ui, egui::Rect::from_center_size(r.center(), vec2(18.0, 18.0)), "line_horizontal_3", pal.text_dim);
            if resp.on_hover_text(if compact { "Show page names" } else { "Show icons only" }).clicked() {
                self.settings.sidebar_compact = !compact;
                self.settings.save();
            }
            if !compact {
                let edit = egui::TextEdit::singleline(&mut self.nav_filter).hint_text("Search…").desired_width(ui.available_width() - 12.0).margin(vec2(8.0, 5.0));
                let r = ui.add(edit);
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    go_first = true;
                }
                if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.nav_filter.clear();
                }
            }
        });
        ui.add_space(8.0);
        let groups: [(&str, &[PageId]); 4] = [
            ("Main", &[PageId::Dashboard, PageId::SystemInfo, PageId::TempStress, PageId::Benchmark, PageId::Overlay]),
            ("Hardware", &[PageId::Storage, PageId::Ram, PageId::Power, PageId::Network]),
            ("Software", &[PageId::Apps, PageId::Services, PageId::Processes, PageId::Startup, PageId::Tools]),
            ("Diagnostics", &[PageId::Health, PageId::Events, PageId::Crashes, PageId::Drivers]),
        ];
        let filter = if compact { String::new() } else { self.nav_filter.trim().to_lowercase() };
        let matches = |id: &PageId| filter.is_empty() || id.title().to_lowercase().contains(&filter);
        if go_first {
            if let Some(&id) = groups.iter().flat_map(|(_, items)| items.iter()).chain(std::iter::once(&PageId::Settings)).find(|id| matches(id)) {
                self.page = id;
                self.nav_filter.clear();
            }
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 50.0).show(ui, |ui| {
            let mut any = false;
            for (title, items) in groups {
                let shown: Vec<PageId> = items.iter().copied().filter(|id| matches(id)).collect();
                if shown.is_empty() {
                    continue;
                }
                any = true;
                ui.horizontal(|ui| {
                    ui.add_space(if compact { 16.0 } else { 14.0 });
                    if !compact {
                        ui.label(RichText::new(title).size(12.0).color(pal.text_faint));
                    }
                    let (r, _) = ui.allocate_exact_size(vec2((ui.available_width() - if compact { 16.0 } else { 14.0 }).max(0.0), 10.0), Sense::hover());
                    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, pal.border));
                });
                for id in shown {
                    self.nav_item(ui, id, compact);
                }
                ui.add_space(6.0);
            }
            if !any && !matches(&PageId::Settings) {
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(widgets::faint("No page matches"));
                });
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(10.0);
            self.nav_item(ui, PageId::Settings, compact);
        });
    }

    fn nav_item(&mut self, ui: &mut egui::Ui, id: PageId, compact: bool) {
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
        let icon_x = if compact { r.center().x } else { r.left() + 22.0 };
        crate::icons::paint(ui, egui::Rect::from_center_size(egui::pos2(icon_x, r.center().y), vec2(18.0, 18.0)), id.icon(), ic);
        let resp = if compact { resp.on_hover_text(id.title()) } else { resp };
        if !compact {
            ui.painter().text(
                r.left_center() + vec2(44.0, 0.0),
                egui::Align2::LEFT_CENTER,
                id.title(),
                if selected { theme::bold(14.0) } else { theme::regular(14.0) },
                pal.text,
            );
        }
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
                let dark = pal.dark;
                let (r, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(6), pal.selection);
                }
                crate::icons::paint(ui, egui::Rect::from_center_size(r.center(), vec2(16.0, 16.0)), "weather_moon", pal.text_dim);
                if resp.on_hover_text("Switch light / dark theme").clicked() {
                    // The new theme is applied by sync_theme at the start of the next frame.
                    self.settings.theme = if dark { ThemeChoice::Light } else { ThemeChoice::Dark };
                    self.settings.save();
                }
                if !self.elevated {
                    let b = widgets::icon_button(ui, "shield", "Run as administrator", pal.warn);
                    if b.on_hover_text("SMART data, some sensors and some Windows settings need administrator rights. Restarts the app elevated.").clicked() {
                        if crate::util::restart_elevated() {
                            crate::tray::quit(ui.ctx());
                        }
                    }
                }
                if widgets::icon_button(ui, "stethoscope", "Health", pal.text).on_hover_text("Open the Health Check").clicked() {
                    self.page = PageId::Health;
                }
                if self.page == PageId::Dashboard {
                    let editing = &mut self.pages.dashboard.editing;
                    let (icon, text) = if *editing { ("checkmark", "Done") } else { ("edit", "Customize") };
                    if widgets::icon_button(ui, icon, text, pal.text).on_hover_text("Move, resize, add and remove the dashboard's cards").clicked() {
                        *editing = !*editing;
                    }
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
        if !s.geometry_done {
            if let Some(ppp) = s.ppp {
                let zoom = ppp / ctx.native_pixels_per_point().unwrap_or(1.0);
                if (ctx.zoom_factor() - zoom).abs() > 1e-3 {
                    ctx.set_zoom_factor(zoom); // takes effect next frame; size the window after that
                    return;
                }
            }
            if let Some(px) = s.size_px {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(px / ctx.pixels_per_point()));
            }
            s.geometry_done = true;
        }
        if s.done.load(std::sync::atomic::Ordering::Acquire) {
            crate::tray::quit(ctx);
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
    /// Transparent, for the overlay's window (eframe clears every window with this colour); the main window's panels
    /// paint all of it.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_theme(ctx);
        if let Some(c) = &mut self.caption {
            c.update(p().dark, p().bg);
        }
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
        self.handle_tray(ctx);
        // charts move every second even without input
        ctx.request_repaint_after(Duration::from_millis(1000));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let pal = p();
        let ctx = ui.ctx().clone();
        // here and not in `logic`: see ZoomSync::sync
        if let Some(z) = &mut self.zoom
            && z.sync(&ctx, &mut self.settings.zoom)
        {
            self.settings.save();
        }
        // not in screenshots: they show the main window only, and must not put a window over the desktop
        if self.overlay.frame(&ctx, &mut self.settings.overlay, pal.accent, &self.live, self.screenshot.is_none()) {
            self.settings.save();
        }
        egui::Panel::left("sidebar")
            .resizable(false)
            .exact_size(if self.settings.sidebar_compact { 66.0 } else { 232.0 })
            .frame(Frame::new().fill(pal.sidebar).stroke(Stroke::new(1.0, pal.border)))
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default().frame(Frame::new().fill(pal.bg).inner_margin(Margin { left: 22, right: 22, top: 16, bottom: 10 })).show(ui, |ui| {
            // customizing ends when another page is opened
            if self.page != PageId::Dashboard {
                self.pages.dashboard.editing = false;
            }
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
                overlay: &self.overlay,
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
                // A theme or accent change is applied by sync_theme at the start of the next frame.
                self.settings.save();
                ctx.request_repaint();
            }
        });
        if let Some((s, m)) = crate::sensor_setup::frame(&ctx) {
            self.toasts.push((s, m, Instant::now()));
        }
        self.toasts_ui(&ctx);
    }
}

/// The app mark (src/mark.rs) in the theme's colours: a segmented ring with a dot.
pub fn logo(ui: &mut egui::Ui, size: f32) {
    use crate::mark;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let c = rect.center();
    let pal = p();
    let colors = [pal.accent, Color32::from_rgb(0x81, 0x6c, 0xf3), pal.ok, pal.warn, pal.crit];
    let share = mark::SWEEP / mark::SEGMENTS as f32;
    for i in 0..mark::SEGMENTS {
        let a0 = mark::START + i as f32 * share;
        let a1 = a0 + share * mark::FILL;
        let pts: Vec<egui::Pos2> = (0..=4).map(|k| {
            let a = a0 + (a1 - a0) * k as f32 / 4.0;
            c + vec2(a.cos(), a.sin()) * size * mark::RADIUS
        }).collect();
        ui.painter().add(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(size * mark::WIDTH, mark::segment_color(i, &colors))));
    }
    ui.painter().circle_filled(c, size * mark::DOT, pal.text);
}

#[cfg(test)]
mod tests {
    use super::ZoomSync;

    /// One pass of egui with `events`, syncing the zoom in it as the app does; returns whether it was to be saved.
    fn pass(ctx: &egui::Context, z: &mut ZoomSync, zoom: &mut f32, events: Vec<egui::Event>) -> bool {
        let mut save = false;
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| save = z.sync(ui.ctx(), zoom));
        out.textures_delta.clear(); // no renderer here to hand the font texture to
        save
    }

    fn ctrl_minus() -> Vec<egui::Event> {
        let key = egui::Event::Key { key: egui::Key::Minus, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        vec![key]
    }

    #[test]
    fn the_zoom_follows_the_setting_and_ctrl_minus_and_is_saved_only_when_a_shortcut_changed_it() {
        let ctx = egui::Context::default();
        let mut zoom = 0.7;
        let mut z = ZoomSync::start(&ctx, zoom);
        // the saved zoom is applied in the first pass and nothing is saved
        assert!(!pass(&ctx, &mut z, &mut zoom, vec![]));
        assert!((ctx.zoom_factor() - 0.7).abs() < 1e-6);
        // Ctrl − takes effect in the pass after; that pass hands the new zoom back to be saved
        assert!(!pass(&ctx, &mut z, &mut zoom, ctrl_minus()));
        assert!(pass(&ctx, &mut z, &mut zoom, vec![]));
        assert!((zoom - 0.6).abs() < 1e-6);
        // below the range it is brought back to the smallest zoom offered
        for _ in 0..3 {
            pass(&ctx, &mut z, &mut zoom, ctrl_minus());
            pass(&ctx, &mut z, &mut zoom, vec![]);
        }
        pass(&ctx, &mut z, &mut zoom, vec![]);
        assert_eq!(zoom, crate::settings::ZOOM_MIN);
        assert!((ctx.zoom_factor() - crate::settings::ZOOM_MIN).abs() < 1e-6);
        // a change in Settings is given to egui, and not saved again
        zoom = 1.2;
        assert!(!pass(&ctx, &mut z, &mut zoom, vec![]));
        assert!(!pass(&ctx, &mut z, &mut zoom, vec![]));
        assert!((ctx.zoom_factor() - 1.2).abs() < 1e-6);
        assert_eq!(zoom, 1.2);
    }
}
