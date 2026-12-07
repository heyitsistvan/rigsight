//! The app's icons: Fluent UI System Icons and SMD Win's drawings in the same style (see `icons_data.rs`), drawn as
//! small white SVGs through egui's image loaders (`egui_extras` with the svg feature, installed in `App::new`) and
//! coloured with a tint, so one rasterised icon serves every colour.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use egui::{Color32, Rect, Ui, Vec2};
use parking_lot::Mutex;

use crate::icons_data::ICONS;

fn index(name: &str) -> Option<usize> {
    ICONS.binary_search_by(|(n, _, _)| (*n).cmp(name)).ok()
}

/// True if `name` is an icon of the set.
pub fn has(name: &str) -> bool {
    index(name).is_some()
}

/// The SVG document of an icon (built once, then shared).
fn svg(i: usize) -> Arc<[u8]> {
    static CACHE: OnceLock<Mutex<HashMap<usize, Arc<[u8]>>>> = OnceLock::new();
    let (_, even_odd, d) = ICONS[i];
    CACHE
        .get_or_init(Default::default)
        .lock()
        .entry(i)
        .or_insert_with(|| {
            let rule = if even_odd { "evenodd" } else { "nonzero" };
            format!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#ffffff" fill-rule="{rule}" d="{d}"/></svg>"##)
                .into_bytes()
                .into()
        })
        .clone()
}

fn base_image(name: &str) -> Option<egui::Image<'static>> {
    let i = index(name)?;
    let src = egui::ImageSource::Bytes { uri: format!("bytes://icon/{}.svg", ICONS[i].0).into(), bytes: egui::load::Bytes::Shared(svg(i)) };
    Some(egui::Image::new(src))
}

/// The icon as an image `size` points square in `color`, e.g. for a button (`egui::Button::image_and_text`).
pub fn image(name: &str, size: f32, color: Color32) -> Option<egui::Image<'static>> {
    Some(base_image(name)?.tint(color).fit_to_exact_size(Vec2::splat(size)))
}

/// Paints the icon into `rect` in `color`. An unknown name paints nothing and returns false.
pub fn paint(ui: &Ui, rect: Rect, name: &str, color: Color32) -> bool {
    match base_image(name) {
        Some(img) => {
            img.tint(color).paint_at(ui, rect);
            true
        }
        None => false,
    }
}

/// The icon as a widget, `size` points square.
pub fn show(ui: &mut Ui, name: &str, size: f32, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    paint(ui, rect, name, color);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_unique_so_lookup_works() {
        assert!(ICONS.windows(2).all(|w| w[0].0 < w[1].0), "icons_data.rs must stay sorted by name");
        for (n, _, d) in ICONS {
            assert!(has(n));
            assert!(d.starts_with('M'), "{n}: path data should start with a move");
        }
        assert!(!has("no_such_icon"));
    }

    #[test]
    fn every_page_has_its_sidebar_icon() {
        for id in crate::pages::PageId::ALL {
            assert!(has(id.icon()), "{:?} uses unknown icon {}", id, id.icon());
        }
    }

    #[test]
    fn every_icon_is_a_valid_svg() {
        for i in 0..ICONS.len() {
            let doc = svg(i);
            let tree = usvg::Tree::from_data(&doc, &usvg::Options::default());
            assert!(tree.is_ok(), "{}: {:?}", ICONS[i].0, tree.err());
            assert!(tree.unwrap().root().has_children(), "{}: nothing drawn", ICONS[i].0);
        }
    }
}
