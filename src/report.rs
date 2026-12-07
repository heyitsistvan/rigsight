// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTML report: one self-contained file (no scripts, no external resources) that can be printed or sent.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::collect::smart::SmartScan;
use crate::inventory::Inventory;
use crate::logic::health::Finding;
use crate::sampler::Live;
use crate::util::{fmt_bytes, fmt_duration, or_dash};
use crate::widgets::Status;

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn class_of(s: Status) -> &'static str {
    match s {
        Status::Crit => "crit",
        Status::Warn => "warn",
        Status::Ok => "ok",
        _ => "info",
    }
}

fn word_of(s: Status) -> &'static str {
    match s {
        Status::Crit => "Problem",
        Status::Warn => "Attention",
        Status::Ok => "OK",
        _ => "Note",
    }
}

const CSS: &str = r#"
*{box-sizing:border-box}
body{font-family:"Segoe UI",Arial,sans-serif;color:#1d2330;background:#f3f5f9;margin:0;padding:28px}
.page{max-width:980px;margin:0 auto;background:#fff;border-radius:12px;padding:32px 36px;box-shadow:0 2px 12px rgba(0,0,0,.06)}
h1{font-size:26px;margin:0 0 4px} h2{font-size:17px;margin:28px 0 10px;padding-bottom:6px;border-bottom:2px solid #e6e9f0}
.muted{color:#6b7385} .small{font-size:12px}
.head{display:flex;justify-content:space-between;align-items:flex-start;gap:24px}
.score{min-width:150px;text-align:center;border-radius:12px;padding:14px 18px;color:#fff}
.score b{display:block;font-size:40px;line-height:1.1}
.score.ok{background:#1f9d63}.score.warn{background:#d68a00}.score.crit{background:#d23c3c}
table{width:100%;border-collapse:collapse;font-size:13.5px}
td,th{padding:7px 9px;border-bottom:1px solid #edf0f5;text-align:left;vertical-align:top}
th{background:#f6f8fb;font-weight:600;color:#465066}
td.k{width:30%;color:#5c6578}
.tag{display:inline-block;border-radius:6px;padding:1px 8px;font-size:12px;font-weight:600;color:#fff}
.tag.ok{background:#1f9d63}.tag.warn{background:#d68a00}.tag.crit{background:#d23c3c}.tag.info{background:#5b7bd5}
.finding{border-left:4px solid #5b7bd5;padding:8px 12px;margin:8px 0;background:#f8f9fc;border-radius:0 8px 8px 0}
.finding.crit{border-color:#d23c3c}.finding.warn{border-color:#d68a00}
.finding .t{font-weight:600}
.good{padding:12px 14px;background:#eaf7f0;border-radius:8px;color:#17734a;font-weight:600}
footer{margin-top:30px;font-size:11.5px;color:#8a92a3;border-top:1px solid #edf0f5;padding-top:10px}
@media print{body{background:#fff;padding:0}.page{box-shadow:none;padding:0}}
"#;

fn row(h: &mut String, k: &str, v: &str) {
    if v.trim().is_empty() || v == "—" {
        return;
    }
    let _ = write!(h, "<tr><td class=k>{}</td><td>{}</td></tr>", esc(k), esc(v));
}

pub struct ReportInput<'a> {
    pub inv: &'a Inventory,
    pub live: &'a Live,
    pub smart: Option<&'a SmartScan>,
    pub findings: &'a [Finding],
    pub score: u8,
    pub overall: Status,
    pub workshop: &'a str,
    pub fahrenheit: bool,
}

fn temp(c: Option<f64>, f: bool) -> String {
    match c {
        Some(c) if f => format!("{:.0} °F", c * 9.0 / 5.0 + 32.0),
        Some(c) => format!("{c:.0} °C"),
        None => String::new(),
    }
}

pub fn html(r: &ReportInput) -> String {
    let inv = r.inv;
    let now = chrono::Local::now();
    let mut h = String::with_capacity(32 * 1024);
    let title = inv.title();
    let _ = write!(
        h,
        "<!DOCTYPE html><html lang=en><head><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>PC report — {}</title><style>{CSS}</style></head><body><div class=page>",
        esc(&title)
    );

    // ── header ──
    let _ = write!(h, "<div class=head><div>");
    if !r.workshop.trim().is_empty() {
        let _ = write!(h, "<div class=muted style=\"font-weight:600;letter-spacing:.5px\">{}</div>", esc(r.workshop.trim()));
    }
    let _ = write!(
        h,
        "<h1>PC health report</h1><div style=\"font-size:18px;font-weight:600\">{}</div><div class=muted>{} · {} · serial {}</div><div class=\"muted small\">{}</div></div>",
        esc(&title),
        esc(&inv.system.computer_name),
        esc(&inv.os.caption),
        esc(&or_dash(&inv.system.serial)),
        now.format("%Y-%m-%d %H:%M")
    );
    let sc = class_of(r.overall);
    let _ = write!(h, "<div class=\"score {}\"><b>{}</b>health score<br><span class=small>{}</span></div></div>", if sc == "info" { "ok" } else { sc }, r.score, word_of(r.overall));

    // ── findings ──
    h.push_str("<h2>Findings</h2>");
    let real: Vec<&Finding> = r.findings.iter().filter(|f| matches!(f.status, Status::Crit | Status::Warn)).collect();
    if real.is_empty() {
        h.push_str("<div class=good>✓ No problems found.</div>");
    }
    for f in r.findings {
        let _ = write!(
            h,
            "<div class=\"finding {}\"><span class=\"tag {}\">{}</span> <span class=muted>{}</span><div class=t>{}</div><div>{}</div></div>",
            class_of(f.status),
            class_of(f.status),
            word_of(f.status),
            esc(f.area),
            esc(&f.title),
            esc(&f.detail)
        );
    }

    // ── system ──
    h.push_str("<h2>System</h2><table>");
    row(&mut h, "Manufacturer / model", &format!("{} {}", inv.system.manufacturer, inv.system.model));
    row(&mut h, "Windows", &format!("{} {} (build {}{})", inv.os.caption, inv.os.display_version, inv.os.build, inv.os.ubr.map(|u| format!(".{u}")).unwrap_or_default()));
    row(&mut h, "Activation", &inv.os.license);
    row(&mut h, "Last update installed", &inv.os.last_update);
    row(&mut h, "Processor", &format!("{} — {} cores / {} threads", inv.cpu.name.trim(), inv.cpu.cores, inv.cpu.threads));
    row(&mut h, "Memory", &inv.memory.summary());
    for g in &inv.gpus {
        row(&mut h, "Graphics", &format!("{}{}", g.name, g.vram.map(|v| format!(" — {}", fmt_bytes(v))).unwrap_or_default()));
    }
    row(&mut h, "Motherboard", &format!("{} {}", inv.board.manufacturer, inv.board.product));
    row(&mut h, "BIOS", &format!("{} {} ({})", inv.board.bios_vendor, inv.board.bios_version, inv.board.bios_date));
    row(&mut h, "Firmware", &format!("{}{}", inv.board.firmware, match inv.board.secure_boot { Some(true) => " · Secure Boot on", Some(false) => " · Secure Boot off", None => "" }));
    row(&mut h, "TPM", &inv.board.tpm);
    h.push_str("</table>");

    // ── live snapshot ──
    let l = r.live;
    h.push_str("<h2>At the time of the report</h2><table>");
    row(&mut h, "Processor load", &format!("{:.0} %", l.cpu_load));
    row(&mut h, "Processor temperature", &temp(l.cpu_temp.map(|t| t as f64), r.fahrenheit));
    if let Some(g) = l.primary_gpu() {
        row(&mut h, "Graphics temperature", &temp(g.temp.map(|t| t as f64), r.fahrenheit));
    }
    if l.mem_total > 0 {
        row(&mut h, "Memory in use", &format!("{} of {} ({:.0} %)", fmt_bytes(l.mem_used), fmt_bytes(l.mem_total), l.mem_pct()));
    }
    row(&mut h, "Running since last restart", &fmt_duration(l.uptime_secs));
    row(&mut h, "Processes", &l.process_count.to_string());
    h.push_str("</table>");

    // ── drives ──
    h.push_str("<h2>Drives</h2><table><tr><th>Drive</th><th>Type</th><th>Size</th><th>Health</th><th>Temp.</th><th>Power-on</th></tr>");
    for d in &inv.disks {
        let s = r.smart.and_then(|s| s.for_disk(d.index));
        let health = match s {
            Some(x) if x.verdict.has_data => {
                let lv = x.verdict.level;
                let cls = match lv {
                    crate::logic::smart::Level::Failing => "crit",
                    crate::logic::smart::Level::Watch => "warn",
                    crate::logic::smart::Level::Good => "ok",
                    _ => "info",
                };
                format!("<span class=\"tag {cls}\">{}</span> {}", esc(lv.word()), esc(&x.verdict.percent_text()))
            }
            _ => match d.health_status.as_str() {
                "" => "<span class=muted>not read</span>".to_string(),
                st => format!("<span class=muted>Windows: {}</span>", esc(st)),
            },
        };
        let t = r.smart.and_then(|s| s.temperature(d.index));
        let hours = s.and_then(|x| x.report.power_on_hours).or_else(|| r.smart.and_then(|s| s.windows_for(d.index)).and_then(|w| w.power_on_hours).map(|v| v as i64));
        let _ = write!(
            h,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(&d.model),
            esc(&d.kind),
            esc(&crate::util::fmt_size_dec(d.size)),
            health,
            esc(&temp(t, r.fahrenheit)),
            hours.map(|v| format!("{v} h")).unwrap_or_default()
        );
    }
    h.push_str("</table>");
    let mut parts = String::new();
    for d in &inv.disks {
        for p in &d.partitions {
            if p.letter.is_empty() {
                continue;
            }
            let free = p.free.map(|f| format!("{} free ({:.0} %)", fmt_bytes(f), if p.size > 0 { f as f64 * 100.0 / p.size as f64 } else { 0.0 })).unwrap_or_default();
            let _ = write!(parts, "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>", esc(&p.letter), esc(&p.label), esc(&p.fs), esc(&fmt_bytes(p.size)), esc(&free));
        }
    }
    if !parts.is_empty() {
        let _ = write!(h, "<table style=\"margin-top:10px\"><tr><th>Volume</th><th>Label</th><th>File system</th><th>Size</th><th>Free</th></tr>{parts}</table>");
    }

    // ── battery ──
    let b = &inv.battery;
    if b.present {
        h.push_str("<h2>Battery</h2><table>");
        row(&mut h, "Battery", &format!("{} {}", b.manufacturer, b.name));
        row(&mut h, "Design capacity", &b.design_mwh.map(|v| format!("{:.1} Wh", v as f64 / 1000.0)).unwrap_or_default());
        row(&mut h, "Full charge capacity", &b.full_mwh.map(|v| format!("{:.1} Wh", v as f64 / 1000.0)).unwrap_or_default());
        row(&mut h, "Health", &b.health_pct().map(|v| format!("{v:.0} %")).unwrap_or_default());
        row(&mut h, "Charge cycles", &b.cycles.map(|v| v.to_string()).unwrap_or_default());
        if let (true, Some(pc)) = (l.battery.present, l.battery.percent) {
            let src = match l.battery.on_ac {
                Some(true) => " · plugged in",
                Some(false) => " · on battery",
                None => "",
            };
            row(&mut h, "Charge now", &format!("{pc} %{src}"));
        }
        h.push_str("</table>");
    }

    let _ = write!(
        h,
        "<footer>Generated by Rigsight {} — an unofficial Rust port of SMD Win by Paul Chirilă, licensed under the GNU GPL v3. Values are read from Windows, the drives' SMART data and the sensors available on this PC; a missing value means this PC did not report it.</footer></div></body></html>",
        env!("CARGO_PKG_VERSION")
    );
    h
}

/// Writes the report into Data\Reports and returns its path.
pub fn save(inv: &Inventory, html: &str) -> std::io::Result<PathBuf> {
    let dir = crate::util::data_subdir("Reports");
    std::fs::create_dir_all(&dir)?;
    let name: String = inv.system.computer_name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    let name = if name.is_empty() { "PC".to_string() } else { name };
    let path = dir.join(format!("Report-{}-{}.html", name, chrono::Local::now().format("%Y%m%d-%H%M%S")));
    std::fs::write(&path, html)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup() {
        assert_eq!(esc("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }

    #[test]
    fn report_is_self_contained() {
        let inv = Inventory::default();
        let live = Live::default();
        let html = html(&ReportInput { inv: &inv, live: &live, smart: None, findings: &[], score: 100, overall: Status::Ok, workshop: "<Shop>", fahrenheit: false });
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("&lt;Shop&gt;"));
        assert!(html.contains("No problems found"));
        assert!(!html.contains("<script") && !html.contains("http://") && !html.contains("https://"));
    }
}
