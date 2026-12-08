// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Minimal Performance Data Helper wrapper. English counter paths, so it works on any Windows display language.

use windows::Win32::System::Performance::*;
use windows::core::PCWSTR;

pub struct Pdh {
    query: PDH_HQUERY,
    counters: Vec<PDH_HCOUNTER>,
}

// PDH handles are plain kernel-side handles; the query is only used from the thread that owns `Pdh`.
unsafe impl Send for Pdh {}

const PDH_FMT_NOCAP100: u32 = 0x0000_8000;

impl Pdh {
    pub fn new() -> Option<Self> {
        let mut q = PDH_HQUERY::default();
        let r = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) };
        (r == 0).then_some(Self { query: q, counters: Vec::new() })
    }

    /// Adds a counter by its English path; returns its index, or None when the counter does not exist on this PC.
    pub fn add(&mut self, path: &str) -> Option<usize> {
        let w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut c = PDH_HCOUNTER::default();
        let r = unsafe { PdhAddEnglishCounterW(self.query, PCWSTR(w.as_ptr()), 0, &mut c) };
        if r == 0 {
            self.counters.push(c);
            Some(self.counters.len() - 1)
        } else {
            None
        }
    }

    pub fn collect(&self) {
        unsafe {
            PdhCollectQueryData(self.query);
        }
    }

    pub fn value(&self, idx: usize) -> Option<f64> {
        let c = *self.counters.get(idx)?;
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let r = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100), None, &mut v) };
        if r == 0 && (v.CStatus == 0 || v.CStatus == 1) {
            let d = unsafe { v.Anonymous.doubleValue };
            d.is_finite().then_some(d)
        } else {
            None
        }
    }

    /// Values of a wildcard counter, by instance name.
    pub fn array(&self, idx: usize) -> Vec<(String, f64)> {
        let Some(&c) = self.counters.get(idx) else { return Vec::new() };
        let fmt = PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);
        let mut size = 0u32;
        let mut count = 0u32;
        unsafe {
            let _ = PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, None);
            if size == 0 {
                return Vec::new();
            }
            // buffer of bytes, aligned for the item struct
            let n_items = (size as usize).div_ceil(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()) + 1;
            let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); n_items];
            let r = PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, Some(buf.as_mut_ptr()));
            if r != 0 {
                return Vec::new();
            }
            buf.truncate(count as usize);
            buf.iter()
                .filter(|it| it.FmtValue.CStatus == 0 || it.FmtValue.CStatus == 1)
                .map(|it| {
                    let name = if it.szName.is_null() { String::new() } else { it.szName.to_string().unwrap_or_default() };
                    (name, it.FmtValue.Anonymous.doubleValue)
                })
                .collect()
        }
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_counters_list_instances_that_appear_later() {
        // each collection lists the instances of that moment, so programs started later (and their graphics
        // engines) are counted
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Some(mut p) = Pdh::new() else { return };
        let Some(i) = p.add(r"\Process(*)\ID Process") else { return };
        p.collect();
        // cmd waits for input on its pipe until it is ended below
        let mut child = Command::new("cmd.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("start cmd");
        std::thread::sleep(std::time::Duration::from_millis(300));
        p.collect();
        let seen = p.array(i).iter().any(|(_, v)| *v as u32 == child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(seen, "pid {} not listed", child.id());
    }
}
