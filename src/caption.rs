//! The window's title bar follows the app theme, like the original's: Windows draws it dark or light (DWM's immersive
//! dark mode, Windows 10 1809 and later) and, on Windows 11, in the app's own colour. Elsewhere this does nothing.

use egui::Color32;

/// The window handle and what was last applied to its title bar.
pub struct Caption {
    #[cfg(windows)]
    hwnd: isize,
    applied: Option<(bool, [u8; 3])>,
}

impl Caption {
    #[cfg(windows)]
    pub fn new(cc: &eframe::CreationContext<'_>) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match cc.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(w) => Some(Self { hwnd: w.hwnd.get(), applied: None }),
            _ => None,
        }
    }

    #[cfg(not(windows))]
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Option<Self> {
        None
    }

    /// Applies `dark` and `color` (the colour next to the title bar) if they changed since the last call.
    pub fn update(&mut self, dark: bool, color: Color32) {
        let key = (dark, [color.r(), color.g(), color.b()]);
        if self.applied == Some(key) {
            return;
        }
        let first = self.applied.is_none();
        self.applied = Some(key);
        #[cfg(windows)]
        self.apply(dark, color, first);
        #[cfg(not(windows))]
        let _ = (dark, color, first);
    }

    #[cfg(windows)]
    fn apply(&self, dark: bool, color: Color32, first: bool) {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::core::BOOL;
        use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};

        let hwnd = HWND(self.hwnd as *mut c_void);
        let on = BOOL::from(dark);
        let colorref: u32 = color.r() as u32 | (color.g() as u32) << 8 | (color.b() as u32) << 16; // 0x00BBGGRR
        // SAFETY: `hwnd` is this app's own window, alive for as long as the app; each value is a valid 4-byte buffer.
        unsafe {
            // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (Windows 10 2004 and later, Windows 11); 1809–1909 used 19.
            let size = std::mem::size_of::<BOOL>() as u32;
            if DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &on as *const BOOL as *const c_void, size).is_err() {
                let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(19), &on as *const BOOL as *const c_void, size);
            }
            // 35 = DWMWA_CAPTION_COLOR: Windows 11 only; Windows 10 refuses it, which is fine.
            let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &colorref as *const u32 as *const c_void, 4);
            if !first {
                // A theme switch while the window is open: make Windows redraw the title bar now.
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
            }
        }
    }
}
