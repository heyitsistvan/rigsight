// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! What a graphics card's own driver reports to Windows about it: temperature, core clock and memory clock, read the
//! way Task Manager reads its "GPU temperature". Any vendor's driver may report them (WDDM 2.4 and newer, so AMD and
//! Intel cards as well as NVIDIA); what a driver leaves at 0 is not reported and stays `None`. It needs no
//! administrator rights and no vendor tool.

use super::taskmgr::Luid;
use std::collections::HashMap;

/// One card's readings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub temp: Option<f32>,
    pub clock_mhz: Option<f32>,
    pub mem_clock_mhz: Option<f32>,
}

/// °C from the driver's tenths of a degree. 0 is "not reported"; past 150 °C it is not a temperature.
fn temp_of(deci: u32) -> Option<f32> {
    (1..=1500).contains(&deci).then(|| deci as f32 / 10.0)
}

/// MHz from hertz. 0 is "not reported"; past 100 GHz it is not a clock.
fn mhz_of(hz: u64) -> Option<f32> {
    (1..=100_000_000_000).contains(&hz).then(|| (hz as f64 / 1e6) as f32)
}

/// The cards opened so far, by adapter LUID: each one's handle and its 3D engine, kept between readings.
#[derive(Default)]
pub struct Reader {
    open: HashMap<Luid, Adapter>,
}

struct Adapter {
    handle: u32,
    /// The node of the 3D engine, whose clock is the card's core clock; `None` when the card has none.
    engine_3d: Option<u32>,
}

#[cfg(windows)]
impl Drop for Adapter {
    fn drop(&mut self) {
        use windows::Wdk::Graphics::Direct3D::{D3DKMT_CLOSEADAPTER, D3DKMTCloseAdapter};
        // SAFETY: the handle came from D3DKMTOpenAdapterFromLuid and is closed once
        let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.handle }) };
    }
}

#[cfg(windows)]
impl Reader {
    /// The readings of the card `luid`, or `None` when Windows does not answer for it (no such card, a driver
    /// without these queries).
    pub fn read(&mut self, luid: Luid) -> Option<Reading> {
        use std::collections::hash_map::Entry;
        use windows::Wdk::Graphics::Direct3D::*;
        let a = match self.open.entry(luid) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(v) => {
                let mut open = D3DKMT_OPENADAPTERFROMLUID {
                    AdapterLuid: windows::Win32::Foundation::LUID { LowPart: luid.1, HighPart: luid.0 as i32 },
                    hAdapter: 0,
                };
                // SAFETY: `open` is a valid D3DKMT_OPENADAPTERFROMLUID for the call
                if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
                    return None;
                }
                v.insert(Adapter { handle: open.hAdapter, engine_3d: engine_3d(open.hAdapter) })
            }
        };
        let (handle, engine_3d) = (a.handle, a.engine_3d);
        let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
        if !query(handle, KMTQAITYPE_ADAPTERPERFDATA, &mut perf) {
            // a stale handle (the driver was restarted) or a driver without the query: opened again next time
            self.open.remove(&luid);
            return None;
        }
        let clock = engine_3d.and_then(|node| {
            let mut n = D3DKMT_NODE_PERFDATA { NodeOrdinal: node, ..Default::default() };
            query(handle, KMTQAITYPE_NODEPERFDATA, &mut n).then_some(n.Frequency)
        });
        Some(Reading { temp: temp_of(perf.Temperature), clock_mhz: clock.and_then(mhz_of), mem_clock_mhz: mhz_of(perf.MemoryFrequency) })
    }
}

#[cfg(not(windows))]
impl Reader {
    pub fn read(&mut self, _luid: Luid) -> Option<Reading> {
        None
    }
}

/// Fills `out` with what D3DKMTQueryAdapterInfo answers for `kind`; false when it refuses.
#[cfg(windows)]
fn query<T>(handle: u32, kind: windows::Wdk::Graphics::Direct3D::KMTQUERYADAPTERINFOTYPE, out: &mut T) -> bool {
    use windows::Wdk::Graphics::Direct3D::{D3DKMT_QUERYADAPTERINFO, D3DKMTQueryAdapterInfo};
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: kind,
        pPrivateDriverData: out as *mut T as *mut std::ffi::c_void,
        PrivateDriverDataSize: std::mem::size_of::<T>() as u32,
    };
    // SAFETY: `pPrivateDriverData` points at `out`, which is `PrivateDriverDataSize` bytes and the type `kind` fills
    unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_ok()
}

/// The first node of the card that is a 3D engine (node 0 on the cards seen so far, but not promised).
#[cfg(windows)]
fn engine_3d(handle: u32) -> Option<u32> {
    use windows::Wdk::Graphics::Direct3D::{D3DKMT_NODEMETADATA, DXGK_ENGINE_TYPE_3D, KMTQAITYPE_NODEMETADATA};
    // physical adapter 0 (the index is in the high 16 bits): a single card
    (0..64u32).map_while(|node| {
        let mut m = D3DKMT_NODEMETADATA { NodeOrdinalAndAdapterIndex: node, ..Default::default() };
        query(handle, KMTQAITYPE_NODEMETADATA, &mut m).then_some((node, m.NodeData.EngineType))
    })
    .find(|&(_, kind)| kind == DXGK_ENGINE_TYPE_3D)
    .map(|(node, _)| node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_means_not_reported() {
        assert_eq!(temp_of(0), None);
        assert_eq!(temp_of(453), Some(45.3));
        // tenths of a degree past 150 °C (a driver giving another unit) are not shown
        assert_eq!(temp_of(3000), None);
        assert_eq!(mhz_of(0), None);
        assert_eq!(mhz_of(1_837_000_000), Some(1837.0));
    }
}
