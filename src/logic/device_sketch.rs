// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (views/DeviceSketch.cs, Services/HardwareArt.Computers.cs) © Paul Chirilă — unofficial Rust port.
//
//! The line drawing of the Benchmark page as data: this computer (a tower from the side, a laptop from below with the
//! cover off, an all-in-one seen through its panel, a mini PC with the lid off) in a 760 × 420 scene, its four
//! benchmarked parts and the point each callout line leaves from. Only what the inventory reports is drawn: the
//! fitted memory modules (the other slots empty), the M.2 drive and the drives in bays, the graphics card when there
//! is a dedicated one. The original's animation (fans, air, heat) and its optical drive are left out: Rigsight has no
//! data for them.

use crate::inventory::{GpuInfo, Inventory};
use egui::{Pos2, Rect, Vec2, pos2, vec2};

pub const SCENE_W: f32 = 760.0;
pub const SCENE_H: f32 = 420.0;

/// The benchmarked parts, with the original's indexes (also the index of `Model::anchor`).
pub const CPU: usize = 0;
pub const MEMORY: usize = 1;
pub const STORAGE: usize = 2;
pub const GRAPHICS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Desktop,
    Laptop,
    AllInOne,
    MiniPc,
}

/// How a shape is stroked: the main line, a thinner secondary line, the main line over the card colour, a faint
/// detail line, or the case outline over a slightly lighter fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sty {
    Line,
    Thin,
    Filled,
    Faint,
    Case,
}

#[derive(Clone, Debug)]
pub enum Shape {
    Shadow { center: Pos2, radius: Vec2 },
    Rect { rect: Rect, corner: f32 },
    Circle { center: Pos2, radius: f32 },
    /// A polyline; closed ones are convex, so they can be filled.
    Poly { points: Vec<Pos2>, closed: bool },
    Fan { center: Pos2, radius: f32 },
    /// A fan seen edge-on.
    EdgeFan { from: Pos2, to: Pos2 },
    Pipe { points: Vec<Pos2> },
    /// The activity light of the system drive.
    Led { center: Pos2 },
    /// The power light.
    Dot { center: Pos2, radius: f32 },
    /// A very faint reflection across the case, which gives the drawing some depth.
    Sheen { points: Vec<Pos2> },
}

#[derive(Clone, Debug)]
pub struct Op {
    pub shape: Shape,
    pub style: Sty,
    /// The benchmarked part this shape belongs to (coloured by its mark).
    pub part: Option<usize>,
    /// A stroke width other than the style's.
    pub width: Option<f32>,
    /// Only drawn with a dedicated graphics card.
    pub dgpu: bool,
    /// Drawn over the callout lines.
    pub front: bool,
}

#[derive(Clone, Debug)]
pub struct Model {
    /// Drawing units → scene: `p * scale + offset`.
    pub scale: f32,
    pub offset: Vec2,
    /// The drawing has a place for a dedicated graphics card.
    pub can_dgpu: bool,
    pub ops: Vec<Op>,
    /// Where each part's callout line starts (drawing units).
    pub anchor: [Pos2; 4],
    /// The height a part's line first goes to before it turns right through a free gap (drawing units).
    pub lane: [Option<f32>; 4],
}

impl Model {
    pub fn map(&self, p: Pos2) -> Pos2 {
        pos2(p.x * self.scale + self.offset.x, p.y * self.scale + self.offset.y)
    }

    /// The right edge of the drawing in the scene: where the callout lines turn towards their rows.
    pub fn right(&self) -> f32 {
        let right = |s: &Shape| match s {
            Shape::Rect { rect, .. } => rect.right(),
            Shape::Circle { center, radius } => center.x + radius,
            Shape::Poly { points, .. } => points.iter().map(|p| p.x).fold(0.0, f32::max),
            _ => 0.0,
        };
        self.ops.iter().map(|o| right(&o.shape)).fold(0.0, f32::max) * self.scale + self.offset.x
    }
}

/// What is fitted in this computer, so the drawing shows the real parts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hardware {
    pub ram_modules: usize,
    pub ram_slots: usize,
    /// A drive on the board (M.2 / NVMe).
    pub nvme: bool,
    /// The drives in bays, the system drive first: true = a hard disk (3.5" in a tower), false = a 2.5" drive.
    pub bay_drives: Vec<bool>,
    /// The tested drive is the one on the board (otherwise the first bay drive).
    pub system_on_nvme: bool,
    pub dedicated_gpu: bool,
}

impl Hardware {
    /// `letter` is the drive the benchmark writes to ("C:").
    pub fn of(inv: &Inventory, letter: &str) -> Hardware {
        let disks: Vec<_> = inv.disks.iter().filter(|d| is_internal(&d.bus, &d.kind)).collect();
        let on_board = |d: &&crate::inventory::DiskInfo| d.bus == "NVMe" || d.kind == "NVMe SSD";
        let sys = disks.iter().position(|d| d.partitions.iter().any(|p| p.letter.eq_ignore_ascii_case(letter))).unwrap_or(0);
        let mut bays: Vec<(bool, bool)> = disks.iter().enumerate().filter(|(_, d)| !on_board(*d)).map(|(i, d)| (i == sys, d.kind == "HDD")).collect();
        bays.sort_by_key(|(is_sys, _)| !is_sys);
        let modules = inv.memory.modules.len();
        Hardware {
            ram_modules: modules,
            ram_slots: modules.max(inv.memory.slots.unwrap_or(0) as usize),
            nvme: disks.iter().any(on_board),
            bay_drives: bays.into_iter().map(|(_, hdd)| hdd).collect(),
            system_on_nvme: disks.get(sys).is_some_and(on_board),
            dedicated_gpu: inv.gpus.iter().any(|g| !is_basic_driver(&g.name) && !is_integrated(&g.name)),
        }
    }

    /// The tested drive is drawn on the board: it is the M.2 drive, or there is no bay drive to point at.
    fn system_on_board(&self) -> bool {
        self.nvme && (self.system_on_nvme || self.bay_drives.is_empty())
    }
}

fn is_internal(bus: &str, kind: &str) -> bool {
    !matches!(bus, "USB" | "SD" | "MMC" | "Virtual" | "File-backed virtual") && !matches!(kind, "USB stick" | "External drive")
}

fn clean_name(name: &str) -> String {
    let mut s = name.to_string();
    for mark in ["(R)", "(r)", "(TM)", "(tm)", "(C)", "®", "™"] {
        s = s.replace(mark, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The graphics adapter worth naming: a separate card before graphics in the processor, then the one with the most
/// memory; Windows' fallback driver only when it is the only one.
pub fn main_gpu(inv: &Inventory) -> Option<&GpuInfo> {
    let rank = |g: &GpuInfo| (!is_basic_driver(&g.name), !is_integrated(&g.name), g.vram.unwrap_or(0));
    inv.gpus.iter().filter(|g| !g.name.trim().is_empty()).max_by_key(|g| rank(g))
}

/// Windows' fallback driver: it says nothing about the graphics hardware.
fn is_basic_driver(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("microsoft basic display") || l.contains("microsoft basic render") || l.contains("standard vga")
}

/// True for graphics that are part of the processor (Intel HD / UHD / Iris, Arc without a model number, Radeon
/// "Graphics" and the 700M series); Iris Xe MAX and the Arc A / B cards are separate chips. (Same rule as System Info.)
fn is_integrated(name: &str) -> bool {
    let n = clean_name(name).to_ascii_lowercase();
    let w: Vec<&str> = n.split_whitespace().collect();
    let pair = |a: &str, b: &str| w.windows(2).any(|p| p[0] == a && p[1] == b);
    if pair("xe", "max") {
        return false;
    }
    if pair("hd", "graphics") || pair("uhd", "graphics") || pair("intel", "graphics") || w.contains(&"iris") {
        return true;
    }
    if let Some(i) = w.iter().position(|x| *x == "arc") {
        let mut j = i + 1;
        if w.get(j) == Some(&"pro") {
            j += 1;
        }
        let model = w.get(j).is_some_and(|m| {
            let b = m.as_bytes();
            b.len() >= 4 && matches!(b[0], b'a' | b'b') && b[1..4].iter().all(u8::is_ascii_digit)
        });
        return !model;
    }
    if let Some(i) = w.iter().position(|x| *x == "radeon") {
        let next = w.get(i + 1).copied().unwrap_or("");
        if next == "graphics" {
            return true;
        }
        let series_m = next.len() == 4 && next.ends_with('m') && next[..3].chars().all(|c| c.is_ascii_digit());
        if series_m {
            return true;
        }
        let family = next.strip_prefix("vega").or_else(|| next.strip_prefix('r').filter(|r| r.starts_with(['3', '4', '5', '6', '7']))).is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()));
        if family {
            let mut j = i + 2;
            if w.get(j).is_some_and(|x| x.chars().all(|c| c.is_ascii_digit())) {
                j += 1;
            }
            return w.get(j) == Some(&"graphics");
        }
    }
    false
}

// ───────────────────────────── which drawing ─────────────────────────────

/// What the maker / model name says about the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Named {
    AllInOne,
    MiniPc,
    Ultrabook,
    Tablet,
}

fn named(name: &str) -> Option<Named> {
    let lower = name.to_ascii_lowercase();
    let w: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()).collect();
    let has = |x: &str| w.contains(&x);
    let pair = |a: &str, b: &[&str]| w.windows(2).any(|p| p[0] == a && b.contains(&p[1]));
    let digit_after = |word: &str, prefix: &str| word.strip_prefix(prefix).and_then(|r| r.chars().next()).is_some_and(|c| c.is_ascii_digit());
    let later = |a: &str, b: &str| w.iter().position(|x| *x == a).is_some_and(|i| w[i + 1..].contains(&b));
    if w.iter().any(|x| digit_after(x, "imac"))
        || w.windows(3).any(|t| t == ["all", "in", "one"])
        || has("allinone")
        || has("aio")
        || w.windows(2).any(|p| p[0] == "ideacentre" && digit_after(p[1], "a"))
        || has("eliteone")
        || has("proone")
        || pair("surface", &["studio"])
    {
        return Some(Named::AllInOne);
    }
    if pair("mac", &["mini"])
        || w.iter().any(|x| x.starts_with("macmini"))
        || has("nuc")
        || w.iter().any(|x| digit_after(x, "nuc"))
        || has("brix")
        || pair("mini", &["pc"])
        || has("minipc")
        || w.iter().any(|x| x.len() == 4 && x.starts_with("pn") && x[2..].chars().all(|c| c.is_ascii_digit()))
        || later("elitedesk", "mini")
        || later("prodesk", "mini")
        || later("thinkcentre", "tiny")
        || later("optiplex", "micro")
        || has("beelink")
        || has("minisforum")
    {
        return Some(Named::MiniPc);
    }
    if w.iter().any(|x| x.starts_with("macbook"))
        || pair("xps", &["13", "15"])
        || has("xps13")
        || has("xps15")
        || has("zenbook")
        || has("spectre")
        || pair("lg", &["gram"])
        || pair("surface", &["laptop"])
        || pair("thinkpad", &["x1"])
        || has("ultrabook")
    {
        return Some(Named::Ultrabook);
    }
    if pair("surface", &["pro", "go"]) || has("ipad") || has("tablet") {
        return Some(Named::Tablet);
    }
    None
}

fn kind_of(n: Named) -> Kind {
    match n {
        Named::AllInOne => Kind::AllInOne,
        Named::MiniPc => Kind::MiniPc,
        Named::Ultrabook | Named::Tablet => Kind::Laptop,
    }
}

/// The drawing for this computer: the case type the firmware reports (`Inventory::system.chassis`), corrected by the
/// model name where the firmware is vague; a battery means a laptop. None when nothing says what it is.
pub fn kind_for(chassis: &str, laptop: bool, maker_model: &str) -> Option<Kind> {
    let by_name = named(maker_model);
    let vague = matches!(chassis, "" | "Desktop");
    if let Some(n) = by_name {
        if vague || matches!(n, Named::AllInOne | Named::MiniPc | Named::Ultrabook) {
            return Some(kind_of(n));
        }
    }
    match chassis {
        "All-in-one" => Some(Kind::AllInOne),
        "Portable" | "Laptop" | "Notebook" | "Sub-notebook" | "Convertible" | "Tablet" | "Detachable" => Some(Kind::Laptop),
        "Mini PC" | "Stick PC" | "Sealed-case PC" => Some(Kind::MiniPc),
        "" => laptop.then_some(Kind::Laptop),
        _ if laptop => Some(Kind::Laptop),
        _ => Some(Kind::Desktop),
    }
}

// ───────────────────────────── SVG paths ─────────────────────────────

/// The subpaths of an SVG path (M, L, H, V, C, Q and Z, absolute or relative), curves flattened; true = closed.
pub fn parse_path(d: &str) -> Vec<(Vec<Pos2>, bool)> {
    let mut tokens: Vec<Result<char, f32>> = Vec::new();
    let mut num = String::new();
    let flush = |num: &mut String, tokens: &mut Vec<Result<char, f32>>| {
        if let Ok(v) = num.parse::<f32>() {
            tokens.push(Err(v));
        }
        num.clear();
    };
    for c in d.chars() {
        if c.is_ascii_alphabetic() {
            flush(&mut num, &mut tokens);
            tokens.push(Ok(c));
        } else if c == '-' && !num.is_empty() || c == ' ' || c == ',' {
            flush(&mut num, &mut tokens);
            if c == '-' {
                num.push(c);
            }
        } else {
            num.push(c);
        }
    }
    flush(&mut num, &mut tokens);

    let mut out: Vec<(Vec<Pos2>, bool)> = Vec::new();
    let mut cur: Vec<Pos2> = Vec::new();
    let mut at = Pos2::ZERO;
    let mut cmd = 'M';
    let mut i = 0;
    let take = |i: &mut usize| -> f32 {
        let v = match tokens.get(*i) {
            Some(Err(v)) => *v,
            _ => 0.0,
        };
        *i += 1;
        v
    };
    while i < tokens.len() {
        if let Ok(c) = tokens[i] {
            cmd = c;
            i += 1;
            if c.eq_ignore_ascii_case(&'z') {
                if cur.len() > 1 {
                    if let Some(first) = cur.first().copied() {
                        at = first;
                    }
                    out.push((std::mem::take(&mut cur), true));
                }
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let base = if rel { at.to_vec2() } else { Vec2::ZERO };
        match cmd.to_ascii_uppercase() {
            'M' => {
                if cur.len() > 1 {
                    out.push((std::mem::take(&mut cur), false));
                }
                cur.clear();
                at = pos2(take(&mut i), take(&mut i)) + base;
                cur.push(at);
                // further pairs after a move are lines
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                at = pos2(take(&mut i), take(&mut i)) + base;
                cur.push(at);
            }
            'H' => {
                let x = take(&mut i);
                at.x = if rel { at.x + x } else { x };
                cur.push(at);
            }
            'V' => {
                let y = take(&mut i);
                at.y = if rel { at.y + y } else { y };
                cur.push(at);
            }
            'C' => {
                let c1 = pos2(take(&mut i), take(&mut i)) + base;
                let c2 = pos2(take(&mut i), take(&mut i)) + base;
                let end = pos2(take(&mut i), take(&mut i)) + base;
                cur.extend(cubic(at, c1, c2, end, 16));
                at = end;
            }
            'Q' => {
                let c1 = pos2(take(&mut i), take(&mut i)) + base;
                let end = pos2(take(&mut i), take(&mut i)) + base;
                cur.extend(quad(at, c1, end, 10));
                at = end;
            }
            _ => i += 1,
        }
    }
    if cur.len() > 1 {
        out.push((cur, false));
    }
    out
}

/// The points after `a` on a cubic Bézier curve.
fn cubic(a: Pos2, b: Pos2, c: Pos2, d: Pos2, n: usize) -> Vec<Pos2> {
    (1..=n)
        .map(|k| {
            let t = k as f32 / n as f32;
            let u = 1.0 - t;
            (a.to_vec2() * u * u * u + b.to_vec2() * 3.0 * u * u * t + c.to_vec2() * 3.0 * u * t * t + d.to_vec2() * t * t * t).to_pos2()
        })
        .collect()
}

/// The points after `a` on a quadratic Bézier curve.
pub fn quad(a: Pos2, b: Pos2, c: Pos2, n: usize) -> Vec<Pos2> {
    (1..=n)
        .map(|k| {
            let t = k as f32 / n as f32;
            let u = 1.0 - t;
            (a.to_vec2() * u * u + b.to_vec2() * 2.0 * u * t + c.to_vec2() * t * t).to_pos2()
        })
        .collect()
}

// ───────────────────────────── the builder ─────────────────────────────

struct Builder {
    m: Model,
    dgpu: bool,
    front: bool,
}

impl Builder {
    fn new(scale: f32, offset: Vec2, can_dgpu: bool) -> Builder {
        Builder { m: Model { scale, offset, can_dgpu, ops: Vec::new(), anchor: [Pos2::ZERO; 4], lane: [None; 4] }, dgpu: false, front: false }
    }

    fn add(&mut self, shape: Shape, style: Sty, part: Option<usize>, width: Option<f32>) {
        self.m.ops.push(Op { shape, style, part, width, dgpu: self.dgpu, front: self.front });
    }

    fn rect_full(&mut self, x: f32, y: f32, w: f32, h: f32, corner: f32, style: Sty, part: Option<usize>, width: Option<f32>) {
        self.add(Shape::Rect { rect: Rect::from_min_size(pos2(x, y), vec2(w, h)), corner }, style, part, width);
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, corner: f32) {
        self.rect_full(x, y, w, h, corner, Sty::Line, None, None);
    }

    fn rect_s(&mut self, x: f32, y: f32, w: f32, h: f32, corner: f32, style: Sty) {
        self.rect_full(x, y, w, h, corner, style, None, None);
    }

    fn part(&mut self, x: f32, y: f32, w: f32, h: f32, corner: f32, part: Option<usize>) {
        self.rect_full(x, y, w, h, corner, Sty::Line, part, None);
    }

    fn circ(&mut self, cx: f32, cy: f32, r: f32, style: Sty) {
        self.add(Shape::Circle { center: pos2(cx, cy), radius: r }, style, None, None);
    }

    fn shadow(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
        self.add(Shape::Shadow { center: pos2(cx, cy), radius: vec2(rx, ry) }, Sty::Faint, None, None);
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, style: Sty) {
        self.add(Shape::Poly { points: vec![pos2(x1, y1), pos2(x2, y2)], closed: false }, style, None, None);
    }

    fn path_full(&mut self, d: &str, style: Sty, width: Option<f32>) {
        for (points, closed) in parse_path(d) {
            self.add(Shape::Poly { points, closed }, style, None, width);
        }
    }

    fn path(&mut self, d: &str, style: Sty) {
        self.path_full(d, style, None);
    }

    fn fan(&mut self, cx: f32, cy: f32, r: f32, part: usize) {
        self.add(Shape::Fan { center: pos2(cx, cy), radius: r }, Sty::Line, Some(part), None);
    }

    fn edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        self.add(Shape::EdgeFan { from: pos2(x1, y1), to: pos2(x2, y2) }, Sty::Thin, None, None);
    }

    fn pipe(&mut self, d: &str, part: usize) {
        for (points, _) in parse_path(d) {
            self.add(Shape::Pipe { points }, Sty::Line, Some(part), None);
        }
    }

    fn led(&mut self, x: f32, y: f32) {
        self.add(Shape::Led { center: pos2(x, y) }, Sty::Line, Some(STORAGE), None);
    }

    fn dot(&mut self, x: f32, y: f32, r: f32) {
        self.add(Shape::Dot { center: pos2(x, y), radius: r }, Sty::Line, None, None);
    }

    fn sheen(&mut self, d: &str) {
        for (points, _) in parse_path(d) {
            self.add(Shape::Sheen { points }, Sty::Faint, None, None);
        }
    }

    fn fins(&mut self, x0: f32, step: f32, n: usize, y1: f32, y2: f32) {
        for i in 0..n {
            let x = x0 + i as f32 * step;
            self.line(x, y1, x, y2, Sty::Faint);
        }
    }

    /// The faint housing of a blower fan, open at the top towards the fin stack it blows through.
    fn blower(&mut self, cx: f32, cy: f32, x1: f32, x2: f32, fin_y: f32) {
        let r = (x2 - x1) / 2.0;
        let mut points = vec![pos2(x1, fin_y), pos2(x1, cy)];
        points.extend((1..=24).map(|k| {
            let a = std::f32::consts::PI * (1.0 - k as f32 / 24.0);
            pos2(cx + r * a.cos(), cy + r * a.sin())
        }));
        points.push(pos2(x2, fin_y));
        self.add(Shape::Poly { points, closed: false }, Sty::Faint, None, None);
    }

    fn empty_slot(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.rect_s(x, y, w, h, 1.5, Sty::Faint);
    }

    fn screw(&mut self, x: f32, y: f32) {
        self.circ(x, y, 1.7, Sty::Faint);
    }

    fn speaker(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.rect_s(x, y, w, h, 6.0, Sty::Thin);
        let r = w.min(h) * 0.32;
        let n = if h > w * 2.0 { 2 } else { 1 };
        for i in 0..n {
            let cy = if n == 1 { y + h / 2.0 } else { y + h * if i == 0 { 0.28 } else { 0.72 } };
            self.circ(x + w / 2.0, cy, r, Sty::Faint);
            self.circ(x + w / 2.0, cy, r * 0.32, Sty::Faint);
        }
    }

    /// A 3.5" hard disk from the side in its bay, or a 2.5" drive in a sled.
    fn bay_drive(&mut self, x: f32, y: f32, w: f32, h: f32, hdd: bool, part: Option<usize>) {
        if hdd {
            self.part(x, y, w, h, 2.0, part);
            self.circ(x + w - h * 0.9, y + h / 2.0, h * 0.32, Sty::Faint);
            self.rect_s(x + 6.0, y + h / 2.0 - 2.0, w * 0.35, 4.0, 1.0, Sty::Faint);
        } else {
            self.rect_s(x, y, w, h, 2.0, Sty::Faint);
            self.part(x + 4.0, y + 3.0, w * 0.66, h - 6.0, 1.5, part);
            self.rect_s(x + 9.0, y + h / 2.0 - 2.0, w * 0.3, 4.0, 1.0, Sty::Faint);
        }
        self.rect_s(x - 4.0, y + h / 2.0 - 3.0, 4.0, 6.0, 1.0, Sty::Thin);
    }

    /// A 2.5" drive from above: its label and connector.
    fn drive25(&mut self, x: f32, y: f32, w: f32, h: f32, part: Option<usize>) {
        self.rect_full(x, y, w, h, 3.0, Sty::Line, part, None);
        if h > w {
            self.rect_s(x + 6.0, y + 8.0, w - 12.0, h * 0.4, 1.5, Sty::Faint);
            self.rect_s(x + w * 0.22, y + h - 6.0, w * 0.56, 4.0, 1.0, Sty::Thin);
        } else {
            self.rect_s(x + 8.0, y + 6.0, w * 0.4, h - 12.0, 1.5, Sty::Faint);
            self.rect_s(x + w - 6.0, y + h * 0.22, 4.0, h * 0.56, 1.0, Sty::Thin);
        }
        self.screw(x + 4.0, y + 4.0);
        self.screw(x + w - 4.0, y + 4.0);
        self.screw(x + 4.0, y + h - 4.0);
        self.screw(x + w - 4.0, y + h - 4.0);
    }

    /// The square memory chips on a module, down its length or along it.
    fn chips(&mut self, x: f32, y: f32, w: f32, h: f32, n: usize, vertical: bool) {
        let nf = n as f32;
        for i in 0..n {
            let fi = i as f32;
            if vertical {
                let c = w * 0.56;
                self.rect_s(x + (w - c) / 2.0, y + 6.0 + fi * (h - 12.0) / nf + ((h - 12.0) / nf - c) / 2.0, c, c, 0.6, Sty::Faint);
            } else {
                let c = ((w - 10.0) / nf - 4.0).min(h * 0.55);
                self.rect_s(x + 5.0 + fi * (w - 10.0) / nf + ((w - 10.0) / nf - 4.0 - c) / 2.0, y + (h - c) / 2.0, c, c, 0.8, Sty::Faint);
            }
        }
    }

    /// Two stacked slots (laptop, all-in-one, mini PC): the fitted modules, the rest empty.
    fn two_slots(&mut self, x: f32, y: f32, w: f32, h: f32, step: f32, modules: usize) {
        for i in 0..2 {
            let yy = y + i as f32 * step;
            if i < modules.min(2) {
                self.part(x, yy, w, h, 2.0, Some(MEMORY));
                self.chips(x, yy, w, h, 4, false);
            } else {
                self.empty_slot(x, yy, w, h);
            }
        }
    }

    /// An M.2 2280 drive (two chips and the controller) or its empty slot.
    fn m2(&mut self, x: f32, y: f32, w: f32, h: f32, fitted: bool, tested: bool, chips: [(f32, f32, f32); 3]) {
        if fitted {
            self.part(x, y, w, h, 2.5, tested.then_some(STORAGE));
            for (cx, cy, c) in chips {
                self.rect_s(cx, cy, c, c, 0.8, Sty::Faint);
            }
        } else {
            self.rect_s(x, y, w, h, 2.5, Sty::Faint);
        }
    }
}

/// The drawing of `kind` with the parts in `hw`.
pub fn build(kind: Kind, hw: &Hardware) -> Model {
    match kind {
        Kind::Desktop => desktop(hw),
        Kind::Laptop => laptop(hw),
        Kind::AllInOne => all_in_one(hw),
        Kind::MiniPc => mini_pc(hw),
    }
}

/// A tower from the side with the glass panel off: rear exhaust, processor cooler, 2 or 4 memory slots, the graphics
/// card, the M.2 drive, the power supply and the drive cage at the bottom, front intake fans.
fn desktop(hw: &Hardware) -> Model {
    let mut b = Builder::new(1.0, vec2(-30.0, 0.0), true);
    b.shadow(270.0, 414.0, 175.0, 7.0);
    b.rect_full(120.0, 22.0, 300.0, 378.0, 12.0, Sty::Case, None, Some(2.2));
    b.rect_s(132.0, 34.0, 268.0, 354.0, 7.0, Sty::Thin);
    b.sheen("M176 34 H246 L166 388 H132 V246 Z");
    b.rect(134.0, 400.0, 30.0, 6.0, 2.0);
    b.rect(376.0, 400.0, 30.0, 6.0, 2.0);
    b.line(408.0, 34.0, 408.0, 388.0, Sty::Thin);
    b.rect(372.0, 17.0, 22.0, 5.0, 2.0);
    b.dot(383.0, 19.5, 1.6);
    b.rect(134.0, 44.0, 12.0, 80.0, 2.0);
    b.edge(140.0, 47.0, 140.0, 121.0);
    b.rect_s(152.0, 44.0, 204.0, 252.0, 4.0, Sty::Thin);
    b.path("M162 54 h80 v12 h-66 v52 h-14 z", Sty::Thin);
    for (x, y) in [(157.0, 49.0), (157.0, 291.0), (351.0, 291.0), (254.0, 291.0), (351.0, 104.0)] {
        b.screw(x, y);
    }
    b.rect_s(196.0, 46.0, 16.0, 6.0, 1.5, Sty::Thin);
    // two modules in a 4-slot board go in the 2nd and 4th slot
    let four = hw.ram_slots >= 4;
    let slot_x: &[f32] = if four { &[270.0, 282.0, 294.0, 306.0] } else { &[282.0, 306.0] };
    let order: &[usize] = if four { &[1, 3, 0, 2] } else { &[0, 1] };
    let mut filled = vec![false; slot_x.len()];
    for &s in order.iter().take(hw.ram_modules.min(slot_x.len())) {
        filled[s] = true;
    }
    let mut ram_right: f32 = 0.0;
    for (i, &x) in slot_x.iter().enumerate() {
        if filled[i] {
            b.part(x, 68.0, 7.0, 104.0, 1.5, Some(MEMORY));
            b.chips(x, 68.0, 7.0, 104.0, 6, true);
            ram_right = ram_right.max(x + 7.0);
        } else {
            b.empty_slot(x + 1.5, 70.0, 4.0, 100.0);
        }
    }
    b.rect_s(338.0, 110.0, 9.0, 40.0, 1.5, Sty::Thin);
    b.part(178.0, 92.0, 72.0, 72.0, 6.0, Some(CPU));
    b.fan(214.0, 128.0, 28.0, CPU);
    for (x, y) in [(184.0, 98.0), (244.0, 98.0), (184.0, 158.0), (244.0, 158.0)] {
        b.circ(x, y, 1.6, Sty::Faint);
    }
    b.line(162.0, 200.0, 336.0, 200.0, Sty::Thin);
    b.line(162.0, 246.0, 300.0, 246.0, Sty::Thin);
    b.dgpu = true;
    b.part(146.0, 190.0, 228.0, 34.0, 5.0, Some(GRAPHICS));
    b.rect_s(146.0, 186.0, 228.0, 4.0, 1.5, Sty::Thin);
    b.rect_s(334.0, 180.0, 18.0, 6.0, 1.5, Sty::Thin);
    b.line(158.0, 207.0, 250.0, 207.0, Sty::Thin);
    b.edge(170.0, 228.0, 236.0, 228.0);
    b.edge(262.0, 228.0, 328.0, 228.0);
    b.dgpu = false;
    b.rect_s(290.0, 254.0, 40.0, 30.0, 4.0, Sty::Thin);
    let sys_m2 = hw.system_on_board();
    b.m2(180.0, 254.0, 68.0, 19.0, hw.nvme, sys_m2, [(186.0, 258.5, 10.0), (200.0, 258.5, 10.0), (215.0, 259.5, 8.0)]);
    b.screw(244.0, 263.5);
    if sys_m2 {
        b.led(236.0, 263.5);
    }
    b.path("M132 304 H400", Sty::Thin);
    b.rect(136.0, 318.0, 128.0, 58.0, 4.0);
    b.fins(150.0, 8.0, 13, 326.0, 368.0);
    b.edge(154.0, 380.0, 246.0, 380.0);
    b.rect_s(150.0, 376.0, 100.0, 8.0, 2.0, Sty::Thin);
    // the drive cage: up to 3 drives, 3.5" disks fill a bay, 2.5" drives sit in a sled
    b.rect_s(294.0, 310.0, 102.0, 74.0, 4.0, Sty::Faint);
    let mut bay_anchor = pos2(392.0, 324.0);
    for (i, &hdd) in hw.bay_drives.iter().take(3).enumerate() {
        let y = 314.0 + i as f32 * 23.0;
        let tested = !sys_m2 && i == 0;
        b.bay_drive(300.0, y, 90.0, 19.0, hdd, tested.then_some(STORAGE));
        if tested {
            b.led(if hdd { 384.0 } else { 358.0 }, y + 9.5);
            bay_anchor = pos2(if hdd { 390.0 } else { 363.4 }, y + 9.5);
        }
    }
    b.front = true;
    b.rect_s(390.0, 56.0, 12.0, 80.0, 2.0, Sty::Filled);
    b.rect_s(390.0, 150.0, 12.0, 80.0, 2.0, Sty::Filled);
    b.edge(396.0, 59.0, 396.0, 133.0);
    b.edge(396.0, 153.0, 396.0, 227.0);
    b.m.anchor[CPU] = pos2(214.0, 92.0);
    b.m.lane[CPU] = Some(49.0);
    b.m.anchor[MEMORY] = pos2(if ram_right > 0.0 { ram_right } else { 313.0 }, 120.0);
    b.m.anchor[STORAGE] = if sys_m2 || hw.bay_drives.is_empty() { pos2(248.0, 263.5) } else { bay_anchor };
    b.m.anchor[GRAPHICS] = pos2(374.0, 207.0);
    b.m
}

/// A 15.6" laptop from below with the cover off: blowers and fin stacks at the rear, heat pipes, two memory slots, the
/// M.2 drive, the Wi-Fi card, the battery and — when fitted — the 2.5" bay.
fn laptop(hw: &Hardware) -> Model {
    let mut b = Builder::new(0.85, vec2(-40.0, 39.0), true);
    b.shadow(300.0, 372.0, 225.0, 8.0);
    b.rect_s(90.0, 46.0, 420.0, 16.0, 6.0, Sty::Thin);
    b.rect_full(90.0, 62.0, 420.0, 292.0, 16.0, Sty::Case, None, Some(2.2));
    b.rect_s(98.0, 70.0, 404.0, 276.0, 11.0, Sty::Thin);
    b.sheen("M150 70 H226 L156 346 H98 V250 Z");
    b.rect_s(204.0, 62.0, 26.0, 8.0, 2.0, Sty::Thin);
    b.rect_s(370.0, 62.0, 26.0, 8.0, 2.0, Sty::Thin);
    b.rect_s(114.0, 72.0, 72.0, 12.0, 2.0, Sty::Thin);
    b.fins(120.0, 8.0, 8, 73.0, 83.0);
    b.dgpu = true;
    b.rect_s(414.0, 72.0, 72.0, 12.0, 2.0, Sty::Thin);
    b.fins(420.0, 8.0, 8, 73.0, 83.0);
    b.dgpu = false;
    b.path("M104 92 H496 V214 H404 V232 H196 V214 H104 Z", Sty::Thin);
    b.blower(150.0, 124.0, 114.0, 186.0, 84.0);
    b.fan(150.0, 124.0, 30.0, CPU);
    b.dgpu = true;
    b.blower(450.0, 124.0, 414.0, 486.0, 84.0);
    b.fan(450.0, 124.0, 30.0, GRAPHICS);
    b.dgpu = false;
    b.part(238.0, 120.0, 30.0, 30.0, 2.0, Some(CPU));
    b.rect_s(246.0, 128.0, 14.0, 14.0, 1.0, Sty::Thin);
    b.dgpu = true;
    b.part(328.0, 116.0, 36.0, 36.0, 2.0, Some(GRAPHICS));
    b.rect_s(337.0, 125.0, 18.0, 18.0, 1.0, Sty::Thin);
    for (x, y) in [(312.0, 112.0), (312.0, 140.0), (370.0, 112.0), (370.0, 140.0)] {
        b.rect_s(x, y, 12.0, 14.0, 1.0, Sty::Thin);
    }
    b.dgpu = false;
    b.pipe("M238 128 C222 124 210 77 190 77 H122", CPU);
    b.pipe("M238 142 C216 138 204 81 190 81 H122", CPU);
    b.dgpu = true;
    b.pipe("M364 128 C382 124 394 77 410 77 H478", GRAPHICS);
    b.pipe("M364 142 C388 138 400 81 410 81 H478", GRAPHICS);
    b.dgpu = false;
    b.two_slots(206.0, 158.0, 82.0, 30.0, 34.0, hw.ram_modules);
    // the coin battery of the clock
    b.circ(302.0, 178.0, 8.0, Sty::Thin);
    b.circ(302.0, 178.0, 5.0, Sty::Faint);
    let bay = !hw.bay_drives.is_empty();
    let sys_m2 = hw.system_on_board();
    b.m2(314.0, 196.0, 80.0, 24.0, hw.nvme, sys_m2, [(321.0, 202.0, 12.0), (337.0, 202.0, 12.0), (354.0, 203.0, 10.0)]);
    b.screw(389.0, 208.0);
    if sys_m2 {
        b.led(380.0, 208.0);
    }
    // the Wi-Fi card with its two antenna wires
    b.rect(160.0, 172.0, 32.0, 36.0, 2.0);
    b.rect_s(166.0, 186.0, 12.0, 12.0, 0.8, Sty::Faint);
    b.circ(167.0, 178.0, 2.4, Sty::Thin);
    b.circ(184.0, 178.0, 2.4, Sty::Thin);
    b.screw(176.0, 204.0);
    b.path("M167 178 C152 172 130 170 108 168", Sty::Faint);
    b.path("M184 178 C170 186 136 186 108 184", Sty::Faint);
    // bottom row: [2.5" bay] [battery] [speaker]
    let (mut left, right) = (138.0, 462.0);
    if bay {
        b.drive25(108.0, 248.0, 80.0, 88.0, (!sys_m2).then_some(STORAGE));
        if !sys_m2 {
            b.led(180.0, 256.0);
        }
        left = 198.0;
    } else {
        b.speaker(104.0, 250.0, 26.0, 80.0);
    }
    b.speaker(470.0, 250.0, 26.0, 80.0);
    b.rect(left, 246.0, right - left, 92.0, 7.0);
    for i in 1..4 {
        let x = left + (right - left) * i as f32 / 4.0;
        b.line(x, 250.0, x, 334.0, Sty::Thin);
    }
    b.rect_s((left + right) / 2.0 - 18.0, 232.0, 36.0, 9.0, 2.0, Sty::Thin);
    b.m.anchor[CPU] = pos2(253.0, 116.0);
    b.m.lane[CPU] = Some(101.0);
    b.m.anchor[MEMORY] = pos2(288.0, 173.0);
    if sys_m2 || !bay {
        b.m.anchor[STORAGE] = pos2(394.0, 208.0);
    } else {
        b.m.anchor[STORAGE] = pos2(188.0, 262.0);
        b.m.lane[STORAGE] = Some(243.5);
    }
    b.m.anchor[GRAPHICS] = pos2(346.0, 152.0);
    b.m.lane[GRAPHICS] = Some(161.0);
    b.m
}

/// A 24" all-in-one from the front, the parts behind the panel drawn through it: the fin stack under the top vent with
/// the blower under it, the board, the power board and — when fitted — the 2.5" drive.
fn all_in_one(hw: &Hardware) -> Model {
    let mut b = Builder::new(0.82, vec2(-26.0, 41.0), false);
    b.shadow(300.0, 414.0, 140.0, 8.0);
    b.path("M282 324 L269 398 H331 L318 324 Z", Sty::Line);
    b.rect(216.0, 398.0, 168.0, 10.0, 5.0);
    b.rect_full(80.0, 24.0, 440.0, 300.0, 12.0, Sty::Case, None, Some(2.2));
    b.rect_s(90.0, 34.0, 420.0, 246.0, 3.0, Sty::Thin);
    b.sheen("M160 34 H262 L176 280 H90 V196 Z");
    b.circ(300.0, 29.0, 2.0, Sty::Thin);
    b.dot(490.0, 302.0, 2.0);
    for i in 0..22 {
        let dx = i as f32 * 4.0;
        b.circ(112.0 + dx, 302.0, 0.9, Sty::Thin);
        b.circ(400.0 + dx, 302.0, 0.9, Sty::Thin);
    }
    b.rect_s(312.0, 37.0, 72.0, 14.0, 2.0, Sty::Thin);
    b.fins(318.0, 8.0, 9, 38.0, 50.0);
    b.blower(348.0, 86.0, 312.0, 384.0, 51.0);
    b.fan(348.0, 86.0, 30.0, CPU);
    b.path("M190 140 H420 V272 H190 Z", Sty::Thin);
    b.pipe("M268 180 C264 112 282 42 308 42 H380", CPU);
    b.pipe("M282 180 C280 120 294 46 308 46 H380", CPU);
    b.part(260.0, 180.0, 32.0, 32.0, 2.0, Some(CPU));
    b.rect_s(268.0, 188.0, 16.0, 16.0, 1.0, Sty::Thin);
    b.two_slots(318.0, 160.0, 82.0, 35.0, 40.0, hw.ram_modules);
    let bay = !hw.bay_drives.is_empty();
    let sys_m2 = hw.system_on_board();
    b.m2(212.0, 237.0, 80.0, 24.0, hw.nvme, sys_m2, [(219.0, 243.0, 12.0), (235.0, 243.0, 12.0), (252.0, 244.0, 10.0)]);
    b.screw(287.0, 249.0);
    if sys_m2 {
        b.led(278.0, 249.0);
    }
    b.rect_s(318.0, 244.0, 26.0, 22.0, 2.0, Sty::Thin);
    // the power board: transformer with its windings, two capacitors, a heatsink, the plugs
    b.rect(104.0, 140.0, 72.0, 128.0, 4.0);
    b.rect_s(114.0, 150.0, 30.0, 28.0, 2.0, Sty::Thin);
    for y in [157.0, 164.0, 171.0] {
        b.line(117.0, y, 141.0, y, Sty::Faint);
    }
    for y in [156.0, 176.0] {
        b.circ(159.0, y, 7.0, Sty::Thin);
        b.circ(159.0, y, 3.0, Sty::Faint);
    }
    b.rect_s(114.0, 192.0, 52.0, 22.0, 2.0, Sty::Thin);
    b.fins(119.0, 6.0, 8, 194.0, 212.0);
    b.rect_s(114.0, 240.0, 18.0, 16.0, 2.0, Sty::Thin);
    b.rect_s(148.0, 242.0, 18.0, 12.0, 2.0, Sty::Thin);
    for (x, y) in [(109.0, 145.0), (171.0, 145.0), (109.0, 263.0), (171.0, 263.0)] {
        b.screw(x, y);
    }
    if bay {
        b.drive25(438.0, 150.0, 54.0, 78.0, (!sys_m2).then_some(STORAGE));
        if !sys_m2 {
            b.led(465.0, 220.0);
        }
    }
    b.m.anchor[CPU] = pos2(289.0, 180.0);
    b.m.lane[CPU] = Some(144.0);
    b.m.anchor[MEMORY] = pos2(400.0, 178.0);
    b.m.anchor[STORAGE] = if sys_m2 || !bay { pos2(292.0, 249.0) } else { pos2(492.0, 189.0) };
    b.m.anchor[GRAPHICS] = b.m.anchor[CPU];
    b.m
}

/// A mini PC from the front and above, lid off: the fin stack at the rear with the blower in front of it, two memory
/// slots, the M.2 drive, the ports in front and — when fitted — the 2.5" drive.
fn mini_pc(hw: &Hardware) -> Model {
    let mut b = Builder::new(1.0, vec2(-70.0, 3.0), false);
    b.shadow(300.0, 372.0, 160.0, 9.0);
    b.path_full("M180 92 Q180 80 192 80 H408 Q420 80 420 92 V300 H180 Z", Sty::Case, Some(2.2));
    b.rect_s(190.0, 90.0, 220.0, 204.0, 8.0, Sty::Thin);
    b.sheen("M214 90 H262 L222 294 H190 V210 Z");
    b.path_full("M180 300 H420 V348 Q420 358 410 358 H190 Q180 358 180 348 Z", Sty::Filled, Some(2.2));
    b.rect(204.0, 322.0, 22.0, 10.0, 2.0);
    b.rect(234.0, 322.0, 22.0, 10.0, 2.0);
    b.rect(266.0, 323.0, 14.0, 7.0, 3.5);
    b.circ(294.0, 327.0, 4.0, Sty::Line);
    b.circ(394.0, 327.0, 7.0, Sty::Line);
    b.dot(394.0, 327.0, 2.2);
    b.rect_s(200.0, 84.0, 80.0, 8.0, 2.0, Sty::Thin);
    b.rect_s(204.0, 94.0, 72.0, 14.0, 2.0, Sty::Thin);
    b.fins(210.0, 8.0, 8, 95.0, 107.0);
    b.blower(240.0, 146.0, 204.0, 276.0, 108.0);
    b.fan(240.0, 146.0, 30.0, CPU);
    b.pipe("M300 168 C302 128 296 98 280 98 H212", CPU);
    b.pipe("M312 168 C314 124 306 102 280 102 H212", CPU);
    b.part(288.0, 168.0, 36.0, 36.0, 2.0, Some(CPU));
    b.rect_s(297.0, 177.0, 18.0, 18.0, 1.0, Sty::Thin);
    b.two_slots(202.0, 212.0, 110.0, 30.0, 36.0, hw.ram_modules);
    let bay = !hw.bay_drives.is_empty();
    let sys_m2 = hw.system_on_board();
    let m2h = if bay { 76.0 } else { 150.0 };
    b.m2(352.0, 130.0, 34.0, m2h, hw.nvme, sys_m2, [(363.0, 138.0, 12.0), (363.0, 154.0, 12.0), (364.0, 170.0, 10.0)]);
    if hw.nvme {
        b.screw(369.0, 130.0 + m2h - 4.0);
    }
    if sys_m2 {
        b.led(369.0, 130.0 + m2h - 14.0);
    }
    if bay {
        b.drive25(336.0, 214.0, 66.0, 68.0, (!sys_m2).then_some(STORAGE));
        if !sys_m2 {
            b.led(394.0, 222.0);
        }
    }
    b.m.anchor[CPU] = pos2(320.0, 168.0);
    b.m.lane[CPU] = Some(121.0);
    b.m.anchor[MEMORY] = pos2(312.0, 263.0);
    b.m.lane[MEMORY] = Some(287.0);
    b.m.anchor[STORAGE] = if sys_m2 || !bay { pos2(386.0, if bay { 180.0 } else { 210.0 }) } else { pos2(402.0, 248.0) };
    b.m.anchor[GRAPHICS] = b.m.anchor[CPU];
    b.m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{DiskInfo, GpuInfo, PartitionInfo, RamModule};

    fn close(a: Pos2, b: Pos2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn paths_absolute_relative_and_closed() {
        let p = parse_path("M10 20 h30 v5 h-30 z");
        assert_eq!(p.len(), 1);
        let (pts, closed) = &p[0];
        assert!(*closed);
        let want = [pos2(10.0, 20.0), pos2(40.0, 20.0), pos2(40.0, 25.0), pos2(10.0, 25.0)];
        assert_eq!(pts.len(), want.len());
        assert!(pts.iter().zip(want).all(|(a, b)| close(*a, b)));

        let p = parse_path("M1,2 L3,4 H7 V-1");
        assert!(!p[0].1);
        assert!(close(p[0].0[3], pos2(7.0, -1.0)));
    }

    #[test]
    fn curves_end_where_they_should() {
        let p = parse_path("M0 0 C0 8 8 8 8 0");
        let pts = &p[0].0;
        assert!(close(pts[0], pos2(0.0, 0.0)) && close(*pts.last().unwrap(), pos2(8.0, 0.0)));
        // the middle of a symmetric cubic sits at 3/4 of the control height
        assert!((pts[pts.len() / 2].y - 6.0).abs() < 1e-3);
        let q = parse_path("M0 0 Q5 10 10 0");
        assert!(close(*q[0].0.last().unwrap(), pos2(10.0, 0.0)));
        // a second move starts a new subpath
        assert_eq!(parse_path("M0 0 H4 M8 8 H12").len(), 2);
    }

    fn variants() -> Vec<Hardware> {
        let mut v = Vec::new();
        for ram_modules in [0, 1, 2, 4] {
            for (nvme, bays, sys_nvme) in [(true, vec![], true), (false, vec![true], false), (true, vec![false, true, true, true], false), (false, vec![], false)] {
                for dedicated_gpu in [false, true] {
                    v.push(Hardware { ram_modules, ram_slots: ram_modules.max(2), nvme, bay_drives: bays.clone(), system_on_nvme: sys_nvme, dedicated_gpu });
                }
            }
        }
        v
    }

    fn convex(points: &[Pos2]) -> bool {
        let n = points.len();
        let turns: Vec<f32> = (0..n)
            .map(|i| {
                let (a, b, c) = (points[i], points[(i + 1) % n], points[(i + 2) % n]);
                (b - a).x * (c - b).y - (b - a).y * (c - b).x
            })
            .filter(|t| t.abs() > 1e-3)
            .collect();
        turns.iter().all(|t| *t > 0.0) || turns.iter().all(|t| *t < 0.0)
    }

    #[test]
    fn every_drawing_stays_in_the_scene() {
        let inside = |m: &Model, p: Pos2| {
            let s = m.map(p);
            (0.0..=SCENE_W).contains(&s.x) && (0.0..=SCENE_H).contains(&s.y)
        };
        for kind in [Kind::Desktop, Kind::Laptop, Kind::AllInOne, Kind::MiniPc] {
            for hw in variants() {
                let m = build(kind, &hw);
                for op in &m.ops {
                    let pts: Vec<Pos2> = match &op.shape {
                        // the soft shadow under a case may touch the edge of the scene
                        Shape::Shadow { center, .. } => vec![*center],
                        Shape::Rect { rect, .. } => vec![rect.min, rect.max],
                        Shape::Circle { center, radius } | Shape::Fan { center, radius } | Shape::Dot { center, radius } => {
                            vec![*center - Vec2::splat(*radius), *center + Vec2::splat(*radius)]
                        }
                        Shape::Poly { points, .. } | Shape::Pipe { points } | Shape::Sheen { points } => points.clone(),
                        Shape::EdgeFan { from, to } => vec![*from, *to],
                        Shape::Led { center } => vec![*center],
                    };
                    assert!(pts.iter().all(|p| inside(&m, *p)), "{kind:?} {op:?}");
                    // the page fills these as convex polygons: a concave one would be filled wrongly
                    let filled = matches!(op.style, Sty::Filled | Sty::Case) || op.part.is_some();
                    match &op.shape {
                        Shape::Poly { points, closed: true } if filled => assert!(convex(points), "{kind:?} {op:?}"),
                        Shape::Sheen { points } => assert!(convex(points), "{kind:?} {op:?}"),
                        _ => {}
                    }
                }
                for a in m.anchor {
                    assert!(inside(&m, a), "{kind:?} anchor {a:?}");
                }
                // the lines turn right of the drawing, before the callout rings
                assert!(m.right() < 450.0, "{kind:?}");
            }
        }
    }

    #[test]
    fn fitted_parts_follow_the_hardware() {
        let parts = |m: &Model, part: usize| m.ops.iter().filter(|o| o.part == Some(part) && matches!(o.shape, Shape::Rect { .. })).count();
        let one = Hardware { ram_modules: 1, ram_slots: 2, nvme: true, system_on_nvme: true, ..Default::default() };
        let two = Hardware { ram_modules: 2, ..one.clone() };
        let none = Hardware { ram_modules: 0, ..one.clone() };
        for kind in [Kind::Desktop, Kind::Laptop, Kind::AllInOne, Kind::MiniPc] {
            assert_eq!(parts(&build(kind, &one), MEMORY), 1, "{kind:?}");
            assert_eq!(parts(&build(kind, &two), MEMORY), 2, "{kind:?}");
            assert_eq!(parts(&build(kind, &none), MEMORY), 0, "{kind:?}");
            assert_eq!(parts(&build(kind, &one), STORAGE), 1, "{kind:?}");
        }
        // the system drive in a bay: the M.2 drive is drawn but not tested
        let bay = Hardware { bay_drives: vec![true], system_on_nvme: false, ..one.clone() };
        let m = build(Kind::Desktop, &bay);
        assert_eq!(parts(&m, STORAGE), 1);
        assert!(m.anchor[STORAGE].y > 300.0);
        // only the drawings with a card slot show one
        assert!(build(Kind::Desktop, &one).ops.iter().any(|o| o.dgpu));
        assert!(!build(Kind::MiniPc, &one).ops.iter().any(|o| o.dgpu));
    }

    #[test]
    fn hardware_from_the_inventory() {
        let disk = |bus: &str, kind: &str, letter: &str| DiskInfo {
            bus: bus.into(),
            kind: kind.into(),
            partitions: if letter.is_empty() { vec![] } else { vec![PartitionInfo { letter: letter.into(), ..Default::default() }] },
            ..Default::default()
        };
        let mut inv = Inventory::default();
        inv.memory.modules = vec![RamModule::default(), RamModule::default()];
        inv.memory.slots = Some(4);
        inv.disks = vec![disk("NVMe", "NVMe SSD", "D:"), disk("SATA", "HDD", "E:"), disk("SATA", "SATA SSD", "C:"), disk("USB", "External drive", "F:")];
        inv.gpus = vec![GpuInfo { name: "Intel(R) UHD Graphics 630".into(), ..Default::default() }];
        let hw = Hardware::of(&inv, "c:");
        assert_eq!((hw.ram_modules, hw.ram_slots), (2, 4));
        assert!(hw.nvme && !hw.system_on_nvme);
        assert_eq!(hw.bay_drives, vec![false, true], "the tested drive first, the USB drive left out");
        assert!(!hw.dedicated_gpu);
        inv.gpus.push(GpuInfo { name: "NVIDIA GeForce GTX 1650".into(), ..Default::default() });
        assert!(Hardware::of(&inv, "C:").dedicated_gpu);
        assert!(Hardware::of(&inv, "D:").system_on_nvme);
        assert_eq!(main_gpu(&inv).map(|g| g.name.as_str()), Some("NVIDIA GeForce GTX 1650"));
        inv.gpus = vec![GpuInfo { name: "Microsoft Basic Display Adapter".into(), ..Default::default() }, GpuInfo { name: "AMD Radeon(TM) 760M".into(), ..Default::default() }];
        assert_eq!(main_gpu(&inv).map(|g| g.name.as_str()), Some("AMD Radeon(TM) 760M"));
        inv.gpus.clear();
        assert!(main_gpu(&inv).is_none());
    }

    #[test]
    fn drawing_kind() {
        assert_eq!(kind_for("Tower", false, "Contoso Workstation 5"), Some(Kind::Desktop));
        assert_eq!(kind_for("Notebook", true, "Contoso Book 14"), Some(Kind::Laptop));
        assert_eq!(kind_for("All-in-one", false, ""), Some(Kind::AllInOne));
        assert_eq!(kind_for("Mini PC", false, ""), Some(Kind::MiniPc));
        assert_eq!(kind_for("Convertible", true, ""), Some(Kind::Laptop));
        // a vague case type: the model name decides
        assert_eq!(kind_for("Desktop", false, "Apple Inc. iMac14,2"), Some(Kind::AllInOne));
        assert_eq!(kind_for("", false, "Intel NUC8i5BEH"), Some(Kind::MiniPc));
        assert_eq!(kind_for("Desktop", false, "Contoso Tower 3"), Some(Kind::Desktop));
        // an all-in-one name wins even over a precise case type; a tablet name does not
        assert_eq!(kind_for("Tower", false, "Contoso All-in-One 24"), Some(Kind::AllInOne));
        assert_eq!(kind_for("Tower", false, "Contoso Tablet Dock"), Some(Kind::Desktop));
        // nothing known: no drawing, unless a battery says laptop
        assert_eq!(kind_for("", false, ""), None);
        assert_eq!(kind_for("", true, ""), Some(Kind::Laptop));
    }

    #[test]
    fn integrated_graphics() {
        assert!(is_integrated("Intel(R) UHD Graphics 770"));
        assert!(is_integrated("AMD Radeon(TM) 760M"));
        assert!(!is_integrated("NVIDIA GeForce GTX 1650"));
        assert!(!is_integrated("Intel(R) Arc(TM) A770 Graphics"));
        assert!(is_basic_driver("Microsoft Basic Display Adapter"));
    }
}
