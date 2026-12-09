// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Gives the Windows exe its icon (the app mark from src/mark.rs, in every size Explorer asks for) and its version
//! information (what Properties › Details and Task Manager show).

#[path = "src/mark.rs"]
#[allow(dead_code)]
mod mark;

/// Icon sizes: Explorer's views, the taskbar and Start at 100–200 % scaling.
const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/mark.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico = out.join("rigsight.ico");
    std::fs::write(&ico, ico_file(&SIZES)).expect("write rigsight.ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().expect("OUT_DIR is not valid UTF-8"))
        .set("ProductName", "Rigsight")
        .set("CompanyName", "Pixobit Solutions")
        // Task Manager and the "Open with" list show this as the program's name
        .set("FileDescription", "Rigsight")
        .set("OriginalFilename", "rigsight.exe")
        .set("LegalCopyright", "GNU GPL v3.0 or later");
    res.compile().expect("compile the Windows resources (rc.exe comes with the Windows SDK)");
}

/// An .ico file with one 32-bit image per size (uncompressed, so any Windows version reads it).
fn ico_file(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| dib(s, &mark::icon_rgba(s))).collect();
    let mut f = Vec::new();
    // ICONDIR: reserved, type 1 (icon), count
    f.extend_from_slice(&[0, 0, 1, 0]);
    f.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, img) in sizes.iter().zip(&images) {
        // ICONDIRENTRY: width and height (0 means 256), colour count, reserved, planes, bits per pixel, size, offset
        let side = if s >= 256 { 0 } else { s as u8 };
        f.extend_from_slice(&[side, side, 0, 0]);
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&(img.len() as u32).to_le_bytes());
        f.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        f.extend_from_slice(&img);
    }
    f
}

/// One icon image: a BITMAPINFOHEADER (height doubled for the mask), BGRA rows bottom to top, then the 1-bit mask
/// (set where the pixel is transparent) for programs that ignore alpha.
fn dib(s: u32, rgba: &[u8]) -> Vec<u8> {
    let mask_row = s.div_ceil(32) * 4;
    let mut d = Vec::with_capacity((40 + s * s * 4 + mask_row * s) as usize);
    for v in [40u32, s, s * 2] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.extend_from_slice(&1u16.to_le_bytes()); // planes
    d.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    d.extend_from_slice(&0u32.to_le_bytes()); // no compression
    d.extend_from_slice(&(s * s * 4 + mask_row * s).to_le_bytes());
    d.extend_from_slice(&[0; 16]); // resolution and palette: unused
    for y in (0..s).rev() {
        for x in 0..s {
            let i = ((y * s + x) * 4) as usize;
            d.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    for y in (0..s).rev() {
        let mut row = vec![0u8; mask_row as usize];
        for x in 0..s {
            if rgba[((y * s + x) * 4 + 3) as usize] == 0 {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        d.extend_from_slice(&row);
    }
    d
}
