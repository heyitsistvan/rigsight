// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The app mark, a segmented ring open at the bottom with a dot in the middle: its shape (shared with the sidebar
//! logo) and its pixels for the window icon and the exe's icon. Standard library only, because build.rs includes this
//! file to make the exe's icon.

use std::f32::consts::PI;

/// Number of ring segments.
pub const SEGMENTS: usize = 10;
/// Where the ring starts (bottom left; angles grow clockwise on screen, y pointing down) and how far it goes.
pub const START: f32 = PI * 0.75;
pub const SWEEP: f32 = PI * 1.5;
/// Part of each segment's share of the sweep that is drawn; the rest is the gap.
pub const FILL: f32 = 0.7;
/// Ring radius (to the middle of the stroke), stroke width and dot radius, as parts of the mark's size.
pub const RADIUS: f32 = 0.4;
pub const WIDTH: f32 = 0.13;
pub const DOT: f32 = 0.08;

/// The colour of segment `i` among `colors`, which run around the ring in equal runs.
pub fn segment_color<T: Copy>(i: usize, colors: &[T]) -> T {
    colors[i * colors.len() / SEGMENTS]
}

/// The icon's colours (RGB): the default theme's accent, purple, green, amber and red, and a mid grey dot that shows
/// on light and dark backgrounds alike.
pub const ICON_COLORS: [[u8; 3]; 5] = [[0x3b, 0x82, 0xf6], [0x81, 0x6c, 0xf3], [0x22, 0xc5, 0x5e], [0xf5, 0x9e, 0x0b], [0xef, 0x44, 0x44]];
pub const ICON_DOT: [u8; 3] = [0x6b, 0x72, 0x80];

/// What covers the point (x, y) of a mark of size `size` (origin top left): a segment's colour index, the dot
/// (`Some(None)`), or nothing.
fn hit(x: f32, y: f32, size: f32) -> Option<Option<usize>> {
    let (dx, dy) = (x - size / 2.0, y - size / 2.0);
    let r = (dx * dx + dy * dy).sqrt();
    if r <= size * DOT {
        return Some(None);
    }
    if (r - size * RADIUS).abs() > size * WIDTH / 2.0 {
        return None;
    }
    let along = (dy.atan2(dx) - START).rem_euclid(2.0 * PI);
    let share = SWEEP / SEGMENTS as f32;
    let i = (along / share) as usize;
    (i < SEGMENTS && along - i as f32 * share <= share * FILL).then_some(Some(i))
}

/// The mark as `size` × `size` RGBA pixels (rows top to bottom, straight alpha), edges smoothed by 8 × 8 samples
/// per pixel.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    const S: u32 = 8;
    let n = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut sum, mut hits) = ([0u32; 3], 0u32);
            for sy in 0..S {
                for sx in 0..S {
                    let x = px as f32 + (sx as f32 + 0.5) / S as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / S as f32;
                    if let Some(what) = hit(x, y, n) {
                        let c = match what {
                            Some(i) => segment_color(i, &ICON_COLORS),
                            None => ICON_DOT,
                        };
                        for k in 0..3 {
                            sum[k] += c[k] as u32;
                        }
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let i = ((py * size + px) * 4) as usize;
                for k in 0..3 {
                    out[i + k] = (sum[k] / hits) as u8;
                }
                out[i + 3] = (hits * 255 / (S * S)) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    }

    #[test]
    fn the_icon_has_the_dot_the_segments_and_the_opening() {
        let n = 256;
        let img = icon_rgba(n);
        assert_eq!(img.len(), (n * n * 4) as usize);
        assert_eq!(px(&img, n, 128, 128), [0x6b, 0x72, 0x80, 255]);
        // the middle of each segment is solid, in its colour run: blue at the bottom left, red at the bottom right
        let share = SWEEP / SEGMENTS as f32;
        for i in 0..SEGMENTS {
            let a = START + share * (i as f32 + FILL / 2.0);
            let (x, y) = (128.0 + a.cos() * n as f32 * RADIUS, 128.0 + a.sin() * n as f32 * RADIUS);
            let [r, g, b] = segment_color(i, &ICON_COLORS);
            assert_eq!(px(&img, n, x as u32, y as u32), [r, g, b, 255], "segment {i}");
        }
        // between two segments, straight below the middle (the opening) and in the corners: nothing
        let gap = START + share * (1.0 - (1.0 - FILL) / 2.0);
        let (x, y) = (128.0 + gap.cos() * n as f32 * RADIUS, 128.0 + gap.sin() * n as f32 * RADIUS);
        assert_eq!(px(&img, n, x as u32, y as u32)[3], 0);
        assert_eq!(px(&img, n, 128, 128 + (n as f32 * RADIUS) as u32)[3], 0);
        assert_eq!(px(&img, n, 0, 0)[3], 0);
    }

    #[test]
    fn colours_run_around_the_ring_in_equal_runs() {
        let five = ['a', 'b', 'c', 'd', 'e'];
        let runs: String = (0..SEGMENTS).map(|i| segment_color(i, &five)).collect();
        assert_eq!(runs, "aabbccddee");
    }

    #[test]
    fn small_icons_are_not_empty() {
        for n in [16, 24, 32] {
            let img = icon_rgba(n);
            assert!(img.chunks(4).filter(|p| p[3] > 128).count() as u32 > n * n / 8, "{n} px");
        }
    }
}
