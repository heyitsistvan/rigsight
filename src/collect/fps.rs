// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The frame rate of the program in the foreground, counted as PresentMon counts it: every frame a DirectX 9–12
//! program hands to Windows raises a "Present" event (providers Microsoft-Windows-DXGI, event 42, and
//! Microsoft-Windows-D3D9, event 1; ids and payloads as Windows' own manifests give them). A real-time event-tracing
//! session receives them. Windows lets only administrators (and members of Performance Log Users) start one.
//!
//! Nothing is injected into other programs. Programs that present through Vulkan or OpenGL without DirectX raise no
//! such events, so they have no reading.

use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Present times are kept this long (100 ns units): the 1 % low is taken over them.
const KEEP: i64 = 10 * 10_000_000;
/// The frame rate is taken over the last second of presents.
const WINDOW: i64 = 10_000_000;
/// A program that presented nothing for this long has no frame rate.
const STALE: i64 = 2 * 10_000_000;
/// The most presents kept per swap chain (10 s at 2000 fps).
const MAX_KEPT: usize = 20_000;

/// The session's state, for the overlay's settings.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Not started: the overlay is off or shows no frame-rate reading.
    Off,
    Starting,
    Running,
    /// Windows refused the session: Rigsight does not run as administrator.
    NeedsAdmin,
    Failed(String),
}

/// One program's frame rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub fps: f32,
    /// The average time between frames, in milliseconds.
    pub frame_ms: f32,
    /// The rate the slowest 1 % of frames would give: from the 99th percentile of the frame times of the last 10 s
    /// (None until there are 100 of them).
    pub low_1pct: Option<f32>,
}

/// Which runtime raised a present event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Dxgi,
    D3d9,
}

const DXGI_PRESENT_TEST: u32 = 1;

/// The swap chain of a present event's payload (a pointer, 4 or 8 bytes as the program's bitness, then Flags:
/// UInt32), and whether it counts: a DXGI present with DXGI_PRESENT_TEST only asks whether presenting would work
/// and shows nothing (PresentMon skips it too).
pub fn parse_present(api: Api, pointer_32: bool, data: &[u8]) -> Option<(u64, bool)> {
    let ptr = if pointer_32 { 4 } else { 8 };
    let chain = if pointer_32 {
        u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as u64
    } else {
        u64::from_le_bytes(data.get(..8)?.try_into().ok()?)
    };
    let flags = u32::from_le_bytes(data.get(ptr..ptr + 4)?.try_into().ok()?);
    Some((chain, api == Api::D3d9 || flags & DXGI_PRESENT_TEST == 0))
}

/// Present times (100 ns units) for each swap chain, by process.
#[derive(Default)]
pub struct Presents {
    chains: HashMap<(u32, u64), VecDeque<i64>>,
}

impl Presents {
    pub fn push(&mut self, pid: u32, chain: u64, t: i64) {
        let times = self.chains.entry((pid, chain)).or_default();
        times.push_back(t);
        while times.front().is_some_and(|&f| f < t - KEEP) || times.len() > MAX_KEPT {
            times.pop_front();
        }
    }

    /// Drops the swap chains that presented nothing in the last 10 s.
    pub fn prune(&mut self, now: i64) {
        self.chains.retain(|_, times| times.back().is_some_and(|&l| l >= now - KEEP));
    }

    /// The frame rate of `pid` at `now`, from its swap chain with the most presents in the last second (a program
    /// may have more than one, e.g. a launcher's). None when it presented nothing in the last 2 s.
    pub fn reading(&self, pid: u32, now: i64) -> Option<Reading> {
        let recent = |times: &VecDeque<i64>| times.iter().rev().take_while(|&&t| t >= now - WINDOW).count();
        let times = self
            .chains
            .iter()
            .filter(|((p, _), times)| *p == pid && times.back().is_some_and(|&l| l >= now - STALE))
            .map(|(_, times)| times)
            .max_by_key(|times| recent(times))?;
        // the last second up to the latest present: events arrive up to a second late, so `now` would cut it short
        let last = *times.back()?;
        let window: Vec<i64> = times.iter().copied().filter(|&t| t >= last - WINDOW).collect();
        if window.len() < 2 {
            return None;
        }
        let span = (last - window[0]) as f32 / 1e7;
        if span <= 0.0 {
            return None;
        }
        let fps = (window.len() - 1) as f32 / span;
        let mut gaps: Vec<i64> = times.iter().zip(times.iter().skip(1)).map(|(a, b)| b - a).collect();
        let low_1pct = (gaps.len() >= 100).then(|| {
            gaps.sort_unstable();
            let p99 = gaps[(gaps.len() * 99).div_ceil(100) - 1];
            1e7 / p99.max(1) as f32
        });
        Some(Reading { fps, frame_ms: 1000.0 / fps, low_1pct })
    }
}

struct Shared {
    presents: Mutex<Presents>,
    state: Mutex<State>,
}

/// The frame-rate reader: an event-tracing session on its own thread while it runs.
pub struct Fps {
    shared: Arc<Shared>,
    /// The program last asked about: (pid, name).
    named: Mutex<Option<(u32, String)>>,
}

impl Default for Fps {
    fn default() -> Self {
        Self { shared: Arc::new(Shared { presents: Mutex::new(Presents::default()), state: Mutex::new(State::Off) }), named: Mutex::new(None) }
    }
}

impl Fps {
    pub fn state(&self) -> State {
        self.shared.state.lock().clone()
    }

    /// Starts the session, unless it runs or Windows refused it (that only changes after a restart as administrator).
    pub fn start(&self) {
        let mut st = self.shared.state.lock();
        if matches!(*st, State::Off | State::Failed(_)) {
            *st = State::Starting;
            drop(st);
            let shared = self.shared.clone();
            let spawned = std::thread::Builder::new().name("fps".into()).spawn(move || session::run(shared));
            if let Err(e) = spawned {
                *self.shared.state.lock() = State::Failed(e.to_string());
            }
        }
    }

    pub fn stop(&self) {
        if matches!(self.state(), State::Running | State::Starting) {
            session::stop();
        }
    }

    /// The program in the foreground (pid and name, as its file is named) and its frame rate, if it has one.
    pub fn foreground(&self) -> Option<(u32, String, Option<Reading>)> {
        let pid = session::foreground_pid()?;
        let name = {
            let mut named = self.named.lock();
            match &*named {
                Some((p, n)) if *p == pid => n.clone(),
                _ => {
                    let n = session::process_name(pid).unwrap_or_default();
                    *named = Some((pid, n.clone()));
                    n
                }
            }
        };
        let now = session::now();
        let mut presents = self.shared.presents.lock();
        presents.prune(now);
        Some((pid, name, presents.reading(pid, now)))
    }
}

impl Drop for Fps {
    fn drop(&mut self) {
        // a session outlives the process that started it
        self.stop();
    }
}

#[cfg(windows)]
mod session {
    use super::{Api, Shared, State, parse_present};
    use std::sync::Arc;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND};
    use windows::Win32::System::Diagnostics::Etw::*;
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use windows::core::{GUID, PCWSTR, PWSTR};

    const NAME: &str = "Rigsight frame rate";
    const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
    const D3D9: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);
    /// Both providers' present events carry these keywords (the Events keyword and the analytic channel's bit).
    const KEYWORDS: u64 = 0x8000_0000_0000_0002;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// EVENT_TRACE_PROPERTIES with room for the session's name after it.
    #[repr(C)]
    struct Props {
        p: EVENT_TRACE_PROPERTIES,
        name: [u16; 64],
    }

    fn props() -> Box<Props> {
        // SAFETY: plain data; zero is a valid value for every field
        let mut b: Box<Props> = Box::new(unsafe { std::mem::zeroed() });
        b.p.Wnode.BufferSize = std::mem::size_of::<Props>() as u32;
        b.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        b.p.Wnode.ClientContext = 1; // QPC time stamps
        b.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        b.p.BufferSize = 16; // KB: small buffers reach the reader sooner
        b.p.FlushTimer = 1; // s
        b.p.LoggerNameOffset = std::mem::offset_of!(Props, name) as u32;
        b
    }

    /// Stops the session by name: this one, or one a previous run left (a session outlives its process).
    pub fn stop() {
        let mut p = props();
        let name = wide(NAME);
        // SAFETY: `p` is a valid, large enough EVENT_TRACE_PROPERTIES; `name` is NUL-terminated
        unsafe {
            let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(name.as_ptr()), &mut p.p, EVENT_TRACE_CONTROL_STOP);
        }
    }

    fn set(shared: &Shared, st: State) {
        *shared.state.lock() = st;
    }

    pub fn run(shared: Arc<Shared>) {
        let name = wide(NAME);
        let mut handle = CONTROLTRACE_HANDLE::default();
        let mut p = props();
        // SAFETY: valid pointers to owned buffers for the duration of each call
        let mut err = unsafe { StartTraceW(&mut handle, PCWSTR(name.as_ptr()), &mut p.p) };
        if err == ERROR_ALREADY_EXISTS {
            stop();
            p = props();
            err = unsafe { StartTraceW(&mut handle, PCWSTR(name.as_ptr()), &mut p.p) };
        }
        if err == ERROR_ACCESS_DENIED {
            return set(&shared, State::NeedsAdmin);
        }
        if err != ERROR_SUCCESS {
            return set(&shared, State::Failed(format!("the event-tracing session did not start (error {})", err.0)));
        }
        for provider in [DXGI, D3D9] {
            let e = unsafe { EnableTraceEx2(handle, &provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_INFORMATION as u8, KEYWORDS, KEYWORDS, 0, None) };
            if e != ERROR_SUCCESS {
                stop();
                return set(&shared, State::Failed(format!("Windows did not enable the present events (error {})", e.0)));
            }
        }
        let mut logger = name.clone();
        // SAFETY: zero is a valid EVENT_TRACE_LOGFILEW; the fields used are set below
        let mut log: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        log.LoggerName = PWSTR(logger.as_mut_ptr());
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        log.Context = Arc::as_ptr(&shared) as *mut core::ffi::c_void;
        let trace = unsafe { OpenTraceW(&mut log) };
        if trace.Value == u64::MAX {
            stop();
            return set(&shared, State::Failed("the event-tracing session could not be read".into()));
        }
        set(&shared, State::Running);
        // returns when the session stops
        // SAFETY: `shared` (behind log.Context) outlives the call: this thread holds an Arc to it
        unsafe {
            let _ = ProcessTrace(&[trace], None, None);
            let _ = CloseTrace(trace);
        }
        let mut st = shared.state.lock();
        if *st == State::Running {
            *st = State::Off;
        }
    }

    unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
        // SAFETY: Windows passes a valid record; UserContext is the `Shared` given in run(), alive while it runs
        let rec = unsafe { &*rec };
        let h = &rec.EventHeader;
        let api = match (h.ProviderId, h.EventDescriptor.Id) {
            (DXGI, 42) => Api::Dxgi,
            (D3D9, 1) => Api::D3d9,
            _ => return,
        };
        if rec.UserData.is_null() || rec.UserDataLength == 0 {
            return;
        }
        let data = unsafe { std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize) };
        let pointer_32 = h.Flags as u32 & EVENT_HEADER_FLAG_32_BIT_HEADER != 0;
        if let Some((chain, true)) = parse_present(api, pointer_32, data) {
            let shared = unsafe { &*(rec.UserContext as *const Shared) };
            // time stamps arrive as system time (100 ns since 1601), as now() gives it
            shared.presents.lock().push(h.ProcessId, chain, h.TimeStamp);
        }
    }

    pub fn now() -> i64 {
        let ft = unsafe { GetSystemTimePreciseAsFileTime() };
        ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
    }

    pub fn foreground_pid() -> Option<u32> {
        let w: HWND = unsafe { GetForegroundWindow() };
        if w.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
        (pid != 0).then_some(pid)
    }

    /// The program's file name without ".exe"; None when Windows does not say (e.g. a protected process).
    pub fn process_name(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = CloseHandle(h);
            r.ok()?;
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let file = path.rsplit(['\\', '/']).next()?.to_string();
            Some(file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(&file).to_string())
        }
    }
}

#[cfg(not(windows))]
mod session {
    use super::{Shared, State};
    use std::sync::Arc;
    pub fn run(shared: Arc<Shared>) {
        *shared.state.lock() = State::Failed("frame rates are read only on Windows".into());
    }
    pub fn stop() {}
    pub fn now() -> i64 {
        0
    }
    pub fn foreground_pid() -> Option<u32> {
        None
    }
    pub fn process_name(_pid: u32) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 10_000_000;

    #[test]
    fn a_present_event_gives_its_swap_chain_and_test_presents_do_not_count() {
        let mut d = 0x1122_3344_5566_7788u64.to_le_bytes().to_vec();
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes()); // SyncInterval
        assert_eq!(parse_present(Api::Dxgi, false, &d), Some((0x1122_3344_5566_7788, true)));
        // DXGI_PRESENT_TEST
        d[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(parse_present(Api::Dxgi, false, &d), Some((0x1122_3344_5566_7788, false)));
        // a 32-bit program: a 4-byte pointer
        let mut d32 = 0xAABB_CCDDu32.to_le_bytes().to_vec();
        d32.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_present(Api::D3d9, true, &d32), Some((0xAABB_CCDD, true)));
        // too short
        assert_eq!(parse_present(Api::Dxgi, false, &d[..10]), None);
    }

    #[test]
    fn the_frame_rate_is_counted_over_the_last_second_of_presents() {
        let mut p = Presents::default();
        // 120 fps for 3 s
        let step = S / 120;
        for i in 0..360 {
            p.push(7, 1, 1000 * S + i * step);
        }
        let last = 1000 * S + 359 * step;
        let r = p.reading(7, last + S / 2).unwrap();
        assert!((r.fps - 120.0).abs() < 0.5, "{}", r.fps);
        assert!((r.frame_ms - 8.33).abs() < 0.05, "{}", r.frame_ms);
        // even frames: the 1 % low is the same rate
        assert!((r.low_1pct.unwrap() - 120.0).abs() < 1.0);
        // another process, and the same one once it stopped presenting
        assert_eq!(p.reading(8, last), None);
        assert_eq!(p.reading(7, last + 3 * S), None);
    }

    #[test]
    fn slow_frames_show_in_the_1_percent_low_and_the_busiest_swap_chain_is_read() {
        let mut p = Presents::default();
        let mut t = 0;
        // 200 frames at 10 ms, 3 of them (before the last second) at 50 ms
        for i in 0..200 {
            t += if matches!(i, 20 | 40 | 60) { S / 20 } else { S / 100 };
            p.push(1, 9, t);
        }
        // a second swap chain of the same program presenting once a second
        p.push(1, 5, t - S / 2);
        p.push(1, 5, t);
        let r = p.reading(1, t).unwrap();
        assert!((r.fps - 100.0).abs() < 3.0, "{}", r.fps);
        let low = r.low_1pct.unwrap();
        assert!((low - 20.0).abs() < 0.5, "{low}");
        // fewer than 100 frame times: no 1 % low
        let mut q = Presents::default();
        for i in 0..50 {
            q.push(2, 1, i * S / 60);
        }
        assert_eq!(q.reading(2, 50 * S / 60).unwrap().low_1pct, None);
    }

    #[test]
    fn old_presents_and_silent_swap_chains_are_dropped() {
        let mut p = Presents::default();
        for i in 0..100 {
            p.push(3, 1, i * S / 10);
        }
        // only the last 10 s are kept
        assert!(p.chains[&(3, 1)].front().copied().unwrap() >= 99 * S / 10 - KEEP);
        p.prune(100 * S);
        assert!(p.chains.is_empty());
    }
}
