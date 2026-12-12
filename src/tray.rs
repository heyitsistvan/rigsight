// SPDX-License-Identifier: GPL-3.0-or-later
// Part of Rigsight, an unofficial Rust re-implementation of SMD Win © Paul Chirilă.
//! The notification-area icon (the "tray"). With the overlay on, the window's close button hides the window instead of
//! ending Rigsight, so the overlay stays; the icon then opens the window again (a click, or Open in its menu) or ends
//! Rigsight (Exit). It exists only while the window is hidden that way. Starting Rigsight again meanwhile opens the
//! hidden one, so two overlays never run at once.
//!
//! The icon's messages go to a hidden window of a thread of its own, which hands what was chosen to the app and asks
//! for a pass (with the window hidden, the app's `logic` still runs).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};

static QUITTING: AtomicBool = AtomicBool::new(false);

/// Ends Rigsight. Its own closes (after restarting as administrator, after a screenshot) go through here; the close
/// button does not, and with the overlay on it hides the window instead.
pub fn quit(ctx: &egui::Context) {
    QUITTING.store(true, Ordering::Release);
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}

/// True once `quit` was called: a close request is then not turned into hiding the window.
pub fn quitting() -> bool {
    QUITTING.load(Ordering::Acquire)
}

/// Whether there is a notification area to go to (elsewhere the close button always ends Rigsight).
pub fn available() -> bool {
    cfg!(windows)
}

/// What was chosen with the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Exit,
}

const NONE: u8 = 0;
const OPEN: u8 = 1;
const EXIT: u8 = 2;

/// The icon and its thread, which starts the first time the icon is shown.
#[derive(Default)]
pub struct Tray {
    shared: Option<Arc<Shared>>,
    shown: bool,
    /// The notice that Rigsight still runs was given (once per run).
    told: bool,
}

struct Shared {
    /// The hidden window, 0 until the thread made it.
    hwnd: AtomicIsize,
    action: AtomicU8,
    ctx: egui::Context,
}

impl Tray {
    /// Adds the icon, with a notice the first time in a run.
    pub fn show(&mut self, ctx: &egui::Context) {
        if self.shown {
            return;
        }
        let shared = self.shared.get_or_insert_with(|| {
            let s = Arc::new(Shared { hwnd: AtomicIsize::new(0), action: AtomicU8::new(NONE), ctx: ctx.clone() });
            let s2 = s.clone();
            let _ = std::thread::Builder::new().name("tray".into()).spawn(move || imp::run(s2));
            s
        });
        // the thread makes its window at once; wait for it (briefly) so the icon is not lost
        for _ in 0..100 {
            if shared.hwnd.load(Ordering::Acquire) != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        imp::send(shared.hwnd.load(Ordering::Acquire), imp::WM_SHOW, !self.told);
        self.told = true;
        self.shown = true;
    }

    /// Removes the icon (and waits for that, so none is left behind when Rigsight ends right after).
    pub fn hide(&mut self) {
        if let Some(s) = &self.shared
            && self.shown
        {
            imp::send(s.hwnd.load(Ordering::Acquire), imp::WM_HIDE, false);
        }
        self.shown = false;
    }

    /// What was chosen with the icon since the last call.
    pub fn take_action(&self) -> Option<Action> {
        match self.shared.as_ref()?.action.swap(NONE, Ordering::AcqRel) {
            OPEN => Some(Action::Open),
            EXIT => Some(Action::Exit),
            _ => None,
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.hide();
    }
}

#[cfg(windows)]
pub use imp::open_hidden;

#[cfg(not(windows))]
pub fn open_hidden() -> bool {
    false
}

#[cfg(windows)]
mod imp {
    use super::{EXIT, OPEN, Shared};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    /// Shows the icon (wParam 1: with the notice).
    pub const WM_SHOW: u32 = WM_APP + 10;
    pub const WM_HIDE: u32 = WM_APP + 11;
    /// The icon's own messages (lParam: the mouse message).
    const WM_ICON: u32 = WM_APP + 12;
    /// From a Rigsight started while this one is hidden: open the window.
    const WM_REOPEN: u32 = WM_APP + 13;
    const CLASS: PCWSTR = w!("RigsightTray");
    /// The hidden window's title while the icon shows; `open_hidden` looks for it.
    const TITLE: PCWSTR = w!("Rigsight");
    const ID_OPEN: usize = 1;
    const ID_EXIT: usize = 2;

    static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
    static SHOWING: AtomicBool = AtomicBool::new(false);

    /// Sends `msg` to the hidden window and waits until it is handled.
    pub fn send(hwnd: isize, msg: u32, flag: bool) {
        if hwnd != 0 {
            // SAFETY: a message to our own window; SendMessageW returns once its thread handled it
            unsafe { SendMessageW(HWND(hwnd as *mut _), msg, Some(WPARAM(flag as usize)), None) };
        }
    }

    /// Opens a Rigsight that is hidden in the notification area, if there is one; true when it was told to.
    pub fn open_hidden() -> bool {
        // SAFETY: plain window lookups and a message post
        unsafe {
            let Ok(hwnd) = FindWindowW(CLASS, TITLE) else { return false };
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            // the one started by the user may come to the front; let the hidden one do so
            let _ = AllowSetForegroundWindow(pid);
            PostMessageW(Some(hwnd), WM_REOPEN, WPARAM(0), LPARAM(0)).is_ok()
        }
    }

    fn taskbar_created() -> u32 {
        static ID: OnceLock<u32> = OnceLock::new();
        // SAFETY: registers (or looks up) a message name
        *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
    }

    fn act(what: u8) {
        if let Some(s) = SHARED.get() {
            s.action.store(what, Ordering::Release);
            s.ctx.request_repaint();
        }
    }

    pub fn run(shared: Arc<Shared>) {
        let _ = SHARED.set(shared.clone());
        // SAFETY: Win32 window calls on this thread, with its own message loop
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() };
            RegisterClassW(&class);
            let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None) else {
                return;
            };
            // a Rigsight that is not elevated may tell an elevated one to open
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_REOPEN, MSGFLT_ALLOW, None);
            let _ = taskbar_created();
            shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// The icon's data: the app icon at the small size, its tooltip and, with `notice`, the notice.
    fn data(hwnd: HWND, notice: bool) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() };
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_ICON;
        // SAFETY: the exe's icon resource (ID 1, see build.rs), at the size the notification area uses
        unsafe {
            let module = GetModuleHandleW(None).unwrap_or_default();
            let (cx, cy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
            d.hIcon = match LoadImageW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) {
                Ok(h) => HICON(h.0),
                Err(_) => LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            };
        }
        copy(&mut d.szTip, "Rigsight: the overlay stays on. Click to open, right-click to exit.");
        if notice {
            d.uFlags |= NIF_INFO;
            d.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME;
            copy(&mut d.szInfoTitle, "Rigsight is still running");
            copy(&mut d.szInfo, "The overlay stays on. Open Rigsight or exit it from its icon here.");
        }
        d
    }

    /// `s` into a fixed UTF-16 buffer, cut to fit, ending with a 0.
    fn copy(buf: &mut [u16], s: &str) {
        let n = buf.len() - 1;
        let mut i = 0;
        for c in s.encode_utf16().take(n) {
            buf[i] = c;
            i += 1;
        }
        buf[i] = 0;
    }

    fn menu(hwnd: HWND) {
        // SAFETY: a popup menu owned by this thread's window, destroyed after use
        unsafe {
            let Ok(m) = CreatePopupMenu() else { return };
            let _ = AppendMenuW(m, MF_STRING, ID_OPEN, w!("Open Rigsight"));
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(m, MF_STRING, ID_EXIT, w!("Exit"));
            let _ = SetMenuDefaultItem(m, ID_OPEN as u32, 0);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // without it, the menu would not close when clicking elsewhere
            let _ = SetForegroundWindow(hwnd);
            // the choice comes back as WM_COMMAND
            let _ = TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(m);
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: called by Windows on this thread for our window
        unsafe {
            match msg {
                WM_SHOW => {
                    SHOWING.store(true, Ordering::Release);
                    let _ = Shell_NotifyIconW(NIM_ADD, &data(hwnd, wparam.0 == 1));
                    let _ = SetWindowTextW(hwnd, TITLE);
                    LRESULT(0)
                }
                WM_HIDE => {
                    SHOWING.store(false, Ordering::Release);
                    let d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() };
                    let _ = Shell_NotifyIconW(NIM_DELETE, &d);
                    let _ = SetWindowTextW(hwnd, PCWSTR::null());
                    LRESULT(0)
                }
                WM_ICON => {
                    match lparam.0 as u32 {
                        WM_LBUTTONUP => act(OPEN),
                        WM_RBUTTONUP => menu(hwnd),
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_COMMAND => {
                    match wparam.0 & 0xFFFF {
                        ID_OPEN => act(OPEN),
                        ID_EXIT => act(EXIT),
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_REOPEN => {
                    if SHOWING.load(Ordering::Acquire) {
                        act(OPEN);
                    }
                    LRESULT(0)
                }
                // Explorer restarted: its notification area lost the icon
                m if m == taskbar_created() && m != 0 => {
                    if SHOWING.load(Ordering::Acquire) {
                        let _ = Shell_NotifyIconW(NIM_ADD, &data(hwnd, false));
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn texts_are_cut_to_fit_and_end_with_a_zero() {
            let mut buf = [1u16; 8];
            super::copy(&mut buf, "Rigsight overlay");
            assert_eq!(String::from_utf16_lossy(&buf[..7]), "Rigsigh");
            assert_eq!(buf[7], 0);
            let mut buf = [1u16; 8];
            super::copy(&mut buf, "abc");
            assert_eq!(&buf[..4], &[97, 98, 99, 0]);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Shared;
    use std::sync::Arc;
    pub const WM_SHOW: u32 = 0;
    pub const WM_HIDE: u32 = 1;
    pub fn send(_hwnd: isize, _msg: u32, _flag: bool) {}
    pub fn run(shared: Arc<Shared>) {
        // no notification area here: mark the thread ready so `show` does not wait
        shared.hwnd.store(-1, std::sync::atomic::Ordering::Release);
    }
}
