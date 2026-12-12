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
//!   rigsight --screenshot out.png [--page p] [--wait secs] [--size WxH] [--ppp scale]
//!                                     save a screenshot of the window, then exit (size in pixels, e.g. 1780x1120 --ppp 1)
//!   rigsight --install-sensor-driver  (as administrator) install the bundled PawnIO driver on opening; what the
//!                                     Enable temperature button restarts Rigsight with, after its confirmation

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod caption;
mod collect;
mod icons;
mod icons_data;
mod inventory;
mod logic;
mod mark;
mod overlay;
mod pages;
mod pdh;
mod report;
mod sampler;
mod sensor_setup;
mod settings;
mod theme;
mod tray;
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
        "cpu_util": live.cpu_util,
        "cpu_mhz": live.cpu_mhz,
        "cpu_base_mhz": live.cpu_base_mhz,
        "cpu_temp": live.cpu_temp,
        "cpu_temp_source": live.cpu_temp_source,
        // the sensor driver: its state, what it read and the raw values behind them, for reports from other machines
        "cpu_sensor": {
            "driver": format!("{:?}", live.cpu_sensor.driver),
            "version": live.cpu_sensor.version,
            "package": live.cpu_sensor.package,
            "sensors": live.cpu_sensor.sensors,
            "package_power": live.cpu_sensor.package_power,
            "powers": live.cpu_sensor.powers,
            "diag": live.cpu_sensor.diag,
        },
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

/// The window and taskbar icon: the app mark, the same picture as the exe's icon (build.rs).
fn app_icon() -> egui::IconData {
    let n = 64;
    egui::IconData { rgba: mark::icon_rgba(n), width: n, height: n }
}

/// The current call stack as offsets into the exe ("exe+0x1a2b3c"), which the build's .pdb turns into functions
/// and lines; frames in other modules (system DLLs) are given as plain addresses.
#[cfg(windows)]
fn stack_offsets() -> String {
    unsafe extern "C" {
        // Provided by the MSVC linker: the address the exe is loaded at.
        static __ImageBase: u8;
    }
    let base = &raw const __ImageBase as usize;
    // SAFETY: `base` is our own loaded image, whose PE headers are mapped and readable for the life of the process.
    // SizeOfImage sits after the PE signature (4 bytes) and file header (20) at offset 56 of the optional header.
    let size = unsafe {
        let pe = base + std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        std::ptr::read_unaligned((pe + 4 + 20 + 56) as *const u32) as usize
    };
    let mut frames = [std::ptr::null_mut(); 62];
    // SAFETY: the buffer is valid for its length; the hash output is not requested.
    let n = unsafe { windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
    frames[..n.min(frames.len())]
        .iter()
        .map(|&ip| match (ip as usize).checked_sub(base) {
            Some(off) if off < size => format!("exe+0x{off:x}"),
            _ => format!("0x{:x}", ip as usize),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(not(windows))]
fn stack_offsets() -> String {
    String::new()
}

/// Appends every panic (time, version, thread, message, place, call stack) to `Data\crash.log`, then runs the
/// default hook. Release builds have no console, so without this a crash leaves no trace.
fn install_crash_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let thread = std::thread::current();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let place = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "unknown place".into());
        // Published builds ship without their .pdb, so the standard backtrace has no names there; it is kept only
        // when it could name our own functions (a local build), and the raw stack below works in every build.
        let names = std::backtrace::Backtrace::force_capture().to_string();
        let names = if names.contains("rigsight::") { names } else { String::new() };
        let entry = format!(
            "{} | Rigsight {} | thread '{}' panicked at {}\n{}\nstack: {}\n{}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            env!("CARGO_PKG_VERSION"),
            thread.name().unwrap_or("unnamed"),
            place,
            msg,
            stack_offsets(),
            names
        );
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(util::data_dir().join("crash.log")) {
            let _ = f.write_all(entry.as_bytes());
        }
        default_hook(info);
    }));
}

fn main() -> eframe::Result<()> {
    install_crash_log();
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
    let installing = args.iter().any(|a| a == sensor_setup::INSTALL_ARG);
    if installing {
        sensor_setup::install_on_start();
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
        size_px: arg_value(&args, "--size").and_then(|s| {
            let (w, h) = s.split_once(['x', 'X'])?;
            Some(egui::vec2(w.trim().parse().ok()?, h.trim().parse().ok()?))
        }),
        ppp: arg_value(&args, "--ppp").and_then(|p| p.parse().ok()).filter(|p: &f32| (0.5..=4.0).contains(p)),
        geometry_done: false,
    });
    // Rigsight is already running, hidden in the notification area for the overlay: open that one instead of a
    // second (whose overlay would cover the first's)
    if screenshot.is_none() && !installing && tray::open_hidden() {
        return Ok(());
    }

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
