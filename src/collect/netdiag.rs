// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (network tools) © Paul Chirilă — unofficial Rust port.
//
//! Network diagnosis: ICMP echo (ping / traceroute), hand-built DNS queries, TCP port checks, public IP and the
//! speed test. Every function here does blocking I/O and is meant for a worker thread started by a button press —
//! nothing in this module runs when a page is merely opened.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

// ───────────────────────────── ICMP ─────────────────────────────

/// IcmpSendEcho wants the IPv4 address as the in-memory (network order) bytes read as a native u32.
pub fn ip_to_u32(ip: Ipv4Addr) -> u32 {
    u32::from_ne_bytes(ip.octets())
}

pub fn u32_to_ip(v: u32) -> Ipv4Addr {
    Ipv4Addr::from(v.to_ne_bytes())
}

/// The outcome of one echo request.
#[derive(Clone, Debug, PartialEq)]
pub enum Echo {
    Reply { from: Ipv4Addr, ms: u32 },
    /// A router on the way answered "time to live exceeded" (traceroute hop).
    TtlExpired { from: Ipv4Addr, ms: u32 },
    Unreachable { from: Option<Ipv4Addr>, why: &'static str },
    Timeout,
    Error(String),
}

impl Echo {
    pub fn ms(&self) -> Option<u32> {
        match self {
            Echo::Reply { ms, .. } | Echo::TtlExpired { ms, .. } => Some(*ms),
            _ => None,
        }
    }
    pub fn from(&self) -> Option<Ipv4Addr> {
        match self {
            Echo::Reply { from, .. } | Echo::TtlExpired { from, .. } => Some(*from),
            Echo::Unreachable { from, .. } => *from,
            _ => None,
        }
    }
}

fn status_text(code: u32) -> Option<&'static str> {
    Some(match code {
        11002 => "network unreachable",
        11003 => "host unreachable",
        11004 => "protocol unreachable",
        11005 => "port unreachable",
        11018 => "bad route",
        11050 => "general failure",
        _ => return None,
    })
}

/// An open ICMP handle (IcmpCreateFile); closed on drop.
pub struct Icmp(windows::Win32::Foundation::HANDLE);

// The handle is only a kernel object reference; IcmpSendEcho may be called from any thread.
unsafe impl Send for Icmp {}

impl Icmp {
    pub fn open() -> Result<Self, String> {
        use windows::Win32::NetworkManagement::IpHelper::IcmpCreateFile;
        unsafe { IcmpCreateFile() }.map(Icmp).map_err(|e| format!("ICMP is not available: {e}"))
    }

    /// Sends one echo request with the given TTL and waits up to `timeout_ms`.
    pub fn echo(&self, ip: Ipv4Addr, ttl: u8, timeout_ms: u32) -> Echo {
        use windows::Win32::Foundation::GetLastError;
        use windows::Win32::NetworkManagement::IpHelper::{
            ICMP_ECHO_REPLY, IP_OPTION_INFORMATION, IP_REQ_TIMED_OUT, IP_SUCCESS, IP_TTL_EXPIRED_TRANSIT, IcmpSendEcho,
        };
        const PAYLOAD: usize = 32;
        let data = [0x61u8; PAYLOAD];
        let opts = IP_OPTION_INFORMATION { Ttl: ttl.max(1), ..Default::default() };
        // Reply struct + payload + 8 bytes for an ICMP error, with plenty of slack; u64 keeps it aligned.
        let mut buf = [0u64; 128];
        let n = unsafe {
            IcmpSendEcho(
                self.0,
                ip_to_u32(ip),
                data.as_ptr() as *const _,
                PAYLOAD as u16,
                Some(&opts),
                buf.as_mut_ptr() as *mut _,
                std::mem::size_of_val(&buf) as u32,
                timeout_ms,
            )
        };
        if n == 0 {
            let code = unsafe { GetLastError() }.0;
            return match code {
                c if c == IP_REQ_TIMED_OUT => Echo::Timeout,
                c if c == IP_TTL_EXPIRED_TRANSIT => Echo::Timeout, // no reply data to say who answered
                c => match status_text(c) {
                    Some(why) => Echo::Unreachable { from: None, why },
                    None => Echo::Error(format!("error {c}")),
                },
            };
        }
        let r: ICMP_ECHO_REPLY = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const ICMP_ECHO_REPLY) };
        let from = u32_to_ip(r.Address);
        match r.Status {
            s if s == IP_SUCCESS => Echo::Reply { from, ms: r.RoundTripTime },
            s if s == IP_TTL_EXPIRED_TRANSIT => Echo::TtlExpired { from, ms: r.RoundTripTime },
            s if s == IP_REQ_TIMED_OUT => Echo::Timeout,
            s => match status_text(s) {
                Some(why) => Echo::Unreachable { from: Some(from), why },
                None => Echo::Error(format!("status {s}")),
            },
        }
    }
}

impl Drop for Icmp {
    fn drop(&mut self) {
        use windows::Win32::NetworkManagement::IpHelper::IcmpCloseHandle;
        unsafe {
            let _ = IcmpCloseHandle(self.0);
        }
    }
}

/// Resolves a host name or literal to its first IPv4 address (system resolver).
pub fn resolve_v4(host: &str) -> Result<Ipv4Addr, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("Enter a host name or address".into());
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip);
    }
    let addrs = (host, 0u16).to_socket_addrs().map_err(|e| format!("Cannot resolve {host}: {e}"))?;
    addrs
        .filter_map(|a| match a.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .next()
        .ok_or_else(|| format!("{host} has no IPv4 address"))
}

/// Sleeps up to `d`, waking early when `stop` turns true. Returns true when stopped.
pub fn sleep_unless(d: Duration, stop: &dyn Fn() -> bool) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if stop() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40).min(end.saturating_duration_since(Instant::now())));
    }
    stop()
}

// ───────────────────────────── ping monitor ─────────────────────────────

pub const PING_HISTORY: usize = 300;

/// Shared state of a running ping monitor (written by the worker, read by the UI).
#[derive(Clone, Debug, Default)]
pub struct PingStats {
    pub target: String,
    pub ip: Option<Ipv4Addr>,
    /// round-trip times in ms; NaN = lost
    pub samples: Vec<f32>,
    pub sent: u32,
    pub received: u32,
    pub min: Option<u32>,
    pub max: Option<u32>,
    pub sum: u64,
    pub last: Option<Echo>,
    pub error: Option<String>,
    pub running: bool,
}

impl PingStats {
    pub fn loss_pct(&self) -> Option<f32> {
        (self.sent > 0).then(|| (self.sent - self.received) as f32 * 100.0 / self.sent as f32)
    }
    pub fn avg(&self) -> Option<f64> {
        (self.received > 0).then(|| self.sum as f64 / self.received as f64)
    }
    pub fn record(&mut self, e: Echo) {
        self.sent += 1;
        match &e {
            Echo::Reply { ms, .. } => {
                self.received += 1;
                self.sum += *ms as u64;
                self.min = Some(self.min.map_or(*ms, |m| m.min(*ms)));
                self.max = Some(self.max.map_or(*ms, |m| m.max(*ms)));
                self.samples.push(*ms as f32);
            }
            _ => self.samples.push(f32::NAN),
        }
        if self.samples.len() > PING_HISTORY {
            let extra = self.samples.len() - PING_HISTORY;
            self.samples.drain(..extra);
        }
        self.last = Some(e);
    }
}

/// Pings `target` once a second until `stop()` is true. Runs on a worker thread.
pub fn ping_loop(target: &str, state: &Arc<Mutex<PingStats>>, stop: &dyn Fn() -> bool, repaint: &dyn Fn()) {
    let fail = |msg: String| {
        let mut s = state.lock();
        s.error = Some(msg);
        s.running = false;
        repaint();
    };
    let ip = match resolve_v4(target) {
        Ok(ip) => ip,
        Err(e) => return fail(e),
    };
    let icmp = match Icmp::open() {
        Ok(i) => i,
        Err(e) => return fail(e),
    };
    state.lock().ip = Some(ip);
    while !stop() {
        let t0 = Instant::now();
        let e = icmp.echo(ip, 128, 1000);
        state.lock().record(e);
        repaint();
        if sleep_unless(Duration::from_secs(1).saturating_sub(t0.elapsed()), stop) {
            break;
        }
    }
    state.lock().running = false;
    repaint();
}

// ───────────────────────────── traceroute ─────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Hop {
    pub ttl: u8,
    pub addr: Option<Ipv4Addr>,
    pub ms: Option<u32>,
    pub name: Option<String>,
    pub note: String,
}

#[derive(Clone, Debug, Default)]
pub struct TraceState {
    pub target: String,
    pub ip: Option<Ipv4Addr>,
    pub hops: Vec<Hop>,
    pub done: bool,
    pub reached: bool,
    pub error: Option<String>,
}

/// ICMP traceroute: one probe per TTL (a second one when the first times out), up to `max_hops`.
/// When `rdns_servers` is not empty, each hop's name is looked up with a PTR query to the first answering server.
pub fn traceroute(target: &str, max_hops: u8, rdns_servers: &[Ipv4Addr], state: &Arc<Mutex<TraceState>>, stop: &dyn Fn() -> bool, repaint: &dyn Fn()) {
    let finish = |err: Option<String>| {
        let mut s = state.lock();
        s.error = err;
        s.done = true;
        repaint();
    };
    let ip = match resolve_v4(target) {
        Ok(ip) => ip,
        Err(e) => return finish(Some(e)),
    };
    let icmp = match Icmp::open() {
        Ok(i) => i,
        Err(e) => return finish(Some(e)),
    };
    state.lock().ip = Some(ip);
    for ttl in 1..=max_hops {
        if stop() {
            break;
        }
        let mut e = icmp.echo(ip, ttl, 1500);
        if e == Echo::Timeout && !stop() {
            e = icmp.echo(ip, ttl, 1500);
        }
        let mut hop = Hop { ttl, addr: e.from(), ms: e.ms(), ..Default::default() };
        hop.note = match &e {
            Echo::Timeout => "no answer".into(),
            Echo::Unreachable { why, .. } => (*why).into(),
            Echo::Error(s) => s.clone(),
            _ => String::new(),
        };
        let reached = matches!(e, Echo::Reply { .. });
        state.lock().hops.push(hop.clone());
        repaint();
        if let (Some(a), false) = (hop.addr, rdns_servers.is_empty()) {
            if let Some(name) = reverse_dns(a, rdns_servers) {
                if let Some(h) = state.lock().hops.iter_mut().find(|h| h.ttl == ttl) {
                    h.name = Some(name);
                }
                repaint();
            }
        }
        if reached {
            state.lock().reached = true;
            break;
        }
        if matches!(e, Echo::Unreachable { .. }) {
            break;
        }
    }
    finish(None);
}

/// PTR lookup with a raw DNS query (the first server that answers wins).
pub fn reverse_dns(ip: Ipv4Addr, servers: &[Ipv4Addr]) -> Option<String> {
    let name = ptr_name(ip);
    for s in servers {
        if let Ok((ans, _)) = udp_query(*s, &name, QTYPE_PTR, Duration::from_millis(1200)) {
            return ans.names.into_iter().next();
        }
    }
    None
}

pub fn ptr_name(ip: Ipv4Addr) -> String {
    let o = ip.octets();
    format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
}

// ───────────────────────────── DNS ─────────────────────────────

pub const QTYPE_A: u16 = 1;
pub const QTYPE_CNAME: u16 = 5;
pub const QTYPE_PTR: u16 = 12;

/// Builds a standard recursive query for one name.
pub fn build_query(id: u16, name: &str, qtype: u16) -> Result<Vec<u8>, String> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() {
        return Err("empty name".into());
    }
    let mut p = Vec::with_capacity(18 + name.len());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
    p.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    p.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN, NS, AR
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("bad label in {name}"));
        }
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.push(0);
    if p.len() - 12 > 255 {
        return Err("name too long".into());
    }
    p.extend_from_slice(&qtype.to_be_bytes());
    p.extend_from_slice(&1u16.to_be_bytes()); // IN
    Ok(p)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DnsAnswer {
    pub rcode: u8,
    pub addrs: Vec<Ipv4Addr>,
    /// CNAME / PTR targets, in answer order
    pub names: Vec<String>,
}

pub fn rcode_text(rcode: u8) -> &'static str {
    match rcode {
        0 => "OK",
        1 => "format error",
        2 => "server failure",
        3 => "name does not exist",
        4 => "not implemented",
        5 => "refused",
        _ => "error",
    }
}

fn be16(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]])).ok_or_else(|| "truncated packet".to_string())
}

/// Reads a (possibly compressed) name at `pos`; returns it and the position right after it in the original stream.
pub fn read_name(buf: &[u8], mut pos: usize) -> Result<(String, usize), String> {
    let mut labels: Vec<String> = Vec::new();
    let mut end: Option<usize> = None;
    let mut jumps = 0;
    loop {
        let len = *buf.get(pos).ok_or("truncated name")? as usize;
        if len & 0xC0 == 0xC0 {
            let ptr = (be16(buf, pos)? & 0x3FFF) as usize;
            end.get_or_insert(pos + 2);
            jumps += 1;
            if jumps > 32 {
                return Err("compression loop".into());
            }
            pos = ptr;
            continue;
        }
        if len == 0 {
            let next = end.unwrap_or(pos + 1);
            return Ok((labels.join("."), next));
        }
        let label = buf.get(pos + 1..pos + 1 + len).ok_or("truncated label")?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
}

/// Parses a response to a query with the given id.
pub fn parse_response(buf: &[u8], id: u16) -> Result<DnsAnswer, String> {
    if buf.len() < 12 {
        return Err("short packet".into());
    }
    if be16(buf, 0)? != id {
        return Err("id mismatch".into());
    }
    let flags = be16(buf, 2)?;
    if flags & 0x8000 == 0 {
        return Err("not a response".into());
    }
    let mut ans = DnsAnswer { rcode: (flags & 0x000F) as u8, ..Default::default() };
    let qd = be16(buf, 4)? as usize;
    let an = be16(buf, 6)? as usize;
    let mut pos = 12;
    for _ in 0..qd {
        let (_, next) = read_name(buf, pos)?;
        pos = next + 4;
    }
    for _ in 0..an {
        let (_, next) = read_name(buf, pos)?;
        pos = next;
        let rtype = be16(buf, pos)?;
        let rdlen = be16(buf, pos + 8)? as usize;
        let rdata = pos + 10;
        if buf.len() < rdata + rdlen {
            return Err("truncated record".into());
        }
        match rtype {
            QTYPE_A if rdlen == 4 => ans.addrs.push(Ipv4Addr::new(buf[rdata], buf[rdata + 1], buf[rdata + 2], buf[rdata + 3])),
            QTYPE_CNAME | QTYPE_PTR => ans.names.push(read_name(buf, rdata)?.0),
            _ => {}
        }
        pos = rdata + rdlen;
    }
    Ok(ans)
}

fn query_id() -> u16 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (n ^ (n >> 16)) as u16 ^ (std::process::id() as u16)
}

/// One UDP query to `server`:53. Returns the answer and the round-trip time in ms.
pub fn udp_query(server: Ipv4Addr, name: &str, qtype: u16, timeout: Duration) -> Result<(DnsAnswer, f64), String> {
    let id = query_id();
    let q = build_query(id, name, qtype)?;
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    sock.send_to(&q, SocketAddr::from((server, 53))).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = sock.recv_from(&mut buf).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "no answer (timeout)".to_string(),
            _ => e.to_string(),
        })?;
        if from.ip() != IpAddr::V4(server) {
            continue;
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        match parse_response(&buf[..n], id) {
            Err(e) if e == "id mismatch" => continue,
            r => return r.map(|a| (a, ms)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DnsRow {
    pub server: String,
    pub label: String,
    pub ms: Option<f64>,
    pub result: String,
    pub ok: bool,
}

/// The DNS test: system resolver, then raw A queries to each server.
pub fn dns_test(name: &str, servers: &[(String, Ipv4Addr)]) -> Vec<DnsRow> {
    let mut rows = Vec::new();
    let t0 = Instant::now();
    let sys = (name.trim(), 0u16).to_socket_addrs();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    rows.push(match sys {
        Ok(a) => {
            let list: Vec<String> = a.map(|s| s.ip().to_string()).take(3).collect();
            DnsRow { server: "Windows resolver".into(), label: "System".into(), ms: Some(ms), ok: !list.is_empty(), result: if list.is_empty() { "no address".into() } else { list.join(", ") } }
        }
        Err(e) => DnsRow { server: "Windows resolver".into(), label: "System".into(), ms: None, ok: false, result: e.to_string() },
    });
    for (label, ip) in servers {
        rows.push(match udp_query(*ip, name, QTYPE_A, Duration::from_secs(2)) {
            Ok((a, ms)) => {
                let ok = a.rcode == 0 && !a.addrs.is_empty();
                let result = if a.rcode != 0 {
                    rcode_text(a.rcode).to_string()
                } else if a.addrs.is_empty() {
                    if a.names.is_empty() { "no address".into() } else { format!("alias {}", a.names.join(" → ")) }
                } else {
                    a.addrs.iter().take(3).map(|x| x.to_string()).collect::<Vec<_>>().join(", ")
                };
                DnsRow { server: ip.to_string(), label: label.clone(), ms: Some(ms), result, ok }
            }
            Err(e) => DnsRow { server: ip.to_string(), label: label.clone(), ms: None, result: e, ok: false },
        });
    }
    rows
}

// ───────────────────────────── ports ─────────────────────────────

pub const COMMON_PORTS: &[(u16, &str)] = &[
    (21, "FTP"),
    (22, "SSH"),
    (23, "Telnet"),
    (25, "SMTP"),
    (53, "DNS"),
    (80, "HTTP"),
    (110, "POP3"),
    (135, "RPC"),
    (139, "NetBIOS"),
    (143, "IMAP"),
    (443, "HTTPS"),
    (445, "SMB"),
    (993, "IMAPS"),
    (1433, "SQL Server"),
    (3306, "MySQL"),
    (3389, "Remote Desktop"),
    (5432, "PostgreSQL"),
    (5900, "VNC"),
    (8080, "HTTP alt"),
];

/// Parses "8000, 9000-9002" into ports (at most 64; invalid parts are ignored).
pub fn parse_ports(s: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for part in s.split([',', ' ', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
                if a > 0 && a <= b {
                    out.extend((a..=b).take(64));
                }
            }
        } else if let Ok(p) = part.parse::<u16>() {
            if p > 0 {
                out.push(p);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out.truncate(64);
    out
}

#[derive(Clone, Debug)]
pub struct PortRow {
    pub port: u16,
    pub name: String,
    /// Ok(ms) when open
    pub result: Result<f64, String>,
}

/// TCP connect to each port (in parallel), with a timeout.
pub fn check_ports(host: &str, ports: &[(u16, String)], timeout: Duration) -> Result<(Ipv4Addr, Vec<PortRow>), String> {
    let ip = resolve_v4(host)?;
    let handles: Vec<_> = ports
        .iter()
        .cloned()
        .map(|(port, name)| {
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let result = match TcpStream::connect_timeout(&SocketAddr::from((ip, port)), timeout) {
                    Ok(_) => Ok(t0.elapsed().as_secs_f64() * 1000.0),
                    Err(e) => Err(match e.kind() {
                        std::io::ErrorKind::ConnectionRefused => "closed".to_string(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "no answer (filtered)".to_string(),
                        _ => e.to_string(),
                    }),
                };
                PortRow { port, name, result }
            })
        })
        .collect();
    let mut rows: Vec<PortRow> = handles.into_iter().filter_map(|h| h.join().ok()).collect();
    rows.sort_by_key(|r| r.port);
    Ok((ip, rows))
}

// ───────────────────────────── HTTP ─────────────────────────────

/// A ureq agent using the Windows TLS stack and certificate store.
pub fn http_agent(timeout: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .user_agent(concat!("rigsight/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
    let mut r = agent.get(url).call().map_err(|e| e.to_string())?;
    r.body_mut().with_config().limit(256 * 1024).read_to_string().map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PublicIp {
    pub ip: String,
    pub isp: String,
    pub city: String,
    pub region: String,
    pub country: String,
    pub source: &'static str,
}

fn js(v: &serde_json::Value, path: &[&str]) -> String {
    let mut cur = v;
    for k in path {
        match cur.get(k) {
            Some(x) => cur = x,
            None => return String::new(),
        }
    }
    cur.as_str().unwrap_or_default().trim().to_string()
}

fn valid_ip(s: &str) -> bool {
    s.parse::<IpAddr>().is_ok()
}

pub fn parse_ipwhois(body: &str) -> Option<PublicIp> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        return None;
    }
    let ip = js(&v, &["ip"]);
    if !valid_ip(&ip) {
        return None;
    }
    let mut isp = js(&v, &["connection", "isp"]);
    if isp.is_empty() {
        isp = js(&v, &["connection", "org"]);
    }
    Some(PublicIp { ip, isp, city: js(&v, &["city"]), region: js(&v, &["region"]), country: js(&v, &["country"]), source: "ipwho.is" })
}

pub fn parse_ipapi(body: &str) -> Option<PublicIp> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if v.get("error").and_then(|s| s.as_bool()) == Some(true) {
        return None;
    }
    let ip = js(&v, &["ip"]);
    if !valid_ip(&ip) {
        return None;
    }
    Some(PublicIp { ip, isp: js(&v, &["org"]), city: js(&v, &["city"]), region: js(&v, &["region"]), country: js(&v, &["country_name"]), source: "ipapi.co" })
}

/// Public address and provider: ipwho.is, falling back to ipapi.co.
pub fn public_ip() -> Result<PublicIp, String> {
    let agent = http_agent(Duration::from_secs(8));
    let first = get_text(&agent, "https://ipwho.is/");
    if let Some(p) = first.as_deref().ok().and_then(parse_ipwhois) {
        return Ok(p);
    }
    match get_text(&agent, "https://ipapi.co/json/") {
        Ok(b) => parse_ipapi(&b).ok_or_else(|| "Both services answered without a usable address".to_string()),
        Err(e2) => Err(match first {
            Err(e1) => format!("ipwho.is: {e1}; ipapi.co: {e2}"),
            Ok(_) => format!("ipapi.co: {e2}"),
        }),
    }
}

// ───────────────────────────── speed test ─────────────────────────────

pub const SPEED_HOST: &str = "https://speed.cloudflare.com";

#[derive(Clone, Debug, Default)]
pub struct SpeedState {
    pub phase: String,
    pub latency_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    /// current rate of the running phase
    pub live_mbps: f64,
    pub down_samples: Vec<f32>,
    pub up_samples: Vec<f32>,
    pub bytes_down: u64,
    pub bytes_up: u64,
    pub error: Option<String>,
    pub running: bool,
}

pub fn mbps(bytes: u64, secs: f64) -> f64 {
    if secs <= 0.0 { 0.0 } else { bytes as f64 * 8.0 / secs / 1_000_000.0 }
}

/// Median and mean absolute successive difference (jitter) of latency samples.
pub fn latency_stats(samples: &[f64]) -> Option<(f64, f64)> {
    if samples.is_empty() {
        return None;
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let med = if s.len() % 2 == 1 { s[s.len() / 2] } else { (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0 };
    let jitter = if samples.len() > 1 { samples.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (samples.len() - 1) as f64 } else { 0.0 };
    Some((med, jitter))
}

const PHASE_SECS: f64 = 8.0;
const DOWN_CHUNK: u64 = 25_000_000;
const DOWN_MAX: u64 = 100_000_000;
const UP_CHUNK: u64 = 10_000_000;
const UP_MAX: u64 = 50_000_000;

/// A reader that produces `remaining` zero bytes and counts them into the shared state.
struct UploadBody {
    remaining: u64,
    state: Arc<Mutex<SpeedState>>,
    start: Instant,
    total_before: u64,
    last_sample: Instant,
    stop: Arc<dyn Fn() -> bool + Send + Sync>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl Read for UploadBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 || self.start.elapsed().as_secs_f64() >= PHASE_SECS {
            return Ok(0);
        }
        if (self.stop)() {
            // end the body; the caller checks stop() and reports "Cancelled"
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.remaining).min(64 * 1024) as usize;
        buf[..n].fill(0);
        self.remaining -= n as u64;
        let mut s = self.state.lock();
        s.bytes_up += n as u64;
        if self.last_sample.elapsed() >= Duration::from_millis(250) {
            self.last_sample = Instant::now();
            let rate = mbps(s.bytes_up - self.total_before, self.start.elapsed().as_secs_f64());
            s.live_mbps = rate;
            s.up_samples.push(rate as f32);
            drop(s);
            (self.repaint)();
        }
        Ok(n)
    }
}

/// Latency, download and upload against speed.cloudflare.com. Writes progress into `state`.
pub fn speed_test(state: Arc<Mutex<SpeedState>>, stop: Arc<dyn Fn() -> bool + Send + Sync>, repaint: Arc<dyn Fn() + Send + Sync>) {
    let set_phase = |p: &str| {
        let mut s = state.lock();
        s.phase = p.into();
        s.live_mbps = 0.0;
        drop(s);
        repaint();
    };
    let fail = |e: String| {
        let mut s = state.lock();
        s.error = Some(e);
        s.running = false;
        s.phase = "Stopped".into();
        drop(s);
        repaint();
    };
    let agent = http_agent(Duration::from_secs(30));

    // latency: one warm-up (TLS handshake), then small requests on the pooled connection
    set_phase("Latency");
    let mut lat = Vec::new();
    for i in 0..9 {
        if stop() {
            return fail("Cancelled".into());
        }
        let t0 = Instant::now();
        match agent.get(&format!("{SPEED_HOST}/__down?bytes=0")).call() {
            Ok(mut r) => {
                let _ = r.body_mut().read_to_vec();
                if i > 0 {
                    lat.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Err(e) => return fail(format!("Cannot reach the speed test server: {e}")),
        }
    }
    if let Some((med, jit)) = latency_stats(&lat) {
        let mut s = state.lock();
        s.latency_ms = Some(med);
        s.jitter_ms = Some(jit);
    }

    // download
    set_phase("Download");
    let start = Instant::now();
    let mut last = Instant::now();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    'down: while start.elapsed().as_secs_f64() < PHASE_SECS && total < DOWN_MAX {
        let mut r = match agent.get(&format!("{SPEED_HOST}/__down?bytes={DOWN_CHUNK}")).call() {
            Ok(r) => r,
            Err(e) => return fail(format!("Download failed: {e}")),
        };
        let mut rd = r.body_mut().with_config().limit(DOWN_CHUNK + 1024).reader();
        loop {
            if stop() {
                return fail("Cancelled".into());
            }
            let n = match rd.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => return fail(format!("Download failed: {e}")),
            };
            total += n as u64;
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                let rate = mbps(total, start.elapsed().as_secs_f64());
                let mut s = state.lock();
                s.bytes_down = total;
                s.live_mbps = rate;
                s.down_samples.push(rate as f32);
                drop(s);
                repaint();
            }
            // stop mid-chunk when the time is up, so slow links never run into the request timeout
            if start.elapsed().as_secs_f64() >= PHASE_SECS {
                break 'down;
            }
        }
    }
    {
        let mut s = state.lock();
        s.bytes_down = total;
        s.down_mbps = Some(mbps(total, start.elapsed().as_secs_f64()));
    }

    // upload
    set_phase("Upload");
    let start = Instant::now();
    let up_before = state.lock().bytes_up;
    let sent = || state.lock().bytes_up - up_before;
    while start.elapsed().as_secs_f64() < PHASE_SECS && sent() < UP_MAX {
        if stop() {
            return fail("Cancelled".into());
        }
        let body = UploadBody {
            remaining: UP_CHUNK,
            state: state.clone(),
            start,
            total_before: up_before,
            last_sample: Instant::now(),
            stop: stop.clone(),
            repaint: repaint.clone(),
        };
        let r = agent
            .post(&format!("{SPEED_HOST}/__up"))
            .header("Content-Type", "application/octet-stream")
            .send(ureq::SendBody::from_owned_reader(body));
        match r {
            Ok(mut resp) => {
                let _ = resp.body_mut().read_to_vec();
            }
            Err(e) => {
                if stop() {
                    return fail("Cancelled".into());
                }
                return fail(format!("Upload failed: {e}"));
            }
        }
    }
    let total_up = sent();
    let mut s = state.lock();
    s.up_mbps = Some(mbps(total_up, start.elapsed().as_secs_f64()));
    s.phase = "Done".into();
    s.live_mbps = 0.0;
    s.running = false;
    drop(s);
    repaint();
}

// ───────────────────────────── diagnosis ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepLevel {
    Ok,
    Warn,
    Fail,
    Skipped,
}

impl StepLevel {
    /// For the connection path: passed (also with a warning) → Some(true), failed → Some(false), not tested → None.
    pub fn reachable(self) -> Option<bool> {
        match self {
            StepLevel::Ok | StepLevel::Warn => Some(true),
            StepLevel::Fail => Some(false),
            StepLevel::Skipped => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Step {
    pub name: &'static str,
    pub level: StepLevel,
    pub detail: String,
    pub ms: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Diagnosis {
    pub steps: Vec<Step>,
    pub verdict: String,
    pub gateway_ms: Option<f64>,
    pub internet_ms: Option<f64>,
}

impl Diagnosis {
    pub fn level_of(&self, step: &str) -> Option<StepLevel> {
        self.steps.iter().find(|s| s.name == step).map(|s| s.level)
    }
}

/// What the diagnosis needs to know about the adapter in use.
#[derive(Clone, Debug, Default)]
pub struct AdapterBrief {
    pub name: String,
    pub connected: bool,
    pub has_ip: bool,
    pub gateway: Option<Ipv4Addr>,
}

/// Adapter up → gateway answers ping → DNS resolves → an HTTPS request completes. One verdict per step.
pub fn diagnose(adapter: Option<AdapterBrief>, progress: &dyn Fn(f32, &str)) -> Diagnosis {
    let mut d = Diagnosis::default();
    let skip = |name| Step { name, level: StepLevel::Skipped, detail: "not tested".into(), ms: None };

    // 1. adapter
    progress(0.05, "Checking the adapter…");
    let gw = match &adapter {
        Some(a) if a.connected && a.has_ip => {
            d.steps.push(Step { name: "Adapter", level: StepLevel::Ok, detail: format!("{} is connected", a.name), ms: None });
            a.gateway
        }
        Some(a) if a.connected => {
            d.steps.push(Step { name: "Adapter", level: StepLevel::Warn, detail: format!("{} is connected but has no IPv4 address", a.name), ms: None });
            a.gateway
        }
        _ => {
            d.steps.push(Step { name: "Adapter", level: StepLevel::Fail, detail: "No connected network adapter".into(), ms: None });
            d.steps.extend([skip("Gateway"), skip("DNS"), skip("HTTPS")]);
            d.verdict = "Not connected: plug in the cable or join a Wi-Fi network.".into();
            return d;
        }
    };

    // 2. gateway
    progress(0.25, "Pinging the gateway…");
    match (gw, Icmp::open()) {
        (None, _) => d.steps.push(Step { name: "Gateway", level: StepLevel::Warn, detail: "No default gateway configured".into(), ms: None }),
        (Some(_), Err(e)) => d.steps.push(Step { name: "Gateway", level: StepLevel::Warn, detail: e, ms: None }),
        (Some(ip), Ok(icmp)) => {
            let times: Vec<u32> = (0..3).filter_map(|_| icmp.echo(ip, 128, 1000).ms()).collect();
            if times.is_empty() {
                d.steps.push(Step { name: "Gateway", level: StepLevel::Warn, detail: format!("{ip} does not answer ping (some routers ignore it)"), ms: None });
            } else {
                let avg = times.iter().sum::<u32>() as f64 / times.len() as f64;
                d.gateway_ms = Some(avg);
                let lvl = if avg > 50.0 { StepLevel::Warn } else { StepLevel::Ok };
                d.steps.push(Step { name: "Gateway", level: lvl, detail: format!("{ip} answers ({}/3)", times.len()), ms: Some(avg) });
            }
        }
    }

    // 3. DNS
    progress(0.5, "Resolving a name…");
    let t0 = Instant::now();
    let dns_ok = match ("www.cloudflare.com", 443u16).to_socket_addrs().map(|mut a| a.next().is_some()) {
        Ok(true) => {
            d.steps.push(Step { name: "DNS", level: StepLevel::Ok, detail: "Names resolve".into(), ms: Some(t0.elapsed().as_secs_f64() * 1000.0) });
            true
        }
        Ok(false) => {
            d.steps.push(Step { name: "DNS", level: StepLevel::Fail, detail: "The resolver returned no address".into(), ms: None });
            false
        }
        Err(e) => {
            d.steps.push(Step { name: "DNS", level: StepLevel::Fail, detail: format!("Names do not resolve: {e}"), ms: None });
            false
        }
    };

    // 4. HTTPS
    progress(0.75, "Opening a secure web page…");
    let agent = http_agent(Duration::from_secs(10));
    let t0 = Instant::now();
    let https_ok = match agent.get("https://www.cloudflare.com/cdn-cgi/trace").call() {
        Ok(mut r) => {
            let _ = r.body_mut().read_to_vec();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            d.internet_ms = Some(ms);
            d.steps.push(Step { name: "HTTPS", level: if ms > 1500.0 { StepLevel::Warn } else { StepLevel::Ok }, detail: "Secure web request completed".into(), ms: Some(ms) });
            true
        }
        Err(e) => {
            d.steps.push(Step { name: "HTTPS", level: StepLevel::Fail, detail: e.to_string(), ms: None });
            false
        }
    };
    progress(1.0, "Done");

    d.verdict = match (dns_ok, https_ok) {
        (true, true) => {
            if d.steps.iter().any(|s| s.level == StepLevel::Warn) {
                "The internet works, with a warning above.".into()
            } else {
                "Everything works: adapter, gateway, DNS and the internet.".into()
            }
        }
        (false, false) => "Names do not resolve — try another DNS server (1.1.1.1 or 8.8.8.8) or restart the router.".into(),
        (true, false) => "Names resolve but web requests fail — a firewall, proxy or captive portal may be in the way.".into(),
        (false, true) => "Web requests work but the system resolver failed — check the DNS settings.".into(),
    };
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_u32_round_trip() {
        let ip = Ipv4Addr::new(192, 168, 1, 254);
        assert_eq!(u32_to_ip(ip_to_u32(ip)), ip);
        // in memory the bytes keep network order
        assert_eq!(ip_to_u32(ip).to_ne_bytes(), [192, 168, 1, 254]);
    }

    #[test]
    fn query_layout() {
        let q = build_query(0xBEEF, "example.com", QTYPE_A).unwrap();
        assert_eq!(&q[..4], &[0xBE, 0xEF, 0x01, 0x00]);
        assert_eq!(&q[4..6], &[0, 1]);
        assert_eq!(&q[12..], b"\x07example\x03com\x00\x00\x01\x00\x01");
        assert!(build_query(1, "", QTYPE_A).is_err());
        assert!(build_query(1, "a..b", QTYPE_A).is_err());
        assert_eq!(build_query(1, "example.com.", QTYPE_A).unwrap(), build_query(1, "example.com", QTYPE_A).unwrap());
    }

    /// A response for www.example.com: CNAME (compressed) to example.com, then an A record.
    fn sample_response() -> Vec<u8> {
        let mut p = build_query(0x1234, "www.example.com", QTYPE_A).unwrap();
        p[2] = 0x81;
        p[3] = 0x80; // QR, RD, RA, rcode 0
        p[7] = 2; // ANCOUNT
        // CNAME: name ptr to 12, type 5, class 1, ttl, rdlen, rdata = ptr to "example.com" at offset 16
        p.extend_from_slice(&[0xC0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 2, 0xC0, 16]);
        // A: name ptr to 16, type 1, class 1, ttl, rdlen 4, 93.184.216.34
        p.extend_from_slice(&[0xC0, 16, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
        p
    }

    #[test]
    fn parse_cname_and_a() {
        let a = parse_response(&sample_response(), 0x1234).unwrap();
        assert_eq!(a.rcode, 0);
        assert_eq!(a.names, vec!["example.com".to_string()]);
        assert_eq!(a.addrs, vec![Ipv4Addr::new(93, 184, 216, 34)]);
    }

    #[test]
    fn parse_rejects_bad_packets() {
        let r = sample_response();
        assert_eq!(parse_response(&r, 0x9999).unwrap_err(), "id mismatch");
        assert!(parse_response(&r[..r.len() - 3], 0x1234).is_err());
        assert!(parse_response(&r[..8], 0x1234).is_err());
        let q = build_query(0x1234, "x.org", QTYPE_A).unwrap();
        assert_eq!(parse_response(&q, 0x1234).unwrap_err(), "not a response");
    }

    #[test]
    fn parse_nxdomain() {
        let mut p = build_query(7, "nope.invalid", QTYPE_A).unwrap();
        p[2] = 0x81;
        p[3] = 0x83;
        let a = parse_response(&p, 7).unwrap();
        assert_eq!(a.rcode, 3);
        assert_eq!(rcode_text(a.rcode), "name does not exist");
        assert!(a.addrs.is_empty());
    }

    #[test]
    fn compression_loop_is_caught() {
        let buf = [0xC0, 0x00];
        assert!(read_name(&buf, 0).is_err());
    }

    #[test]
    fn ptr_query_name_and_answer() {
        assert_eq!(ptr_name(Ipv4Addr::new(1, 2, 3, 4)), "4.3.2.1.in-addr.arpa");
        let mut p = build_query(9, "1.1.1.1.in-addr.arpa", QTYPE_PTR).unwrap();
        p[2] = 0x81;
        p[3] = 0x80;
        p[7] = 1;
        p.extend_from_slice(&[0xC0, 12, 0, 12, 0, 1, 0, 0, 0, 60, 0, 17]);
        p.extend_from_slice(b"\x03one\x03one\x03one\x03one\x00");
        let a = parse_response(&p, 9).unwrap();
        assert_eq!(a.names, vec!["one.one.one.one".to_string()]);
    }

    #[test]
    fn ports_parse() {
        assert_eq!(parse_ports("8080, 22;  9000-9002 x 0 70000"), vec![22, 8080, 9000, 9001, 9002]);
        assert!(parse_ports("").is_empty());
        assert_eq!(parse_ports("5-3"), Vec::<u16>::new());
    }

    #[test]
    fn public_ip_parsers() {
        let w = r#"{"ip":"203.0.113.7","success":true,"city":"Cluj","region":"Cluj","country":"Romania","connection":{"isp":"Example ISP","org":"Ex"}}"#;
        let p = parse_ipwhois(w).unwrap();
        assert_eq!((p.ip.as_str(), p.isp.as_str(), p.country.as_str()), ("203.0.113.7", "Example ISP", "Romania"));
        assert!(parse_ipwhois(r#"{"success":false,"message":"rate limited"}"#).is_none());
        assert!(parse_ipwhois(r#"{"ip":""}"#).is_none());
        assert!(parse_ipwhois("<html>").is_none());
        let a = r#"{"ip":"2001:db8::1","city":"Berlin","region":"Berlin","country_name":"Germany","org":"AS64500 Example"}"#;
        let p = parse_ipapi(a).unwrap();
        assert_eq!((p.ip.as_str(), p.country.as_str(), p.source), ("2001:db8::1", "Germany", "ipapi.co"));
        assert!(parse_ipapi(r#"{"error":true,"reason":"RateLimited"}"#).is_none());
    }

    #[test]
    fn speed_math() {
        assert!((mbps(12_500_000, 1.0) - 100.0).abs() < 1e-9);
        assert_eq!(mbps(10, 0.0), 0.0);
        let (med, jit) = latency_stats(&[10.0, 14.0, 12.0]).unwrap();
        assert_eq!(med, 12.0);
        assert!((jit - 3.0).abs() < 1e-9);
        assert!(latency_stats(&[]).is_none());
    }

    #[test]
    fn path_states_from_steps() {
        let step = |name, level| Step { name, level, detail: String::new(), ms: None };
        let d = Diagnosis {
            steps: vec![step("Adapter", StepLevel::Ok), step("Gateway", StepLevel::Warn), step("DNS", StepLevel::Fail), step("HTTPS", StepLevel::Skipped)],
            ..Default::default()
        };
        // a gateway that ignores ping still counts as reachable; a skipped step is untested, not reachable
        assert_eq!(d.level_of("Gateway").and_then(StepLevel::reachable), Some(true));
        assert_eq!(d.level_of("DNS").and_then(StepLevel::reachable), Some(false));
        assert_eq!(d.level_of("HTTPS").and_then(StepLevel::reachable), None);
        assert_eq!(d.level_of("Missing"), None);
    }

    #[test]
    fn ping_stats() {
        let mut s = PingStats::default();
        s.record(Echo::Reply { from: Ipv4Addr::LOCALHOST, ms: 10 });
        s.record(Echo::Timeout);
        s.record(Echo::Reply { from: Ipv4Addr::LOCALHOST, ms: 20 });
        assert_eq!((s.sent, s.received, s.min, s.max), (3, 2, Some(10), Some(20)));
        assert_eq!(s.avg(), Some(15.0));
        assert!((s.loss_pct().unwrap() - 33.333).abs() < 0.01);
        assert!(s.samples[1].is_nan());
    }
}
