// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Windows Services, laid out like the original's page: the views (key services, services of other makers, all) and
//! services.msc at the top, the state of the common switches (read-only here), the table with status, start type and
//! risk, and at the right either the problems (failed automatic services, recent crashes from the event log, services
//! of other makers) or the chosen service: what it does, what it depends on, and Start / Stop / Restart behind a
//! confirmation.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::web_search_url;
use crate::collect::service_facts::{self, Dependencies, Problem, ProblemKind, UpdateSettings};
use crate::collect::services::{self, Action, ServiceInfo};
use crate::theme::{self, mix, p};
use crate::util::{self, Job, Loadable};
use crate::widgets::{self, Confirm, Status};
use chrono::{DateTime, Local, Utc};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Galley, Layout, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use std::sync::Arc;

const GAP: f32 = 12.0;
const SIDE_W: f32 = 340.0;
const ROW_H: f32 = 46.0;
const HEADER_H: f32 = 32.0;
/// Days of event log behind "Recent problems", as in the original.
const PROBLEM_DAYS: u32 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum View {
    Key,
    Third,
    All,
}

/// Value, label and the name `RIGSIGHT_SERVICES_TAB` takes.
const VIEWS: [(View, &str, &str); 3] = [(View::Key, "Key services", "key"), (View::Third, "Non-Microsoft", "third"), (View::All, "All services", "all")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Running,
    Stopped,
    Auto,
    Failed,
}

const FILTERS: [(Filter, &str); 5] = [(Filter::All, "All"), (Filter::Running, "Running"), (Filter::Stopped, "Stopped"), (Filter::Auto, "Automatic"), (Filter::Failed, "Failed")];

/// The original's "services worth knowing": the ones people most often ask about or change.
const KEY_SERVICES: [&str; 21] = [
    "wuauserv",
    "WSearch",
    "SysMain",
    "DiagTrack",
    "WerSvc",
    "Spooler",
    "BITS",
    "wscsvc",
    "MpsSvc",
    "WinDefend",
    "TabletInputService",
    "XblGameSave",
    "XboxNetApiSvc",
    "MapsBroker",
    "lfsvc",
    "RetailDemo",
    "RemoteRegistry",
    "TrkWks",
    "Fax",
    "PhoneSvc",
    "WMPNetworkSvc",
];

/// Security and the core of Windows: without them the PC is unprotected or the session falls over.
const CRITICAL: [&str; 7] = ["MpsSvc", "WinDefend", "wscsvc", "SecurityHealthService", "SamSs", "RpcSs", "DcomLaunch"];

/// Features many PCs never use; they can be set to Manual or Disabled and turned back on at any time.
const SAFE: [&str; 13] = [
    "DiagTrack",
    "WerSvc",
    "TabletInputService",
    "XblGameSave",
    "XboxNetApiSvc",
    "MapsBroker",
    "lfsvc",
    "RetailDemo",
    "Fax",
    "PhoneSvc",
    "WMPNetworkSvc",
    "TrkWks",
    "RemoteRegistry",
];

fn listed(list: &[&str], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Risk {
    DoNotDisable,
    Caution,
    Safe,
}

/// Everything that is neither critical nor known to be safe gets the cautious word, as in the original.
fn risk_of(name: &str) -> Risk {
    if listed(&CRITICAL, name) {
        Risk::DoNotDisable
    } else if listed(&SAFE, name) {
        Risk::Safe
    } else {
        Risk::Caution
    }
}

impl Risk {
    fn label(self) -> &'static str {
        match self {
            Risk::DoNotDisable => "Do not disable",
            Risk::Caution => "Caution",
            Risk::Safe => "Safe",
        }
    }
    fn status(self) -> Status {
        match self {
            Risk::DoNotDisable => Status::Crit,
            Risk::Caution => Status::Warn,
            Risk::Safe => Status::Ok,
        }
    }
    fn advice(self) -> &'static str {
        match self {
            Risk::DoNotDisable => "Needed by Windows or by security — keep it as it is.",
            Risk::Safe => "Safe to set to Manual or Disabled if the feature is not used; it can be turned back on at any time.",
            Risk::Caution => "Change it only if you know this PC does not need it — some features may stop working.",
        }
    }
}

/// A service with the maker of its program.
#[derive(Clone, Debug, Default)]
struct Entry {
    info: ServiceInfo,
    publisher: String,
    third_party: bool,
}

impl Entry {
    /// The line under the name: the service name, and the maker for services that are not part of Windows.
    fn sub_line(&self) -> String {
        if self.third_party && !self.publisher.is_empty() { format!("{} · {}", self.info.name, self.publisher) } else { self.info.name.clone() }
    }

    fn in_view(&self, view: View) -> bool {
        match view {
            View::Key => listed(&KEY_SERVICES, &self.info.name),
            View::Third => self.third_party,
            View::All => true,
        }
    }

    fn passes(&self, filter: Filter) -> bool {
        let s = &self.info;
        match filter {
            Filter::All => true,
            Filter::Running => s.running(),
            Filter::Stopped => s.stopped(),
            Filter::Auto => s.start_mode.eq_ignore_ascii_case("Auto"),
            Filter::Failed => s.is_problem(),
        }
    }

    /// `q` is the lower-case search text.
    fn matches(&self, q: &str) -> bool {
        q.is_empty() || format!("{} {} {}", self.info.display, self.info.name, self.info.description).to_lowercase().contains(q)
    }
}

fn load() -> Result<Arc<Vec<Entry>>, String> {
    let list = services::all()?;
    let makers = service_facts::publishers(&list);
    Ok(Arc::new(
        list.into_iter()
            .map(|info| {
                let publisher = makers.get(&info.name).cloned().unwrap_or_default();
                let third_party = service_facts::is_third_party(&info.path, &publisher);
                Entry { info, publisher, third_party }
            })
            .collect(),
    ))
}

pub struct Page {
    list: Loadable<Arc<Vec<Entry>>>,
    problems: Loadable<Vec<Problem>>,
    updates: Loadable<UpdateSettings>,
    view: View,
    filter: Filter,
    search: String,
    /// Selected service name.
    selected: Option<String>,
    /// A service picked outside the table: the table scrolls to it once.
    scroll_to: Option<String>,
    deps: Option<(String, Loadable<Dependencies>)>,
    confirm: Option<Confirm>,
    pending: Option<(String, String, Action)>,
    job: Option<(Job<Result<(), String>>, String, Action)>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_SERVICES_TAB=key|third|all opens that view first (used for screenshots of the other views).
        let view = std::env::var("RIGSIGHT_SERVICES_TAB").ok().and_then(|t| VIEWS.iter().find(|v| v.2.eq_ignore_ascii_case(t.trim())).map(|v| v.0)).unwrap_or(View::Key);
        Self {
            list: Loadable::default(),
            problems: Loadable::default(),
            updates: Loadable::default(),
            view,
            filter: Filter::All,
            search: String::new(),
            selected: None,
            scroll_to: None,
            deps: None,
            confirm: None,
            pending: None,
            job: None,
        }
    }
}

// ───────────────────────────── texts ─────────────────────────────

fn view_title(view: View) -> &'static str {
    match view {
        View::Key => "Key services",
        View::Third => "Non-Microsoft services",
        View::All => "All services",
    }
}

/// The table caption's second part; `shown` only when a filter or the search narrows the view.
fn caption_sub(view: View, total: usize, running: usize, shown: Option<usize>) -> String {
    let what = match view {
        View::Key => format!("{total} services worth knowing"),
        View::Third => format!("{total} from other makers"),
        View::All => format!("{total} services"),
    };
    let shown = shown.map(|n| format!(" · {n} shown")).unwrap_or_default();
    format!("{what} · {running} running{shown}")
}

fn empty_text(view: View, total: usize) -> &'static str {
    match (view, total) {
        (View::Key, 0) => "None of the key services is on this PC.",
        (View::Third, 0) => "Every service on this PC is part of Windows.",
        (View::All, 0) => "No services were found.",
        _ => "No service matches. Clear the search or pick another filter.",
    }
}

fn ago(now: DateTime<Local>, when: DateTime<Local>) -> String {
    let d = now - when;
    if d.num_hours() < 1 {
        "just now".into()
    } else if d.num_days() < 1 {
        format!("{} h ago", d.num_hours())
    } else if d.num_days() < 2 {
        "yesterday".into()
    } else {
        format!("{} days ago", d.num_days())
    }
}

fn problem_sub(pr: &Problem, now: DateTime<Local>) -> String {
    let what = match pr.kind {
        ProblemKind::Crashed => "stopped unexpectedly",
        ProblemKind::NotStarted => "did not start",
        ProblemKind::StoppedWithError => "stopped with an error",
    };
    let times = if pr.count > 1 { format!(" · {} times", pr.count) } else { String::new() };
    format!("{what}{times} · {}", ago(now, pr.last))
}

fn problem_pill(kind: ProblemKind) -> (Status, &'static str) {
    match kind {
        ProblemKind::Crashed => (Status::Crit, "Crashed"),
        ProblemKind::NotStarted => (Status::Warn, "Did not start"),
        ProblemKind::StoppedWithError => (Status::Warn, "Error"),
    }
}

/// "Nothing", one name, or the first and how many more (the full list goes into the tooltip).
fn first_and_more(names: &[String]) -> String {
    match names {
        [] => "Nothing".into(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first}, {} more", rest.len()),
    }
}

/// One footer cell of the dependencies and its tooltip lines; `None` while they are being read. Each side can fail on
/// its own, because Windows may refuse the list of dependents while it still shows the configuration.
fn dep_texts(side: Option<&Result<Vec<String>, String>>) -> (String, Option<String>) {
    match side {
        None => ("…".into(), None),
        Some(Err(err)) => ("—".into(), Some(format!("could not be read: {err}"))),
        Some(Ok(names)) => (first_and_more(names), Some(if names.is_empty() { "nothing".into() } else { names.join("\n") })),
    }
}

/// Display names for service names; load-order groups ("+Group") are named as groups.
fn display_names(list: &[Entry], names: &[String]) -> Vec<String> {
    names
        .iter()
        .map(|n| match n.strip_prefix('+') {
            Some(group) => format!("{group} (group)"),
            None => list.iter().find(|e| e.info.name.eq_ignore_ascii_case(n)).map(|e| e.info.display.clone()).unwrap_or_else(|| n.clone()),
        })
        .collect()
}

fn find_by_display<'a>(list: &'a [Entry], name: &str) -> Option<&'a Entry> {
    list.iter().find(|e| e.info.display.eq_ignore_ascii_case(name)).or_else(|| list.iter().find(|e| e.info.name.eq_ignore_ascii_case(name)))
}

fn state_status(s: &ServiceInfo) -> Status {
    if s.is_problem() {
        Status::Crit
    } else if s.running() {
        Status::Ok
    } else if s.stopped() {
        Status::Idle
    } else {
        Status::Warn
    }
}

fn state_text(s: &ServiceInfo) -> &str {
    if s.is_problem() { "Failed" } else { s.state.as_str() }
}

// ───────────────────────────── the switches ─────────────────────────────

/// One of the original's quick switches, shown here as its current state only.
struct Switch {
    icon: &'static str,
    title: &'static str,
    desc: &'static str,
    state: (Status, String),
    /// The service a click selects.
    service: Option<&'static str>,
    tip: String,
}

fn disabled(e: &Entry) -> bool {
    e.info.start_mode.eq_ignore_ascii_case("Disabled")
}

/// The switches whose service exists on this PC, read from the service list and the update settings. The original
/// counts a service as on unless it is disabled, and Windows Update as off when it is disabled or paused for over a year.
fn switches(list: &[Entry], upd: Option<&UpdateSettings>, now: DateTime<Utc>) -> Vec<Switch> {
    let find = |name: &str| list.iter().find(|e| e.info.name.eq_ignore_ascii_case(name));
    let on_off = |e: &Entry| if disabled(e) { (Status::Idle, "Off".to_string()) } else { (Status::Info, "On".to_string()) };
    let mut out = Vec::new();
    if let Some(e) = find("wuauserv") {
        let paused = upd.and_then(|u| u.paused_until).filter(|t| *t > now);
        let (state, tip) = match paused {
            _ if disabled(e) => ((Status::Idle, "Off".to_string()), "The Windows Update service is disabled.".to_string()),
            Some(t) => {
                let date = t.with_timezone(&Local).format("%d %b %Y").to_string();
                let state = if t > now + chrono::Duration::days(365) { (Status::Idle, "Off".to_string()) } else { (Status::Warn, format!("Paused · {}", t.with_timezone(&Local).format("%d %b"))) };
                (state, format!("Updates are paused until {date}."))
            }
            None => ((Status::Info, "On".to_string()), format!("The Windows Update service starts {}.", e.info.start_label().to_lowercase())),
        };
        out.push(Switch { icon: "arrow_sync", title: "Updates", desc: "Downloads and installs Windows updates", state, service: Some("wuauserv"), tip });
    }
    for (name, icon, title, desc) in [
        ("SysMain", "memory", "SysMain", "Preloads the apps you use often"),
        ("WSearch", "search", "Search index", "Indexes files for fast search"),
        ("DiagTrack", "globe", "Telemetry", "Sends usage data to Microsoft"),
    ] {
        if let Some(e) = find(name) {
            let tip = format!("{} ({name}) starts {} and is {}.", e.info.display, e.info.start_label().to_lowercase(), e.info.state.to_lowercase());
            out.push(Switch { icon, title, desc, state: on_off(e), service: Some(name), tip });
        }
    }
    if let Some(u) = upd {
        let (state, tip) = match &u.held_at {
            Some(v) => ((Status::Info, format!("On · {v}")), format!("A policy keeps Windows on version {v} (TargetReleaseVersion).")),
            None => ((Status::Idle, "Off".to_string()), "No policy holds Windows at a version; feature upgrades are offered as usual.".to_string()),
        };
        out.push(Switch { icon: "lock_closed", title: "Block Win version", desc: "No feature upgrades. Security updates still install.", state, service: None, tip });
    }
    out
}

// ───────────────────────────── drawing helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w`.
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

fn pill_width(ui: &Ui, s: &str) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), theme::bold(12.0), Color32::WHITE).size().x + 16.0
}

/// A tinted pill whose left edge is at `left`, centred on `y`, on a background of `under`.
fn paint_pill(ui: &Ui, left: f32, y: f32, st: Status, s: &str, under: Color32) {
    let c = st.color();
    let g = ui.painter().layout_no_wrap(s.to_owned(), theme::bold(12.0), c);
    let r = Rect::from_min_size(pos2(left, y - 10.0), vec2(g.size().x + 16.0, 20.0));
    ui.painter().rect_filled(r, CornerRadius::same(10), mix(under, c, 0.18));
    ui.painter().galley(pos2(r.left() + 8.0, r.center().y - g.size().y / 2.0), g, c);
}

/// The Windows-style mark: a tick, "!" or "i" in a filled circle.
fn paint_mark(ui: &Ui, center: Pos2, size: f32, st: Status) {
    let name = match st {
        Status::Ok => "checkmark_circle_filled",
        Status::Info | Status::Idle => "info_filled",
        Status::Warn => "warning_filled",
        Status::Crit => "error_circle_filled",
    };
    crate::icons::paint(ui, Rect::from_center_size(center, vec2(size, size)), name, st.color());
}

/// A small upper-case caption over a group of rows in the side card.
fn caption(ui: &mut Ui, s: &str, first: bool) {
    if !first {
        ui.add_space(12.0);
    }
    ui.label(RichText::new(s.to_uppercase()).font(theme::bold(11.5)).color(p().text_dim));
    ui.add_space(2.0);
}

/// What sits at the right of a side-card row.
enum Tail<'a> {
    Pill(Status, &'a str),
    Link(&'a str),
}

/// A side-card row: a name, a dim line under it and a pill or link at the right. Returns true when clicked.
fn side_row(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, name: &str, sub: &str, tail: Tail, clickable: bool) -> bool {
    let pal = p();
    let w = ui.available_width();
    let (_, rect) = ui.allocate_space(vec2(w, 42.0));
    let resp = ui.interact(rect, ui.make_persistent_id(key), if clickable { Sense::click() } else { Sense::hover() });
    if clickable && resp.hovered() {
        ui.painter().rect_filled(rect.expand2(vec2(6.0, 0.0)), CornerRadius::same(6), mix(pal.card, pal.text, 0.06));
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let tail_w = match tail {
        Tail::Pill(_, s) => pill_width(ui, s),
        Tail::Link(s) => ui.painter().layout_no_wrap(s.to_owned(), theme::bold(13.0), pal.accent).size().x,
    };
    let text_w = w - tail_w - 12.0;
    let n = text(ui, name, theme::bold(14.0), pal.text, text_w);
    let s = text(ui, sub, theme::regular(12.0), pal.text_dim, text_w);
    let top = rect.center().y - (n.size().y + s.size().y) / 2.0;
    let n_h = n.size().y;
    ui.painter().galley(pos2(rect.left(), top), n, pal.text);
    ui.painter().galley(pos2(rect.left(), top + n_h), s, pal.text_dim);
    match tail {
        Tail::Pill(st, label) => paint_pill(ui, rect.right() - tail_w, rect.center().y, st, label, pal.card),
        Tail::Link(label) => {
            let r = ui.painter().text(pos2(rect.right(), rect.center().y), Align2::RIGHT_CENTER, label, theme::bold(13.0), pal.accent);
            if resp.hovered() {
                ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0, pal.accent));
            }
        }
    }
    if !sub.is_empty() { resp.on_hover_text(sub).clicked() } else { resp.clicked() }
}

/// A label over a value, the way the original's detail panel shows facts. `width` is the column's.
fn fact(ui: &mut Ui, width: f32, label: &str, value: &str, color: Color32, wrap: bool) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(RichText::new(label).size(12.0).color(p().text_dim));
        // a cut value shows in full on hover (egui does that for truncated labels)
        let label = egui::Label::new(RichText::new(value).font(theme::bold(13.5)).color(color));
        ui.add(if wrap { label.wrap() } else { label.truncate() });
    });
}

/// A secondary button of a given width with an icon before its text.
fn wide_button(ui: &mut Ui, icon: &str, label: &str, width: f32, enabled: bool) -> Response {
    let color = p().text;
    let rt = RichText::new(label).font(theme::regular(14.0)).color(color);
    let b = match crate::icons::image(icon, 15.0, color) {
        Some(img) => egui::Button::image_and_text(img, rt),
        None => egui::Button::new(rt),
    };
    ui.add_enabled(enabled, b.corner_radius(CornerRadius::same(6)).min_size(vec2(width, 30.0)))
}

/// A bordered button with an icon before its text, like the original's "services.msc".
fn icon_text_button(ui: &mut Ui, icon: &str, label: &str) -> Response {
    let color = p().text;
    let rt = RichText::new(label).font(theme::regular(14.0)).color(color);
    let b = match crate::icons::image(icon, 14.0, color) {
        Some(img) => egui::Button::image_and_text(img, rt),
        None => egui::Button::new(rt),
    };
    ui.add(b.corner_radius(CornerRadius::same(6)).min_size(vec2(0.0, 28.0)))
}

// ───────────────────────────── the page ─────────────────────────────

impl Page {
    fn ask(&mut self, s: &ServiceInfo, action: Action) {
        let body = match action {
            Action::Stop => format!(
                "Stop \"{}\" ({})?\n\nPrograms and Windows features that depend on it may stop working until it is started again or the PC restarts.",
                s.display, s.name
            ),
            Action::Start => format!("Start \"{}\" ({})?", s.display, s.name),
            Action::Restart => format!("Restart \"{}\" ({})?\n\nIt is stopped and started again; whatever uses it is interrupted briefly.", s.display, s.name),
        };
        let mut c = Confirm::new(action.verb(), format!("{} service", action.verb()), body, action.verb());
        c.danger = action != Action::Start;
        self.confirm = Some(c);
        self.pending = Some((s.name.clone(), s.display.clone(), action));
    }

    fn poll_job(&mut self, cx: &mut Cx, ctx: &egui::Context) {
        let done = self.job.as_ref().and_then(|(j, _, _)| j.take());
        if let Some(r) = done {
            let (_, display, action) = self.job.take().expect("job present");
            match r {
                Ok(()) => cx.toast(Status::Ok, format!("{} — {} done.", display, action.verb().to_lowercase())),
                Err(e) => cx.toast(Status::Crit, format!("{display}: {e}")),
            }
            self.list.reload(ctx, load);
        }
    }

    fn reload_all(&mut self, ctx: &egui::Context) {
        self.list.reload(ctx, load);
        self.problems.reload(ctx, || service_facts::recent_problems(PROBLEM_DAYS));
        self.updates.reload(ctx, || Ok(service_facts::update_settings()));
        self.deps = None;
    }

    fn shows(&self, e: &Entry) -> bool {
        e.in_view(self.view) && e.passes(self.filter) && e.matches(&self.search.trim().to_lowercase())
    }

    /// Selects a service picked outside the table; when the table does not show it, it switches to all services.
    fn pick(&mut self, name: &str, list: &[Entry]) {
        if !list.iter().any(|e| e.info.name == name && self.shows(e)) {
            self.view = View::All;
            self.filter = Filter::All;
            self.search.clear();
        }
        self.selected = Some(name.to_string());
        self.scroll_to = Some(name.to_string());
    }

    /// The figures on the left; the views, Refresh and services.msc on the right, where the original has them.
    fn top_row(&mut self, ui: &mut Ui, cx: &mut Cx, list: Option<&[Entry]>) {
        let pal = p();
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.set_min_height(30.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_text_button(ui, "open", "services.msc").on_hover_text("Open Windows' own Services console").clicked() && !util::launch("services.msc", "") {
                    cx.toast(Status::Warn, "services.msc could not be opened.");
                }
                if self.list.is_loading() {
                    widgets::spinner(ui);
                } else if widgets::button(ui, "⟳ Refresh").on_hover_text("Read the services, the event log and the update settings again").clicked() {
                    self.reload_all(&ctx);
                }
                ui.add_space(6.0);
                let options: Vec<(View, &str)> = VIEWS.iter().map(|v| (v.0, v.1)).collect();
                if widgets::segmented(ui, &mut self.view, &options) {
                    // the chosen service stays chosen; bring it into sight if the new view has it
                    self.scroll_to = self.selected.clone();
                }
                let Some(list) = list else { return };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let count = |f: &dyn Fn(&ServiceInfo) -> bool| list.iter().filter(|e| f(&e.info)).count().to_string();
                    let parts = [
                        (list.len().to_string(), "services"),
                        (count(&|s| s.running()), "running"),
                        (count(&|s| s.start_mode.eq_ignore_ascii_case("Auto")), "automatic"),
                        (count(&|s| s.start_mode.eq_ignore_ascii_case("Disabled")), "disabled"),
                    ];
                    let failed = list.iter().filter(|e| e.info.is_problem()).count();
                    let mut job = LayoutJob::default();
                    let dot = || TextFormat::simple(theme::regular(13.0), pal.text_faint);
                    for (i, (n, label)) in parts.iter().enumerate() {
                        if i > 0 {
                            job.append("  ·  ", 0.0, dot());
                        }
                        job.append(n, 0.0, TextFormat::simple(theme::bold(13.5), pal.text));
                        job.append(&format!(" {label}"), 0.0, TextFormat::simple(theme::regular(13.0), pal.text_dim));
                    }
                    job.append("  ·  ", 0.0, dot());
                    let (st, msg) = if failed == 0 { (Status::Ok, "No failed services".to_string()) } else { (Status::Warn, format!("{failed} failed")) };
                    job.append(&format!("{} {msg}", st.icon()), 0.0, TextFormat::simple(theme::bold(13.0), st.color()));
                    ui.add(egui::Label::new(job).selectable(false).truncate());
                });
            });
        });
    }

    /// The original's quick switches as their current state: nothing here changes them.
    fn switches_card(&mut self, ui: &mut Ui, list: &[Entry]) {
        let pal = p();
        let items = switches(list, self.updates.get(), Utc::now());
        if items.is_empty() {
            return;
        }
        let mut picked = None;
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                crate::icons::show(ui, "flash", 18.0, pal.accent);
                ui.label(RichText::new("Common switches").font(theme::bold(16.0)).color(pal.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new("Current state · read-only here").size(12.5).color(pal.text_dim));
                });
            });
            ui.add_space(8.0);
            let gap = 10.0;
            let w = ui.available_width();
            // one row as in the original; on a narrow page as many per row as stay wide enough for their titles
            let fit = (1..=items.len()).rev().find(|&c| (w - gap * (c as f32 - 1.0)) / c as f32 >= 190.0).unwrap_or(1);
            // rows of even length (3 + 2 rather than 4 + 1)
            let rows = items.len().div_ceil(fit);
            let cols = items.len().div_ceil(rows);
            let bw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
            // as tall as the longest explanation needs once wrapped to the box width
            let descs: Vec<Arc<Galley>> = items.iter().map(|s| ui.painter().layout(s.desc.to_owned(), theme::regular(12.5), pal.text_dim, bw - 28.0)).collect();
            let bh = 36.0 + descs.iter().map(|g| g.size().y).fold(0.0, f32::max) + 12.0;
            let (area, _) = ui.allocate_exact_size(vec2(w, rows as f32 * (bh + gap) - gap), Sense::hover());
            for (i, (s, d)) in items.iter().zip(descs).enumerate() {
                let (row, col) = (i / cols, i % cols);
                let r = Rect::from_min_size(pos2(area.left() + col as f32 * (bw + gap), area.top() + row as f32 * (bh + gap)), vec2(bw, bh));
                let resp = ui.interact(r, ui.make_persistent_id(("svc_switch", s.title)), if s.service.is_some() { Sense::click() } else { Sense::hover() });
                let hot = s.service.is_some() && resp.hovered();
                let fill = if hot { mix(pal.card_alt, pal.accent, 0.08) } else { pal.card_alt };
                ui.painter().rect(r, CornerRadius::same(8), fill, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
                let y = r.top() + 20.0;
                crate::icons::paint(ui, Rect::from_center_size(pos2(r.left() + 23.0, y), vec2(18.0, 18.0)), s.icon, pal.text);
                let pw = pill_width(ui, &s.state.1);
                paint_pill(ui, r.right() - 12.0 - pw, y, s.state.0, &s.state.1, fill);
                let t = text(ui, s.title, theme::bold(14.0), pal.text, r.right() - 12.0 - pw - 8.0 - (r.left() + 40.0));
                ui.painter().galley(pos2(r.left() + 40.0, y - t.size().y / 2.0), t, pal.text);
                ui.painter().galley(pos2(r.left() + 14.0, y + 16.0), d, pal.text_dim);
                let tip = if s.service.is_some() { format!("{}\nClick to see the service.", s.tip) } else { s.tip.clone() };
                let resp = resp.on_hover_text(tip);
                if hot {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    picked = s.service;
                }
            }
        });
        if let Some(name) = picked.and_then(|n| list.iter().find(|e| e.info.name.eq_ignore_ascii_case(n))).map(|e| e.info.name.clone()) {
            self.pick(&name, list);
        }
    }

    fn table_card(&mut self, ui: &mut Ui, list: &[Entry], h: f32) {
        let pal = p();
        let q = self.search.trim().to_lowercase();
        let in_view: Vec<&Entry> = list.iter().filter(|e| e.in_view(self.view)).collect();
        let rows: Vec<&Entry> = in_view.iter().copied().filter(|e| e.passes(self.filter) && e.matches(&q)).collect();
        let running = in_view.iter().filter(|e| e.info.running()).count();
        let narrowed = self.filter != Filter::All || !q.is_empty();
        let sub = caption_sub(self.view, in_view.len(), running, narrowed.then_some(rows.len()));
        let scroll_idx = self.scroll_to.take().and_then(|n| rows.iter().position(|e| e.info.name == n));
        let top = ui.cursor().top();
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin { left: 0, right: 0, top: 14, bottom: 8 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(h - 24.0);
                // a narrow card puts the state filter on a line of its own instead of over the caption
                let one_line = ui.available_width() >= 960.0;
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    ui.add_space(18.0);
                    crate::icons::show(ui, "layer", 20.0, pal.accent);
                    ui.add_space(4.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(18.0);
                        widgets::search_field(ui, &mut self.search, "Search name or description", 230.0);
                        if one_line {
                            ui.add_space(6.0);
                            widgets::segmented(ui, &mut self.filter, &FILTERS);
                        }
                        ui.add_space(10.0);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.label(RichText::new(view_title(self.view)).font(theme::bold(16.0)).color(pal.text));
                            ui.add(egui::Label::new(RichText::new(&sub).size(13.0).color(pal.text_dim)).truncate());
                        });
                    });
                });
                if !one_line {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        widgets::segmented(ui, &mut self.filter, &FILTERS);
                    });
                }
                ui.add_space(8.0);
                if rows.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(widgets::dim(empty_text(self.view, in_view.len())));
                    });
                    return;
                }
                let body_h = (top + h - 10.0 - ui.cursor().top() - HEADER_H).max(ROW_H * 3.0);
                ui.scope(|ui| {
                    ui.style_mut().interaction.selectable_labels = false;
                    let t = &mut ui.visuals_mut().table;
                    t.header_fill = mix(pal.card, pal.bg, 0.55);
                    t.header_stroke = Stroke::new(1.0, pal.border);
                    t.hovered_row_fill = Some(mix(pal.card, pal.text, 0.05));
                    t.selected_row_fill = Some(mix(pal.card, pal.accent, 0.20));
                    t.cell_margin = Margin::symmetric(0, 0);
                    let mut tb = TableBuilder::new(ui)
                        .id_salt(("services_table", self.view))
                        .striped(false)
                        .sense(Sense::click())
                        .vscroll(true)
                        .min_scrolled_height(body_h)
                        .max_scroll_height(body_h)
                        .auto_shrink([false, true])
                        .cell_layout(Layout::left_to_right(Align::Center))
                        .column(Column::remainder().at_least(180.0).clip(true))
                        .column(Column::exact(115.0))
                        .column(Column::exact(155.0))
                        .column(Column::exact(135.0));
                    if let Some(i) = scroll_idx {
                        tb = tb.scroll_to_row(i, Some(Align::Center));
                    }
                    tb.header(HEADER_H, |mut hr| {
                        for (i, t) in ["Service", "Status", "Starts", "Risk"].into_iter().enumerate() {
                            hr.col(|ui| {
                                ui.add_space(if i == 0 { 18.0 } else { 0.0 });
                                widgets::th(ui, t);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(ROW_H, rows.len(), |mut row| {
                            let e = rows[row.index()];
                            let s = &e.info;
                            let sel = self.selected.as_deref() == Some(s.name.as_str());
                            row.set_selected(sel);
                            row.col(|ui| {
                                let r = ui.max_rect();
                                let x = r.left() + 18.0;
                                let w = r.right() - x - 10.0;
                                let name = text(ui, &s.display, theme::bold(13.5), pal.text, w);
                                let line = text(ui, &e.sub_line(), theme::regular(12.0), pal.text_dim, w);
                                let name_h = name.size().y;
                                let y = r.center().y - (name_h + line.size().y) / 2.0;
                                ui.painter().galley(pos2(x, y), name, pal.text);
                                ui.painter().galley(pos2(x, y + name_h), line, pal.text_dim);
                            });
                            row.col(|ui| {
                                let r = ui.max_rect();
                                let st = state_status(s);
                                let color = if s.is_problem() { st.color() } else { pal.text };
                                // a running service's process ID goes on the second line, so it can be found at a glance
                                let y = if s.pid > 0 { r.center().y - 8.0 } else { r.center().y };
                                ui.painter().circle_filled(pos2(r.left() + 3.0, y), 3.0, st.color());
                                ui.painter().text(pos2(r.left() + 14.0, y), Align2::LEFT_CENTER, state_text(s), theme::regular(13.5), color);
                                if s.pid > 0 {
                                    ui.painter().text(pos2(r.left() + 14.0, r.center().y + 9.0), Align2::LEFT_CENTER, format!("PID {}", s.pid), theme::regular(12.0), pal.text_dim);
                                }
                            });
                            row.col(|ui| {
                                let r = ui.max_rect();
                                ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, s.start_label(), theme::regular(13.5), pal.text_dim);
                            });
                            row.col(|ui| {
                                let r = ui.max_rect();
                                let risk = risk_of(&s.name);
                                if risk == Risk::DoNotDisable {
                                    let under = if sel { mix(pal.card, pal.accent, 0.20) } else { pal.card };
                                    paint_pill(ui, r.left(), r.center().y, Status::Crit, risk.label(), under);
                                } else {
                                    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, risk.label(), theme::regular(12.0), pal.text_dim);
                                }
                            });
                            // what the service does, as the original's tooltip on the name
                            let tip = s.description.trim();
                            let resp = row.response();
                            let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
                            if resp.clicked() {
                                self.selected = if sel { None } else { Some(s.name.clone()) };
                            }
                        });
                    });
                });
            });
    }

    /// The right column: the chosen service, or the problems when none is chosen. `h` is its outer height.
    fn side_card(&mut self, ui: &mut Ui, list: &[Entry], h: f32) {
        let pal = p();
        let chosen = self.selected.as_ref().and_then(|n| list.iter().find(|e| &e.info.name == n)).cloned();
        let top = ui.cursor().top();
        let bottom = top + h - 17.0;
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(h - 34.0);
                match &chosen {
                    Some(e) => self.detail(ui, e, list, bottom),
                    None => self.summary(ui, list, bottom),
                }
            });
    }

    fn summary(&mut self, ui: &mut Ui, list: &[Entry], bottom: f32) {
        let pal = p();
        let now = Local::now();
        let mut picked: Option<String> = None;
        let mut show_third = false;
        let max_h = (bottom - ui.cursor().top()).max(120.0);
        egui::ScrollArea::vertical().id_salt("svc_summary").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            let failed: Vec<&Entry> = list.iter().filter(|e| e.info.is_problem()).collect();
            let problems = self.problems.get();
            let mut first = true;
            if !failed.is_empty() {
                caption(ui, "Stopped with an error", first);
                first = false;
                for e in failed.iter().take(8) {
                    if side_row(ui, ("svc_failed", &e.info.name), &e.info.display, &e.info.exit_text(), Tail::Pill(Status::Crit, "Failed"), true) {
                        picked = Some(e.info.name.clone());
                    }
                }
                ui.add(egui::Label::new(widgets::faint("Some services stop on their own when they have nothing to do; a failed one matters when a feature that needs it is broken.")).wrap());
            }
            let note = match (problems, self.problems.error()) {
                (Some(ps), _) if !ps.is_empty() => {
                    caption(ui, "Recent problems", first);
                    first = false;
                    for pr in ps.iter().take(4) {
                        let target = find_by_display(list, &pr.service).map(|e| e.info.name.clone());
                        let (st, label) = problem_pill(pr.kind);
                        if side_row(ui, ("svc_problem", &pr.service, pr.kind), &pr.service, &problem_sub(pr, now), Tail::Pill(st, label), target.is_some()) {
                            picked = target;
                        }
                    }
                    None
                }
                // with failed services listed above, "no problems" would contradict them
                (Some(_), _) => failed.is_empty().then(|| (format!("No service problems in the last {PROBLEM_DAYS} days."), Status::Ok.color())),
                (None, Some(e)) => Some((format!("The event log could not be read: {e}"), pal.text_dim)),
                (None, None) => Some(("Reading the event log…".to_string(), pal.text_dim)),
            };
            if let Some((msg, color)) = note {
                if !first {
                    ui.add_space(10.0);
                }
                ui.add(egui::Label::new(RichText::new(msg).size(13.0).color(color)).wrap());
                first = false;
            }
            let third: Vec<&Entry> = list.iter().filter(|e| e.third_party).collect();
            if self.view != View::Third && !third.is_empty() {
                caption(ui, "Services of other makers", first);
                let running = third.iter().filter(|e| e.info.running()).count();
                show_third = side_row(ui, "svc_third", &format!("{} services", third.len()), &format!("not part of Windows · {running} running"), Tail::Link("Show"), true);
            }
            ui.add_space(10.0);
            widgets::separator(ui);
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new("Click a service to see what it does, how risky a change is, and to start or stop it.").size(12.5).color(pal.text_dim)).wrap());
        });
        if let Some(name) = picked {
            self.pick(&name, list);
        }
        if show_third {
            self.view = View::Third;
        }
    }

    fn detail(&mut self, ui: &mut Ui, e: &Entry, list: &[Entry], bottom: f32) {
        let pal = p();
        let s = &e.info;
        let risk = risk_of(&s.name);
        if self.deps.as_ref().is_none_or(|(n, _)| n != &s.name) {
            self.deps = Some((s.name.clone(), Loadable::default()));
        }
        let ctx = ui.ctx().clone();
        // None while the Service Control Manager is being asked
        let deps: Option<[Result<Vec<String>, String>; 2]> = self.deps.as_mut().and_then(|(n, l)| {
            let n = n.clone();
            l.ensure(&ctx, move || service_facts::dependencies(&n));
            let named = |side: &Result<Vec<String>, String>| side.as_ref().map(|v| display_names(list, v)).map_err(String::clone);
            match (l.get(), l.error()) {
                (Some(d), _) => Some([named(&d.depends_on), named(&d.needed_by)]),
                (None, Some(err)) => Some([Err(err.to_string()), Err(err.to_string())]),
                (None, None) => None,
            }
        });
        let footer_h = 44.0;
        let scroll_h = (bottom - ui.cursor().top() - footer_h - 6.0).max(120.0);
        let mut close = false;
        egui::ScrollArea::vertical().id_salt(("svc_detail", &s.name)).max_height(scroll_h).auto_shrink([false, false]).show(ui, |ui| {
            let w = ui.available_width();
            ui.horizontal_top(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(r, CornerRadius::same(6), mix(pal.card, pal.text, 0.08));
                    }
                    crate::icons::paint(ui, Rect::from_center_size(r.center(), vec2(14.0, 14.0)), "dismiss", pal.text_dim);
                    close = resp.on_hover_text("Back to the overview").clicked();
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add(egui::Label::new(RichText::new(&s.display).font(theme::bold(16.0)).color(pal.text)).wrap());
                    });
                });
            });
            ui.label(RichText::new(&s.name).size(12.5).color(pal.text_dim));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                paint_mark(ui, r.center(), 13.0, risk.status());
                ui.label(RichText::new(risk.label()).font(theme::bold(12.5)).color(risk.status().color()));
            });
            ui.add_space(6.0);
            let desc = s.description.trim();
            let desc = if desc.is_empty() { "No description provided by Windows." } else { desc };
            ui.add(egui::Label::new(RichText::new(desc).size(13.0).color(pal.text_dim)).wrap());
            ui.add_space(12.0);

            let half = (w - 12.0) / 2.0;
            let st = state_status(s);
            let state_color = if s.running() || s.is_problem() { st.color() } else { pal.text };
            let rows: [[(&str, String, Color32); 2]; 2] = [
                [("Status", state_text(s).to_string(), state_color), ("Starts", s.start_label(), pal.text)],
                [("Process ID", if s.pid > 0 { s.pid.to_string() } else { "—".into() }, pal.text), ("Runs as", util::or_dash(&s.account), pal.text)],
            ];
            for pair in rows {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for (k, v, c) in pair {
                        fact(ui, half, k, &v, c, false);
                    }
                });
                ui.add_space(8.0);
            }
            fact(ui, w, "Publisher", &util::or_dash(&e.publisher), pal.text, false);
            ui.add_space(8.0);
            fact(ui, w, "Last exit", &s.exit_text(), pal.text, true);
            ui.add_space(8.0);
            fact(ui, w, "Program", &util::or_dash(&s.path), pal.text, true);
            ui.add_space(14.0);

            if self.job.is_some() {
                widgets::loading(ui, "Working…");
            } else {
                let bw = (w - 8.0) / 2.0;
                let can_start = !s.running() && !s.start_mode.eq_ignore_ascii_case("Disabled");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if wide_button(ui, "play_filled", "Start", bw, can_start).on_hover_text("Start this service").clicked() {
                        self.ask(s, Action::Start);
                    }
                    if wide_button(ui, "stop_filled", "Stop", bw, s.running()).on_hover_text("Stop this service").clicked() {
                        self.ask(s, Action::Stop);
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if wide_button(ui, "arrow_sync", "Restart", bw, s.running()).on_hover_text("Stop and start this service").clicked() {
                        self.ask(s, Action::Restart);
                    }
                    if wide_button(ui, "search", "Search online", bw, true).on_hover_text("Look the service up on the web").clicked() {
                        util::open(&web_search_url(&format!("Windows service {} {}", s.name, s.display)));
                    }
                });
            }
            if s.start_mode.eq_ignore_ascii_case("Disabled") {
                ui.add(egui::Label::new(widgets::faint("Disabled services cannot be started; change the start type in services.msc first.")).wrap());
            }
            if !util::is_elevated() {
                ui.add(egui::Label::new(widgets::faint("Starting and stopping services needs administrator rights.")).wrap());
            }
            ui.add_space(12.0);
            Frame::new()
                .fill(mix(pal.card, pal.text, 0.04))
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("IF YOU CHANGE IT").font(theme::bold(11.5)).color(pal.text_dim));
                    ui.add(egui::Label::new(RichText::new(risk.advice()).size(13.0).color(pal.text)).wrap());
                });
        });
        let left = bottom - ui.cursor().top() - footer_h;
        if left > 0.0 {
            ui.add_space(left);
        }
        let top = ui.cursor().top();
        let [depends, needed] = deps.as_ref().map_or([None, None], |[d, n]| [Some(d), Some(n)]);
        let ((depends_text, depends_tip), (needed_text, needed_tip)) = (dep_texts(depends), dep_texts(needed));
        widgets::footer_cells(ui, &[("Depends on", depends_text), ("Needed by", needed_text)]);
        if let (Some(d), Some(n)) = (depends_tip, needed_tip) {
            let tip = format!("Depends on:\n{d}\n\nNeeded by:\n{n}");
            let r = Rect::from_min_max(pos2(ui.min_rect().left(), top), pos2(ui.min_rect().right(), ui.cursor().top()));
            ui.interact(r, ui.make_persistent_id(("svc_deps", &s.name)), Sense::hover()).on_hover_text(tip);
        }
        if close {
            self.selected = None;
        }
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        // The page sits in a scroll area: the visible height, measured from the page's top, does not move with scrolling.
        let page_bottom = ui.max_rect().top() + ui.clip_rect().height();
        self.list.ensure(&ctx, load);
        self.problems.ensure(&ctx, || service_facts::recent_problems(PROBLEM_DAYS));
        self.updates.ensure(&ctx, || Ok(service_facts::update_settings()));
        self.poll_job(cx, &ctx);

        if let Some(tag) = widgets::confirm_dialog(&ctx, &mut self.confirm) {
            if let Some((name, display, action)) = self.pending.take().filter(|(_, _, a)| a.verb() == tag) {
                let n = name.clone();
                self.job = Some((Job::spawn(&ctx, move |_| services::control(&n, action)), display, action));
            }
        } else if self.confirm.is_none() {
            self.pending = None;
        }

        let list = self.list.get().cloned();
        self.top_row(ui, cx, list.as_deref().map(|v| v.as_slice()));
        ui.add_space(GAP);
        if let Some(e) = self.list.error() {
            widgets::error_box(ui, e);
            return;
        }
        let Some(list) = list else {
            widgets::card(ui, |ui| widgets::loading(ui, "Reading services…"));
            return;
        };

        self.switches_card(ui, &list);
        ui.add_space(GAP);
        let h = (page_bottom - ui.cursor().top() - 12.0).max(460.0);
        let width = ui.available_width();
        let table_w = width - SIDE_W - GAP;
        // the table needs about 600 px for its columns; below that the side card goes under it
        if table_w < 600.0 {
            self.table_card(ui, &list, h);
            ui.add_space(GAP);
            self.side_card(ui, &list, h);
            return;
        }
        let side_w = SIDE_W;
        ui.horizontal_top(|ui| {
            let spacing = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(vec2(table_w, h), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                ui.set_width(table_w);
                self.table_card(ui, &list, h);
            });
            ui.add_space(GAP);
            ui.allocate_ui_with_layout(vec2(side_w, h), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                ui.set_width(side_w);
                self.side_card(ui, &list, h);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn entry(name: &str, state: &str, start: &str) -> Entry {
        Entry { info: ServiceInfo { name: name.into(), display: format!("{name} display"), state: state.into(), start_mode: start.into(), ..Default::default() }, ..Default::default() }
    }

    #[test]
    fn risk_words() {
        assert_eq!(risk_of("windefend"), Risk::DoNotDisable);
        assert_eq!(risk_of("RemoteRegistry"), Risk::Safe);
        assert_eq!(risk_of("SomethingElse"), Risk::Caution);
        // every safe service is also a key service, and the lists do not overlap
        assert!(SAFE.iter().all(|s| listed(&KEY_SERVICES, s) && !listed(&CRITICAL, s)));
    }

    #[test]
    fn views_filters_and_search() {
        let mut third = entry("MakerAgent", "Running", "Auto");
        third.third_party = true;
        third.publisher = "Maker Co".into();
        third.info.description = "Keeps the gadget in sync".into();
        let key = entry("Spooler", "Stopped", "Manual");
        assert!(key.in_view(View::Key) && !key.in_view(View::Third) && key.in_view(View::All));
        assert!(third.in_view(View::Third) && !third.in_view(View::Key));
        assert!(third.passes(Filter::Running) && third.passes(Filter::Auto) && !third.passes(Filter::Stopped));
        assert!(third.matches("gadget") && third.matches("makeragent") && !third.matches("printer"));
        assert_eq!(third.sub_line(), "MakerAgent · Maker Co");
        assert_eq!(key.sub_line(), "Spooler");
        let mut failed = entry("Thing", "Stopped", "Auto");
        failed.info.exit_code = 1067;
        assert!(failed.passes(Filter::Failed) && !key.passes(Filter::Failed));
        assert_eq!(state_text(&failed.info), "Failed");
    }

    #[test]
    fn captions() {
        assert_eq!(caption_sub(View::Key, 7, 3, None), "7 services worth knowing · 3 running");
        assert_eq!(caption_sub(View::Third, 4, 2, Some(1)), "4 from other makers · 2 running · 1 shown");
        assert_eq!(caption_sub(View::All, 300, 150, None), "300 services · 150 running");
        assert_eq!(empty_text(View::Third, 0), "Every service on this PC is part of Windows.");
        assert!(empty_text(View::All, 10).starts_with("No service matches"));
    }

    #[test]
    fn times_and_lists() {
        let now = Local.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
        assert_eq!(ago(now, now - chrono::Duration::minutes(20)), "just now");
        assert_eq!(ago(now, now - chrono::Duration::hours(9)), "9 h ago");
        assert_eq!(ago(now, now - chrono::Duration::hours(30)), "yesterday");
        assert_eq!(ago(now, now - chrono::Duration::days(3)), "3 days ago");
        let pr = Problem { service: "Sample".into(), kind: ProblemKind::Crashed, last: now - chrono::Duration::hours(3), count: 2 };
        assert_eq!(problem_sub(&pr, now), "stopped unexpectedly · 2 times · 3 h ago");
        assert_eq!(first_and_more(&[]), "Nothing");
        assert_eq!(first_and_more(&["A".into()]), "A");
        assert_eq!(first_and_more(&["A".into(), "B".into(), "C".into()]), "A, 2 more");
        let list = vec![entry("Alpha", "Running", "Auto")];
        assert_eq!(display_names(&list, &["alpha".into(), "+Group".into(), "Gone".into()]), vec!["Alpha display", "Group (group)", "Gone"]);
        assert_eq!(find_by_display(&list, "ALPHA DISPLAY").map(|e| e.info.name.as_str()), Some("Alpha"));
    }

    #[test]
    fn dependency_cells_fail_one_side_at_a_time() {
        assert_eq!(dep_texts(None), ("…".into(), None));
        assert_eq!(dep_texts(Some(&Err("Access is denied.".into()))), ("—".into(), Some("could not be read: Access is denied.".into())));
        assert_eq!(dep_texts(Some(&Ok(vec![]))), ("Nothing".into(), Some("nothing".into())));
        assert_eq!(dep_texts(Some(&Ok(vec!["A".into(), "B".into()]))), ("A, 1 more".into(), Some("A\nB".into())));
    }

    #[test]
    fn switch_states() {
        let now = Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
        let list = vec![entry("wuauserv", "Stopped", "Manual"), entry("SysMain", "Stopped", "Disabled"), entry("WSearch", "Running", "Auto")];
        let s = switches(&list, None, now);
        // no telemetry service, and the version switch waits for the registry
        assert_eq!(s.iter().map(|x| x.title).collect::<Vec<_>>(), vec!["Updates", "SysMain", "Search index"]);
        assert_eq!(s[0].state, (Status::Info, "On".to_string()));
        assert_eq!(s[1].state.1, "Off");
        let paused = UpdateSettings { paused_until: Some(now + chrono::Duration::days(5)), held_at: Some("23H2".into()) };
        let s = switches(&list, Some(&paused), now);
        assert_eq!(s[0].state.0, Status::Warn);
        assert!(s[0].state.1.starts_with("Paused"));
        assert_eq!(s.last().map(|x| x.state.1.as_str()), Some("On · 23H2"));
        let blocked = UpdateSettings { paused_until: Some(now + chrono::Duration::days(3650)), held_at: None };
        let s = switches(&list, Some(&blocked), now);
        assert_eq!(s[0].state.1, "Off");
        assert_eq!(s.last().map(|x| x.state.1.as_str()), Some("Off"));
    }
}
