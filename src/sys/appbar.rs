//! Optional top work-area reservation ("fullscreen to the status bar").
//!
//! Registers an `ABE_TOP` AppBar with the shell so maximised / snapped
//! windows stop below our top status bar, exactly like the native Windows
//! taskbar reserves space. `ABM_REMOVE` (or destroying the owner window)
//! restores the previous work area.

use std::mem::size_of;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, APPBARDATA, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
};

pub struct WorkAreaBar {
    hwnd: HWND,
    registered: bool,
}

impl Default for WorkAreaBar {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkAreaBar {
    pub fn new() -> Self {
        Self {
            hwnd: HWND::default(),
            registered: false,
        }
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Registers (if needed) and applies a full-width top strip ending at
    /// `rect.bottom`. `rect` is in physical screen pixels.
    pub fn apply(&mut self, hwnd: HWND, rect: RECT) -> bool {
        if hwnd.0.is_null() || rect.bottom <= rect.top {
            return false;
        }
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: 0,
            uEdge: ABE_TOP,
            rc: rect,
            lParam: Default::default(),
        };
        if !self.registered {
            let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
            if !ok {
                return false;
            }
            self.registered = true;
        }
        self.hwnd = hwnd;
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            // The shell may shrink rc to avoid other AppBars at the top; we
            // keep our requested top and height so the reserved strip always
            // matches the status bar window.
            abd.rc.bottom = abd.rc.top + (rect.bottom - rect.top);
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }
        true
    }

    /// Unregisters the AppBar and lets the shell restore the work area.
    pub fn remove(&mut self) {
        if !self.registered {
            return;
        }
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.hwnd,
            uCallbackMessage: 0,
            uEdge: ABE_TOP,
            rc: RECT::default(),
            lParam: Default::default(),
        };
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        self.registered = false;
        self.hwnd = HWND::default();
    }
}

impl Drop for WorkAreaBar {
    fn drop(&mut self) {
        self.remove();
    }
}
