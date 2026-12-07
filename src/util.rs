// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! Small shared helpers: formatting, hidden child processes, elevation, paths, background jobs.

use parking_lot::Mutex;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ───────────────────────────── formatting ─────────────────────────────

pub fn fmt_bytes(b: u64) -> String {
    fmt_bytes_f(b as f64)
}

pub fn fmt_bytes_f(b: f64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} {}", U[i])
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else if v >= 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.2} {}", U[i])
    }
}

/// Decimal disk-style size (as printed on the drive label): 480 GB, 1.0 TB.
pub fn fmt_size_dec(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 { format!("{:.1} TB", gb / 1000.0) } else if gb >= 10.0 { format!("{gb:.0} GB") } else { format!("{gb:.1} GB") }
}

pub fn fmt_rate(bytes_per_sec: f64) -> String {
    format!("{}/s", fmt_bytes_f(bytes_per_sec.max(0.0)))
}

pub fn fmt_duration(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else if m > 0 {
        format!("{m} min {s} s")
    } else {
        format!("{s} s")
    }
}

pub fn fmt_mhz(mhz: f64) -> String {
    if mhz >= 1000.0 { format!("{:.2} GHz", mhz / 1000.0) } else { format!("{mhz:.0} MHz") }
}

pub fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "—".into())
}

pub fn or_dash(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() { "—".into() } else { t.to_string() }
}

/// "20230815000000.000000+000" (WMI CIM_DATETIME) or "20230815" → "2023-08-15".
pub fn wmi_date(s: &str) -> String {
    let d: String = s.chars().take(8).collect();
    if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) {
        format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8])
    } else {
        or_dash(s)
    }
}

pub fn wmi_datetime(s: &str) -> Option<chrono::NaiveDateTime> {
    if s.len() < 14 {
        return None;
    }
    chrono::NaiveDateTime::parse_from_str(&s[..14], "%Y%m%d%H%M%S").ok()
}

// ───────────────────────────── processes ─────────────────────────────

/// Runs a program without flashing a console window and returns its output.
pub fn run_hidden(program: &str, args: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output()
}

/// stdout of a hidden program as text (lossy), or an empty string on failure.
pub fn run_text(program: &str, args: &[&str]) -> String {
    match run_hidden(program, args) {
        Ok(o) => decode_console(&o.stdout),
        Err(_) => String::new(),
    }
}

/// Console output may be UTF-8 or the OEM code page; try UTF-8 first, then fall back to lossless-ish latin1.
pub fn decode_console(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_execute(verb: &str, file: &str, params: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;
    let (v, f, p) = (wide(verb), wide(file), wide(params));
    let r = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(v.as_ptr()),
            PCWSTR(f.as_ptr()),
            if params.is_empty() { PCWSTR::null() } else { PCWSTR(p.as_ptr()) },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as isize > 32
}

/// Opens a URL, file or folder with the default handler.
pub fn open(target: &str) -> bool {
    shell_execute("open", target, "")
}

/// Starts a program elevated (UAC prompt). Only ever called from a button the user pressed.
pub fn run_elevated(program: &str, params: &str) -> bool {
    shell_execute("runas", program, params)
}

/// Starts a program normally, with parameters (e.g. "devmgmt.msc").
pub fn launch(program: &str, params: &str) -> bool {
    shell_execute("open", program, params)
}

pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Restarts this program elevated (user-initiated). Returns true when the new instance was started.
pub fn restart_elevated() -> bool {
    match std::env::current_exe() {
        Ok(exe) => run_elevated(&exe.to_string_lossy(), ""),
        Err(_) => false,
    }
}

// ───────────────────────────── paths ─────────────────────────────

/// The portable `Data` folder next to the exe (falls back to %LOCALAPPDATA%\rigsight when not writable).
pub fn data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let d = dir.join("Data");
                if std::fs::create_dir_all(&d).is_ok() {
                    let probe = d.join(".write-test");
                    if std::fs::write(&probe, b"ok").is_ok() {
                        let _ = std::fs::remove_file(probe);
                        return d;
                    }
                }
            }
        }
        let base = std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join("rigsight");
        let _ = std::fs::create_dir_all(&d);
        d
    })
    .clone()
}

pub fn data_subdir(name: &str) -> PathBuf {
    let d = data_dir().join(name);
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn windows_dir() -> PathBuf {
    std::env::var("SystemRoot").or_else(|_| std::env::var("windir")).map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(r"C:\Windows"))
}

// ───────────────────────────── system look ─────────────────────────────

type DwordSlot = parking_lot::Mutex<Option<(std::time::Instant, Option<u32>)>>;

/// A DWORD under HKEY_CURRENT_USER, read again at most every 3 s (the app asks every frame).
#[cfg(windows)]
fn hkcu_dword(slot: &DwordSlot, path: &str, name: &str) -> Option<u32> {
    let mut g = slot.lock();
    if let Some((t, v)) = *g {
        if t.elapsed() < std::time::Duration::from_secs(3) {
            return v;
        }
    }
    let v = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(path).ok().and_then(|k| k.get_value::<u32, _>(name).ok());
    *g = Some((std::time::Instant::now(), v));
    v
}

/// The system's accent colour. Windows keeps it as 0xAABBGGRR in DWM\AccentColor (read the same way as the original).
pub fn system_accent() -> Option<egui::Color32> {
    #[cfg(windows)]
    {
        static SLOT: DwordSlot = parking_lot::Mutex::new(None);
        hkcu_dword(&SLOT, r"Software\Microsoft\Windows\DWM", "AccentColor").map(|v| egui::Color32::from_rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8))
    }
    #[cfg(not(windows))]
    None
}

/// Whether the system's app theme is dark (Windows: Personalize\AppsUseLightTheme = 0); None when unknown.
pub fn system_dark() -> Option<bool> {
    #[cfg(windows)]
    {
        static SLOT: DwordSlot = parking_lot::Mutex::new(None);
        hkcu_dword(&SLOT, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme").map(|v| v == 0)
    }
    #[cfg(not(windows))]
    None
}

// ───────────────────────────── background jobs ─────────────────────────────

struct JobInner<T> {
    result: Mutex<Option<T>>,
    progress: Mutex<(f32, String)>,
    cancel: AtomicBool,
    done: AtomicBool,
}

/// A task running on its own thread, with progress, cancel and a result. Cheap to clone.
pub struct Job<T> {
    inner: Arc<JobInner<T>>,
}

impl<T> Clone for Job<T> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

/// Handle given to the job's closure.
pub struct JobCtx<T> {
    inner: Arc<JobInner<T>>,
    ctx: egui::Context,
}

impl<T> JobCtx<T> {
    pub fn progress(&self, frac: f32, msg: impl Into<String>) {
        *self.inner.progress.lock() = (frac.clamp(0.0, 1.0), msg.into());
        self.ctx.request_repaint();
    }
    pub fn cancelled(&self) -> bool {
        self.inner.cancel.load(Ordering::Relaxed)
    }
    pub fn egui(&self) -> &egui::Context {
        &self.ctx
    }
}

impl<T: Send + 'static> Job<T> {
    pub fn spawn(ctx: &egui::Context, f: impl FnOnce(&JobCtx<T>) -> T + Send + 'static) -> Self {
        let inner = Arc::new(JobInner {
            result: Mutex::new(None),
            progress: Mutex::new((0.0, String::new())),
            cancel: AtomicBool::new(false),
            done: AtomicBool::new(false),
        });
        let jc = JobCtx { inner: inner.clone(), ctx: ctx.clone() };
        std::thread::Builder::new()
            .name("job".into())
            .spawn(move || {
                let r = f(&jc);
                *jc.inner.result.lock() = Some(r);
                jc.inner.done.store(true, Ordering::Release);
                jc.ctx.request_repaint();
            })
            .expect("spawn job thread");
        Self { inner }
    }

    pub fn is_done(&self) -> bool {
        self.inner.done.load(Ordering::Acquire)
    }
    /// Takes the result once the job is done.
    pub fn take(&self) -> Option<T> {
        if self.is_done() { self.inner.result.lock().take() } else { None }
    }
    pub fn progress(&self) -> (f32, String) {
        self.inner.progress.lock().clone()
    }
    pub fn cancel(&self) {
        self.inner.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancel.load(Ordering::Relaxed)
    }
}

/// A value loaded in the background once (and reloadable): NotLoaded → Loading → Ready / Failed.
pub struct Loadable<T> {
    job: Option<Job<Result<T, String>>>,
    value: Option<Result<T, String>>,
    pub loaded_at: Option<std::time::Instant>,
}

impl<T> Default for Loadable<T> {
    fn default() -> Self {
        Self { job: None, value: None, loaded_at: None }
    }
}

impl<T: Send + 'static> Loadable<T> {
    /// Moves a finished job's result into the value.
    pub fn poll(&mut self) {
        if let Some(j) = &self.job {
            if let Some(r) = j.take() {
                self.value = Some(r);
                self.job = None;
                self.loaded_at = Some(std::time::Instant::now());
            }
        }
    }

    /// Starts loading when nothing was loaded yet.
    pub fn ensure(&mut self, ctx: &egui::Context, f: impl FnOnce() -> Result<T, String> + Send + 'static) {
        self.poll();
        if self.job.is_none() && self.value.is_none() {
            self.job = Some(Job::spawn(ctx, move |_| f()));
        }
    }

    /// Starts (re)loading now, keeping the old value visible until the new one arrives.
    pub fn reload(&mut self, ctx: &egui::Context, f: impl FnOnce() -> Result<T, String> + Send + 'static) {
        self.poll();
        if self.job.is_none() {
            self.job = Some(Job::spawn(ctx, move |_| f()));
        }
    }

    pub fn is_loading(&self) -> bool {
        self.job.is_some()
    }
    pub fn get(&self) -> Option<&T> {
        self.value.as_ref().and_then(|r| r.as_ref().ok())
    }
    #[allow(dead_code)]
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.as_mut().and_then(|r| r.as_mut().ok())
    }
    pub fn error(&self) -> Option<&str> {
        self.value.as_ref().and_then(|r| r.as_ref().err()).map(|s| s.as_str())
    }
    #[allow(dead_code)]
    pub fn set(&mut self, v: T) {
        self.value = Some(Ok(v));
        self.loaded_at = Some(std::time::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.50 KB");
        assert_eq!(fmt_bytes(8 * 1024 * 1024 * 1024), "8.00 GB");
        assert_eq!(fmt_size_dec(480_103_981_056), "480 GB");
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(59), "59 s");
        assert_eq!(fmt_duration(3600 * 6 + 26 * 60), "6 h 26 min");
        assert_eq!(fmt_duration(86_400 * 2 + 3600), "2 d 1 h");
    }

    #[test]
    fn wmi_dates() {
        assert_eq!(wmi_date("20230815000000.000000+000"), "2023-08-15");
        assert_eq!(wmi_date(""), "—");
    }
}
