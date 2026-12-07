// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Colours and egui style. Dark is the default, like the original; light is a setting.

use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};
use parking_lot::RwLock;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub sidebar: Color32,
    pub card: Color32,
    pub card_alt: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    #[allow(dead_code)]
    pub accent_soft: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub crit: Color32,
    pub info: Color32,
    pub chart_line: Color32,
    #[allow(dead_code)]
    pub chart_fill: Color32,
    pub chart_grid: Color32,
    pub gauge_track: Color32,
    pub selection: Color32,
}

pub const DARK: Palette = Palette {
    dark: true,
    bg: Color32::from_rgb(0x1c, 0x1c, 0x1e),
    sidebar: Color32::from_rgb(0x20, 0x20, 0x22),
    card: Color32::from_rgb(0x2a, 0x2a, 0x2d),
    card_alt: Color32::from_rgb(0x31, 0x31, 0x35),
    border: Color32::from_rgb(0x3a, 0x3a, 0x3f),
    text: Color32::from_rgb(0xf3, 0xf4, 0xf6),
    text_dim: Color32::from_rgb(0xa1, 0xa1, 0xaa),
    text_faint: Color32::from_rgb(0x71, 0x71, 0x7a),
    accent: Color32::from_rgb(0x3b, 0x82, 0xf6),
    accent_soft: Color32::from_rgb(0x1e, 0x3a, 0x5f),
    ok: Color32::from_rgb(0x22, 0xc5, 0x5e),
    warn: Color32::from_rgb(0xf5, 0x9e, 0x0b),
    crit: Color32::from_rgb(0xef, 0x44, 0x44),
    info: Color32::from_rgb(0x60, 0xa5, 0xfa),
    chart_line: Color32::from_rgb(0x3b, 0x82, 0xf6),
    chart_fill: Color32::from_rgba_premultiplied(0x1d, 0x3d, 0x6b, 0x60),
    chart_grid: Color32::from_rgb(0x36, 0x36, 0x3b),
    gauge_track: Color32::from_rgb(0x48, 0x48, 0x4f),
    selection: Color32::from_rgb(0x34, 0x34, 0x3a),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    bg: Color32::from_rgb(0xf3, 0xf4, 0xf8),
    sidebar: Color32::from_rgb(0xec, 0xee, 0xf4),
    card: Color32::from_rgb(0xff, 0xff, 0xff),
    card_alt: Color32::from_rgb(0xf7, 0xf8, 0xfb),
    border: Color32::from_rgb(0xe2, 0xe5, 0xec),
    text: Color32::from_rgb(0x11, 0x18, 0x27),
    text_dim: Color32::from_rgb(0x4b, 0x55, 0x63),
    text_faint: Color32::from_rgb(0x9c, 0xa3, 0xaf),
    accent: Color32::from_rgb(0x25, 0x63, 0xeb),
    accent_soft: Color32::from_rgb(0xdb, 0xe5, 0xfb),
    ok: Color32::from_rgb(0x16, 0xa3, 0x4a),
    warn: Color32::from_rgb(0xd9, 0x77, 0x06),
    crit: Color32::from_rgb(0xdc, 0x26, 0x26),
    info: Color32::from_rgb(0x25, 0x63, 0xeb),
    chart_line: Color32::from_rgb(0x25, 0x63, 0xeb),
    chart_fill: Color32::from_rgba_premultiplied(0x9c, 0xb8, 0xf0, 0x60),
    chart_grid: Color32::from_rgb(0xe8, 0xeb, 0xf0),
    gauge_track: Color32::from_rgb(0xd5, 0xd9, 0xe2),
    selection: Color32::from_rgb(0xdc, 0xe4, 0xf7),
};

static PAL: RwLock<Palette> = RwLock::new(DARK);

/// The active palette.
pub fn p() -> Palette {
    *PAL.read()
}

/// Sets the palette and egui's style for a theme and accent colour (see `App::sync_theme`, which calls this when
/// either changes).
pub fn apply(ctx: &egui::Context, dark: bool, accent: Color32) {
    let mut pal = if dark { DARK } else { LIGHT };
    pal.accent = accent;
    pal.chart_line = accent;
    pal.accent_soft = mix(pal.card, accent, 0.25);
    *PAL.write() = pal;
    // fix the theme so egui does not follow the system theme behind our back
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });

    let mut visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    visuals.panel_fill = pal.bg;
    visuals.window_fill = pal.card;
    visuals.extreme_bg_color = if dark { Color32::from_rgb(0x18, 0x18, 0x1a) } else { Color32::WHITE };
    visuals.faint_bg_color = pal.card_alt;
    visuals.window_stroke = Stroke::new(1.0, pal.border);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.selection.bg_fill = pal.accent;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = pal.accent;
    visuals.slider_trailing_fill = true; // the filled part of a slider in the accent colour, as in Windows 11
    visuals.override_text_color = Some(pal.text);

    let r = CornerRadius::same(6);
    visuals.widgets.noninteractive.bg_fill = pal.card;
    visuals.widgets.noninteractive.weak_bg_fill = pal.card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text);
    visuals.widgets.noninteractive.corner_radius = r;
    visuals.widgets.inactive.bg_fill = pal.card_alt;
    visuals.widgets.inactive.weak_bg_fill = pal.card_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text);
    visuals.widgets.inactive.corner_radius = r;
    visuals.widgets.hovered.bg_fill = pal.selection;
    visuals.widgets.hovered.weak_bg_fill = pal.selection;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, pal.text);
    visuals.widgets.hovered.corner_radius = r;
    visuals.widgets.active.bg_fill = pal.accent;
    visuals.widgets.active.weak_bg_fill = pal.accent;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = r;
    visuals.widgets.open.bg_fill = pal.selection;
    visuals.widgets.open.weak_bg_fill = pal.selection;
    visuals.widgets.open.corner_radius = r;
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(24.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.floating = true;
    });
}

/// Loads Segoe UI (proportional) and Consolas (monospace) from Windows, keeping egui's fonts as fallback for symbols.
pub fn install_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions};
    use std::sync::Arc;
    let mut fonts = FontDefinitions::default();
    let dir = crate::util::windows_dir().join("Fonts");
    let mut add = |name: &str, file: &str, family: FontFamily| {
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts.families.entry(family).or_default().insert(0, name.to_owned());
        }
    };
    add("segoeui", "segoeui.ttf", FontFamily::Proportional);
    add("consolas", "consola.ttf", FontFamily::Monospace);
    // a semibold face for headings and values
    if let Ok(bytes) = std::fs::read(dir.join("seguisb.ttf")) {
        fonts.font_data.insert("segoeui-sb".into(), Arc::new(FontData::from_owned(bytes)));
        let mut fam = vec!["segoeui-sb".to_string()];
        fam.extend(fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
        fonts.families.insert(FontFamily::Name("bold".into()), fam);
    } else {
        let fam = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        fonts.families.insert(FontFamily::Name("bold".into()), fam);
    }
    // Segoe UI Symbol for the few glyphs Segoe UI lacks (arrows, gauges)
    if let Ok(bytes) = std::fs::read(dir.join("seguisym.ttf")) {
        fonts.font_data.insert("seguisym".into(), Arc::new(FontData::from_owned(bytes)));
        for fam in [FontFamily::Proportional, FontFamily::Name("bold".into())] {
            fonts.families.entry(fam).or_default().push("seguisym".into());
        }
    }
    ctx.set_fonts(fonts);
}

/// Semibold font of a given size.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Linear blend of two colours.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}
