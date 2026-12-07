// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Drivers, laid out like the original's page: a card with what needs attention (problem codes, disabled devices,
//! unsigned drivers), the quick filters and search, then every device grouped by category (Basic) or one sortable table
//! (Advanced), with the chosen device's driver in a card at the right.

use super::{Cx, Page as PageTrait};
use crate::collect::drivers::{self, DeviceProblem, DriverInfo, web_search_url};
use crate::theme::{self, mix, p};
use crate::util::{self, Loadable};
use crate::widgets::{self, Confirm, Status};
use chrono::NaiveDate;
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

const GAP: f32 = 12.0;
/// The original's detail column.
const DETAIL_W: f32 = 400.0;
/// Below this width the detail card goes above the list instead of beside it.
const TWO_COLUMNS_FROM: f32 = 900.0;
const HEAD_H: f32 = 48.0;
const ROW_H: f32 = 46.0;
const RADIUS: u8 = 10;
const CHIP_H: f32 = 20.0;
/// Rows the attention card lists before "Show all", as the original.
const ATTENTION_ROWS: usize = 6;
const BULK_TAG: &str = "drivers-search-all";

// ───────────────────────────── categories ─────────────────────────────

/// The original's simplified device categories, which group Windows' many device classes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Cat {
    Graphics,
    Audio,
    Network,
    Bluetooth,
    Usb,
    Input,
    Storage,
    System,
    Battery,
    Printer,
    Camera,
    Software,
    Other,
}

impl Cat {
    /// Win32_PnPSignedDriver reports classes in capitals ("HIDCLASS"), Win32_PnPEntity as written ("HIDClass").
    fn of(class: &str) -> Cat {
        match class.trim().to_ascii_lowercase().as_str() {
            "display" | "videoadaptor" => Cat::Graphics,
            "media" | "audioendpoint" => Cat::Audio,
            "net" | "netclient" | "netservice" | "nettrans" => Cat::Network,
            "bluetooth" => Cat::Bluetooth,
            "usb" => Cat::Usb,
            "hidclass" | "mouse" | "keyboard" => Cat::Input,
            "diskdrive" | "scsiadapter" | "hdc" | "volume" | "volumesnapshot" => Cat::Storage,
            "system" | "computer" | "processor" => Cat::System,
            "battery" => Cat::Battery,
            "printqueue" | "printer" => Cat::Printer,
            "image" | "camera" => Cat::Camera,
            "softwaredevice" | "softwarecomponent" | "extension" => Cat::Software,
            _ => Cat::Other,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Cat::Graphics => "Graphics",
            Cat::Audio => "Audio",
            Cat::Network => "Network",
            Cat::Bluetooth => "Bluetooth",
            Cat::Usb => "USB",
            Cat::Input => "Input / HID",
            Cat::Storage => "Storage",
            Cat::System => "System",
            Cat::Battery => "Battery",
            Cat::Printer => "Printer",
            Cat::Camera => "Camera / Imaging",
            Cat::Software => "Software / Virtual",
            Cat::Other => "Other",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Cat::Graphics => "desktop",
            Cat::Audio => "speaker_2",
            Cat::Network => "wifi_1",
            Cat::Bluetooth => "bluetooth",
            Cat::Usb => "usb_plug",
            Cat::Input => "keyboard",
            Cat::Storage => "hard_drive",
            Cat::System => "developer_board",
            Cat::Battery => "battery_5",
            Cat::Printer => "print",
            Cat::Camera => "camera",
            Cat::Software => "document",
            Cat::Other => "info",
        }
    }

    /// The original's "Important" filter: the drivers people most often have to fix by hand.
    fn important(self) -> bool {
        matches!(self, Cat::Graphics | Cat::Audio | Cat::Network | Cat::Bluetooth)
    }
}

// ───────────────────────────── devices ─────────────────────────────

/// A device with its driver: the driver list joined with Device Manager's problem codes.
#[derive(Clone, Debug)]
struct Device {
    name: String,
    /// The device class as Windows reports it.
    class: String,
    cat: Cat,
    provider: String,
    version: String,
    date: Option<NaiveDate>,
    inf: String,
    signed: Option<bool>,
    device_id: String,
    hardware_id: String,
    old: bool,
    inbox: bool,
    /// Device Manager's problem code; 0 when the device works.
    code: u32,
    /// Windows' wording for `code`.
    problem: String,
    /// False when Device Manager's problem codes could not be read, so `code` says nothing.
    code_known: bool,
}

/// Worst first, which is also the order rows are listed in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum State {
    Problem,
    Disabled,
    Unsigned,
    /// Works as far as the driver list says, but the problem codes could not be read.
    Unknown,
    Ok,
}

impl State {
    fn color(self) -> Color32 {
        match self {
            State::Problem => p().crit,
            State::Disabled => p().info,
            State::Unsigned => p().warn,
            State::Unknown => p().text_dim,
            State::Ok => p().ok,
        }
    }
}

impl Device {
    fn from_driver(d: &DriverInfo, code_known: bool) -> Device {
        Device {
            name: d.device.clone(),
            class: d.class.clone(),
            cat: Cat::of(&d.class),
            provider: d.provider.clone(),
            version: d.version.clone(),
            date: d.date,
            inf: d.inf.clone(),
            signed: d.signed,
            device_id: d.device_id.clone(),
            hardware_id: d.hardware_id.clone(),
            old: d.old,
            inbox: d.inbox,
            code: 0,
            problem: String::new(),
            code_known,
        }
    }

    /// A device Windows lists with a problem but without a driver entry.
    fn from_problem(d: &DeviceProblem) -> Device {
        Device {
            name: d.name.clone(),
            class: d.class.clone(),
            cat: Cat::of(&d.class),
            provider: String::new(),
            version: String::new(),
            date: None,
            inf: String::new(),
            signed: None,
            device_id: d.device_id.clone(),
            hardware_id: String::new(),
            old: false,
            inbox: false,
            code: d.error_code,
            problem: d.error_text.clone(),
            code_known: true,
        }
    }

    fn has_driver(&self) -> bool {
        !self.version.is_empty() || !self.inf.is_empty()
    }

    /// Windows' basic display driver standing in for the real one, which the original counts as a missing driver.
    fn generic_display(&self) -> bool {
        let n = self.name.to_lowercase();
        self.cat == Cat::Graphics && ["basic display", "basic render", "standard vga"].iter().any(|k| n.contains(k))
    }

    fn state(&self) -> State {
        if self.code == 22 {
            State::Disabled
        } else if self.code != 0 || self.generic_display() {
            State::Problem
        } else if self.signed == Some(false) {
            State::Unsigned
        } else if self.code_known {
            State::Ok
        } else {
            State::Unknown
        }
    }

    fn third_party(&self) -> bool {
        self.has_driver() && !self.provider.to_lowercase().contains("microsoft")
    }

    /// The hardware ID when Windows reports one, which reads better than the instance path.
    fn id_line(&self) -> &str {
        if self.hardware_id.is_empty() { &self.device_id } else { &self.hardware_id }
    }

    /// What is wrong, in one line (empty when nothing is).
    fn why(&self) -> String {
        match self.state() {
            State::Problem if self.code == 0 => "Windows' basic display driver stands in: the graphics driver is missing".into(),
            State::Problem | State::Disabled => format!("{} · code {}", self.problem, self.code),
            State::Unsigned => "Driver not signed — works, but Windows can't verify who made it".into(),
            State::Unknown | State::Ok => String::new(),
        }
    }

    /// The next step for a device with a problem; a stand-in display driver is fixed like a missing one.
    fn hint(&self) -> Option<&'static str> {
        match self.state() {
            State::Problem | State::Disabled => Some(drivers::problem_hint(if self.code == 0 { 28 } else { self.code })),
            State::Unsigned | State::Unknown | State::Ok => None,
        }
    }

    fn search_query(&self) -> String {
        if self.code != 0 {
            format!("{} driver code {}", self.name, self.code)
        } else if self.generic_display() {
            // the name only says "basic display adapter"; the hardware ID says which card it is
            format!("{} driver", self.id_line())
        } else {
            format!("{} {} driver", self.provider, self.name).trim().to_string()
        }
    }
}

/// Every driver entry with its device's problem code, plus the devices with a problem that have no driver entry.
/// Joined on the device ID (the same device can appear under several identical names). `problems` is None when the
/// problem codes could not be read.
fn merge(drivers: &[DriverInfo], problems: Option<&[DeviceProblem]>) -> Vec<Device> {
    let known = problems.is_some();
    let problems = problems.unwrap_or_default();
    let key = |id: &str| id.trim().to_uppercase();
    let by_id: HashMap<String, &DeviceProblem> = problems.iter().filter(|p| !p.device_id.trim().is_empty()).map(|p| (key(&p.device_id), p)).collect();
    let mut seen = HashSet::new();
    let mut out: Vec<Device> = drivers
        .iter()
        .map(|d| {
            let mut dev = Device::from_driver(d, known);
            let k = key(&d.device_id);
            if let Some(p) = by_id.get(&k) {
                dev.code = p.error_code;
                dev.problem = p.error_text.clone();
            }
            seen.insert(k);
            dev
        })
        .collect();
    out.extend(problems.iter().filter(|p| p.device_id.trim().is_empty() || !seen.contains(&key(&p.device_id))).map(Device::from_problem));
    out
}

fn cmp_text(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// The devices that need attention, worst first.
fn attention(devices: &[Device]) -> Vec<&Device> {
    let mut rows: Vec<&Device> = devices.iter().filter(|d| matches!(d.state(), State::Problem | State::Disabled | State::Unsigned)).collect();
    rows.sort_by(|a, b| a.state().cmp(&b.state()).then_with(|| cmp_text(&a.name, &b.name)));
    rows
}

#[derive(Default, Debug, PartialEq)]
struct Tally {
    problem: usize,
    disabled: usize,
    unsigned: usize,
}

impl Tally {
    fn of<'a>(devices: impl IntoIterator<Item = &'a Device>) -> Tally {
        let mut t = Tally::default();
        for d in devices {
            match d.state() {
                State::Problem => t.problem += 1,
                State::Disabled => t.disabled += 1,
                State::Unsigned => t.unsigned += 1,
                State::Unknown | State::Ok => {}
            }
        }
        t
    }

    fn total(&self) -> usize {
        self.problem + self.disabled + self.unsigned
    }

    /// "3 of 180 devices · 1 with a problem · 2 not signed" (without the share while the device count is unknown).
    fn line(&self, devices: Option<usize>) -> String {
        let mut parts = Vec::new();
        if self.problem > 0 {
            parts.push(format!("{} with a problem", self.problem));
        }
        if self.disabled > 0 {
            parts.push(format!("{} disabled", self.disabled));
        }
        if self.unsigned > 0 {
            parts.push(format!("{} not signed", self.unsigned));
        }
        match devices {
            Some(n) => format!("{} of {n} devices · {}", self.total(), parts.join(" · ")),
            None => parts.join(" · "),
        }
    }
}

/// One search per device without a working driver; devices with the same name and code share one.
fn bulk_urls(devices: &[Device]) -> Vec<String> {
    let mut seen = HashSet::new();
    devices.iter().filter(|d| d.state() == State::Problem).map(|d| web_search_url(&d.search_query())).filter(|u| seen.insert(u.clone())).collect()
}

/// "< 1y", "7y", or "in-box" for the placeholder date of Windows' own drivers; None without a date.
fn age_label(date: Option<NaiveDate>, inbox: bool, today: NaiveDate) -> Option<String> {
    let d = date?;
    if inbox {
        return Some("in-box".into());
    }
    let days = (today - d).num_days();
    Some(if days < 365 { "< 1y".into() } else { format!("{}y", days / 365) })
}

fn date_tip(date: NaiveDate, inbox: bool) -> String {
    let d = date.format("%Y-%m-%d");
    if inbox { format!("Driver date: {d}, the placeholder date Windows gives its in-box drivers") } else { format!("Driver date: {d}") }
}

// ───────────────────────────── filters, groups, sorting ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Issues,
    NotInstalled,
    Unsigned,
    Important,
    Old,
    ThirdParty,
}

/// Value, label, icon, hover text and the name `RIGSIGHT_DRIVERS_TAB` takes.
const FILTERS: [(Filter, &str, &str, &str, &str); 7] = [
    (Filter::All, "All", "list", "Every device", "all"),
    (Filter::Issues, "Issues", "warning", "Devices with a problem, or disabled", "issues"),
    (Filter::NotInstalled, "Not Installed", "plug_disconnected", "Devices without a working driver", "not-installed"),
    (Filter::Unsigned, "Unsigned", "shield", "Unsigned drivers", "unsigned"),
    (Filter::Important, "Important", "star", "Graphics, Audio, Network, Bluetooth", "important"),
    (Filter::Old, "Old", "clock", "Drivers older than 5 years, not from Microsoft", "old"),
    (Filter::ThirdParty, "Not Microsoft", "puzzle_piece", "Drivers from other makers than Microsoft", "not-microsoft"),
];

impl Filter {
    fn keeps(self, d: &Device) -> bool {
        match self {
            Filter::All => true,
            Filter::Issues => matches!(d.state(), State::Problem | State::Disabled),
            Filter::NotInstalled => d.state() == State::Problem,
            Filter::Unsigned => d.signed == Some(false),
            Filter::Important => d.cat.important(),
            Filter::Old => d.old,
            Filter::ThirdParty => d.third_party(),
        }
    }
}

/// `q` is the lower-case search text.
fn matches_search(d: &Device, q: &str) -> bool {
    q.is_empty() || [d.name.as_str(), &d.provider, &d.inf, &d.class, &d.version, &d.device_id, &d.hardware_id, d.cat.label()].iter().any(|s| s.to_lowercase().contains(q))
}

struct Group<'a> {
    cat: Cat,
    items: Vec<&'a Device>,
}

impl Group<'_> {
    fn count(&self, st: State) -> usize {
        self.items.iter().filter(|d| d.state() == st).count()
    }

    fn has_issues(&self) -> bool {
        self.items.iter().any(|d| matches!(d.state(), State::Problem | State::Disabled))
    }

    /// Where the category goes: by its worst device when that one has a problem or is disabled, else with the rest.
    fn rank(&self) -> State {
        self.items.iter().map(|d| d.state()).min().filter(|s| matches!(s, State::Problem | State::Disabled)).unwrap_or(State::Ok)
    }
}

/// The devices by category: categories with a problem first, then disabled ones, then by name; worst devices first in
/// each.
fn group<'a>(list: &[&'a Device]) -> Vec<Group<'a>> {
    let mut map: HashMap<Cat, Vec<&'a Device>> = HashMap::new();
    for d in list {
        map.entry(d.cat).or_default().push(d);
    }
    let mut out: Vec<Group<'a>> = map
        .into_iter()
        .map(|(cat, mut items)| {
            items.sort_by(|a, b| a.state().cmp(&b.state()).then_with(|| cmp_text(&a.name, &b.name)));
            Group { cat, items }
        })
        .collect();
    out.sort_by(|a, b| a.rank().cmp(&b.rank()).then_with(|| a.cat.label().cmp(b.cat.label())));
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortKey {
    Device,
    Class,
    Version,
    Provider,
    Date,
    Signed,
}

const SORT_COLUMNS: [(SortKey, &str); 6] =
    [(SortKey::Device, "Device"), (SortKey::Class, "Class"), (SortKey::Version, "Version"), (SortKey::Provider, "Provider"), (SortKey::Date, "Date"), (SortKey::Signed, "Signed")];

/// Dotted versions by their numbers, so 10.0.2 comes before 10.0.10.
fn cmp_version(a: &str, b: &str) -> Ordering {
    let parts = |s: &str| s.split('.').map(|x| x.trim().parse::<u64>().ok()).collect::<Vec<_>>();
    parts(a).cmp(&parts(b)).then_with(|| a.cmp(b))
}

fn sort_devices(list: &mut [&Device], key: SortKey, ascending: bool) {
    list.sort_by(|a, b| {
        let o = match key {
            SortKey::Device => cmp_text(&a.name, &b.name),
            SortKey::Class => cmp_text(&a.class, &b.class).then_with(|| cmp_text(&a.name, &b.name)),
            SortKey::Version => cmp_version(&a.version, &b.version),
            SortKey::Provider => cmp_text(&a.provider, &b.provider),
            SortKey::Date => a.date.cmp(&b.date),
            SortKey::Signed => a.signed.cmp(&b.signed),
        };
        if ascending { o } else { o.reverse() }
    });
}

// ───────────────────────────── page ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Basic,
    Advanced,
}

/// What a click in the list asks for, applied once the list is drawn.
enum ListAct {
    Toggle((Cat, bool), bool),
    Pick(String),
}

pub struct Page {
    problems: Loadable<Vec<DeviceProblem>>,
    drivers: Loadable<Vec<DriverInfo>>,
    /// Both lists joined, rebuilt when either finishes loading (they are told apart by their load times).
    devices: Vec<Device>,
    built_from: (Option<Instant>, Option<Instant>),
    mode: Mode,
    filter: Filter,
    search: String,
    sort: (SortKey, bool),
    /// Categories the user opened or closed, kept apart for a filtered and an unfiltered list (a filter or a search
    /// opens every category).
    open: HashMap<(Cat, bool), bool>,
    /// The device in the detail card, by its device ID.
    selected: Option<String>,
    /// Picks the first device that needs attention after a scan, so the card shows what to do without a click.
    auto_pick: bool,
    attention_all: bool,
    confirm: Option<Confirm>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_DRIVERS_TAB=basic|advanced and/or a filter name ("advanced,old") opens the page that way (used for
        // screenshots of the other views).
        let mut mode = Mode::Basic;
        let mut filter = Filter::All;
        for t in std::env::var("RIGSIGHT_DRIVERS_TAB").unwrap_or_default().split(',').map(str::trim) {
            if t.eq_ignore_ascii_case("advanced") {
                mode = Mode::Advanced;
            } else if let Some(f) = FILTERS.iter().find(|x| x.4.eq_ignore_ascii_case(t)) {
                filter = f.0;
            }
        }
        Self {
            problems: Loadable::default(),
            drivers: Loadable::default(),
            devices: Vec::new(),
            built_from: (None, None),
            mode,
            filter,
            search: String::new(),
            sort: (SortKey::Class, true),
            open: HashMap::new(),
            selected: None,
            auto_pick: true,
            attention_all: false,
            confirm: None,
        }
    }
}

impl Page {
    fn rebuild(&mut self) {
        let key = (self.problems.loaded_at, self.drivers.loaded_at);
        if key == self.built_from {
            return;
        }
        self.built_from = key;
        self.devices = merge(self.drivers.get().map_or(&[], Vec::as_slice), self.problems.get().map(Vec::as_slice));
        if self.auto_pick && self.selected.is_none() {
            if let Some(d) = attention(&self.devices).first() {
                self.selected = Some(d.device_id.clone());
                self.auto_pick = false;
            }
        }
        if !self.problems.is_loading() && !self.drivers.is_loading() {
            self.auto_pick = false;
        }
    }

    fn selected_device(&self) -> Option<&Device> {
        let id = self.selected.as_deref()?;
        self.devices.iter().find(|d| d.device_id == id)
    }

    fn ask_bulk_search(&mut self) {
        let need = self.devices.iter().filter(|d| d.state() == State::Problem).count();
        let tabs = bulk_urls(&self.devices).len();
        let mut c = Confirm::new(
            BULK_TAG,
            "Search for drivers",
            format!("Found {need} device(s) without a working driver. This opens {tabs} browser tab(s), one search per device. Continue?"),
            format!("Open {tabs} searches"),
        );
        c.danger = false;
        self.confirm = Some(c);
    }

    fn search_all(&self, cx: &mut Cx) {
        let failed = bulk_urls(&self.devices).iter().filter(|u| !util::open(u)).count();
        if failed > 0 {
            cx.toast(Status::Warn, format!("{failed} search(es) could not be opened."));
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let loading = self.problems.is_loading() || self.drivers.is_loading();
        let status = if self.problems.is_loading() { "Checking devices…" } else { "Reading the driver list (WMI can take 10–20 seconds)…" };
        // From this frame's text widths: a narrow window gets the Basic / Advanced switch on a row of its own, and the
        // loading text only where it fits.
        let gap = ui.spacing().item_spacing.x;
        let buttons_w = [("Scan", true), ("Search all missing drivers", false), ("Optional driver updates", false), ("Device Manager", false)]
            .iter()
            .map(|(l, primary)| btn_width(ui, l, *primary) + gap)
            .sum::<f32>();
        let switch_w = ["Basic", "Advanced"].iter().map(|l| text_width(ui, l, theme::bold(13.0)) + 2.0 * ui.spacing().button_padding.x).sum::<f32>() + 16.0 + gap;
        let status_w = 24.0 + text_width(ui, status, theme::regular(14.0)) + 2.0 * gap;
        let w = ui.available_width();
        let one_row = buttons_w + switch_w <= w;
        let status_text = (if one_row { buttons_w + switch_w } else { switch_w }) + status_w <= w;
        if one_row {
            ui.horizontal(|ui| {
                ui.set_min_height(34.0);
                if loading {
                    load_status(ui, status_text.then_some(status));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.toolbar_buttons(ui, cx, loading);
                    ui.add_space(4.0);
                    self.mode_switch(ui);
                });
            });
        } else {
            ui.horizontal(|ui| {
                self.mode_switch(ui);
                if loading {
                    ui.add_space(8.0);
                    load_status(ui, status_text.then_some(status));
                }
            });
            ui.horizontal(|ui| {
                ui.set_min_height(34.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.toolbar_buttons(ui, cx, loading));
            });
        }
    }

    fn mode_switch(&mut self, ui: &mut Ui) {
        ui.scope(|ui| widgets::segmented(ui, &mut self.mode, &[(Mode::Basic, "Basic"), (Mode::Advanced, "Advanced")]))
            .response
            .on_hover_text("Basic: devices by category. Advanced: every device and its driver in one sortable table.");
    }

    /// The page actions, laid out right to left as the original's header.
    fn toolbar_buttons(&mut self, ui: &mut Ui, cx: &mut Cx, loading: bool) {
        let ctx = ui.ctx().clone();
        let scan = ui.add_enabled_ui(!loading, |ui| btn(ui, "search", "Scan", true)).inner;
        if scan.on_hover_text("Read all devices and drivers again").clicked() {
            self.problems.reload(&ctx, drivers::problem_devices);
            self.drivers.reload(&ctx, drivers::signed_drivers);
            self.auto_pick = self.selected.is_none();
        }
        let need = self.devices.iter().any(|d| d.state() == State::Problem);
        let bulk = ui.add_enabled_ui(need, |ui| btn(ui, "history", "Search all missing drivers", false)).inner;
        if bulk
            .on_hover_text("Search online for every device without a working driver at once: one browser tab per device")
            .on_disabled_hover_text("No device is without a working driver.")
            .clicked()
        {
            self.ask_bulk_search();
        }
        if btn(ui, "arrow_download", "Optional driver updates", false).on_hover_text("Windows Update → Advanced options → Optional updates").clicked() {
            util::open("ms-settings:windowsupdate-optionalupdates");
        }
        if btn(ui, "settings", "Device Manager", false).on_hover_text("Open Windows Device Manager").clicked() && !util::launch("devmgmt.msc", "") {
            cx.toast(Status::Warn, "Device Manager could not be opened.");
        }
    }

    fn attention_card(&mut self, ui: &mut Ui) {
        let pal = p();
        let mut pick: Option<String> = None;
        let mut bulk = false;
        let mut toggle_all = false;
        widgets::card(ui, |ui| {
            if let Some(e) = self.problems.error() {
                widgets::card_header(ui, "warning", "Devices with problems", None);
                widgets::error_box(ui, e);
                return;
            }
            if self.problems.get().is_none() {
                verdict_line(ui, "scan", pal.text_dim, "Checking devices", "Reading Device Manager's problem codes…", &[], 0);
                return;
            }
            let rows = attention(&self.devices);
            let tally = Tally::of(rows.iter().copied());
            let drivers_ready = self.drivers.get().is_some();
            let figures: Vec<(&str, String)> = if drivers_ready {
                vec![
                    ("Drivers", self.devices.iter().filter(|d| d.has_driver()).count().to_string()),
                    ("Not from Microsoft", self.devices.iter().filter(|d| d.third_party()).count().to_string()),
                    ("Older than 5 years", self.devices.iter().filter(|d| d.old).count().to_string()),
                    ("Unsigned", self.devices.iter().filter(|d| d.signed == Some(false)).count().to_string()),
                ]
            } else {
                Vec::new()
            };
            let (icon, color, caption, sub) = if tally.total() == 0 {
                let sub = if drivers_ready {
                    format!("All {} devices have a working, signed driver", self.devices.len())
                } else if self.drivers.error().is_some() {
                    "Windows reports no problem for any device.".to_string()
                } else {
                    "Windows reports no problem for any device · checking the drivers…".to_string()
                };
                ("checkmark_circle", pal.ok, if drivers_ready { "All good" } else { "No device problems" }, sub)
            } else {
                let worst = rows.first().map_or(State::Ok, |d| d.state());
                ("warning", worst.color(), "Needs attention", tally.line(drivers_ready.then_some(self.devices.len())))
            };
            bulk = verdict_line(ui, icon, color, caption, &sub, &figures, tally.problem);
            if rows.is_empty() {
                return;
            }
            ui.add_space(6.0);
            let shown = if self.attention_all { rows.len() } else { rows.len().min(ATTENTION_ROWS) };
            let cols = if shown > 4 { 2 } else { 1 };
            let row_h = if rows[..shown].iter().any(|d| d.hint().is_some()) { 64.0 } else { 50.0 };
            let col_gap = 24.0;
            let w = ui.available_width();
            let col_w = (w - col_gap * (cols - 1) as f32) / cols as f32;
            let (block, _) = ui.allocate_exact_size(vec2(w, shown.div_ceil(cols) as f32 * row_h), Sense::hover());
            for (i, d) in rows[..shown].iter().enumerate() {
                let at = pos2(block.left() + (i % cols) as f32 * (col_w + col_gap), block.top() + (i / cols) as f32 * row_h);
                if attention_row(ui, Rect::from_min_size(at, vec2(col_w, row_h)), d, self.selected.as_deref() == Some(d.device_id.as_str())) {
                    pick = Some(d.device_id.clone());
                }
            }
            if rows.len() > ATTENTION_ROWS {
                let label = if self.attention_all { "Show fewer ▲".to_string() } else { format!("Show all ({}) ▼", rows.len()) };
                let (r, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, pal.border));
                ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, label, theme::bold(13.5), pal.accent);
                toggle_all = resp.on_hover_cursor(CursorIcon::PointingHand).clicked();
            }
        });
        if let Some(id) = pick {
            self.selected = Some(id);
        }
        if toggle_all {
            self.attention_all = !self.attention_all;
        }
        if bulk {
            self.ask_bulk_search();
        }
    }

    fn filter_bar(&mut self, ui: &mut Ui) {
        let mut below = false;
        ui.horizontal(|ui| {
            filter_tabs(ui, &mut self.filter);
            ui.add_space(4.0);
            // a narrow window puts the search under the filters rather than squeezing it
            if ui.available_width() >= 220.0 {
                search_box(ui, &mut self.search);
            } else {
                below = true;
            }
        });
        if below {
            ui.add_space(6.0);
            search_box(ui, &mut self.search);
        }
    }

    fn main_area(&mut self, ui: &mut Ui, cx: &mut Cx, today: NaiveDate) {
        let w = ui.available_width();
        if w < TWO_COLUMNS_FROM {
            if self.selected_device().is_some() {
                self.detail(ui, cx, today, None);
                ui.add_space(GAP);
            }
            self.list(ui, today, None);
            return;
        }
        // The page scrolls as a whole, so the list and the card get the visible height and scroll on their own: the card
        // then stays beside the row that was clicked.
        let h = (ui.clip_rect().bottom() - ui.cursor().top() - 20.0).max(380.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let list_rect = Rect::from_min_size(rect.min, vec2(w - DETAIL_W - GAP, h));
        let detail_rect = Rect::from_min_size(pos2(rect.right() - DETAIL_W, rect.top()), vec2(DETAIL_W, h));
        let mut list_ui = ui.new_child(UiBuilder::new().max_rect(list_rect).layout(Layout::top_down(Align::Min)));
        self.list(&mut list_ui, today, Some(h));
        let mut detail_ui = ui.new_child(UiBuilder::new().max_rect(detail_rect).layout(Layout::top_down(Align::Min)));
        self.detail(&mut detail_ui, cx, today, Some(h));
    }

    fn list(&mut self, ui: &mut Ui, today: NaiveDate, h: Option<f32>) {
        if let Some(e) = self.drivers.error() {
            widgets::card(ui, |ui| {
                widgets::card_header(ui, "puzzle_piece", "Installed drivers", None);
                widgets::error_box(ui, e);
            });
            return;
        }
        if self.drivers.get().is_none() {
            widgets::card(ui, |ui| widgets::loading(ui, "Reading the driver list (WMI can take 10–20 seconds)…"));
            return;
        }
        let q = self.search.trim().to_lowercase();
        let filtering = self.filter != Filter::All || !q.is_empty();
        let mut shown: Vec<&Device> = self.devices.iter().filter(|d| self.filter.keeps(d) && matches_search(d, &q)).collect();
        if shown.is_empty() {
            widgets::card(ui, |ui| {
                if q.is_empty() && matches!(self.filter, Filter::Issues | Filter::NotInstalled) {
                    widgets::status_text(ui, Status::Ok, "No device has a problem.");
                } else {
                    ui.label(widgets::dim("No driver matches."));
                }
            });
            return;
        }
        let selected = self.selected.as_deref();
        let act = match self.mode {
            Mode::Basic => basic_list(ui, &group(&shown), &self.open, filtering, selected, today, h),
            Mode::Advanced => advanced_table(ui, &mut shown, &mut self.sort, selected, h),
        };
        match act {
            Some(ListAct::Toggle(k, open)) => {
                self.open.insert(k, open);
            }
            Some(ListAct::Pick(id)) => self.selected = Some(id),
            None => {}
        }
    }

    fn detail(&mut self, ui: &mut Ui, cx: &mut Cx, today: NaiveDate, h: Option<f32>) {
        let pal = p();
        let Some(d) = self.selected_device().cloned() else {
            widgets::card_frame().inner_margin(Margin::symmetric(18, 18)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Selected device").font(theme::bold(15.0)).color(pal.text));
                ui.add_space(2.0);
                ui.add(egui::Label::new(widgets::dim("Click a device to see its driver, age and actions.")).wrap());
            });
            return;
        };
        let mut body = |ui: &mut Ui| {
            let close = detail_head(ui, &d);
            ui.add_space(12.0);
            status_banner(ui, &d);
            if let Some(hint) = d.hint() {
                ui.add_space(6.0);
                ui.add(egui::Label::new(widgets::small(format!("What to do: {hint}"))).wrap());
            }
            ui.add_space(12.0);
            caption(ui, "Info");
            detail_rows(ui, cx, &d, today);
            ui.add_space(8.0);
            widgets::separator(ui);
            ui.add_space(4.0);
            caption(ui, "Actions");
            let repair = wide_btn(ui, "wrench", "Repair in Device Manager", false)
                .on_hover_text("Opens Device Manager, where this driver can be updated, rolled back or reinstalled");
            if repair.clicked() && !util::launch("devmgmt.msc", "") {
                cx.toast(Status::Warn, "Device Manager could not be opened.");
            }
            ui.add_space(4.0);
            let search = wide_btn(ui, "globe", "Search Driver Online", d.state() == State::Problem).on_hover_text(format!("Searches the web for \"{}\"", d.search_query()));
            if search.clicked() {
                util::open(&web_search_url(&d.search_query()));
            }
            close
        };
        let close = widgets::card_frame()
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match h {
                    // beside the list the card keeps the list's height and scrolls on its own
                    Some(h) => {
                        ui.set_min_height(h - 30.0);
                        egui::ScrollArea::vertical().id_salt("drv_detail").auto_shrink([false, true]).max_height(h - 30.0).show(ui, body).inner
                    }
                    // above the list it takes the height it needs and scrolls with the page
                    None => body(ui),
                }
            })
            .inner;
        if close {
            self.selected = None;
        }
    }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let ctx = ui.ctx().clone();
        self.problems.ensure(&ctx, drivers::problem_devices);
        self.drivers.ensure(&ctx, drivers::signed_drivers);
        self.rebuild();
        if widgets::confirm_dialog(&ctx, &mut self.confirm).as_deref() == Some(BULK_TAG) {
            self.search_all(cx);
        }
        let today = chrono::Local::now().date_naive();
        self.toolbar(ui, cx);
        ui.add_space(8.0);
        self.attention_card(ui);
        ui.add_space(12.0);
        self.filter_bar(ui);
        ui.add_space(10.0);
        self.main_area(ui, cx, today);
    }
}

// ───────────────────────────── drawing helpers ─────────────────────────────

/// One line of text, cut with "…" at `max_w`.
fn text(ui: &Ui, s: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.painter().layout_job(job)
}

fn text_width(ui: &Ui, s: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), font, Color32::WHITE).size().x
}

fn hover_fill() -> Color32 {
    let pal = p();
    mix(pal.card, pal.text, if pal.dark { 0.05 } else { 0.035 })
}

fn chip_width(ui: &Ui, s: &str) -> f32 {
    text_width(ui, s, theme::bold(11.5)) + 14.0
}

/// The original's small rounded chip: tinted in a status colour, or grey when `tone` is None.
fn paint_chip(ui: &Ui, rect: Rect, s: &str, tone: Option<Color32>) {
    let pal = p();
    let (fg, bg, edge) = match tone {
        Some(c) => (c, mix(pal.card, c, 0.14), mix(pal.card, c, 0.32)),
        None => (pal.text_dim, pal.card_alt, pal.border),
    };
    ui.painter().rect(rect, CornerRadius::same(5), bg, Stroke::new(1.0, edge), StrokeKind::Inside);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, s, theme::bold(11.5), fg);
}

fn chip(ui: &mut Ui, s: &str, tone: Option<Color32>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(chip_width(ui, s), CHIP_H), Sense::hover());
    paint_chip(ui, rect, s, tone);
    resp
}

fn make_btn(icon: &str, label: &str, primary: bool) -> egui::Button<'static> {
    let pal = p();
    let color = if primary { Color32::WHITE } else { pal.text };
    let rt = RichText::new(label).font(if primary { theme::bold(13.5) } else { theme::regular(13.5) }).color(color);
    let b = match crate::icons::image(icon, 14.0, color) {
        Some(img) => egui::Button::image_and_text(img, rt),
        None => egui::Button::new(rt),
    };
    let b = b.corner_radius(CornerRadius::same(6));
    if primary { b.fill(pal.accent) } else { b }
}

/// A button with an icon before its label, as the original's; `primary` fills it with the accent colour.
fn btn(ui: &mut Ui, icon: &str, label: &str, primary: bool) -> Response {
    ui.add(make_btn(icon, label, primary).min_size(vec2(0.0, 30.0)))
}

/// What `btn` will measure, for laying out a row before drawing it.
fn btn_width(ui: &Ui, label: &str, primary: bool) -> f32 {
    let font = if primary { theme::bold(13.5) } else { theme::regular(13.5) };
    text_width(ui, label, font) + 14.0 + ui.spacing().icon_spacing + 2.0 * ui.spacing().button_padding.x
}

fn load_status(ui: &mut Ui, text: Option<&str>) {
    widgets::spinner(ui);
    if let Some(t) = text {
        ui.label(widgets::dim(t));
    }
}

fn search_box(ui: &mut Ui, search: &mut String) {
    ui.add(egui::TextEdit::singleline(search).hint_text("Search driver…").desired_width(ui.available_width()).margin(Margin::symmetric(10, 7)))
        .on_hover_text("Search by name, maker, class, version, INF file or device ID");
}

/// A full-width button with its icon and label centred, as the original's detail actions (egui's own button keeps
/// its content at the left edge).
fn wide_btn(ui: &mut Ui, icon: &str, label: &str, primary: bool) -> Response {
    let pal = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let hovered = resp.hovered();
    let (fill, stroke, color) = if primary {
        (if hovered { mix(pal.accent, Color32::WHITE, 0.12) } else { pal.accent }, Stroke::NONE, Color32::WHITE)
    } else {
        (if hovered { pal.selection } else { pal.card_alt }, Stroke::new(1.0, if hovered { pal.accent } else { pal.border }), pal.text)
    };
    ui.painter().rect(rect, CornerRadius::same(6), fill, stroke, StrokeKind::Inside);
    let g = ui.painter().layout_no_wrap(label.to_owned(), if primary { theme::bold(13.5) } else { theme::regular(13.5) }, color);
    let x = rect.center().x - (20.0 + g.size().x) / 2.0;
    crate::icons::paint(ui, Rect::from_min_size(pos2(x, rect.center().y - 7.0), vec2(14.0, 14.0)), icon, color);
    ui.painter().galley(pos2(x + 20.0, rect.center().y - g.size().y / 2.0), g, color);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// The quick filters, as a strip of icon tabs like the original's.
fn filter_tabs(ui: &mut Ui, current: &mut Filter) {
    let pal = p();
    egui::Frame::new().fill(pal.card_alt).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (f, label, icon, tip, _) in FILTERS {
                let sel = *current == f;
                let color = if sel { pal.text } else { pal.text_dim };
                let rt = if sel { RichText::new(label).font(theme::bold(13.5)).color(color) } else { RichText::new(label).size(13.5).color(color) };
                let b = match crate::icons::image(icon, 14.0, color) {
                    Some(img) => egui::Button::image_and_text(img, rt),
                    None => egui::Button::new(rt),
                }
                .fill(if sel { pal.card } else { Color32::TRANSPARENT })
                .stroke(if sel { Stroke::new(1.0, pal.border) } else { Stroke::NONE })
                .corner_radius(CornerRadius::same(6))
                .min_size(vec2(0.0, 28.0));
                if ui.add(b).on_hover_text(tip).clicked() {
                    *current = f;
                }
            }
        });
    });
}

fn caption(ui: &mut Ui, s: &str) {
    ui.label(RichText::new(s).font(theme::bold(12.0)).color(p().text_dim));
    ui.add_space(2.0);
}

/// Label / value cells in a row (label above, value below), separated by thin lines; the width they take.
fn figures_width(ui: &Ui, cells: &[(&str, String)]) -> f32 {
    cells.iter().map(|(l, v)| text_width(ui, l, theme::regular(12.0)).max(text_width(ui, v, theme::bold(14.0))) + 28.0).sum()
}

fn paint_figures(ui: &mut Ui, cells: &[(&str, String)]) {
    let pal = p();
    let (rect, _) = ui.allocate_exact_size(vec2(figures_width(ui, cells), 38.0), Sense::hover());
    let mut x = rect.left();
    for (i, (label, value)) in cells.iter().enumerate() {
        let w = text_width(ui, label, theme::regular(12.0)).max(text_width(ui, value, theme::bold(14.0))) + 28.0;
        if i > 0 {
            ui.painter().vline(x, rect.top() + 3.0..=rect.bottom() - 3.0, Stroke::new(1.0, pal.border));
        }
        ui.painter().text(pos2(x + 14.0, rect.top() + 2.0), Align2::LEFT_TOP, label, theme::regular(12.0), pal.text_dim);
        ui.painter().text(pos2(x + 14.0, rect.bottom() - 1.0), Align2::LEFT_BOTTOM, value, theme::bold(14.0), pal.text);
        x += w;
    }
}

/// The attention card's first line: an icon, the verdict and a dim summary, with the figures and the "search all"
/// button at the right (the figures go below when they do not fit). True when "search all" was clicked.
fn verdict_line(ui: &mut Ui, icon: &str, color: Color32, caption: &str, sub: &str, figures: &[(&str, String)], need: usize) -> bool {
    let pal = p();
    let bulk_label = (need >= 2).then(|| format!("Search all {need} online"));
    let bulk_w = bulk_label.as_ref().map_or(0.0, |l| text_width(ui, l, theme::bold(13.5)) + 48.0);
    let fixed = 34.0 + text_width(ui, caption, theme::bold(16.0)) + 16.0;
    let inline = figures.is_empty() || fixed + figures_width(ui, figures) + bulk_w + 200.0 <= ui.available_width();
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.set_min_height(40.0);
        crate::icons::show(ui, icon, 20.0, color);
        ui.add_space(2.0);
        ui.label(RichText::new(caption).font(theme::bold(16.0)).color(pal.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(l) = &bulk_label {
                clicked = btn(ui, "search", l, true).on_hover_text("Opens one search per device without a working driver").clicked();
            }
            if inline && !figures.is_empty() {
                paint_figures(ui, figures);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(sub).size(13.0).color(pal.text_dim)).truncate());
            });
        });
    });
    if !inline {
        widgets::footer_cells(ui, figures);
    }
    clicked
}

/// One device in the attention card: dot, name, what is wrong and the next step, with its actions at the right.
/// True when the row (not one of its buttons) was clicked or "Details" was pressed.
fn attention_row(ui: &mut Ui, cell: Rect, d: &Device, selected: bool) -> bool {
    let pal = p();
    let state = d.state();
    let resp = ui.interact(cell, ui.make_persistent_id(("drv_attn", &d.device_id, d.code)), Sense::click());
    if selected || resp.hovered() {
        let fill = if selected { mix(pal.card, pal.accent, 0.12) } else { hover_fill() };
        ui.painter().rect_filled(cell.shrink2(vec2(0.0, 1.0)), CornerRadius::same(6), fill);
    }
    ui.painter().hline(cell.x_range(), cell.top(), Stroke::new(1.0, pal.border));
    let mut child = ui.new_child(UiBuilder::new().max_rect(cell.shrink2(vec2(8.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
    let mut details = false;
    match state {
        State::Problem | State::Disabled => {
            if btn(&mut child, "search", "Search online", state == State::Problem).on_hover_text(format!("Searches the web for \"{}\"", d.search_query())).clicked() {
                util::open(&web_search_url(&d.search_query()));
            }
            if btn(&mut child, "copy", "ID", false).on_hover_text(format!("Copy the device ID\n{}", d.device_id)).clicked() {
                child.ctx().copy_text(d.device_id.clone());
            }
        }
        State::Unsigned | State::Unknown | State::Ok => details = btn(&mut child, "info", "Details", false).clicked(),
    }
    let text_w = (cell.width() - child.min_rect().width() - 8.0 - 26.0 - 12.0).max(40.0);
    let x = cell.left() + 26.0;
    let painter = ui.painter();
    let hint = d.hint();
    let top = cell.top() + if hint.is_some() { 9.0 } else { 7.0 };
    painter.circle_filled(pos2(cell.left() + 10.0, top + 9.0), 4.0, state.color());
    painter.galley(pos2(x, top), text(ui, &d.name, theme::bold(13.5), pal.text, text_w), pal.text);
    painter.galley(pos2(x, top + 19.0), text(ui, &d.why(), theme::regular(12.5), pal.text_dim, text_w), pal.text_dim);
    if let Some(h) = hint {
        painter.galley(pos2(x, top + 36.0), text(ui, &format!("What to do: {h}"), theme::regular(12.0), pal.text_faint, text_w), pal.text_faint);
    }
    let mut tip = format!("{}\n{}", d.name, d.why());
    if let Some(h) = hint {
        tip.push_str(&format!("\nWhat to do: {h}"));
    }
    tip.push_str(&format!("\n{}", d.device_id));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    clicked || details
}

/// Basic: one card per category, opened and closed by its header, with a row per device.
fn basic_list(ui: &mut Ui, groups: &[Group], open: &HashMap<(Cat, bool), bool>, filtering: bool, selected: Option<&str>, today: NaiveDate, h: Option<f32>) -> Option<ListAct> {
    let mut act = None;
    let mut cards = |ui: &mut Ui| {
        // room at the right for the scroll bar, which floats over the content
        egui::Frame::new().inner_margin(Margin { left: 0, right: 10, top: 0, bottom: 0 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for g in groups {
                let key = (g.cat, filtering);
                let is_open = open.get(&key).copied().unwrap_or(filtering || g.has_issues());
                if let Some(a) = category_card(ui, g, is_open, selected, today) {
                    act = Some(match a {
                        CardAct::Toggle => ListAct::Toggle(key, !is_open),
                        CardAct::Pick(id) => ListAct::Pick(id),
                    });
                }
                ui.add_space(10.0);
            }
        });
    };
    match h {
        Some(h) => {
            egui::ScrollArea::vertical().id_salt("drv_basic").auto_shrink([false, false]).max_height(h).show(ui, cards);
        }
        None => cards(ui),
    }
    act
}

enum CardAct {
    Toggle,
    Pick(String),
}

fn category_card(ui: &mut Ui, g: &Group, open: bool, selected: Option<&str>, today: NaiveDate) -> Option<CardAct> {
    let pal = p();
    let w = ui.available_width();
    let height = HEAD_H + if open { g.items.len() as f32 * ROW_H } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(w, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let mut act = None;
    let painter = ui.painter();
    painter.rect(rect, CornerRadius::same(RADIUS), pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let inner = RADIUS - 1;

    // ── header: chevron, icon tile, name, and the chips at the right ──
    let head = Rect::from_min_size(rect.min, vec2(w, HEAD_H));
    let hr = ui.interact(head, ui.make_persistent_id(("drv_cat", g.cat)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if hr.hovered() {
        let bottom = if open { 0 } else { inner };
        painter.rect_filled(head.shrink(1.0), CornerRadius { nw: inner, ne: inner, sw: bottom, se: bottom }, hover_fill());
    }
    if hr.clicked() {
        act = Some(CardAct::Toggle);
    }
    let cy = head.center().y;
    crate::icons::paint(ui, Rect::from_center_size(pos2(head.left() + 20.0, cy), vec2(13.0, 13.0)), if open { "chevron_down" } else { "chevron_right" }, pal.text_dim);
    let tile = Rect::from_min_size(pos2(head.left() + 36.0, cy - 14.0), vec2(28.0, 28.0));
    painter.rect_filled(tile, CornerRadius::same(7), pal.card_alt);
    let problems = g.count(State::Problem);
    crate::icons::paint(ui, Rect::from_center_size(tile.center(), vec2(16.0, 16.0)), g.cat.icon(), if problems > 0 { pal.crit } else { pal.text });
    let old = g.items.iter().filter(|d| d.old).count();
    let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let total = g.items.len();
    let chips: Vec<(String, Option<Color32>, String)> = [
        (problems, plural(problems, "issue", "issues"), Some(pal.crit), "Devices with a problem code"),
        (g.count(State::Disabled), format!("{} disabled", g.count(State::Disabled)), Some(pal.info), "Disabled devices"),
        (g.count(State::Unsigned), format!("{} unsigned", g.count(State::Unsigned)), Some(pal.warn), "Drivers without a valid digital signature"),
        (old, format!("{old} old"), Some(pal.warn), "Drivers older than 5 years, not from Microsoft"),
    ]
    .into_iter()
    .filter(|c| c.0 > 0)
    .map(|(_, t, c, tip)| (t, c, tip.to_string()))
    .chain(std::iter::once((total.to_string(), None, plural(total, "device", "devices"))))
    .collect();
    let mut x = head.right() - 16.0;
    for (t, tone, tip) in chips.iter().rev() {
        let cw = chip_width(ui, t);
        let r = Rect::from_min_size(pos2(x - cw, cy - CHIP_H / 2.0), vec2(cw, CHIP_H));
        paint_chip(ui, r, t, *tone);
        ui.interact(r, ui.make_persistent_id(("drv_chip", g.cat, t)), Sense::hover()).on_hover_text(tip);
        x -= cw + 6.0;
    }
    let name_x = head.left() + 76.0;
    painter.galley(pos2(name_x, cy - 9.5), text(ui, g.cat.label(), theme::bold(14.0), pal.text, x - name_x - 8.0), pal.text);

    // ── the devices ──
    if open {
        for (i, d) in g.items.iter().enumerate() {
            let row = Rect::from_min_size(pos2(rect.left(), head.bottom() + i as f32 * ROW_H), vec2(w, ROW_H));
            if !ui.is_rect_visible(row) {
                continue;
            }
            let resp = ui.interact(row, ui.make_persistent_id(("drv_row", g.cat, i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            if resp.clicked() {
                act = Some(CardAct::Pick(d.device_id.clone()));
            }
            device_row(ui, row, d, selected == Some(d.device_id.as_str()), resp.hovered(), i + 1 == g.items.len(), today);
            resp.on_hover_text(row_tip(d));
        }
    }
    act
}

fn device_row(ui: &Ui, row: Rect, d: &Device, selected: bool, hovered: bool, last: bool, today: NaiveDate) {
    let pal = p();
    let painter = ui.painter();
    let state = d.state();
    let fill = if selected {
        Some(mix(pal.card, pal.accent, 0.14))
    } else if state == State::Problem {
        Some(mix(pal.card, pal.crit, if hovered { 0.12 } else { 0.08 }))
    } else if hovered {
        Some(hover_fill())
    } else {
        None
    };
    if let Some(c) = fill {
        let inner = RADIUS - 1;
        let bottom = if last { inner } else { 0 };
        let r = Rect::from_min_max(pos2(row.left() + 1.0, row.top() + 1.0), pos2(row.right() - 1.0, row.bottom() - if last { 1.0 } else { 0.0 }));
        painter.rect_filled(r, CornerRadius { nw: 0, ne: 0, sw: bottom, se: bottom }, c);
    }
    painter.hline(row.x_range(), row.top(), Stroke::new(1.0, pal.border));
    let cy = row.center().y;
    painter.circle_filled(pos2(row.left() + 54.0, cy), 4.0, state.color());
    crate::icons::paint(ui, Rect::from_center_size(pos2(row.right() - 20.0, cy), vec2(12.0, 12.0)), "chevron_right", pal.text_dim);
    let mut right = row.right() - 36.0;
    if let Some(age) = age_label(d.date, d.inbox, today) {
        let cw = chip_width(ui, &age);
        paint_chip(ui, Rect::from_min_size(pos2(right - cw, cy - CHIP_H / 2.0), vec2(cw, CHIP_H)), &age, d.old.then_some(pal.warn));
        right -= cw + 10.0;
    }
    let x = row.left() + 68.0;
    let w = right - x;
    let (name_font, name_color) = if state == State::Problem { (theme::bold(13.5), pal.crit) } else { (theme::regular(13.5), pal.text) };
    let (sub, sub_color) = match state {
        State::Problem | State::Disabled => (d.why(), pal.text_dim),
        State::Unsigned => (format!("Unsigned · {}", d.id_line()), pal.warn),
        State::Unknown | State::Ok => (d.id_line().to_string(), pal.text_dim),
    };
    if sub.is_empty() {
        painter.galley(pos2(x, cy - 9.0), text(ui, &d.name, name_font, name_color, w), name_color);
    } else {
        painter.galley(pos2(x, cy - 17.0), text(ui, &d.name, name_font, name_color, w), name_color);
        painter.galley(pos2(x, cy + 2.0), text(ui, &sub, theme::regular(12.0), sub_color, w), sub_color);
    }
}

fn row_tip(d: &Device) -> String {
    let mut tip = d.name.clone();
    if let Some(date) = d.date {
        tip.push_str(&format!("\n{}", date_tip(date, d.inbox)));
    }
    tip.push_str(&format!("\nINF: {}\n{}", util::or_dash(&d.inf), d.device_id));
    tip
}

/// Advanced: every device in one table, sorted by the clicked column header.
fn advanced_table(ui: &mut Ui, list: &mut [&Device], sort: &mut (SortKey, bool), selected: Option<&str>, h: Option<f32>) -> Option<ListAct> {
    let pal = p();
    sort_devices(list, sort.0, sort.1);
    let mut act = None;
    widgets::card_frame().inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.style_mut().interaction.selectable_labels = false;
        // a soft selection like the Basic list's, instead of the solid accent row
        ui.visuals_mut().selection.bg_fill = mix(pal.card, pal.accent, 0.2);
        ui.visuals_mut().selection.stroke.color = pal.text;
        let table = TableBuilder::new(ui)
            .id_salt("drv_adv")
            .striped(true)
            .sense(Sense::click())
            .auto_shrink([false, true])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().at_least(180.0).clip(true))
            .column(Column::initial(120.0).at_least(60.0).clip(true))
            .column(Column::initial(130.0).at_least(60.0).clip(true))
            .column(Column::initial(170.0).at_least(60.0).clip(true))
            .column(Column::exact(140.0))
            .column(Column::exact(64.0))
            .column(Column::exact(34.0));
        let table = match h {
            Some(h) => table.vscroll(true).max_scroll_height((h - 56.0).max(120.0)),
            None => table.vscroll(false),
        };
        table
            .header(26.0, |mut head| {
                for (key, title) in SORT_COLUMNS {
                    head.col(|ui| {
                        let arrow = if sort.0 == key { if sort.1 { " ▲" } else { " ▼" } } else { "" };
                        let b = egui::Button::new(RichText::new(format!("{title}{arrow}")).font(theme::bold(12.5)).color(pal.text_dim)).frame(false);
                        if ui.add(b).on_hover_text("Sort by this column").clicked() {
                            *sort = if sort.0 == key { (key, !sort.1) } else { (key, true) };
                        }
                    });
                }
                head.col(|_| {});
            })
            .body(|body| {
                body.rows(26.0, list.len(), |mut row| {
                    let d = list[row.index()];
                    let state = d.state();
                    row.set_selected(selected == Some(d.device_id.as_str()));
                    row.col(|ui| {
                        widgets::dot(ui, state.color());
                        let color = if state == State::Problem { pal.crit } else { pal.text };
                        ui.add(egui::Label::new(RichText::new(&d.name).color(color)).truncate()).on_hover_text(row_tip(d));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(widgets::small(util::or_dash(&d.class))).truncate());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(widgets::small(util::or_dash(&d.version))).truncate());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(widgets::small(util::or_dash(&d.provider))).truncate());
                    });
                    row.col(|ui| {
                        ui.label(widgets::small(d.date.map_or_else(|| "—".to_string(), |x| x.format("%Y-%m-%d").to_string())));
                        if d.old {
                            chip(ui, "old", Some(pal.warn)).on_hover_text("Older than 5 years, not from Microsoft");
                        }
                    });
                    row.col(|ui| {
                        let (t, c) = match d.signed {
                            Some(true) => ("Yes", pal.ok),
                            Some(false) => ("No", pal.warn),
                            None => ("—", pal.text_dim),
                        };
                        ui.label(RichText::new(t).font(theme::bold(12.5)).color(c));
                    });
                    row.col(|ui| {
                        if ui.small_button("🔍").on_hover_text("Search online for a newer driver").clicked() {
                            util::open(&web_search_url(&d.search_query()));
                        }
                    });
                    if row.response().clicked() {
                        act = Some(ListAct::Pick(d.device_id.clone()));
                    }
                });
            });
    });
    act
}

/// The detail card's top: the category icon on a tile, the device name and category, and a close button.
/// True when the close button was clicked.
fn detail_head(ui: &mut Ui, d: &Device) -> bool {
    let pal = p();
    let mut close = false;
    ui.horizontal_top(|ui| {
        let (tile, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
        ui.painter().rect_filled(tile, CornerRadius::same(8), pal.card_alt);
        crate::icons::paint(ui, Rect::from_center_size(tile.center(), vec2(20.0, 20.0)), d.cat.icon(), if d.state() == State::Problem { pal.crit } else { pal.text });
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            let resp = resp.on_hover_text("Close the details panel");
            ui.painter().rect(r, CornerRadius::same(6), if resp.hovered() { hover_fill() } else { pal.card_alt }, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            crate::icons::paint(ui, Rect::from_center_size(r.center(), vec2(12.0, 12.0)), "dismiss", pal.text_dim);
            close = resp.clicked();
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(&d.name).font(theme::bold(15.0)).color(pal.text)).wrap());
                ui.label(RichText::new(d.cat.label()).size(13.0).color(pal.text_dim));
            });
        });
    });
    close
}

/// The state of the chosen device in a tinted band, as the original's status LED.
fn status_banner(ui: &mut Ui, d: &Device) {
    let pal = p();
    let state = d.state();
    let msg = match state {
        State::Problem if d.code == 0 => d.why(),
        State::Problem | State::Disabled => d.problem.clone(),
        State::Unsigned => "Driver not digitally signed".into(),
        State::Unknown => "State unknown: Device Manager's problem codes could not be read".into(),
        State::Ok if !d.has_driver() => "Working · Windows lists no driver package for it".into(),
        State::Ok => match d.date.filter(|_| d.old) {
            Some(date) => format!("Driver OK · from {}. Older hardware often has no newer driver, and that's fine.", date.format("%Y")),
            None => "Driver OK".into(),
        },
    };
    let c = state.color();
    egui::Frame::new()
        .fill(mix(pal.card, c, 0.10))
        .stroke(Stroke::new(1.0, mix(pal.card, c, 0.35)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 5.5, c);
                ui.add(egui::Label::new(RichText::new(msg).font(theme::bold(13.5)).color(c)).wrap());
            });
        });
}

/// A label in a fixed column and its value beside it, as the original's detail rows.
fn info_row(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(22.0);
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(118.0, 22.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_width(118.0);
            ui.label(RichText::new(label).size(13.0).color(p().text_dim));
        });
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            value(ui);
        });
    });
}

/// A value, or a dim "n/a" when the driver does not report it (the original's wording).
fn value_or_na(ui: &mut Ui, v: &str, font: FontId) {
    if v.trim().is_empty() {
        ui.label(RichText::new("n/a").size(13.0).color(p().text_faint)).on_hover_text("Not reported by this driver");
    } else {
        ui.add(egui::Label::new(RichText::new(v).font(font).color(p().text)).truncate()).on_hover_text(v);
    }
}

fn detail_rows(ui: &mut Ui, cx: &mut Cx, d: &Device, today: NaiveDate) {
    let pal = p();
    let state = d.state();
    ui.spacing_mut().item_spacing.y = 3.0;
    info_row(ui, "Version", |ui| value_or_na(ui, &d.version, theme::bold(14.0)));
    info_row(ui, "Provider", |ui| value_or_na(ui, &d.provider, theme::regular(14.0)));
    info_row(ui, "Driver Date", |ui| match d.date {
        Some(date) => {
            ui.label(RichText::new(date.format("%Y-%m-%d").to_string()).size(14.0).color(pal.text));
            if let Some(age) = age_label(Some(date), d.inbox, today) {
                chip(ui, &age, d.old.then_some(pal.warn)).on_hover_text(date_tip(date, d.inbox));
            }
        }
        None => value_or_na(ui, "", theme::regular(14.0)),
    });
    info_row(ui, "Status", |ui| {
        let (t, c) = match state {
            State::Problem if d.code == 0 => ("Generic driver".to_string(), pal.crit),
            State::Problem => (format!("Code {}", d.code), pal.crit),
            State::Disabled => (format!("Disabled · code {}", d.code), pal.info),
            State::Unsigned | State::Ok => ("OK".to_string(), pal.ok),
            State::Unknown => ("Unknown".to_string(), pal.text_dim),
        };
        ui.label(RichText::new(t).font(theme::bold(13.5)).color(c));
    });
    info_row(ui, "Digitally Signed", |ui| {
        let (t, c) = match d.signed {
            Some(true) => ("Yes", pal.ok),
            Some(false) => ("Unsigned", pal.warn),
            None => ("—", pal.text_dim),
        };
        ui.label(RichText::new(t).font(theme::bold(13.5)).color(c));
    });
    info_row(ui, "Class", |ui| value_or_na(ui, &d.class, theme::regular(13.5)));
    info_row(ui, "INF file", |ui| value_or_na(ui, &d.inf, theme::regular(13.5)));
    if !d.hardware_id.is_empty() {
        info_row(ui, "Hardware ID", |ui| {
            ui.add(egui::Label::new(RichText::new(&d.hardware_id).font(FontId::monospace(12.5)).color(pal.text_dim)).truncate()).on_hover_text(&d.hardware_id);
        });
    }
    info_row(ui, "Device ID", |ui| {
        ui.add(egui::Label::new(RichText::new(util::or_dash(&d.device_id)).font(FontId::monospace(12.5)).color(pal.text_dim)).truncate()).on_hover_text(&d.device_id);
    });
    ui.add_space(2.0);
    if btn(ui, "copy", "Copy", false).on_hover_text("Copy the device ID to the clipboard").clicked() {
        ui.ctx().copy_text(d.device_id.clone());
        cx.toast(Status::Ok, "Device ID copied.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn driver(name: &str, class: &str, provider: &str, id: &str) -> DriverInfo {
        DriverInfo {
            device: name.into(),
            class: class.into(),
            version: "1.2.3".into(),
            date: NaiveDate::from_ymd_opt(2024, 5, 1),
            provider: provider.into(),
            inf: "oem1.inf".into(),
            signed: Some(true),
            device_id: id.into(),
            hardware_id: String::new(),
            old: false,
            inbox: false,
        }
    }

    fn problem(name: &str, class: &str, code: u32, id: &str) -> DeviceProblem {
        DeviceProblem { name: name.into(), class: class.into(), error_code: code, error_text: drivers::problem_text(code).into(), device_id: id.into() }
    }

    #[test]
    fn classes_map_to_the_original_categories_in_any_case() {
        assert_eq!(Cat::of("DISPLAY"), Cat::Graphics);
        assert_eq!(Cat::of("HIDClass"), Cat::Input);
        assert_eq!(Cat::of("Net"), Cat::Network);
        assert_eq!(Cat::of("AUDIOENDPOINT"), Cat::Audio);
        assert_eq!(Cat::of("PRINTQUEUE"), Cat::Printer);
        assert_eq!(Cat::of(""), Cat::Other);
        assert_eq!(Cat::of("FIRMWARE"), Cat::Other);
        assert!(Cat::Bluetooth.important() && !Cat::Usb.important());
        for c in [Cat::Graphics, Cat::Audio, Cat::Network, Cat::Bluetooth, Cat::Usb, Cat::Input, Cat::Storage, Cat::System, Cat::Battery, Cat::Printer, Cat::Camera, Cat::Software, Cat::Other] {
            assert!(crate::icons::has(c.icon()), "{c:?}");
        }
    }

    #[test]
    fn filter_icons_exist() {
        for f in FILTERS {
            assert!(crate::icons::has(f.2), "{}", f.1);
        }
    }

    #[test]
    fn merge_joins_on_device_id_and_keeps_driverless_problems() {
        let drivers = [driver("Pad", "HIDCLASS", "Contoso", "HID\\VID_1&PID_2\\7&1"), driver("Pad", "HIDCLASS", "Contoso", "HID\\VID_1&PID_2\\7&2")];
        let problems = [problem("Pad", "HIDClass", 22, "hid\\vid_1&pid_2\\7&2"), problem("Gadget", "", 28, "ROOT\\GADGET\\0000")];
        let all = merge(&drivers, Some(&problems[..]));
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].state(), State::Ok);
        assert_eq!(all[1].state(), State::Disabled);
        assert_eq!(all[1].problem, drivers::problem_text(22));
        assert_eq!(all[2].name, "Gadget");
        assert_eq!(all[2].state(), State::Problem);
        assert!(!all[2].has_driver());
        assert_eq!(all[2].cat, Cat::Other);
        let unread = merge(&drivers, None);
        assert_eq!(unread.len(), 2);
        assert_eq!(unread[0].state(), State::Unknown, "without the problem codes a device is not called OK");
        assert!(attention(&unread).is_empty());
    }

    #[test]
    fn states_follow_codes_signatures_and_the_basic_display_driver() {
        let mut d = Device::from_driver(&driver("Microsoft Basic Display Adapter", "DISPLAY", "Microsoft", "PCI\\X\\1"), true);
        assert_eq!(d.state(), State::Problem);
        assert!(d.hint().is_some());
        d.cat = Cat::System;
        assert_eq!(d.state(), State::Ok);
        let mut u = Device::from_driver(&driver("Card reader", "USB", "Contoso", "USB\\Y\\1"), true);
        u.signed = Some(false);
        assert_eq!(u.state(), State::Unsigned);
        u.signed = None;
        assert_eq!(u.state(), State::Ok, "an unknown signature is not an unsigned driver");
    }

    #[test]
    fn filters_pick_the_right_devices() {
        let drivers = [driver("Speaker", "MEDIA", "Microsoft", "A"), driver("Port", "USB", "Contoso", "B")];
        let problems = [problem("Port", "USB", 22, "B"), problem("Gadget", "", 28, "C")];
        let all = merge(&drivers, Some(&problems[..]));
        let names = |f: Filter| all.iter().filter(|d| f.keeps(d)).map(|d| d.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names(Filter::Issues), ["Port", "Gadget"]);
        assert_eq!(names(Filter::NotInstalled), ["Gadget"]);
        assert_eq!(names(Filter::Important), ["Speaker"]);
        assert_eq!(names(Filter::ThirdParty), ["Port"], "a device without a driver has no maker");
        assert!(matches_search(&all[1], "contoso"));
        assert!(matches_search(&all[1], "oem1"));
        assert!(matches_search(&all[0], "audio"));
        assert!(!matches_search(&all[0], "contoso"));
    }

    #[test]
    fn groups_put_problems_first_then_names() {
        let drivers = [driver("Mouse", "MOUSE", "Microsoft", "A"), driver("Speaker", "MEDIA", "Microsoft", "B"), driver("Disk", "DISKDRIVE", "Microsoft", "C"), driver("Zed", "DISKDRIVE", "Contoso", "D")];
        let problems = [problem("Zed", "DiskDrive", 10, "D")];
        let all = merge(&drivers, Some(&problems[..]));
        let refs: Vec<&Device> = all.iter().collect();
        let groups = group(&refs);
        let cats: Vec<Cat> = groups.iter().map(|g| g.cat).collect();
        assert_eq!(cats, [Cat::Storage, Cat::Audio, Cat::Input]);
        assert_eq!(groups[0].items[0].name, "Zed", "the device with a problem leads its group");
        assert_eq!(groups[0].count(State::Problem), 1);
        let all = merge(&drivers, Some(&[problem("Mouse", "Mouse", 22, "A"), problem("Speaker", "MEDIA", 28, "B")][..]));
        let refs: Vec<&Device> = all.iter().collect();
        let cats: Vec<Cat> = group(&refs).iter().map(|g| g.cat).collect();
        assert_eq!(cats, [Cat::Audio, Cat::Input, Cat::Storage], "a problem goes before a disabled device");
    }

    #[test]
    fn attention_text_counts_each_kind() {
        let t = Tally { problem: 1, disabled: 0, unsigned: 2 };
        assert_eq!(t.line(Some(180)), "3 of 180 devices · 1 with a problem · 2 not signed");
        assert_eq!(t.line(None), "1 with a problem · 2 not signed");
        let drivers = [driver("Pad", "HIDCLASS", "Contoso", "A")];
        let all = merge(&drivers, Some(&[problem("Pad", "HIDClass", 22, "A"), problem("Gadget", "", 28, "C")][..]));
        assert_eq!(Tally::of(&all), Tally { problem: 1, disabled: 1, unsigned: 0 });
        assert_eq!(attention(&all)[0].name, "Gadget");
    }

    #[test]
    fn age_labels() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(age_label(NaiveDate::from_ymd_opt(2026, 3, 1), false, today).as_deref(), Some("< 1y"));
        assert_eq!(age_label(NaiveDate::from_ymd_opt(2019, 11, 1), false, today).as_deref(), Some("7y"));
        assert_eq!(age_label(NaiveDate::from_ymd_opt(2006, 6, 21), true, today).as_deref(), Some("in-box"));
        assert_eq!(age_label(None, false, today), None);
    }

    #[test]
    fn bulk_search_opens_one_tab_per_distinct_search() {
        let all = merge(&[], Some(&[problem("Gadget", "", 28, "A"), problem("Gadget", "", 28, "B"), problem("Sensor", "", 43, "C"), problem("Port", "USB", 22, "D")][..]));
        let urls = bulk_urls(&all);
        assert_eq!(urls.len(), 2, "same name and code share one search; disabled devices need none");
        assert!(urls[0].contains("Gadget+driver+code+28"));
    }

    #[test]
    fn searches_keep_the_existing_queries() {
        let ok = Device::from_driver(&driver("Wireless card", "NET", "Contoso", "A"), true);
        assert_eq!(ok.search_query(), "Contoso Wireless card driver");
        let mut basic = Device::from_driver(&driver("Microsoft Basic Display Adapter", "DISPLAY", "Microsoft", "PCI\\VEN_1&DEV_2\\3"), true);
        basic.hardware_id = "PCI\\VEN_1&DEV_2".into();
        assert_eq!(basic.search_query(), "PCI\\VEN_1&DEV_2 driver");
    }

    #[test]
    fn versions_sort_by_number() {
        assert_eq!(cmp_version("10.0.2", "10.0.10"), Ordering::Less);
        assert_eq!(cmp_version("31.0.15.1", "4.5"), Ordering::Greater);
        let drivers = [driver("B", "USB", "X", "1"), driver("a", "USB", "X", "2")];
        let all = merge(&drivers, Some(&[][..]));
        let mut refs: Vec<&Device> = all.iter().collect();
        sort_devices(&mut refs, SortKey::Device, true);
        assert_eq!(refs[0].name, "a");
        sort_devices(&mut refs, SortKey::Device, false);
        assert_eq!(refs[0].name, "B");
    }
}
