// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Thin wrapper over the Windows Event Log API (wevtapi): XPath queries per channel, newest first, events
//! rendered as XML plus (optionally) their formatted message, and small helpers that read fields out of the XML.
//! Level, ID, provider and time always come from the XML; the formatted message is only for display.

use std::collections::HashMap;
use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
use windows::Win32::System::EventLog::{
    EVT_HANDLE, EvtClose, EvtFormatMessage, EvtFormatMessageEvent, EvtNext, EvtOpenPublisherMetadata, EvtQuery, EvtQueryChannelPath,
    EvtQueryReverseDirection, EvtQueryTolerateQueryErrors, EvtRender, EvtRenderEventXml,
};
use windows::core::{HSTRING, PCWSTR};

/// Closes an event-log handle when dropped.
struct Handle(EVT_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = EvtClose(self.0);
            }
        }
    }
}

/// One event: its XML and, when asked for, the message Windows would show.
#[derive(Clone, Debug, Default)]
pub struct RawEvent {
    pub xml: String,
    pub message: Option<String>,
}

fn open_query(channel: &str, xpath: &str) -> Result<Handle, String> {
    let flags = EvtQueryChannelPath.0 | EvtQueryReverseDirection.0 | EvtQueryTolerateQueryErrors.0;
    let h = unsafe { EvtQuery(None, &HSTRING::from(channel), &HSTRING::from(xpath), flags) }.map_err(|e| format!("{channel} log: {}", e.message()))?;
    Ok(Handle(h))
}

/// Walks the result set; `f` returns false to stop. Returns how many events were visited.
fn walk(q: &Handle, mut f: impl FnMut(EVT_HANDLE) -> bool) -> Result<usize, String> {
    let mut seen = 0usize;
    loop {
        let mut buf = [0isize; 64];
        let mut n = 0u32;
        let r = unsafe { EvtNext(q.0, &mut buf, u32::MAX, 0, &mut n) };
        if let Err(e) = r {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() || seen > 0 {
                return Ok(seen);
            }
            return Err(e.message());
        }
        // Wrap every returned handle first so each one is closed even when we stop early.
        let handles: Vec<Handle> = buf[..(n as usize).min(buf.len())].iter().map(|&h| Handle(EVT_HANDLE(h))).collect();
        for h in &handles {
            seen += 1;
            if !f(h.0) {
                return Ok(seen);
            }
        }
        if n == 0 {
            return Ok(seen);
        }
    }
}

fn render_xml(ev: EVT_HANDLE) -> Option<String> {
    let flags = EvtRenderEventXml.0;
    let (mut used, mut props) = (0u32, 0u32);
    // First call only asks for the size (in bytes).
    let _ = unsafe { EvtRender(None, ev, flags, 0, None, &mut used, &mut props) };
    if used == 0 {
        return None;
    }
    let mut buf: Vec<u16> = vec![0; used as usize / 2 + 2];
    let size = (buf.len() * 2) as u32;
    unsafe { EvtRender(None, ev, flags, size, Some(buf.as_mut_ptr().cast()), &mut used, &mut props) }.ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn format_message(meta: EVT_HANDLE, ev: EVT_HANDLE) -> Option<String> {
    let flags = EvtFormatMessageEvent.0;
    let mut used = 0u32;
    // Size in UTF-16 characters.
    let _ = unsafe { EvtFormatMessage(Some(meta), Some(ev), 0, None, flags, None, &mut used) };
    if used == 0 {
        return None;
    }
    let mut buf: Vec<u16> = vec![0; used as usize + 1];
    let r = unsafe { EvtFormatMessage(Some(meta), Some(ev), 0, None, flags, Some(&mut buf), &mut used) };
    // Messages with unresolved inserts still fill the buffer; only give up when nothing came back.
    if r.is_err() && buf[0] == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Runs an XPath query on one channel (newest first), up to `max` events.
/// `messages`: also format each event's message (slower). `stop` is polled between events.
pub fn query(channel: &str, xpath: &str, max: usize, messages: bool, stop: &dyn Fn() -> bool) -> Result<Vec<RawEvent>, String> {
    let q = open_query(channel, xpath)?;
    let mut out = Vec::new();
    let mut publishers: HashMap<String, Option<Handle>> = HashMap::new();
    walk(&q, |ev| {
        if out.len() >= max || stop() {
            return false;
        }
        let Some(xml) = render_xml(ev) else {
            return true;
        };
        let message = if messages {
            let provider = attr(&xml, "Provider", "Name").unwrap_or_default();
            let meta = publishers.entry(provider.clone()).or_insert_with(|| {
                if provider.is_empty() {
                    return None;
                }
                unsafe { EvtOpenPublisherMetadata(None, &HSTRING::from(provider.as_str()), PCWSTR::null(), 0, 0) }.ok().map(Handle)
            });
            meta.as_ref().and_then(|m| format_message(m.0, ev))
        } else {
            None
        };
        out.push(RawEvent { xml, message });
        true
    })?;
    Ok(out)
}

/// Counts the events matching an XPath query on one channel (stops at `cap`). Nothing is rendered.
pub fn count(channel: &str, xpath: &str, cap: usize) -> Result<usize, String> {
    let q = open_query(channel, xpath)?;
    let mut n = 0usize;
    walk(&q, |_| {
        n += 1;
        n < cap
    })?;
    Ok(n)
}

// ───────────────────────────── XML helpers ─────────────────────────────

/// Undoes the XML escapes used in rendered events.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';').filter(|&p| p <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Byte offset of the next `<elem` start tag (exact name) at or after `from`.
fn find_elem(xml: &str, elem: &str, from: usize) -> Option<usize> {
    let pat = format!("<{elem}");
    let mut i = from;
    while i <= xml.len() {
        let p = xml[i..].find(&pat)? + i;
        let after = p + pat.len();
        match xml.as_bytes().get(after) {
            Some(b' ' | b'>' | b'/' | b'\t' | b'\r' | b'\n') => return Some(p),
            _ => i = after,
        }
    }
    None
}

fn attr_in_tag(tag: &str, name: &str) -> Option<String> {
    let mut i = 0;
    while let Some(p) = tag[i..].find(name) {
        let s = i + p;
        i = s + name.len();
        if s == 0 || !tag.as_bytes()[s - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[i..].trim_start();
        let Some(v) = rest.strip_prefix('=') else {
            continue;
        };
        let v = v.trim_start();
        let q = v.chars().next()?;
        if q != '\'' && q != '"' {
            continue;
        }
        let body = &v[1..];
        let end = body.find(q)?;
        return Some(unescape(&body[..end]));
    }
    None
}

/// Value of attribute `name` on the first `<elem …>` tag.
pub fn attr(xml: &str, elem: &str, name: &str) -> Option<String> {
    let s = find_elem(xml, elem, 0)?;
    let end = xml[s..].find('>')? + s;
    attr_in_tag(&xml[s..end], name)
}

/// Text inside the first `<elem …>text</elem>`; empty for `<elem/>`.
pub fn text(xml: &str, elem: &str) -> Option<String> {
    let s = find_elem(xml, elem, 0)?;
    let gt = xml[s..].find('>')? + s;
    if xml.as_bytes()[gt - 1] == b'/' {
        return Some(String::new());
    }
    let close = format!("</{elem}>");
    let e = xml[gt + 1..].find(&close)? + gt + 1;
    Some(unescape(&xml[gt + 1..e]))
}

/// All `<Data>` items of the event, in order, with their `Name` attribute when present.
pub fn data_items(xml: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(s) = find_elem(xml, "Data", i) {
        let Some(gt) = xml[s..].find('>').map(|g| g + s) else {
            break;
        };
        let name = attr_in_tag(&xml[s..gt], "Name");
        if xml.as_bytes()[gt - 1] == b'/' {
            out.push((name, String::new()));
            i = gt + 1;
            continue;
        }
        let Some(e) = xml[gt + 1..].find("</Data>").map(|e| e + gt + 1) else {
            break;
        };
        out.push((name, unescape(&xml[gt + 1..e])));
        i = e + 7;
    }
    out
}

/// The `<Data Name='name'>` value.
pub fn data(xml: &str, name: &str) -> Option<String> {
    data_items(xml).into_iter().find(|(n, _)| n.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))).map(|(_, v)| v)
}

/// When the event was written, in local time.
pub fn time_created(xml: &str) -> Option<chrono::DateTime<chrono::Local>> {
    let t = attr(xml, "TimeCreated", "SystemTime")?;
    chrono::DateTime::parse_from_rfc3339(&t).ok().map(|d| d.with_timezone(&chrono::Local))
}

pub fn event_id(xml: &str) -> Option<u32> {
    text(xml, "EventID")?.trim().parse().ok()
}

pub fn level(xml: &str) -> Option<u8> {
    text(xml, "Level")?.trim().parse().ok()
}

/// Provider name, and the classic event source name when the provider has one (e.g. "BugCheck").
pub fn provider(xml: &str) -> (String, Option<String>) {
    (attr(xml, "Provider", "Name").unwrap_or_default(), attr(xml, "Provider", "EventSourceName"))
}

/// XPath clause for "written in the last N days".
pub fn within_days(days: u32) -> String {
    format!("TimeCreated[timediff(@SystemTime) <= {}]", days as u64 * 86_400_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Rendered by Windows (single-quoted attributes, Qualifiers on EventID).
    const WER: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-WER-SystemErrorReporting' Guid='{ABCE23E7-DE45-4366-8631-84FA6C525952}' EventSourceName='BugCheck'/><EventID Qualifiers='16384'>1001</EventID><Version>0</Version><Level>2</Level><Task>0</Task><Opcode>0</Opcode><Keywords>0x80000000000000</Keywords><TimeCreated SystemTime='2026-11-24T14:20:44.1215566Z'/><EventRecordID>249072</EventRecordID><Correlation/><Execution ProcessID='0' ThreadID='0'/><Channel>System</Channel><Computer>PC</Computer><Security/></System><EventData><Data Name='param1'>0x00000139 (0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000001)</Data><Data Name='param2'>C:\\Windows\\MEMORY.DMP</Data><Data Name='param3'>00000000-0000-0000-0000-000000000000</Data></EventData></Event>";
    const BTH: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='BTHUSB'/><EventID Qualifiers='49157'>5</EventID><Version>0</Version><Level>2</Level><TimeCreated SystemTime='2026-12-06T22:20:13.2702899Z'/><Channel>System</Channel><Security/></System><EventData><Data></Data><Data>a &amp; b &lt;c&gt; &#x41;</Data><Binary>0000</Binary></EventData></Event>";

    #[test]
    fn reads_system_fields() {
        assert_eq!(event_id(WER), Some(1001));
        assert_eq!(level(WER), Some(2));
        assert_eq!(provider(WER), ("Microsoft-Windows-WER-SystemErrorReporting".to_string(), Some("BugCheck".to_string())));
        assert_eq!(text(WER, "Channel").as_deref(), Some("System"));
        assert_eq!(text(WER, "Security").as_deref(), Some(""));
        let t = time_created(WER).expect("time");
        assert_eq!(t.with_timezone(&chrono::Utc).format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-24 14:20:44");
        // <EventRecordID> must not be mistaken for <EventID>
        assert_eq!(text(WER, "EventRecordID").as_deref(), Some("249072"));
    }

    #[test]
    fn reads_data_items() {
        assert_eq!(data(WER, "param2").as_deref(), Some(r"C:\Windows\MEMORY.DMP"));
        assert!(data(WER, "param1").unwrap().starts_with("0x00000139 ("));
        assert_eq!(data(WER, "missing"), None);
        let items = data_items(BTH);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], (None, String::new()));
        assert_eq!(items[1].1, "a & b <c> A");
        assert_eq!(provider(BTH), ("BTHUSB".to_string(), None));
        assert_eq!(event_id(BTH), Some(5));
    }

    #[test]
    fn unescape_leaves_plain_ampersands() {
        assert_eq!(unescape("R&D &amp; QA"), "R&D & QA");
        assert_eq!(unescape("x &#65;"), "x A");
    }
}
