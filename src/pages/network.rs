// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (network page) © Paul Chirilă — unofficial Rust port.
//
//! Network: the connection path, adapters and live traffic, plus the diagnosis tools. Opening the page sends nothing
//! over the network — every probe (ping, DNS, ports, public IP, speed test) starts from a button.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Align, Align2, Color32, Layout, RichText, Sense, Stroke, Ui, vec2};
use parking_lot::Mutex;

use super::{Cx, Page as PageTrait};
use crate::collect::netdiag::{self, Diagnosis, DnsRow, PingStats, PortRow, PublicIp, SpeedState, StepLevel, TraceState};
use crate::collect::netwifi::{self, WifiState};
use crate::inventory::NetAdapter;
use crate::theme::{self, p};
use crate::util::{Job, Loadable, fmt_bytes, fmt_rate, or_dash};
use crate::widgets::{self, ChartOpts, Series, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Overview,
    Diagnosis,
    Ping,
    Trace,
    Dns,
    Ports,
    PublicIp,
    Speed,
    Wifi,
}

const TABS: [(Tab, &str); 9] = [
    (Tab::Overview, "Overview"),
    (Tab::Diagnosis, "Diagnosis"),
    (Tab::Ping, "Ping"),
    (Tab::Trace, "Traceroute"),
    (Tab::Dns, "DNS"),
    (Tab::Ports, "Ports"),
    (Tab::PublicIp, "Public IP"),
    (Tab::Speed, "Speed test"),
    (Tab::Wifi, "Wi-Fi"),
];

const WINDOW: usize = 300;

type PortResult = Result<(Ipv4Addr, Vec<PortRow>), String>;

pub struct Page {
    tab: Tab,
    show_all_adapters: bool,
    defaults_set: bool,

    diag_job: Option<Job<Diagnosis>>,
    diag: Option<Diagnosis>,

    ping_target: String,
    ping: Arc<Mutex<PingStats>>,
    ping_job: Option<Job<()>>,

    trace_target: String,
    trace_rdns: bool,
    trace: Arc<Mutex<TraceState>>,
    trace_job: Option<Job<()>>,

    dns_name: String,
    dns_job: Option<Job<Vec<DnsRow>>>,
    dns_rows: Vec<DnsRow>,

    port_host: String,
    port_extra: String,
    port_job: Option<Job<PortResult>>,
    port_result: Option<PortResult>,

    pip_job: Option<Job<Result<PublicIp, String>>>,
    pip: Option<Result<PublicIp, String>>,

    speed: Arc<Mutex<SpeedState>>,
    speed_stop: Arc<AtomicBool>,
    speed_job: Option<Job<()>>,

    wifi: Loadable<WifiState>,
}

impl Default for Page {
    fn default() -> Self {
        // RIGSIGHT_NET_TAB=<name> opens a given tab first (used for screenshots of the idle tabs).
        let tab = std::env::var("RIGSIGHT_NET_TAB")
            .ok()
            .and_then(|t| TABS.iter().find(|(_, n)| n.replace([' ', '-'], "").eq_ignore_ascii_case(&t.replace([' ', '-'], ""))).map(|x| x.0))
            .unwrap_or(Tab::Overview);
        Self {
            tab,
            show_all_adapters: false,
            defaults_set: false,
            diag_job: None,
            diag: None,
            ping_target: String::new(),
            ping: Default::default(),
            ping_job: None,
            trace_target: "1.1.1.1".into(),
            trace_rdns: true,
            trace: Default::default(),
            trace_job: None,
            dns_name: "www.microsoft.com".into(),
            dns_job: None,
            dns_rows: Vec::new(),
            port_host: "127.0.0.1".into(),
            port_extra: String::new(),
            port_job: None,
            port_result: None,
            pip_job: None,
            pip: None,
            speed: Default::default(),
            speed_stop: Arc::new(AtomicBool::new(false)),
            speed_job: None,
            wifi: Loadable::default(),
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        for j in [&self.ping_job, &self.trace_job, &self.speed_job].into_iter().flatten() {
            j.cancel();
        }
        self.speed_stop.store(true, Ordering::Relaxed);
    }
}

fn poll<T: Send + 'static>(job: &mut Option<Job<T>>) -> Option<T> {
    let r = job.as_ref()?.take();
    if r.is_some() {
        *job = None;
    }
    r
}

fn running<T: Send + 'static>(job: &Option<Job<T>>) -> bool {
    job.as_ref().is_some_and(|j| !j.is_done())
}

fn first_v4(list: &[String]) -> Option<Ipv4Addr> {
    list.iter().find_map(|s| s.trim().parse::<Ipv4Addr>().ok())
}

fn adapter_label(a: &NetAdapter) -> String {
    if a.connection_id.is_empty() { a.name.clone() } else { a.connection_id.clone() }
}

fn fmt_link(bps: Option<u64>) -> String {
    match bps {
        Some(b) if b >= 1_000_000_000 => format!("{:.1} Gb/s", b as f64 / 1e9),
        Some(b) if b > 0 => format!("{:.0} Mb/s", b as f64 / 1e6),
        _ => "—".into(),
    }
}

fn ms_text(ms: Option<f64>) -> String {
    match ms {
        Some(v) if v < 10.0 => format!("{v:.1} ms"),
        Some(v) => format!("{v:.0} ms"),
        None => "—".into(),
    }
}

fn step_status(l: StepLevel) -> Status {
    match l {
        StepLevel::Ok => Status::Ok,
        StepLevel::Warn => Status::Warn,
        StepLevel::Fail => Status::Crit,
        StepLevel::Skipped => Status::Idle,
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

impl PageTrait for Page {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        self.poll_jobs();
        let primary = cx.inv.and_then(|i| i.primary_adapter()).cloned();
        if !self.defaults_set && cx.inv.is_some() {
            self.defaults_set = true;
            if self.ping_target.trim().is_empty() {
                self.ping_target = primary.as_ref().and_then(|a| first_v4(&a.gateway)).map(|g| g.to_string()).unwrap_or_else(|| "1.1.1.1".into());
            }
        }

        ui.horizontal(|ui| {
            widgets::segmented(ui, &mut self.tab, &TABS);
        });
        ui.add_space(8.0);

        match self.tab {
            Tab::Overview => self.overview(ui, cx, primary.as_ref()),
            Tab::Diagnosis => self.diagnosis_tab(ui, primary.as_ref()),
            Tab::Ping => self.ping_tab(ui),
            Tab::Trace => self.trace_tab(ui, primary.as_ref()),
            Tab::Dns => self.dns_tab(ui, primary.as_ref()),
            Tab::Ports => self.ports_tab(ui),
            Tab::PublicIp => self.public_ip_tab(ui),
            Tab::Speed => self.speed_tab(ui),
            Tab::Wifi => self.wifi_tab(ui),
        }
    }
}

impl Page {
    fn poll_jobs(&mut self) {
        if let Some(d) = poll(&mut self.diag_job) {
            self.diag = Some(d);
        }
        poll(&mut self.ping_job);
        poll(&mut self.trace_job);
        if let Some(r) = poll(&mut self.dns_job) {
            self.dns_rows = r;
        }
        if let Some(r) = poll(&mut self.port_job) {
            self.port_result = Some(r);
        }
        if let Some(r) = poll(&mut self.pip_job) {
            self.pip = Some(r);
        }
        poll(&mut self.speed_job);
        self.wifi.poll();
    }

    fn start_diagnosis(&mut self, ctx: &egui::Context, primary: Option<&NetAdapter>) {
        if running(&self.diag_job) {
            return;
        }
        let brief = primary.map(|a| netdiag::AdapterBrief {
            name: adapter_label(a),
            connected: a.connected,
            has_ip: !a.ipv4.is_empty(),
            gateway: first_v4(&a.gateway),
        });
        self.diag_job = Some(Job::spawn(ctx, move |jc| netdiag::diagnose(brief, &|f, m| jc.progress(f, m))));
    }

    // ───────────────────────────── overview ─────────────────────────────

    fn overview(&mut self, ui: &mut Ui, cx: &mut Cx, primary: Option<&NetAdapter>) {
        let ctx = ui.ctx().clone();
        let mut start = false;
        widgets::card(ui, |ui| {
            let st = match (cx.inv.is_some(), primary) {
                (false, _) => (Status::Idle, "Loading…"),
                (true, Some(a)) if a.connected => (Status::Ok, "Connected"),
                _ => (Status::Warn, "Not connected"),
            };
            widgets::card_header(ui, "router", "Connection path", Some(st));
            self.path(ui, cx, primary);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if running(&self.diag_job) {
                    let (f, m) = self.diag_job.as_ref().map(|j| j.progress()).unwrap_or_default();
                    widgets::progress(ui, f, &m);
                } else {
                    if widgets::primary_button(ui, "Test connection").clicked() {
                        start = true;
                    }
                    let hint = match &self.diag {
                        Some(d) => d.verdict.clone(),
                        None => "Latencies appear after a test (pings the gateway, resolves a name, opens one HTTPS page).".into(),
                    };
                    ui.label(widgets::dim(hint));
                }
            });
        });
        if start {
            self.start_diagnosis(&ctx, primary);
        }
        ui.add_space(8.0);

        let shared = cx.live.clone();
        let live = shared.read();
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "arrow_swap", "Traffic", None);
            let rx = live.history.net_rx.last_n(WINDOW);
            let tx = live.history.net_tx.last_n(WINDOW);
            ui.horizontal(|ui| {
                widgets::dot(ui, p().chart_line);
                ui.label(widgets::small(format!("Download {}", fmt_rate(live.net_rx_bps))));
                ui.add_space(10.0);
                widgets::dot(ui, p().ok);
                ui.label(widgets::small(format!("Upload {}", fmt_rate(live.net_tx_bps))));
            });
            widgets::chart(
                ui,
                vec2(ui.available_width(), 170.0),
                &[Series { data: &rx, color: p().chart_line, fill: true }, Series { data: &tx, color: p().ok, fill: false }],
                &ChartOpts { min: Some(0.0), capacity: WINDOW, fmt: |v| fmt_rate(v as f64), ..Default::default() },
            );
            let peak_rx = live.history.net_rx.max_last(WINDOW).unwrap_or(0.0) as f64;
            let peak_tx = live.history.net_tx.max_last(WINDOW).unwrap_or(0.0) as f64;
            let (trx, ttx) = live.nets.iter().fold((0u64, 0u64), |(a, b), n| (a + n.total_rx, b + n.total_tx));
            let pip = match &self.pip {
                Some(Ok(p)) => p.ip.clone(),
                _ => "—".into(),
            };
            widgets::footer_cells(
                ui,
                &[
                    ("Peak ↓ (5 min)", fmt_rate(peak_rx)),
                    ("Peak ↑ (5 min)", fmt_rate(peak_tx)),
                    ("Received since boot", if trx > 0 { fmt_bytes(trx) } else { "—".into() }),
                    ("Sent since boot", if ttx > 0 { fmt_bytes(ttx) } else { "—".into() }),
                    ("Public IP", pip),
                ],
            );
        });
        drop(live);
        ui.add_space(8.0);

        widgets::card(ui, |ui| {
            let Some(inv) = cx.inv else {
                widgets::card_header(ui, "plug_connected", "Adapters", None);
                widgets::loading(ui, "Reading adapters…");
                return;
            };
            let connected: Vec<&NetAdapter> = inv.adapters.iter().filter(|a| a.connected).collect();
            let others: Vec<&NetAdapter> = inv.adapters.iter().filter(|a| !a.connected).collect();
            let summary = format!("{} connected", connected.len());
            widgets::card_header(ui, "plug_connected", "Adapters", Some((if connected.is_empty() { Status::Warn } else { Status::Ok }, &summary)));
            if inv.adapters.is_empty() {
                ui.label(widgets::dim("No network adapters were found."));
                return;
            }
            let mut list = connected.clone();
            if self.show_all_adapters {
                list.extend(others.iter().copied());
            }
            adapters_table(ui, &list);
            if !others.is_empty() {
                ui.add_space(4.0);
                let label = if self.show_all_adapters { "Hide disconnected adapters".to_string() } else { format!("Show {} disconnected adapter(s)", others.len()) };
                if ui.link(label).clicked() {
                    self.show_all_adapters = !self.show_all_adapters;
                }
            }
        });
    }

    fn path(&self, ui: &mut Ui, cx: &Cx, primary: Option<&NetAdapter>) {
        let pal = p();
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 118.0), Sense::hover());
        let painter = ui.painter_at(rect);
        let r = 24.0;
        let n = 4;
        let step = (rect.width() - 2.0 * 70.0) / (n - 1) as f32;
        let cy = rect.top() + 34.0;
        let xs: Vec<f32> = (0..n).map(|i| rect.left() + 70.0 + step * i as f32).collect();

        let connected = primary.is_some_and(|a| a.connected);
        let gateway = primary.and_then(|a| a.gateway.first().cloned());
        let d = self.diag.as_ref();
        let gw_ok = d.and_then(|d| d.level_of("Gateway")).and_then(StepLevel::reachable);
        let net_ok = d.and_then(|d| d.level_of("HTTPS")).and_then(StepLevel::reachable);

        let col = |known: Option<bool>| match known {
            Some(true) => pal.ok,
            Some(false) => pal.crit,
            None => pal.text_faint,
        };
        let links = [
            (Some(connected).filter(|_| cx.inv.is_some()), String::new()),
            (if gateway.is_some() { Some(gw_ok.unwrap_or(true)).filter(|_| connected) } else { cx.inv.map(|_| false) }, ms_text(d.and_then(|d| d.gateway_ms))),
            (net_ok, ms_text(d.and_then(|d| d.internet_ms))),
        ];
        for (i, (state, label)) in links.iter().enumerate() {
            let a = egui::pos2(xs[i] + r + 4.0, cy);
            let b = egui::pos2(xs[i + 1] - r - 4.0, cy);
            let c = col(*state);
            if state.is_some() {
                painter.line_segment([a, b], Stroke::new(2.5, c));
            } else {
                let dashes = egui::Shape::dashed_line(&[a, b], Stroke::new(2.0, c), 6.0, 5.0);
                painter.extend(dashes);
            }
            if i > 0 {
                painter.text(egui::pos2((a.x + b.x) / 2.0, cy - 12.0), Align2::CENTER_BOTTOM, label, theme::regular(12.0), pal.text_dim);
            }
        }

        let kind_icon = match primary.map(|a| a.kind.as_str()) {
            Some("Wi-Fi") => "📶",
            _ => "🔌",
        };
        let nodes: [(&str, String, String, Option<bool>); 4] = [
            ("🖥", "This PC".into(), cx.inv.map(|i| i.title()).unwrap_or_default(), Some(true)),
            (
                kind_icon,
                primary.map(adapter_label).unwrap_or_else(|| if cx.inv.is_some() { "No adapter".into() } else { "Adapter".into() }),
                primary.map(|a| a.ipv4.first().cloned().unwrap_or_else(|| "no IPv4".into())).unwrap_or_default(),
                Some(connected).filter(|_| cx.inv.is_some()),
            ),
            ("📡", "Gateway".into(), gateway.clone().unwrap_or_else(|| "—".into()), if gateway.is_some() { gw_ok.or(Some(true)).filter(|_| connected) } else { None }),
            ("🌐", "Internet".into(), match net_ok {
                Some(true) => "reachable".into(),
                Some(false) => "unreachable".into(),
                None => "not tested".into(),
            }, net_ok),
        ];
        for (i, (icon, title, sub, state)) in nodes.iter().enumerate() {
            let c = egui::pos2(xs[i], cy);
            let ring = col(*state);
            painter.circle(c, r, theme::mix(pal.card, ring, 0.14), Stroke::new(2.0, ring));
            painter.text(c, Align2::CENTER_CENTER, *icon, egui::FontId::proportional(18.0), pal.text);
            painter.text(egui::pos2(c.x, cy + r + 6.0), Align2::CENTER_TOP, truncate(title, 24), theme::bold(13.0), pal.text);
            painter.text(egui::pos2(c.x, cy + r + 24.0), Align2::CENTER_TOP, truncate(sub, 28), theme::regular(12.0), pal.text_dim);
        }
    }

    // ───────────────────────────── diagnosis ─────────────────────────────

    fn diagnosis_tab(&mut self, ui: &mut Ui, primary: Option<&NetAdapter>) {
        let ctx = ui.ctx().clone();
        let mut start = false;
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "stethoscope", "Connection diagnosis", None);
            ui.label(widgets::dim("Checks each link in turn: the adapter, the gateway (3 pings), name resolution, and one HTTPS request to cloudflare.com."));
            ui.add_space(8.0);
            if running(&self.diag_job) {
                let (f, m) = self.diag_job.as_ref().map(|j| j.progress()).unwrap_or_default();
                widgets::progress(ui, f, &m);
            } else if widgets::primary_button(ui, if self.diag.is_some() { "Run again" } else { "Run diagnosis" }).clicked() {
                start = true;
            }
            if let Some(d) = &self.diag {
                ui.add_space(10.0);
                egui::Grid::new("net-diag").num_columns(4).spacing([16.0, 8.0]).show(ui, |ui| {
                    for s in &d.steps {
                        let st = step_status(s.level);
                        ui.label(RichText::new(st.icon()).color(st.color()).size(15.0));
                        ui.label(widgets::strong(s.name));
                        ui.label(RichText::new(&s.detail).color(p().text));
                        ui.label(widgets::dim(ms_text(s.ms)));
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
                let worst = d.steps.iter().map(|s| s.level).fold(StepLevel::Ok, |a, b| match (a, b) {
                    (StepLevel::Fail, _) | (_, StepLevel::Fail) => StepLevel::Fail,
                    (StepLevel::Warn, _) | (_, StepLevel::Warn) => StepLevel::Warn,
                    _ => StepLevel::Ok,
                });
                widgets::note(ui, step_status(worst), &d.verdict);
            }
        });
        if start {
            self.start_diagnosis(&ctx, primary);
        }
    }

    // ───────────────────────────── ping ─────────────────────────────

    fn ping_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let is_running = running(&self.ping_job);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "pulse", "Ping monitor", is_running.then_some((Status::Ok, "Running")));
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Target"));
                ui.add_enabled(!is_running, egui::TextEdit::singleline(&mut self.ping_target).desired_width(220.0).hint_text("host or address"));
                if is_running {
                    if widgets::button(ui, "■ Stop").clicked() {
                        if let Some(j) = &self.ping_job {
                            j.cancel();
                        }
                    }
                } else if widgets::primary_button(ui, "▶ Start").clicked() {
                    let target = self.ping_target.trim().to_string();
                    *self.ping.lock() = PingStats { target: target.clone(), running: true, ..Default::default() };
                    let state = self.ping.clone();
                    self.ping_job = Some(Job::spawn(&ctx, move |jc| {
                        netdiag::ping_loop(&target, &state, &|| jc.cancelled(), &|| jc.egui().request_repaint());
                    }));
                }
                ui.label(widgets::faint("ICMP echo, once a second"));
            });
            ui.add_space(8.0);
            let s = self.ping.lock().clone();
            if let Some(e) = &s.error {
                widgets::error_box(ui, e);
                ui.add_space(6.0);
            }
            let last = match &s.last {
                Some(netdiag::Echo::Reply { ms, .. }) => format!("{ms} ms"),
                Some(netdiag::Echo::Timeout) => "lost".into(),
                Some(netdiag::Echo::Unreachable { why, .. }) => (*why).into(),
                Some(netdiag::Echo::Error(e)) => e.clone(),
                Some(netdiag::Echo::TtlExpired { .. }) => "TTL expired".into(),
                None => "—".into(),
            };
            widgets::footer_cells(
                ui,
                &[
                    ("Address", match s.ip {
                        Some(ip) if s.target != ip.to_string() => format!("{} ({ip})", s.target),
                        Some(ip) => ip.to_string(),
                        None => "—".into(),
                    }),
                    ("Last", last),
                    ("Sent / received", if s.sent > 0 { format!("{} / {}", s.sent, s.received) } else { "—".into() }),
                    ("Loss", s.loss_pct().map(|l| format!("{l:.1} %")).unwrap_or_else(|| "—".into())),
                    ("Min", s.min.map(|v| format!("{v} ms")).unwrap_or_else(|| "—".into())),
                    ("Avg", ms_text(s.avg())),
                    ("Max", s.max.map(|v| format!("{v} ms")).unwrap_or_else(|| "—".into())),
                ],
            );
            ui.add_space(6.0);
            widgets::chart(
                ui,
                vec2(ui.available_width(), 200.0),
                &[Series { data: &s.samples, color: p().chart_line, fill: true }],
                &ChartOpts { min: Some(0.0), capacity: netdiag::PING_HISTORY, fmt: |v| format!("{v:.0} ms"), ..Default::default() },
            );
            ui.label(widgets::faint("Lost replies show as gaps in the line. The last 5 minutes are kept."));
        });
    }

    // ───────────────────────────── traceroute ─────────────────────────────

    fn trace_tab(&mut self, ui: &mut Ui, primary: Option<&NetAdapter>) {
        let ctx = ui.ctx().clone();
        let is_running = running(&self.trace_job);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "globe", "Traceroute", is_running.then_some((Status::Info, "Tracing…")));
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Target"));
                ui.add_enabled(!is_running, egui::TextEdit::singleline(&mut self.trace_target).desired_width(220.0));
                ui.add_enabled(!is_running, egui::Checkbox::new(&mut self.trace_rdns, "Look up names"));
                if is_running {
                    if widgets::button(ui, "■ Stop").clicked() {
                        if let Some(j) = &self.trace_job {
                            j.cancel();
                        }
                    }
                } else if widgets::primary_button(ui, "▶ Trace").clicked() {
                    let target = self.trace_target.trim().to_string();
                    *self.trace.lock() = TraceState { target: target.clone(), ..Default::default() };
                    let state = self.trace.clone();
                    let mut servers: Vec<Ipv4Addr> = primary.map(|a| a.dns.iter().filter_map(|s| s.parse().ok()).collect()).unwrap_or_default();
                    if servers.is_empty() {
                        servers.push(Ipv4Addr::new(1, 1, 1, 1));
                    }
                    if !self.trace_rdns {
                        servers.clear();
                    }
                    self.trace_job = Some(Job::spawn(&ctx, move |jc| {
                        netdiag::traceroute(&target, 30, &servers, &state, &|| jc.cancelled(), &|| jc.egui().request_repaint());
                    }));
                }
            });
            ui.label(widgets::faint("ICMP with increasing TTL, up to 30 hops. Routers that ignore ICMP show as \"no answer\"."));
            ui.add_space(8.0);
            let t = self.trace.lock().clone();
            if let Some(e) = &t.error {
                widgets::error_box(ui, e);
            }
            if t.hops.is_empty() {
                if t.error.is_none() && !is_running {
                    ui.label(widgets::dim("No trace yet."));
                }
                return;
            }
            egui::Grid::new("net-trace").num_columns(4).striped(true).spacing([18.0, 5.0]).min_col_width(40.0).show(ui, |ui| {
                widgets::th(ui, "Hop");
                widgets::th(ui, "Address");
                widgets::th(ui, "Name");
                widgets::th(ui, "Time");
                ui.end_row();
                for h in &t.hops {
                    ui.label(h.ttl.to_string());
                    ui.label(h.addr.map(|a| a.to_string()).unwrap_or_else(|| "*".into()));
                    ui.label(widgets::dim(h.name.clone().unwrap_or_else(|| if h.note.is_empty() { "—".into() } else { h.note.clone() })));
                    ui.label(h.ms.map(|m| format!("{m} ms")).unwrap_or_else(|| "—".into()));
                    ui.end_row();
                }
            });
            if t.done {
                ui.add_space(6.0);
                if t.reached {
                    let ip = t.ip.map(|i| i.to_string()).unwrap_or_default();
                    let who = if t.target == ip { ip } else { format!("{} ({ip})", t.target) };
                    widgets::note(ui, Status::Ok, &format!("Reached {who} in {} hops.", t.hops.len()));
                } else if t.error.is_none() {
                    widgets::note(ui, Status::Warn, "The target was not reached (it may not answer ping, or the trace was stopped).");
                }
            }
        });
    }

    // ───────────────────────────── DNS ─────────────────────────────

    fn dns_tab(&mut self, ui: &mut Ui, primary: Option<&NetAdapter>) {
        let ctx = ui.ctx().clone();
        let is_running = running(&self.dns_job);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "search", "DNS test", None);
            ui.horizontal(|ui| {
                ui.label(widgets::dim("Name"));
                ui.add_enabled(!is_running, egui::TextEdit::singleline(&mut self.dns_name).desired_width(240.0));
                if is_running {
                    widgets::loading(ui, "Querying…");
                } else if widgets::primary_button(ui, "Test").clicked() {
                    let mut servers: Vec<(String, Ipv4Addr)> = primary.map(|a| a.dns.iter().filter_map(|s| s.parse().ok()).map(|ip| ("Adapter".to_string(), ip)).collect()).unwrap_or_default();
                    for (label, ip) in [("Cloudflare", Ipv4Addr::new(1, 1, 1, 1)), ("Google", Ipv4Addr::new(8, 8, 8, 8))] {
                        if !servers.iter().any(|s| s.1 == ip) {
                            servers.push((label.to_string(), ip));
                        }
                    }
                    let name = self.dns_name.trim().to_string();
                    self.dns_job = Some(Job::spawn(&ctx, move |_| netdiag::dns_test(&name, &servers)));
                }
            });
            ui.label(widgets::faint("The Windows resolver, then a hand-built UDP query to each server: your adapter's DNS, 1.1.1.1 and 8.8.8.8."));
            ui.add_space(8.0);
            if self.dns_rows.is_empty() {
                ui.label(widgets::dim("No test yet."));
                return;
            }
            egui::Grid::new("net-dns").num_columns(5).striped(true).spacing([18.0, 5.0]).show(ui, |ui| {
                ui.label("");
                widgets::th(ui, "Server");
                widgets::th(ui, "Address");
                widgets::th(ui, "Time");
                widgets::th(ui, "Answer");
                ui.end_row();
                for r in &self.dns_rows {
                    let st = if r.ok { Status::Ok } else { Status::Crit };
                    ui.label(RichText::new(st.icon()).color(st.color()));
                    ui.label(widgets::strong(&r.label));
                    ui.label(&r.server);
                    ui.label(ms_text(r.ms));
                    ui.label(widgets::dim(&r.result));
                    ui.end_row();
                }
            });
            if let Some(best) = self.dns_rows.iter().skip(1).filter(|r| r.ok).filter_map(|r| r.ms.map(|m| (r, m))).min_by(|a, b| a.1.total_cmp(&b.1)) {
                ui.add_space(6.0);
                widgets::note(ui, Status::Info, &format!("Fastest server: {} ({}) at {}.", best.0.label, best.0.server, ms_text(Some(best.1))));
            }
        });
    }

    // ───────────────────────────── ports ─────────────────────────────

    fn ports_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let is_running = running(&self.port_job);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "lock_closed", "Port check", None);
            egui::Grid::new("net-port-in").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label(widgets::dim("Host"));
                ui.add_enabled(!is_running, egui::TextEdit::singleline(&mut self.port_host).desired_width(240.0));
                ui.end_row();
                ui.label(widgets::dim("Extra ports"));
                ui.add_enabled(!is_running, egui::TextEdit::singleline(&mut self.port_extra).desired_width(240.0).hint_text("e.g. 8000, 9000-9005"));
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if is_running {
                    widgets::loading(ui, "Connecting…");
                } else if widgets::primary_button(ui, "Check ports").clicked() {
                    let mut ports: Vec<(u16, String)> = netdiag::COMMON_PORTS.iter().map(|(p, n)| (*p, n.to_string())).collect();
                    for p in netdiag::parse_ports(&self.port_extra) {
                        if !ports.iter().any(|x| x.0 == p) {
                            ports.push((p, "custom".into()));
                        }
                    }
                    let host = self.port_host.trim().to_string();
                    self.port_job = Some(Job::spawn(&ctx, move |_| netdiag::check_ports(&host, &ports, std::time::Duration::from_millis(1200))));
                }
                ui.label(widgets::faint("TCP connect to common service ports, 1.2 s timeout each (in parallel)."));
            });
            ui.add_space(8.0);
            match &self.port_result {
                None => {
                    ui.label(widgets::dim("No check yet."));
                }
                Some(Err(e)) => widgets::error_box(ui, e),
                Some(Ok((ip, rows))) => {
                    let open = rows.iter().filter(|r| r.result.is_ok()).count();
                    widgets::note(ui, if open > 0 { Status::Info } else { Status::Idle }, &format!("{ip}: {open} open of {} checked.", rows.len()));
                    ui.add_space(6.0);
                    egui::Grid::new("net-ports").num_columns(4).striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                        widgets::th(ui, "Port");
                        widgets::th(ui, "Service");
                        widgets::th(ui, "State");
                        widgets::th(ui, "Time");
                        ui.end_row();
                        for r in rows {
                            ui.label(r.port.to_string());
                            ui.label(&r.name);
                            match &r.result {
                                Ok(ms) => {
                                    ui.label(RichText::new("● open").color(p().ok));
                                    ui.label(ms_text(Some(*ms)));
                                }
                                Err(e) => {
                                    let c = if e == "closed" { p().text_dim } else { p().warn };
                                    ui.label(RichText::new(e).color(c));
                                    ui.label("—");
                                }
                            }
                            ui.end_row();
                        }
                    });
                }
            }
        });
    }

    // ───────────────────────────── public IP ─────────────────────────────

    fn public_ip_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "shield_globe", "Public IP", None);
            ui.label(widgets::dim("The address the internet sees. Sends one request to ipwho.is (ipapi.co if that fails)."));
            ui.add_space(8.0);
            if running(&self.pip_job) {
                widgets::loading(ui, "Asking…");
            } else if widgets::primary_button(ui, if self.pip.is_some() { "Look up again" } else { "Look up public IP" }).clicked() {
                self.pip_job = Some(Job::spawn(&ctx, |_| netdiag::public_ip()));
            }
            ui.add_space(8.0);
            match &self.pip {
                None => {}
                Some(Err(e)) => widgets::error_box(ui, e),
                Some(Ok(ip)) => {
                    let loc = [ip.city.as_str(), ip.region.as_str(), ip.country.as_str()]
                        .iter()
                        .filter(|s| !s.is_empty())
                        .fold(Vec::<&str>::new(), |mut v, s| {
                            if !v.contains(s) {
                                v.push(s);
                            }
                            v
                        })
                        .join(", ");
                    ui.label(widgets::big(&ip.ip, 26.0));
                    ui.add_space(4.0);
                    widgets::kv_grid(ui, "net-pip", &[("Provider", or_dash(&ip.isp)), ("Location", or_dash(&loc)), ("Source", ip.source.to_string())]);
                }
            }
        });
    }

    // ───────────────────────────── speed test ─────────────────────────────

    fn speed_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let is_running = running(&self.speed_job);
        widgets::card(ui, |ui| {
            widgets::card_header(ui, "gauge", "Speed test", None);
            ui.label(widgets::dim("Downloads and uploads test data from speed.cloudflare.com for about 8 seconds each (up to ~150 MB)."));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if is_running {
                    if widgets::button(ui, "■ Stop").clicked() {
                        self.speed_stop.store(true, Ordering::Relaxed);
                    }
                } else if widgets::primary_button(ui, "▶ Start speed test").clicked() {
                    *self.speed.lock() = SpeedState { running: true, phase: "Starting".into(), ..Default::default() };
                    self.speed_stop.store(false, Ordering::Relaxed);
                    let state = self.speed.clone();
                    let stop = self.speed_stop.clone();
                    let c = ctx.clone();
                    self.speed_job = Some(Job::spawn(&ctx, move |_| {
                        netdiag::speed_test(state, Arc::new(move || stop.load(Ordering::Relaxed)), Arc::new(move || c.request_repaint()));
                    }));
                }
                let s = self.speed.lock();
                if is_running {
                    widgets::spinner(ui);
                    ui.label(widgets::strong(format!("{} — {:.1} Mb/s", s.phase, s.live_mbps)));
                }
            });
            ui.add_space(10.0);
            let s = self.speed.lock().clone();
            if let Some(e) = &s.error {
                widgets::error_box(ui, e);
                ui.add_space(6.0);
            }
            let mb = |v: Option<f64>| v.map(|x| if x >= 100.0 { format!("{x:.0}") } else { format!("{x:.1}") }).unwrap_or_else(|| "—".into());
            ui.columns(4, |cols| {
                big_stat(&mut cols[0], "Download", &mb(s.down_mbps), "Mb/s", p().chart_line);
                big_stat(&mut cols[1], "Upload", &mb(s.up_mbps), "Mb/s", p().ok);
                big_stat(&mut cols[2], "Latency", &s.latency_ms.map(|v| format!("{v:.0}")).unwrap_or_else(|| "—".into()), "ms", p().text);
                big_stat(&mut cols[3], "Jitter", &s.jitter_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "—".into()), "ms", p().text);
            });
            ui.add_space(8.0);
            let cap = s.down_samples.len().max(s.up_samples.len()).max(60);
            ui.columns(2, |cols| {
                cols[0].label(widgets::small("Download"));
                let w = cols[0].available_width();
                widgets::chart(&mut cols[0], vec2(w, 120.0), &[Series { data: &s.down_samples, color: p().chart_line, fill: true }], &ChartOpts { min: Some(0.0), capacity: cap, fmt: |v| format!("{v:.0} Mb/s"), ..Default::default() });
                cols[1].label(widgets::small("Upload"));
                let w = cols[1].available_width();
                widgets::chart(&mut cols[1], vec2(w, 120.0), &[Series { data: &s.up_samples, color: p().ok, fill: true }], &ChartOpts { min: Some(0.0), capacity: cap, fmt: |v| format!("{v:.0} Mb/s"), ..Default::default() });
            });
            if s.bytes_down + s.bytes_up > 0 {
                ui.label(widgets::faint(format!("Transferred: {} down, {} up", fmt_bytes(s.bytes_down), fmt_bytes(s.bytes_up))));
            }
        });
    }

    // ───────────────────────────── Wi-Fi ─────────────────────────────

    fn wifi_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.wifi.ensure(&ctx, || Ok(netwifi::query()));
        let mut refresh = false;
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("📶").size(16.0).color(p().accent));
                ui.label(RichText::new("Wi-Fi").font(theme::bold(16.0)).color(p().text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.wifi.is_loading() {
                        widgets::spinner(ui);
                    } else if widgets::button(ui, "⟳ Refresh").clicked() {
                        refresh = true;
                    }
                });
            });
            ui.add_space(4.0);
            match self.wifi.get() {
                None => widgets::loading(ui, "Reading Wi-Fi…"),
                Some(WifiState::NoAdapter(msg)) => widgets::note(ui, Status::Idle, msg),
                Some(WifiState::Off { adapter }) => widgets::note(ui, Status::Warn, &format!("Wi-Fi is turned off on {adapter}. Turn it on in Windows settings or with the keyboard's wireless key.")),
                Some(WifiState::Ready { adapter, state, current, networks }) => {
                    ui.label(widgets::dim(format!("{adapter} — {state}")));
                    ui.add_space(6.0);
                    match current {
                        Some(c) => {
                            ui.horizontal(|ui| {
                                ui.label(widgets::big(or_dash(&c.ssid), 20.0));
                                widgets::pill(ui, signal_status(c.signal_pct), &format!("{} %", c.signal_pct));
                            });
                            ui.add_space(4.0);
                            let chan = match (c.channel, c.band) {
                                (Some(ch), Some(b)) => format!("{ch} ({b})"),
                                _ => "—".into(),
                            };
                            widgets::kv_grid(
                                ui,
                                "net-wifi-cur",
                                &[
                                    ("Signal", format!("{} %{}", c.signal_pct, c.rssi.map(|r| format!(" · {r} dBm")).unwrap_or_default())),
                                    ("Channel", chan),
                                    ("Standard", c.phy.to_string()),
                                    ("Link rate", if c.rx_mbps > 0.0 { format!("↓ {:.0} Mb/s · ↑ {:.0} Mb/s", c.rx_mbps, c.tx_mbps) } else { "—".into() }),
                                    ("Security", c.auth.to_string()),
                                    ("Access point", or_dash(&c.bssid)),
                                    ("Profile", or_dash(&c.profile)),
                                ],
                            );
                        }
                        None => widgets::note(ui, Status::Idle, "Not connected to a Wi-Fi network."),
                    }
                    ui.add_space(10.0);
                    widgets::section(ui, &format!("Nearby networks ({})", networks.len()));
                    ui.label(widgets::faint("From the adapter's last scan. Windows rescans every minute or so."));
                    ui.add_space(4.0);
                    if networks.is_empty() {
                        ui.label(widgets::dim("No networks in range."));
                    } else {
                        egui::Grid::new("net-wifi-list").num_columns(5).striped(true).spacing([18.0, 5.0]).show(ui, |ui| {
                            widgets::th(ui, "Network");
                            widgets::th(ui, "Signal");
                            widgets::th(ui, "Channel");
                            widgets::th(ui, "Band");
                            widgets::th(ui, "Security");
                            ui.end_row();
                            for n in networks {
                                let name = if n.ssid.is_empty() { "(hidden)".to_string() } else { n.ssid.clone() };
                                if n.connected {
                                    ui.label(RichText::new(format!("● {name}")).color(p().ok).strong());
                                } else {
                                    ui.label(name);
                                }
                                ui.horizontal(|ui| {
                                    widgets::bar(ui, 70.0, 6.0, n.signal_pct as f32 / 100.0, signal_status(n.signal_pct).color());
                                    ui.label(widgets::small(match n.rssi {
                                        Some(r) => format!("{} % · {r} dBm", n.signal_pct),
                                        None => format!("{} %", n.signal_pct),
                                    }));
                                })
                                .response
                                .on_hover_text(format!("{} access point(s){}", n.bssids, if n.has_profile { " · saved network" } else { "" }));
                                ui.label(n.channel.map(|c| c.to_string()).unwrap_or_else(|| "—".into()));
                                ui.label(n.band.unwrap_or("—"));
                                ui.label(if n.secured { n.auth } else { "Open" });
                                ui.end_row();
                            }
                        });
                    }
                }
            }
            if let Some(e) = self.wifi.error() {
                widgets::error_box(ui, e);
            }
        });
        if refresh {
            self.wifi.reload(&ctx, || Ok(netwifi::query()));
        }
    }
}

fn signal_status(pct: u32) -> Status {
    match pct {
        60.. => Status::Ok,
        35..=59 => Status::Warn,
        _ => Status::Crit,
    }
}

fn big_stat(ui: &mut Ui, label: &str, value: &str, unit: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.label(widgets::dim(label));
        ui.horizontal(|ui| {
            ui.label(RichText::new(value).font(theme::bold(30.0)).color(color));
            ui.label(widgets::dim(unit));
        });
    });
}

fn adapters_table(ui: &mut Ui, list: &[&NetAdapter]) {
    egui::ScrollArea::horizontal().id_salt("net-adapters-scroll").show(ui, |ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        egui::Grid::new("net-adapters").num_columns(7).striped(true).spacing([16.0, 6.0]).show(ui, |ui| {
            for h in ["Adapter", "Status", "IPv4", "Gateway", "DNS", "MAC", "Link"] {
                widgets::th(ui, h);
            }
            ui.end_row();
            for a in list {
                ui.vertical(|ui| {
                    ui.label(widgets::strong(truncate(&adapter_label(a), 30)));
                    ui.label(widgets::faint(truncate(&a.name, 38)));
                });
                if a.connected {
                    ui.label(RichText::new("● Connected").color(p().ok));
                } else {
                    ui.label(widgets::dim(if a.status.is_empty() { "Disconnected".to_string() } else { a.status.clone() }));
                }
                ui.label(if a.ipv4.is_empty() { "—".into() } else { a.ipv4.join("\n") });
                ui.label(if a.gateway.is_empty() { "—".into() } else { a.gateway.join("\n") });
                ui.label(if a.dns.is_empty() { "—".into() } else { a.dns.iter().take(3).cloned().collect::<Vec<_>>().join("\n") });
                ui.label(widgets::dim(or_dash(&a.mac)));
                ui.label(if a.connected { fmt_link(a.speed_bps) } else { "—".into() });
                ui.end_row();
            }
        });
    });
}
