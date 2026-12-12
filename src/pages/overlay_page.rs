// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The overlay's settings: whether it shows, its shortcut, which readings, where and how it looks, with a preview drawn
//! as the overlay draws itself. Changes are saved and shown at once.

use super::{Cx, Page as PageTrait};
use crate::collect::fps::State as FpsState;
use crate::overlay::{self, Frame, Group, Item, hotkey::Status as KeyStatus};
use crate::settings::{OverlayCorner, OverlayLayout, OverlaySettings, Shortcut};
use crate::theme::{mix, p};
use crate::widgets;
use egui::{Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, vec2};

#[derive(Default)]
pub struct Page {
    /// Waiting for the keys of a new shortcut.
    capturing: bool,
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let mut changed = false;
        ui.label(widgets::dim("Changes are saved automatically."));
        ui.add_space(6.0);
        let gap = 12.0;
        let w = ui.available_width();
        let lw = ((w - gap) / 2.0).floor();
        let spacing = ui.spacing().item_spacing;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = spacing;
                ui.set_width(lw);
                changed |= self.overlay_card(ui, cx);
                ui.add_space(10.0);
                changed |= readings_card(ui, cx);
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = spacing;
                ui.set_width(w - gap - lw);
                preview_card(ui, cx);
                ui.add_space(10.0);
                changed |= look_card(ui, cx);
            });
        });
        if changed {
            *cx.settings_changed = true;
        }
    }
}

impl Page {
    /// On or off, and the shortcut.
    fn overlay_card(&mut self, ui: &mut Ui, cx: &mut Cx) -> bool {
        let mut changed = false;
        let s = &mut cx.settings.overlay;
        widgets::card(ui, |ui| {
            widgets::card_header_sub(ui, "eye", "Overlay", "On top of every window; clicks go through it");
            widgets::setting_row(
                ui,
                true,
                "Show the overlay",
                "Stays on top while Rigsight runs, also with its window minimized or closed: closing the window then \
                 keeps Rigsight in the notification area, where its icon opens it again or exits. Over a game it shows \
                 in borderless or windowed mode; Windows draws nothing over exclusive full screen.",
                |ui| changed |= widgets::toggle(ui, &mut s.enabled).changed(),
            );
            if self.capturing {
                let events = ui.input(|i| i.events.clone());
                for e in events {
                    if let egui::Event::Key { key, pressed: true, modifiers, .. } = e {
                        if key == egui::Key::Escape {
                            self.capturing = false;
                            break;
                        }
                        if overlay::hotkey::key_code(key.name()).is_some() && (modifiers.ctrl || modifiers.alt || modifiers.shift) {
                            s.shortcut = Some(Shortcut { ctrl: modifiers.ctrl, shift: modifiers.shift, alt: modifiers.alt, key: key.name().to_string() });
                            self.capturing = false;
                            changed = true;
                            break;
                        }
                    }
                }
            }
            let label = s.shortcut.as_ref().map(|k| k.label());
            let desc = match (&label, cx.overlay.shortcut_status()) {
                _ if self.capturing => "Press the keys, with Ctrl, Shift or Alt and a letter, digit, F-key or Insert to Page Down. Esc cancels.".to_string(),
                (None, _) => "Shows and hides the overlay from any program. None is set, so no program's shortcut is taken.".to_string(),
                (Some(l), KeyStatus::Taken) => format!("{l} is taken by another program: choose another."),
                (Some(l), KeyStatus::Unsupported) => format!("{l} cannot be a shortcut: choose another."),
                (Some(l), _) => format!("{l} shows and hides the overlay from any program."),
            };
            widgets::setting_row(ui, false, "Shortcut", &desc, |ui| {
                // right-to-left: the last button is drawn first
                if self.capturing {
                    if widgets::button(ui, "Cancel").clicked() {
                        self.capturing = false;
                    }
                } else {
                    if s.shortcut.is_some() && widgets::button(ui, "Remove").clicked() {
                        s.shortcut = None;
                        changed = true;
                    }
                    if widgets::button(ui, if s.shortcut.is_some() { "Change" } else { "Set" }).clicked() {
                        self.capturing = true;
                    }
                }
            });
        });
        changed
    }
}

/// A reading to switch on or off.
fn chip(ui: &mut Ui, on: bool, text: &str) -> egui::Response {
    let pal = p();
    let t = RichText::new(text).size(13.0).color(if on { pal.text } else { pal.text_dim });
    ui.add(
        egui::Button::new(t)
            .fill(if on { mix(pal.card, pal.accent, 0.18) } else { Color32::TRANSPARENT })
            .stroke(Stroke::new(1.0, if on { pal.accent } else { pal.border }))
            .corner_radius(CornerRadius::same(13))
            .min_size(vec2(0.0, 26.0)),
    )
}

/// What a part's readings lack now, in a line under its chips.
fn note(g: Group, s: &OverlaySettings, f: &Frame, fps: &FpsState) -> Option<(String, bool)> {
    let live = f.live;
    let missing: Vec<&str> =
        g.items().filter(|i| *i != Item::App && s.shows(i.id()) && overlay::value(*i, f).trim() == "—").map(|i| i.name()).collect();
    match g {
        Group::Fps => {
            let base = "Of the program in front, from the frames it hands to Windows through DirectX 9 to 12. Programs that \
                        draw with Vulkan or OpenGL alone have none, and neither do those that draw in a helper process, \
                        such as web browsers and apps built on them.";
            Some(match fps {
                FpsState::NeedsAdmin => (format!("{base} Counting them needs Rigsight to run as administrator."), true),
                FpsState::Failed(e) => (format!("{base} Counting did not start: {e}."), true),
                FpsState::Running if f.foreground.as_ref().is_some_and(|x| x.1.is_none()) => {
                    (format!("{base} Counting now; the program in front has shown no frames in the last 2 s."), false)
                }
                FpsState::Running => (format!("{base} Counting now."), false),
                FpsState::Off | FpsState::Starting => (format!("{base} Counted while the overlay shows a frame-rate reading."), false),
            })
        }
        Group::Battery if !live.battery.present && live.tick > 0 => Some(("This PC has no battery.".into(), false)),
        Group::Cpu if s.shows(Item::CpuTemp.id()) && live.cpu_temp.is_none() && live.tick > 0 => {
            let rest: Vec<&str> = missing.iter().copied().filter(|m| *m != "Temperature").collect();
            let more = if rest.is_empty() { String::new() } else { format!(" No reading now: {}.", rest.join(", ")) };
            Some((format!("{}{more}", live.cpu_temp_hint()), true))
        }
        _ if !missing.is_empty() && live.tick > 0 => {
            let of = match g {
                Group::Gpu => live.primary_gpu().map(|g| format!(" from {}", g.name)).unwrap_or_default(),
                _ => String::new(),
            };
            Some((format!("No reading now{of}: {}.", missing.join(", ")), false))
        }
        Group::Gpu => live.primary_gpu().map(|g| (format!("Of {}.", g.name), false)),
        _ => None,
    }
}

fn readings_card(ui: &mut Ui, cx: &mut Cx) -> bool {
    let mut changed = false;
    let fps_state = cx.overlay.fps.state();
    let foreground = cx.overlay.fps.foreground().map(|(_, n, r)| (n, r));
    let live = cx.live.read();
    let frame = Frame { live: &live, foreground, time: String::new() };
    let s = &mut cx.settings.overlay;
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "list", "Readings", "Choose what the overlay shows; hover a reading for what it is");
        let pal = p();
        for (n, g) in Group::ALL.into_iter().enumerate() {
            if n > 0 {
                let y = ui.cursor().top() + 1.0;
                ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, pal.border));
                ui.add_space(8.0);
            }
            ui.label(RichText::new(g.title()).size(14.0).color(pal.text));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for item in g.items() {
                    let on = s.shows(item.id());
                    if chip(ui, on, item.name()).on_hover_text(item.about()).clicked() {
                        s.set_shown(item.id(), !on);
                        changed = true;
                    }
                }
            });
            if let Some((text, warn)) = note(g, s, &frame, &fps_state) {
                let t = if warn { RichText::new(text).size(12.0).color(pal.warn) } else { widgets::faint(text) };
                ui.add(egui::Label::new(t).wrap());
            }
            ui.add_space(4.0);
        }
    });
    changed
}

fn preview_card(ui: &mut Ui, cx: &mut Cx) {
    let s = &cx.settings.overlay;
    let foreground = overlay::shows_frame_rate(s).then(|| cx.overlay.fps.foreground()).flatten().map(|(_, n, r)| (n, r));
    let live = cx.live.read();
    let frame = Frame { live: &live, foreground, time: chrono::Local::now().format("%H:%M").to_string() };
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "eye", "Preview", "Live readings at their real size, over a light and a dark background");
        let laid = overlay::lay_out(ui.painter(), s, p().accent, &frame, 1.0 / ui.ctx().zoom_factor());
        let pad = 16.0;
        let w = ui.available_width();
        let h = laid.size.y.max(30.0) + 2.0 * pad;
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        // the background behind the overlay: light on the left, dark on the right, so its opacity shows
        let split = rect.left() + pad + (laid.size.x / 2.0).max(40.0);
        painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(0x2a, 0x2e, 0x35));
        painter.rect_filled(Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom())), CornerRadius::same(6), Color32::from_rgb(0xd8, 0xdc, 0xe2));
        if laid.size.x > 0.0 {
            laid.paint(&painter, rect.min + vec2(pad, pad));
        } else {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "No reading chosen", egui::FontId::proportional(13.0), Color32::from_gray(0x88));
        }
        if laid.size.x + 2.0 * pad > w {
            ui.label(widgets::faint("Wider than this preview: shown cut off here."));
        }
    });
}

/// (top, column) of a corner: column 0 left, 1 centre, 2 right.
fn split(c: OverlayCorner) -> (bool, u8) {
    match c {
        OverlayCorner::TopLeft => (true, 0),
        OverlayCorner::TopCenter => (true, 1),
        OverlayCorner::TopRight => (true, 2),
        OverlayCorner::BottomLeft => (false, 0),
        OverlayCorner::BottomCenter => (false, 1),
        OverlayCorner::BottomRight => (false, 2),
    }
}

fn join(top: bool, col: u8) -> OverlayCorner {
    match (top, col) {
        (true, 0) => OverlayCorner::TopLeft,
        (true, 1) => OverlayCorner::TopCenter,
        (true, _) => OverlayCorner::TopRight,
        (false, 0) => OverlayCorner::BottomLeft,
        (false, 1) => OverlayCorner::BottomCenter,
        (false, _) => OverlayCorner::BottomRight,
    }
}

fn percent(ui: &mut Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>) -> bool {
    let mut pct = (*v * 100.0).round();
    let r = ui.add(egui::Slider::new(&mut pct, (range.start() * 100.0)..=(range.end() * 100.0)).suffix(" %").step_by(5.0).fixed_decimals(0)).changed();
    if r {
        *v = pct / 100.0;
    }
    r
}

fn look_card(ui: &mut Ui, cx: &mut Cx) -> bool {
    let mut changed = false;
    let s = &mut cx.settings.overlay;
    widgets::card(ui, |ui| {
        widgets::card_header_sub(ui, "settings", "Place and look", "Where the overlay sits and how it is drawn");
        widgets::setting_row(ui, true, "Position", "A corner or the middle of an edge", |ui| {
            let (mut top, mut col) = split(s.corner);
            // right-to-left: the column choice is drawn right of the edge choice
            let a = widgets::segmented(ui, &mut col, &[(0, "Left"), (1, "Middle"), (2, "Right")]);
            let b = widgets::segmented(ui, &mut top, &[(true, "Top"), (false, "Bottom")]);
            if a || b {
                s.corner = join(top, col);
                changed = true;
            }
        });
        let displays = overlay::displays();
        let name = |i: usize, d: &overlay::Display| {
            format!("Display {} · {} × {}{}", i + 1, d.rect.2 - d.rect.0, d.rect.3 - d.rect.1, if d.primary { " (main)" } else { "" })
        };
        let current = match displays.iter().position(|d| d.name == s.display) {
            Some(i) => name(i, &displays[i]),
            None if s.display.is_empty() => "Main display".to_string(),
            None => "Main display (the chosen one is not connected)".to_string(),
        };
        widgets::setting_row(ui, false, "Display", "", |ui| {
            egui::ComboBox::from_id_salt("overlay_display").selected_text(current).width(260.0).show_ui(ui, |ui| {
                if ui.selectable_label(s.display.is_empty(), "Main display").clicked() && !s.display.is_empty() {
                    s.display.clear();
                    changed = true;
                }
                for (i, d) in displays.iter().enumerate() {
                    if ui.selectable_label(s.display == d.name, name(i, d)).clicked() && s.display != d.name {
                        s.display = d.name.clone();
                        changed = true;
                    }
                }
            });
        });
        widgets::setting_row(ui, false, "Distance from the edges", "In pixels at the display's scaling", |ui| {
            changed |= ui.add(egui::Slider::new(&mut s.margin, OverlaySettings::MARGIN).suffix(" px").step_by(1.0)).changed();
        });
        widgets::setting_row(ui, false, "Arrangement", "", |ui| {
            changed |= widgets::segmented(ui, &mut s.layout, &[(OverlayLayout::Rows, "A row per part"), (OverlayLayout::Line, "One line")]);
        });
        widgets::setting_row(ui, false, "Text size", "In points at the display's scaling; Zoom does not change it", |ui| {
            changed |= ui.add(egui::Slider::new(&mut s.text_size, OverlaySettings::TEXT_SIZE).suffix(" pt").step_by(1.0).fixed_decimals(0)).changed();
        });
        widgets::setting_row(ui, false, "Background opacity", "0 % leaves only the text", |ui| {
            changed |= percent(ui, &mut s.background_opacity, 0.0..=1.0);
        });
        widgets::setting_row(ui, false, "Text opacity", "", |ui| {
            changed |= percent(ui, &mut s.text_opacity, OverlaySettings::TEXT_OPACITY);
        });
        widgets::setting_row(ui, false, "Text shadow", "A dark edge that keeps the text readable over bright pictures", |ui| {
            changed |= widgets::toggle(ui, &mut s.shadow).changed();
        });
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_its_edge_and_column() {
        for c in [
            OverlayCorner::TopLeft,
            OverlayCorner::TopCenter,
            OverlayCorner::TopRight,
            OverlayCorner::BottomLeft,
            OverlayCorner::BottomCenter,
            OverlayCorner::BottomRight,
        ] {
            let (top, col) = split(c);
            assert_eq!(join(top, col), c);
        }
    }
}
