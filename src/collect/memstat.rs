// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Memory facts the inventory does not read, for the RAM page: whether the memory corrects errors (ECC), the result of
//! the last Windows Memory Diagnostic, the memory errors the hardware corrected, and the rate of hard page faults. All
//! read-only. `facts` and `PageReads::open` are slow the first time (WMI, the event log, PDH): call them from a worker
//! thread.

use crate::collect::evt;
use crate::pdh::Pdh;
use crate::wmiq::{self, RowExt};
use chrono::{DateTime, Local};

#[derive(Clone, Debug, Default)]
pub struct MemFacts {
    /// Some(true) when the memory corrects errors (ECC); None when Windows does not say.
    pub ecc: Option<bool>,
    /// The last Windows Memory Diagnostic run: when, and whether it found errors.
    pub last_diagnostic: Option<(DateTime<Local>, bool)>,
    /// Memory errors the hardware corrected in the last 30 days; None when the System log could not be read.
    pub corrected_errors: Option<usize>,
}

pub fn facts() -> MemFacts {
    let widths: Vec<(Option<u64>, Option<u64>)> =
        wmiq::query("SELECT TotalWidth, DataWidth FROM Win32_PhysicalMemory").unwrap_or_default().iter().map(|r| (r.u("TotalWidth"), r.u("DataWidth"))).collect();
    // Use 3 is the system memory; other arrays (video, flash) say nothing about the RAM
    let codes: Vec<u64> = wmiq::query("SELECT MemoryErrorCorrection, Use FROM Win32_PhysicalMemoryArray")
        .unwrap_or_default()
        .iter()
        .filter(|r| r.u("Use").is_none_or(|u| u == 3))
        .filter_map(|r| r.u("MemoryErrorCorrection"))
        .collect();
    MemFacts { ecc: ecc_from(&widths, &codes), last_diagnostic: last_diagnostic(), corrected_errors: corrected_errors() }
}

/// ECC from the modules' widths, as the original decides it: a module with check bits is wider than its data (72 bits
/// against 64). Without widths, the memory array's error correction code: 3 none, 4 parity (detects, does not correct),
/// 5 single-bit and 6 multi-bit ECC; the other codes say nothing.
pub fn ecc_from(widths: &[(Option<u64>, Option<u64>)], array_codes: &[u64]) -> Option<bool> {
    let known: Vec<bool> = widths
        .iter()
        .filter_map(|w| match *w {
            (Some(total), Some(data)) if total > 0 && data > 0 => Some(total > data),
            _ => None,
        })
        .collect();
    if !known.is_empty() {
        // one module without check bits turns ECC off for all of them
        return Some(known.iter().all(|e| *e));
    }
    array_codes.iter().find_map(|c| match c {
        3 | 4 => Some(false),
        5 | 6 => Some(true),
        _ => None,
    })
}

/// Whether a Windows Memory Diagnostic result event reports errors: 1101 / 1201 none, 1102 / 1202 errors.
pub fn diagnostic_found_errors(event_id: u32) -> Option<bool> {
    match event_id {
        1101 | 1201 => Some(false),
        1102 | 1202 => Some(true),
        _ => None,
    }
}

fn last_diagnostic() -> Option<(DateTime<Local>, bool)> {
    let xpath = "*[System[Provider[@Name='Microsoft-Windows-MemoryDiagnostics-Results'] and (EventID=1101 or EventID=1102 or EventID=1201 or EventID=1202)]]";
    let ev = evt::query("System", xpath, 1, false, &|| false).ok()?.into_iter().next()?;
    Some((evt::time_created(&ev.xml)?, diagnostic_found_errors(evt::event_id(&ev.xml)?)?))
}

/// WHEA-Logger event 47 is a memory error the hardware corrected (ECC) before anything was lost.
fn corrected_errors() -> Option<usize> {
    let xpath = format!("*[System[Provider[@Name='Microsoft-Windows-WHEA-Logger'] and EventID=47 and {}]]", evt::within_days(30));
    evt::count("System", &xpath, 10_000).ok()
}

/// Hard page faults: the reads Windows makes from the disk to bring memory back (`\Memory\Page Reads/sec`, read
/// operations rather than pages, as the original counts them: one read brings in many pages).
pub struct PageReads {
    pdh: Pdh,
    idx: usize,
}

impl PageReads {
    /// None when the counter does not exist on this PC.
    pub fn open() -> Option<PageReads> {
        let mut pdh = Pdh::new()?;
        let idx = pdh.add(r"\Memory\Page Reads/sec")?;
        // a rate needs two samples: this is the first
        pdh.collect();
        Some(PageReads { pdh, idx })
    }

    /// Reads per second since the previous call.
    pub fn rate(&self) -> Option<f64> {
        self.pdh.collect();
        self.pdh.value(self.idx).filter(|v| *v >= 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecc_from_widths_then_array() {
        assert_eq!(ecc_from(&[(Some(72), Some(64)), (Some(72), Some(64))], &[]), Some(true));
        assert_eq!(ecc_from(&[(Some(64), Some(64))], &[6]), Some(false));
        assert_eq!(ecc_from(&[(Some(72), Some(64)), (Some(64), Some(64))], &[]), Some(false));
        assert_eq!(ecc_from(&[(None, Some(64)), (Some(0), Some(0))], &[5]), Some(true));
        assert_eq!(ecc_from(&[], &[3]), Some(false));
        assert_eq!(ecc_from(&[], &[2, 6]), Some(true));
        assert_eq!(ecc_from(&[], &[0, 1, 2, 7]), None);
        assert_eq!(ecc_from(&[], &[]), None);
    }

    #[test]
    fn diagnostic_result_ids() {
        assert_eq!(diagnostic_found_errors(1201), Some(false));
        assert_eq!(diagnostic_found_errors(1101), Some(false));
        assert_eq!(diagnostic_found_errors(1202), Some(true));
        assert_eq!(diagnostic_found_errors(1102), Some(true));
        assert_eq!(diagnostic_found_errors(1001), None);
    }
}
