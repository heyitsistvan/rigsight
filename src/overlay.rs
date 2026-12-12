// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The overlay: a small window over other programs with the readings chosen on the Overlay page. It stays on top, lets
//! clicks through, takes no focus and has no taskbar button; it lives while Rigsight runs, also with Rigsight's window
//! minimized. Windows draws nothing over a game in exclusive full screen: there it shows only in borderless or windowed
//! mode.
//!
//! The readings are the ones the rest of the app takes (the sampler's), plus the frame rate of the program in the
//! foreground (`collect::fps`). The same drawing serves the overlay's window and the page's preview.

use crate::collect::fps::{self, Fps};
use crate::sampler::{Live, Shared};
use crate::settings::{OverlayCorner, OverlayLayout, OverlaySettings, fmt_temp};
use crate::util::{fmt_mhz, fmt_rate};
use egui::{Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Ui, Vec2, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The window's title (found by it to place the window).
pub const TITLE: &str = "Rigsight overlay";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Fps,
    Cpu,
    Gpu,
    Ram,
    Disk,
    Net,
    Battery,
    Time,
}

impl Group {
    pub const ALL: [Group; 8] = [Group::Fps, Group::Cpu, Group::Gpu, Group::Ram, Group::Disk, Group::Net, Group::Battery, Group::Time];

    /// The short name at the start of its readings on the overlay.
    pub fn label(self) -> &'static str {
        match self {
            Group::Fps => "FPS",
            Group::Cpu => "CPU",
            Group::Gpu => "GPU",
            Group::Ram => "RAM",
            Group::Disk => "DISK",
            Group::Net => "NET",
            Group::Battery => "BAT",
            Group::Time => "TIME",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Group::Fps => "Frame rate",
            Group::Cpu => "Processor",
            Group::Gpu => "Graphics card",
            Group::Ram => "Memory",
            Group::Disk => "Disks",
            Group::Net => "Network",
            Group::Battery => "Battery",
            Group::Time => "Time",
        }
    }

    pub fn items(self) -> impl Iterator<Item = Item> {
        Item::ALL.into_iter().filter(move |i| i.group() == self)
    }
}

/// A reading the overlay can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Fps,
    FrameTime,
    FpsLow,
    App,
    CpuLoad,
    CpuThread,
    CpuTemp,
    CpuClock,
    CpuPower,
    GpuLoad,
    GpuTemp,
    GpuClock,
    GpuPower,
    GpuVram,
    GpuFan,
    RamUsed,
    RamPct,
    DiskRw,
    DiskActive,
    Net,
    BatCharge,
    BatRate,
    BatTime,
    Time,
}

impl Item {
    pub const ALL: [Item; 24] = [
        Item::Fps,
        Item::FrameTime,
        Item::FpsLow,
        Item::App,
        Item::CpuLoad,
        Item::CpuThread,
        Item::CpuTemp,
        Item::CpuClock,
        Item::CpuPower,
        Item::GpuLoad,
        Item::GpuTemp,
        Item::GpuClock,
        Item::GpuPower,
        Item::GpuVram,
        Item::GpuFan,
        Item::RamUsed,
        Item::RamPct,
        Item::DiskRw,
        Item::DiskActive,
        Item::Net,
        Item::BatCharge,
        Item::BatRate,
        Item::BatTime,
        Item::Time,
    ];

    /// Its name in settings.json.
    pub fn id(self) -> &'static str {
        match self {
            Item::Fps => "fps",
            Item::FrameTime => "frame-time",
            Item::FpsLow => "fps-low",
            Item::App => "app",
            Item::CpuLoad => "cpu-load",
            Item::CpuThread => "cpu-thread",
            Item::CpuTemp => "cpu-temp",
            Item::CpuClock => "cpu-clock",
            Item::CpuPower => "cpu-power",
            Item::GpuLoad => "gpu-load",
            Item::GpuTemp => "gpu-temp",
            Item::GpuClock => "gpu-clock",
            Item::GpuPower => "gpu-power",
            Item::GpuVram => "gpu-vram",
            Item::GpuFan => "gpu-fan",
            Item::RamUsed => "ram-used",
            Item::RamPct => "ram-pct",
            Item::DiskRw => "disk-rw",
            Item::DiskActive => "disk-active",
            Item::Net => "net",
            Item::BatCharge => "battery",
            Item::BatRate => "battery-rate",
            Item::BatTime => "battery-time",
            Item::Time => "time",
        }
    }

    pub fn group(self) -> Group {
        match self {
            Item::Fps | Item::FrameTime | Item::FpsLow | Item::App => Group::Fps,
            Item::CpuLoad | Item::CpuThread | Item::CpuTemp | Item::CpuClock | Item::CpuPower => Group::Cpu,
            Item::GpuLoad | Item::GpuTemp | Item::GpuClock | Item::GpuPower | Item::GpuVram | Item::GpuFan => Group::Gpu,
            Item::RamUsed | Item::RamPct => Group::Ram,
            Item::DiskRw | Item::DiskActive => Group::Disk,
            Item::Net => Group::Net,
            Item::BatCharge | Item::BatRate | Item::BatTime => Group::Battery,
            Item::Time => Group::Time,
        }
    }

    /// Its name on the Overlay page.
    pub fn name(self) -> &'static str {
        match self {
            Item::Fps => "FPS",
            Item::FrameTime => "Frame time",
            Item::FpsLow => "1 % low",
            Item::App => "Program",
            Item::CpuLoad | Item::GpuLoad => "Load",
            Item::CpuThread => "Busiest thread",
            Item::CpuTemp | Item::GpuTemp => "Temperature",
            Item::CpuClock | Item::GpuClock | Item::Time => "Clock",
            Item::CpuPower | Item::GpuPower => "Power",
            Item::GpuVram => "Video memory",
            Item::GpuFan => "Fan",
            Item::RamUsed => "Used",
            Item::RamPct => "Percent",
            Item::DiskRw => "Read and write",
            Item::DiskActive => "Active time",
            Item::Net => "Download and upload",
            Item::BatCharge => "Charge",
            Item::BatRate => "Charge rate",
            Item::BatTime => "Time left",
        }
    }

    /// What it shows, for its hover text on the Overlay page.
    pub fn about(self) -> &'static str {
        match self {
            Item::Fps => "Frames per second of the program in the foreground, over the last second",
            Item::FrameTime => "The average time between its frames over the last second",
            Item::FpsLow => "The rate its slowest 1 % of frames give: the 99th percentile frame time of the last 10 s",
            Item::App => "Which program the frame rate is of",
            Item::CpuLoad => "Processor load as Task Manager shows it",
            Item::CpuThread => "The load of the busiest logical processor: a game held back by one thread shows here",
            Item::CpuTemp => "The processor temperature (where it is read: see Temp & Stress)",
            Item::CpuClock => "The processor's current clock",
            Item::CpuPower => "The processor package's power (through the PawnIO driver)",
            Item::GpuLoad => "The graphics card's load",
            Item::GpuTemp => "The graphics card's temperature",
            Item::GpuClock => "The graphics card's core clock",
            Item::GpuPower => "The graphics card's power draw",
            Item::GpuVram => "Video memory in use, of the total",
            Item::GpuFan => "The graphics card's fan speed, in percent",
            Item::RamUsed => "Memory in use, of the total",
            Item::RamPct => "Memory in use, in percent",
            Item::DiskRw => "Read and write speed over all disks",
            Item::DiskActive => "How busy the disks are, as Task Manager's active time",
            Item::Net => "Download and upload speed over all adapters",
            Item::BatCharge => "Battery charge",
            Item::BatRate => "Charging (+) or discharging (−) power",
            Item::BatTime => "Battery time left, as Windows estimates it",
            Item::Time => "The time of day",
        }
    }

    /// Characters a typical value takes: values are padded to it, so the overlay does not change width with them.
    fn width(self) -> usize {
        match self {
            Item::Fps => 3,
            Item::FrameTime => 7,
            Item::FpsLow => 6,
            Item::App => 0,
            Item::CpuLoad | Item::GpuLoad | Item::CpuPower | Item::GpuPower | Item::RamPct | Item::BatCharge | Item::Time => 5,
            Item::CpuThread => 9,
            Item::CpuTemp | Item::GpuTemp => 6,
            Item::CpuClock | Item::GpuClock => 8,
            Item::GpuVram | Item::RamUsed => 12,
            Item::GpuFan | Item::DiskActive | Item::BatTime => 10,
            Item::DiskRw | Item::Net => 24,
            Item::BatRate => 7,
        }
    }
}

/// The items of `s`, in the overlay's order.
pub fn shown(s: &OverlaySettings) -> Vec<Item> {
    Item::ALL.into_iter().filter(|i| s.shows(i.id())).collect()
}

pub fn shows_frame_rate(s: &OverlaySettings) -> bool {
    Group::Fps.items().any(|i| s.shows(i.id()))
}

/// What one drawing of the overlay shows.
pub struct Frame<'a> {
    pub live: &'a Live,
    /// The program in the foreground, by name, and its frame rate.
    pub foreground: Option<(String, Option<fps::Reading>)>,
    /// The time of day, as shown.
    pub time: String,
}

fn gib(b: u64) -> f64 {
    b as f64 / 1_073_741_824.0
}

/// The value of `item`, or "—" without a reading.
pub fn value(item: Item, f: &Frame) -> String {
    let live = f.live;
    let gpu = live.primary_gpu();
    let rate = f.foreground.as_ref().and_then(|x| x.1);
    let sampled = live.tick > 0;
    let bat = live.battery.present.then_some(&live.battery);
    let v: Option<String> = match item {
        Item::Fps => rate.map(|r| format!("{:.0}", r.fps)),
        Item::FrameTime => rate.map(|r| format!("{:.1} ms", r.frame_ms)),
        Item::FpsLow => rate.and_then(|r| r.low_1pct).map(|l| format!("1% {l:.0}")),
        Item::App => f.foreground.as_ref().map(|x| x.0.clone()).filter(|n| !n.is_empty()),
        Item::CpuLoad => sampled.then(|| format!("{:.0} %", live.cpu_util)),
        Item::CpuThread => live.cpu_per_core.iter().copied().reduce(f32::max).map(|v| format!("max {v:.0} %")),
        Item::CpuTemp => live.cpu_temp.map(|t| fmt_temp(Some(t))),
        Item::CpuClock => live.cpu_mhz.map(fmt_mhz),
        Item::CpuPower => live.cpu_power_w.map(|w| format!("{w:.0} W")),
        Item::GpuLoad => gpu.and_then(|g| g.load).map(|l| format!("{l:.0} %")),
        Item::GpuTemp => gpu.and_then(|g| g.temp).map(|t| fmt_temp(Some(t))),
        Item::GpuClock => gpu.and_then(|g| g.clock_mhz).map(|m| format!("{m:.0} MHz")),
        Item::GpuPower => gpu.and_then(|g| g.power_w).map(|w| format!("{w:.0} W")),
        Item::GpuVram => gpu.and_then(|g| {
            let used = gib(g.vram_used?);
            Some(match g.vram_total {
                Some(t) => format!("{used:.1} / {:.0} GB", gib(t)),
                None => format!("{used:.1} GB"),
            })
        }),
        Item::GpuFan => gpu.and_then(|g| g.fan_pct).map(|p| format!("fan {p:.0} %")),
        Item::RamUsed => (live.mem_total > 0).then(|| format!("{:.1} / {:.0} GB", gib(live.mem_used), gib(live.mem_total))),
        Item::RamPct => (live.mem_total > 0).then(|| format!("{:.0} %", live.mem_pct())),
        Item::DiskRw => sampled.then(|| format!("R {:>9}  W {:>9}", fmt_rate(live.disk_read_bps), fmt_rate(live.disk_write_bps))),
        Item::DiskActive => live.disk_active.map(|a| format!("busy {a:.0} %")),
        Item::Net => sampled.then(|| format!("↓ {:>9}  ↑ {:>9}", fmt_rate(live.net_rx_bps), fmt_rate(live.net_tx_bps))),
        Item::BatCharge => bat.and_then(|b| b.percent).map(|p| format!("{p} %")),
        Item::BatRate => bat.and_then(|b| b.rate_mw).map(|mw| {
            let w = mw as f64 / 1000.0;
            format!("{}{:.1} W", if w > 0.0 { "+" } else if w < 0.0 { "−" } else { "" }, w.abs())
        }),
        Item::BatTime => bat.and_then(|b| b.remaining_secs).map(|s| format!("{}:{:02} left", s / 3600, s % 3600 / 60)),
        Item::Time => Some(f.time.clone()),
    };
    let v = v.unwrap_or_else(|| "—".into());
    let w = item.width();
    format!("{v:>w$}")
}

/// The overlay's readings laid out, ready to paint at any place.
pub struct Laid {
    pub size: Vec2,
    pad: f32,
    radius: f32,
    shadow: Option<Vec2>,
    background: Color32,
    text: Color32,
    label: Color32,
    /// (offset from the top left, galley, is a label)
    parts: Vec<(Vec2, Arc<Galley>, bool)>,
}

/// Lays out what `s` shows. `scale` turns the settings' sizes into points (1 / zoom: the Zoom setting does not change
/// the overlay).
pub fn lay_out(painter: &Painter, s: &OverlaySettings, accent: Color32, f: &Frame, scale: f32) -> Laid {
    let size = s.text_size * scale;
    let font = FontId::monospace(size);
    let pad = (size * 0.6).round();
    let gap = size * 0.75;
    let line_gap = (size * 0.25).round();
    let galley = |t: String| painter.layout_no_wrap(t, font.clone(), Color32::PLACEHOLDER);
    let items = shown(s);
    let rows: Vec<(Group, Vec<String>)> = Group::ALL
        .into_iter()
        .filter_map(|g| {
            let values: Vec<String> = items.iter().filter(|i| i.group() == g).map(|&i| value(i, f)).collect();
            (!values.is_empty()).then_some((g, values))
        })
        .collect();
    let mut parts = Vec::new();
    let mut w: f32 = 0.0;
    let mut y = pad;
    match s.layout {
        OverlayLayout::Rows => {
            let labels: Vec<Arc<Galley>> = rows.iter().map(|(g, _)| galley(g.label().into())).collect();
            let label_w = labels.iter().map(|g| g.size().x).fold(0.0, f32::max);
            for ((_, values), label) in rows.iter().zip(labels) {
                let h = label.size().y;
                parts.push((vec2(pad, y), label, true));
                let mut x = pad + label_w + gap;
                for v in values {
                    let g = galley(v.clone());
                    let gw = g.size().x;
                    parts.push((vec2(x, y), g, false));
                    x += gw + gap;
                }
                w = w.max(x - gap + pad);
                y += h + line_gap;
            }
            if !rows.is_empty() {
                y -= line_gap;
            }
        }
        OverlayLayout::Line => {
            let mut x = pad;
            let mut h: f32 = 0.0;
            for (i, (g, values)) in rows.iter().enumerate() {
                if i > 0 {
                    x += gap;
                }
                let label = galley(g.label().into());
                h = h.max(label.size().y);
                let lw = label.size().x;
                parts.push((vec2(x, y), label, true));
                x += lw + gap * 0.6;
                for v in values {
                    let gl = galley(v.clone());
                    let gw = gl.size().x;
                    parts.push((vec2(x, y), gl, false));
                    x += gw + gap * 0.6;
                }
                x -= gap * 0.6;
            }
            w = x + pad;
            y += h;
        }
    }
    let size = if parts.is_empty() { Vec2::ZERO } else { vec2(w, y + pad) };
    let alpha = s.text_opacity.clamp(0.0, 1.0);
    Laid {
        size,
        pad,
        radius: (size.y.min(size.x) * 0.2).min(pad),
        shadow: s.shadow.then(|| Vec2::splat((s.text_size * scale / 12.0).clamp(0.75, 2.0))),
        background: Color32::from_black_alpha((s.background_opacity.clamp(0.0, 1.0) * 255.0).round() as u8),
        text: Color32::WHITE.gamma_multiply(alpha),
        label: accent.gamma_multiply(alpha),
        parts,
    }
}

impl Laid {
    pub fn paint(&self, painter: &Painter, at: Pos2) {
        if self.parts.is_empty() {
            return;
        }
        let _ = self.pad;
        painter.rect_filled(Rect::from_min_size(at, self.size), CornerRadius::same(self.radius as u8), self.background);
        if let Some(off) = self.shadow {
            let shade = Color32::BLACK.gamma_multiply(0.85 * self.text.a() as f32 / 255.0);
            for (pos, g, _) in &self.parts {
                painter.galley(at + *pos + off, g.clone(), shade);
            }
        }
        for (pos, g, is_label) in &self.parts {
            painter.galley(at + *pos, g.clone(), if *is_label { self.label } else { self.text });
        }
    }
}

// ───────────────────────────── the window ─────────────────────────────

/// The overlay's window, its frame-rate reader and its shortcut, owned by the app.
#[derive(Default)]
pub struct Overlay {
    pub fps: Fps,
    place: Placement,
    hotkey: hotkey::Hotkey,
    /// Where the window first appears (points), worked out when it opens; afterwards it is placed in pixels.
    initial: Option<Pos2>,
}

fn overlay_id() -> ViewportId {
    ViewportId::from_hash_of("rigsight_overlay")
}

impl Overlay {
    pub fn shortcut_status(&self) -> hotkey::Status {
        self.hotkey.status()
    }

    /// Call in every pass of the main window. `allowed` is false for screenshots. Returns true when the shortcut
    /// switched the overlay on or off (the settings then need saving).
    ///
    /// While a shortcut is set the window stays open, empty and 1 × 1 when the overlay is off: with Rigsight minimized
    /// and no window of it visible, eframe runs no passes, and the shortcut could not bring the overlay back.
    pub fn frame(&mut self, ctx: &egui::Context, s: &mut OverlaySettings, accent: Color32, live: &Shared, allowed: bool) -> bool {
        let mut changed = false;
        if allowed {
            self.hotkey.sync(s.shortcut.as_ref(), ctx);
            if self.hotkey.take_pressed() {
                s.enabled = !s.enabled;
                changed = true;
            }
        }
        let show = allowed && s.enabled;
        if show && shows_frame_rate(s) {
            self.fps.start();
        } else {
            self.fps.stop();
        }
        if !allowed || !(s.enabled || s.shortcut.is_some()) || ctx.embed_viewports() {
            self.initial = None;
            return changed;
        }
        let initial = *self.initial.get_or_insert_with(|| initial_position(s, ctx.zoom_factor()));
        let builder = ViewportBuilder::default()
            .with_title(TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_resizable(false)
            .with_mouse_passthrough(true)
            .with_inner_size(vec2(1.0, 1.0))
            .with_position(initial);
        // Drawn within this pass of the main window (an immediate viewport). With a pass of its own (deferred) it waited
        // for its own WM_PAINT, which Windows holds back from a click-through (WS_EX_TRANSPARENT) window while a window
        // of the same thread beneath it keeps repainting, as Rigsight's does while a spinner turns: the overlay froze.
        let (fps, place, settings) = (&self.fps, &mut self.place, &*s);
        ctx.show_viewport_immediate(overlay_id(), builder, |ui, _| window_ui(ui, settings, accent, live, fps, place));
        // so the main window's passes come as often as the overlay needs, also with the window minimized
        let every = if show && shows_frame_rate(s) { 250 } else { 1000 };
        ctx.request_repaint_after(Duration::from_millis(every));
        changed
    }
}

fn window_ui(ui: &mut Ui, s: &OverlaySettings, accent: Color32, live: &Shared, fps: &Fps, place: &mut Placement) {
    let ctx = ui.ctx().clone();
    let laid = if s.enabled {
        let foreground = shows_frame_rate(s).then(|| fps.foreground()).flatten().map(|(_, name, r)| (name, r));
        let live = live.read();
        let frame = Frame { live: &live, foreground, time: chrono::Local::now().format("%H:%M").to_string() };
        Some(lay_out(ui.painter(), s, accent, &frame, 1.0 / ctx.zoom_factor()))
    } else {
        None
    };
    let want = match &laid {
        Some(l) if l.size.x > 0.0 => {
            l.paint(ui.painter(), ui.max_rect().min);
            l.size.ceil()
        }
        _ => vec2(1.0, 1.0),
    };
    let have = ctx.input(|i| i.viewport().inner_rect.map(|r| r.size()));
    if have.is_none_or(|h| (h - want).abs().max_elem() > 0.5) {
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(want));
    }
    place.update(s);
}

/// A display: its device name, its rectangle in pixels (left, top, right, bottom), its scaling and whether it is the
/// main one.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub name: String,
    pub rect: (i32, i32, i32, i32),
    pub scale: f32,
    pub primary: bool,
}

/// The display `name` (a device name), or the main one when it is empty or not connected.
pub fn pick<'a>(displays: &'a [Display], name: &str) -> Option<&'a Display> {
    displays.iter().find(|d| !name.is_empty() && d.name == name).or_else(|| displays.iter().find(|d| d.primary)).or_else(|| displays.first())
}

/// The top left corner, in pixels, of a window of `size` pixels placed at `corner` of `display`, `margin` points from
/// its edges.
pub fn place(corner: OverlayCorner, display: &Display, margin: f32, size: (i32, i32)) -> (i32, i32) {
    let (l, t, r, b) = display.rect;
    let m = (margin * display.scale).round() as i32;
    let x = match corner {
        OverlayCorner::TopLeft | OverlayCorner::BottomLeft => l + m,
        OverlayCorner::TopCenter | OverlayCorner::BottomCenter => l + (r - l - size.0) / 2,
        OverlayCorner::TopRight | OverlayCorner::BottomRight => r - m - size.0,
    };
    let y = match corner {
        OverlayCorner::TopLeft | OverlayCorner::TopCenter | OverlayCorner::TopRight => t + m,
        _ => b - m - size.1,
    };
    (x, y)
}

/// Where the window first appears, in points: near enough, as the window's size is not known yet; the first drawing
/// places it exactly.
fn initial_position(s: &OverlaySettings, zoom: f32) -> Pos2 {
    let displays = displays();
    match pick(&displays, &s.display) {
        Some(d) => {
            let (x, y) = place(s.corner, d, s.margin, (0, 0));
            pos2(x as f32, y as f32) / (d.scale * zoom)
        }
        None => pos2(16.0, 16.0),
    }
}

/// The window's handle, found by its title among the windows of the thread that draws it.
#[derive(Default)]
struct Placement {
    hwnd: isize,
    topmost_at: Option<Instant>,
}

#[cfg(windows)]
pub fn displays() -> Vec<Display> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::core::BOOL;
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec passed below, alive for the call; MONITORINFOEXW starts with MONITORINFO
        unsafe {
            let list = &mut *(data.0 as *mut Vec<Display>);
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                let r = info.monitorInfo.rcMonitor;
                let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
                list.push(Display {
                    name: String::from_utf16_lossy(&info.szDevice[..end]),
                    rect: (r.left, r.top, r.right, r.bottom),
                    scale: dx.max(1) as f32 / 96.0,
                    primary: info.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                });
            }
        }
        BOOL(1)
    }
    let mut list: Vec<Display> = Vec::new();
    // SAFETY: the callback only touches `list`, which outlives the call
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut Vec<Display> as isize));
    }
    list
}

#[cfg(not(windows))]
pub fn displays() -> Vec<Display> {
    Vec::new()
}

#[cfg(windows)]
impl Placement {
    /// Finds the window, keeps it out of Alt+Tab and unable to take focus, and moves it to its corner; every 2 s it is
    /// put back on top, as a game in borderless full screen may have put itself over it.
    fn update(&mut self, s: &OverlaySettings) {
        use windows::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::BOOL;
        unsafe extern "system" fn each(w: HWND, data: LPARAM) -> BOOL {
            // SAFETY: `data` is the isize below, alive for the call
            unsafe {
                let mut buf = [0u16; 64];
                let n = GetWindowTextW(w, &mut buf) as usize;
                if String::from_utf16_lossy(&buf[..n]) == super::overlay::TITLE {
                    *(data.0 as *mut isize) = w.0 as isize;
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        unsafe {
            if self.hwnd == 0 || !IsWindow(Some(HWND(self.hwnd as *mut _))).as_bool() {
                self.hwnd = 0;
                let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(&mut self.hwnd as *mut isize as isize));
                if self.hwnd == 0 {
                    return;
                }
            }
            let hwnd = HWND(self.hwnd as *mut _);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let want = (ex | WS_EX_TOOLWINDOW.0 as isize | WS_EX_NOACTIVATE.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
            if want != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return;
            }
            let displays = displays();
            let Some(d) = pick(&displays, &s.display) else { return };
            let (x, y) = place(s.corner, d, s.margin, (r.right - r.left, r.bottom - r.top));
            let lift = self.topmost_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
            if (x, y) != (r.left, r.top) || lift {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                self.topmost_at = Some(Instant::now());
            }
        }
    }
}

#[cfg(not(windows))]
impl Placement {
    fn update(&mut self, _s: &OverlaySettings) {}
}

// ───────────────────────────── the shortcut ─────────────────────────────

pub mod hotkey {
    use crate::settings::Shortcut;
    use parking_lot::Mutex;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Status {
        /// No shortcut set.
        #[default]
        None,
        Active,
        /// Windows refused it: another program has it.
        Taken,
        /// A key that cannot be a shortcut.
        Unsupported,
    }

    /// The Windows key code of a key as egui names it: letters, digits, F1–F24 but F12 (Windows keeps it for
    /// debuggers), and Insert, Delete, Home, End, Page Up and Page Down.
    pub fn key_code(key: &str) -> Option<u32> {
        let k = key.trim();
        let mut chars = k.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let c = c.to_ascii_uppercase();
            if c.is_ascii_uppercase() || c.is_ascii_digit() {
                return Some(c as u32);
            }
        }
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            return ((1..=24).contains(&n) && n != 12).then_some(0x70 + n - 1);
        }
        match k {
            "Insert" => Some(0x2D),
            "Delete" => Some(0x2E),
            "Home" => Some(0x24),
            "End" => Some(0x23),
            "PageUp" => Some(0x21),
            "PageDown" => Some(0x22),
            _ => None,
        }
    }

    /// MOD_ALT, MOD_CONTROL and MOD_SHIFT as RegisterHotKey takes them.
    pub fn modifiers(s: &Shortcut) -> u32 {
        (s.alt as u32) | (s.ctrl as u32) << 1 | (s.shift as u32) << 2
    }

    /// The shortcut, registered from a thread of its own with a message loop (RegisterHotKey sends WM_HOTKEY to the
    /// thread that registered it).
    #[derive(Default)]
    pub struct Hotkey {
        thread: Arc<AtomicU32>,
        started: bool,
        pressed: Arc<AtomicBool>,
        status: Arc<Mutex<Status>>,
        /// The shortcut last handed to the thread.
        sent: Option<Option<Shortcut>>,
    }

    impl Hotkey {
        pub fn status(&self) -> Status {
            *self.status.lock()
        }

        pub fn take_pressed(&self) -> bool {
            self.pressed.swap(false, Ordering::AcqRel)
        }

        /// Registers `want` (or nothing) if it is not what is registered.
        pub fn sync(&mut self, want: Option<&Shortcut>, ctx: &egui::Context) {
            if self.sent.as_ref().map(|s| s.as_ref()) == Some(want) {
                return;
            }
            let code = match want {
                Some(s) => match key_code(&s.key) {
                    Some(vk) => (modifiers(s), vk),
                    None => {
                        *self.status.lock() = Status::Unsupported;
                        self.send(0, 0, ctx);
                        self.sent = Some(want.cloned());
                        return;
                    }
                },
                None => (0, 0),
            };
            if want.is_none() && !self.started {
                *self.status.lock() = Status::None;
                self.sent = Some(None);
                return;
            }
            if self.send(code.0, code.1, ctx) {
                self.sent = Some(want.cloned());
            }
        }

        /// Hands (modifiers, key) to the thread, starting it first; false while it is not ready yet.
        fn send(&mut self, mods: u32, vk: u32, ctx: &egui::Context) -> bool {
            if !self.started {
                self.started = true;
                let (thread, pressed, status, ctx) = (self.thread.clone(), self.pressed.clone(), self.status.clone(), ctx.clone());
                let _ = std::thread::Builder::new().name("shortcut".into()).spawn(move || run(thread, pressed, status, ctx));
            }
            post(self.thread.load(Ordering::Acquire), mods, vk)
        }
    }

    #[cfg(windows)]
    fn post(thread: u32, mods: u32, vk: u32) -> bool {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
        // SAFETY: plain message post
        thread != 0 && unsafe { PostThreadMessageW(thread, WM_APP, WPARAM(mods as usize), LPARAM(vk as isize)) }.is_ok()
    }

    #[cfg(windows)]
    fn run(thread: Arc<AtomicU32>, pressed: Arc<AtomicBool>, status: Arc<Mutex<Status>>, ctx: egui::Context) {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
        use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, WM_APP, WM_HOTKEY};
        // SAFETY: Win32 calls on this thread's own message queue
        unsafe {
            let mut msg = MSG::default();
            // makes the queue, so that messages can be posted to it
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            thread.store(GetCurrentThreadId(), Ordering::Release);
            ctx.request_repaint();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    WM_HOTKEY => {
                        pressed.store(true, Ordering::Release);
                        ctx.request_repaint();
                    }
                    WM_APP => {
                        let _ = UnregisterHotKey(None, 1);
                        let vk = msg.lParam.0 as u32;
                        let st = if vk == 0 {
                            None
                        } else if RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(msg.wParam.0 as u32) | MOD_NOREPEAT, vk).is_ok() {
                            Some(Status::Active)
                        } else {
                            Some(Status::Taken)
                        };
                        // an unsupported key stays as it was said
                        let mut cur = status.lock();
                        *cur = match st {
                            Some(s) => s,
                            None if *cur == Status::Unsupported => Status::Unsupported,
                            None => Status::None,
                        };
                        drop(cur);
                        ctx.request_repaint();
                    }
                    _ => {}
                }
            }
        }
    }

    #[cfg(not(windows))]
    fn post(_thread: u32, _mods: u32, _vk: u32) -> bool {
        true
    }

    #[cfg(not(windows))]
    fn run(_thread: Arc<AtomicU32>, _pressed: Arc<AtomicBool>, status: Arc<Mutex<Status>>, _ctx: egui::Context) {
        *status.lock() = Status::Unsupported;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(rect: (i32, i32, i32, i32), scale: f32, primary: bool, name: &str) -> Display {
        Display { name: name.into(), rect, scale, primary }
    }

    #[test]
    fn the_overlay_goes_to_its_corner_of_its_display() {
        let d = display((0, 0, 2560, 1600), 1.5, true, r"\\.\DISPLAY1");
        let size = (300, 120);
        assert_eq!(place(OverlayCorner::TopLeft, &d, 16.0, size), (24, 24));
        assert_eq!(place(OverlayCorner::TopRight, &d, 16.0, size), (2560 - 24 - 300, 24));
        assert_eq!(place(OverlayCorner::BottomCenter, &d, 0.0, size), ((2560 - 300) / 2, 1600 - 120));
        // a second display to the left of the main one
        let left = display((-1920, 0, 0, 1080), 1.0, false, r"\\.\DISPLAY2");
        assert_eq!(place(OverlayCorner::BottomLeft, &left, 10.0, size), (-1910, 1080 - 10 - 120));
    }

    #[test]
    fn the_chosen_display_or_else_the_main_one() {
        let list = [display((-1920, 0, 0, 1080), 1.0, false, "B"), display((0, 0, 2560, 1600), 1.5, true, "A")];
        assert_eq!(pick(&list, "B").unwrap().name, "B");
        assert_eq!(pick(&list, "").unwrap().name, "A");
        assert_eq!(pick(&list, "gone").unwrap().name, "A");
        assert!(pick(&[], "A").is_none());
    }

    #[test]
    fn every_item_has_its_own_id_and_the_defaults_are_known() {
        for (i, a) in Item::ALL.iter().enumerate() {
            assert!(Item::ALL[i + 1..].iter().all(|b| a.id() != b.id()), "{}", a.id());
        }
        for id in crate::settings::OVERLAY_DEFAULT_ITEMS {
            assert!(Item::ALL.iter().any(|i| i.id() == id), "{id}");
        }
    }

    #[test]
    fn values_without_a_reading_are_a_dash_and_keep_their_width() {
        let live = Live::default();
        let f = Frame { live: &live, foreground: None, time: "14:05".into() };
        assert_eq!(value(Item::CpuTemp, &f), "     —");
        assert_eq!(value(Item::Fps, &f), "  —");
        assert_eq!(value(Item::Time, &f), "14:05");
        let mut live = Live { tick: 3, cpu_util: 7.0, mem_total: 32 << 30, mem_used: 12 << 30, ..Default::default() };
        live.battery.present = true;
        live.battery.rate_mw = Some(-8500);
        let r = fps::Reading { fps: 143.6, frame_ms: 6.96, low_1pct: Some(97.2) };
        let f = Frame { live: &live, foreground: Some(("game".into(), Some(r))), time: String::new() };
        assert_eq!(value(Item::CpuLoad, &f), "  7 %");
        assert_eq!(value(Item::RamUsed, &f), "12.0 / 32 GB");
        assert_eq!(value(Item::Fps, &f), "144");
        assert_eq!(value(Item::FrameTime, &f), " 7.0 ms");
        assert_eq!(value(Item::FpsLow, &f), " 1% 97");
        assert_eq!(value(Item::App, &f), "game");
        assert_eq!(value(Item::BatRate, &f), " −8.5 W");
    }

    #[test]
    fn shortcut_keys_map_to_windows_key_codes() {
        use hotkey::{key_code, modifiers};
        assert_eq!(key_code("O"), Some(0x4F));
        assert_eq!(key_code("7"), Some(0x37));
        assert_eq!(key_code("F10"), Some(0x79));
        assert_eq!(key_code("F12"), None);
        assert_eq!(key_code("F24"), Some(0x87));
        assert_eq!(key_code("PageDown"), Some(0x22));
        assert_eq!(key_code("Escape"), None);
        let s = crate::settings::Shortcut { ctrl: true, shift: true, alt: false, key: "O".into() };
        assert_eq!(modifiers(&s), 2 | 4);
    }
}
