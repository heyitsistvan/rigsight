// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Pages and the context they receive.

pub mod apps;
pub mod benchmark;
pub mod crashes;
pub mod dashboard;
pub mod drivers;
pub mod events;
pub mod health;
pub mod network;
pub mod overlay_page;
pub mod power;
pub mod processes;
pub mod ram;
pub mod services;
pub mod settings_page;
pub mod startup;
pub mod storage;
pub mod stress;
pub mod sysinfo;
pub mod tools;

use crate::collect::smart::SmartScan;
use crate::inventory::Inventory;
use crate::sampler::Shared;
use crate::settings::Settings;
use crate::util::Loadable;
use crate::widgets::Status;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PageId {
    Dashboard,
    SystemInfo,
    TempStress,
    Benchmark,
    Overlay,
    Storage,
    Ram,
    Power,
    Network,
    Apps,
    Services,
    Processes,
    Startup,
    Tools,
    Health,
    Events,
    Crashes,
    Drivers,
    Settings,
}

impl PageId {
    pub const ALL: [PageId; 19] = [
        PageId::Dashboard,
        PageId::SystemInfo,
        PageId::TempStress,
        PageId::Benchmark,
        PageId::Overlay,
        PageId::Storage,
        PageId::Ram,
        PageId::Power,
        PageId::Network,
        PageId::Apps,
        PageId::Services,
        PageId::Processes,
        PageId::Startup,
        PageId::Tools,
        PageId::Health,
        PageId::Events,
        PageId::Crashes,
        PageId::Drivers,
        PageId::Settings,
    ];

    pub fn title(self) -> &'static str {
        match self {
            PageId::Dashboard => "Dashboard",
            PageId::SystemInfo => "System Info",
            PageId::TempStress => "Temp & Stress",
            PageId::Benchmark => "Benchmark",
            PageId::Overlay => "Overlay",
            PageId::Storage => "Storage",
            PageId::Ram => "RAM Memory",
            PageId::Power => "Power",
            PageId::Network => "Network",
            PageId::Apps => "Applications",
            PageId::Services => "Windows Services",
            PageId::Processes => "Process Monitor",
            PageId::Startup => "Startup Manager",
            PageId::Tools => "Tools",
            PageId::Health => "Health Check",
            PageId::Events => "Event Viewer",
            PageId::Crashes => "BSOD / Crash",
            PageId::Drivers => "Drivers",
            PageId::Settings => "Settings",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            PageId::Dashboard => "",
            PageId::SystemInfo => "The whole PC on one screen",
            PageId::TempStress => "Live sensors • Stress tests",
            PageId::Benchmark => "Marks from 1 to 10 for processor, memory and storage",
            PageId::Overlay => "Readings over games and other programs",
            PageId::Storage => "Health, SMART, activity, speed",
            PageId::Ram => "Modules, slots, live use, memory test",
            PageId::Power => "Battery, power plans, sleep",
            PageId::Network => "Connection, traffic, diagnosis tools",
            PageId::Apps => "Installed applications — size, age, publisher",
            PageId::Services => "Windows services and their state",
            PageId::Processes => "What is running now",
            PageId::Startup => "What starts with Windows",
            PageId::Tools => "Repair, clean up, Windows tools",
            PageId::Health => "Real problems only",
            PageId::Events => "Recent errors, with explanations",
            PageId::Crashes => "Blue screens and their likely cause",
            PageId::Drivers => "Problems first",
            PageId::Settings => "Appearance, units, paths",
        }
    }

    /// The sidebar icon (a name from `icons`), as in the original's sidebar. The original has Health Check in its title
    /// bar rather than the sidebar, so that one is the set's stethoscope.
    pub fn icon(self) -> &'static str {
        match self {
            PageId::Dashboard => "gauge",
            PageId::SystemInfo => "desktop",
            PageId::TempStress => "temperature",
            PageId::Benchmark => "nav_benchmark",
            PageId::Overlay => "eye",
            PageId::Storage => "hard_drive",
            PageId::Ram => "memory",
            PageId::Power => "battery_5",
            PageId::Network => "wifi_1",
            PageId::Apps => "grid",
            PageId::Services => "layer",
            PageId::Processes => "pulse",
            PageId::Startup => "rocket",
            PageId::Tools => "nav_tools",
            PageId::Health => "stethoscope",
            PageId::Events => "document_text",
            PageId::Crashes => "dismiss_circle",
            PageId::Drivers => "developer_board",
            PageId::Settings => "settings",
        }
    }

    /// Name used on the command line (`--page storage`).
    pub fn slug(self) -> &'static str {
        match self {
            PageId::Dashboard => "dashboard",
            PageId::SystemInfo => "sysinfo",
            PageId::TempStress => "stress",
            PageId::Benchmark => "benchmark",
            PageId::Overlay => "overlay",
            PageId::Storage => "storage",
            PageId::Ram => "ram",
            PageId::Power => "power",
            PageId::Network => "network",
            PageId::Apps => "apps",
            PageId::Services => "services",
            PageId::Processes => "processes",
            PageId::Startup => "startup",
            PageId::Tools => "tools",
            PageId::Health => "health",
            PageId::Events => "events",
            PageId::Crashes => "crashes",
            PageId::Drivers => "drivers",
            PageId::Settings => "settings",
        }
    }

    pub fn from_slug(s: &str) -> Option<PageId> {
        PageId::ALL.iter().copied().find(|p| p.slug().eq_ignore_ascii_case(s))
    }
}

/// What every page gets each frame.
pub struct Cx<'a> {
    pub live: &'a Shared,
    /// The inventory (None while it is still loading).
    pub inv: Option<&'a Inventory>,
    pub smart: &'a mut Loadable<SmartScan>,
    pub settings: &'a mut Settings,
    /// Set to switch page after this frame.
    pub nav: &'a mut Option<PageId>,
    /// Short messages shown in the corner.
    pub toasts: &'a mut Vec<(Status, String)>,
    /// Set when settings changed and must be saved / re-applied.
    pub settings_changed: &'a mut bool,
    /// The overlay: its frame-rate reader and shortcut state, for the Overlay page.
    pub overlay: &'a crate::overlay::Overlay,
}

impl Cx<'_> {
    pub fn toast(&mut self, st: Status, msg: impl Into<String>) {
        self.toasts.push((st, msg.into()));
    }

    /// (Re)loads SMART data in the background (needs the inventory for disk matching).
    pub fn reload_smart(&mut self, ctx: &egui::Context) {
        let disks = self.inv.map(|i| i.disks.clone()).unwrap_or_default();
        self.smart.reload(ctx, move || Ok(crate::collect::smart::scan(&disks)));
    }
}

/// Interface of a page.
pub trait Page {
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx);
}
