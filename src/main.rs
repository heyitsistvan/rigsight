// SPDX-License-Identifier: GPL-3.0-or-later
//! Rigsight — a PC diagnostics tool: hardware, temperatures, storage health, stress tests and
//! system problems in one portable exe. Unofficial Rust re-implementation of SMD Win by Paul Chirilă.
//!
//! Command line:
//!   rigsight                          start the app
//!   rigsight --page storage           start on a page
//!   rigsight --light / --dark         force the theme for this run
//!   rigsight --dump [file.json]       print inventory, one live sample and SMART as JSON, then exit
//!   rigsight --report [file.html]     run the health check and write the HTML report (default: Data\Reports), then exit
//!   rigsight --screenshot out.png [--page p] [--wait secs]   save a screenshot of the window, then exit

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod collect;
mod inventory;
mod logic;
mod pages;
mod pdh;
mod report;
mod sampler;
mod settings;
mod theme;
mod util;
mod widgets;
mod wmiq;

use pages::PageId;
use std::time::Duration;

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).filter(|v| !v.starts_with("--")).cloned()
}

/// Release builds have no console; attach to the parent's so `--dump` output is visible.
fn attach_console() {
    #[cfg(not(debug_assertions))]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn dump(out: Option<String>) {
    attach_console();
    let _ = settings::Settings::load();
    let inv = std::thread::spawn(inventory::collect).join().unwrap_or_default();
    let live = sampler::sample_once();
    let disks = inv.disks.clone();
    let smart = std::thread::spawn(move || collect::smart::scan(&disks)).join().unwrap_or_default();
    let live_json = serde_json::json!({
        "cpu_load": live.cpu_load,
        "cpu_mhz": live.cpu_mhz,
        "cpu_base_mhz": live.cpu_base_mhz,
        "cpu_temp": live.cpu_temp,
        "cpu_temp_source": live.cpu_temp_source,
        "cpu_power_w": live.cpu_power_w,
        "gpus": live.gpus,
        "mem_used": live.mem_used,
        "mem_total": live.mem_total,
        "disk_active": live.disk_active,
        "disk_read_bps": live.disk_read_bps,
        "disk_write_bps": live.disk_write_bps,
        "disks": live.disks,
        "net_rx_bps": live.net_rx_bps,
        "net_tx_bps": live.net_tx_bps,
        "nets": live.nets,
        "battery": live.battery,
        "top_cpu": live.top_cpu,
        "top_mem": live.top_mem,
        "process_count": live.process_count,
        "uptime_secs": live.uptime_secs,
        "sensors": live.sensors,
        "sources": live.sources,
    });
    let doc = serde_json::json!({ "inventory": inv, "live": live_json, "smart": smart });
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    match out {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, &text) {
                eprintln!("cannot write {path}: {e}");
            }
        }
        None => println!("{text}"),
    }
}

fn app_icon() -> egui::IconData {
    // a small segmented ring, drawn in code
    let n = 64u32;
    let mut rgba = vec![0u8; (n * n * 4) as usize];
    let c = n as f32 / 2.0;
    for y in 0..n {
        for x in 0..n {
            let dx = x as f32 + 0.5 - c;
            let dy = y as f32 + 0.5 - c;
            let r = (dx * dx + dy * dy).sqrt();
            let a = dy.atan2(dx).to_degrees();
            let a = (a + 360.0 - 135.0) % 360.0;
            let i = ((y * n + x) * 4) as usize;
            if (19.0..29.0).contains(&r) && a <= 270.0 && (a % 27.0) < 20.0 {
                let t = a / 270.0;
                let (cr, cg, cb) = if t < 0.6 { (59, 130, 246) } else if t < 0.8 { (245, 158, 11) } else { (239, 68, 68) };
                rgba[i..i + 4].copy_from_slice(&[cr, cg, cb, 255]);
            } else if r < 5.0 {
                rgba[i..i + 4].copy_from_slice(&[230, 230, 235, 255]);
            }
        }
    }
    egui::IconData { rgba, width: n, height: n }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--dump") {
        dump(arg_value(&args, "--dump"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--report") {
        attach_console();
        match pages::health::report_cli(arg_value(&args, "--report")) {
            Ok(p) => println!("{}", p.display()),
            Err(e) => {
                eprintln!("report failed: {e}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    let page = arg_value(&args, "--page").and_then(|s| PageId::from_slug(&s)).unwrap_or(PageId::Dashboard);
    let force_light = if args.iter().any(|a| a == "--light") {
        Some(true)
    } else if args.iter().any(|a| a == "--dark") {
        Some(false)
    } else {
        None
    };
    let screenshot = arg_value(&args, "--screenshot").map(|path| app::Screenshot {
        path: path.into(),
        after: Duration::from_secs_f32(arg_value(&args, "--wait").and_then(|w| w.parse().ok()).unwrap_or(6.0)),
        requested: false,
        done: Default::default(),
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rigsight")
            .with_inner_size([1480.0, 960.0])
            .with_min_inner_size([980.0, 640.0])
            .with_icon(app_icon()),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Rigsight",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, page, screenshot, force_light)))),
    )
}
