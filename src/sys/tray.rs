//! Notification-area icon and its native context menu.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::Tr;
use crate::sys::icon::destroy_icon;
use crate::sys::to_wide;

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    None,
    Open,
    Empty,
    Settings,
    Autostart,
    Center,
    Exit,
}

const CMD_OPEN: u32 = 101;
const CMD_EMPTY: u32 = 102;
const CMD_SETTINGS: u32 = 103;
const CMD_AUTOSTART: u32 = 104;
const CMD_CENTER: u32 = 105;
const CMD_EXIT: u32 = 106;

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND, icon: HICON, tip: &str) -> Self {
        let mut t = Self {
            hwnd,
            icon,
            added: false,
        };
        t.added = unsafe {
            Shell_NotifyIconW(NIM_ADD, &t.data(NIF_MESSAGE | NIF_ICON | NIF_TIP, tip)).as_bool()
        };
        t
    }

    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS, tip: &str) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: flags,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        copy_tip(&mut d.szTip, tip);
        d
    }

    pub fn set_tip(&self, tip: &str) {
        if self.added {
            let d = self.data(NIF_TIP, tip);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.added {
            let d = self.data(NOTIFY_ICON_DATA_FLAGS(0), "");
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
        }
        if !self.icon.is_invalid() {
            destroy_icon(self.icon);
        }
    }
}

fn copy_tip(slot: &mut [u16; 128], tip: &str) {
    for (dst, ch) in slot.iter_mut().zip(tip.encode_utf16()) {
        *dst = ch;
    }
}

/// Shows the native tray menu at the cursor. Blocks (pumps messages) until the
/// user picks an item, so callers must not hold any app borrows.
pub fn show_menu(owner: HWND, tr: &Tr, autostart: bool) -> TrayCmd {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return TrayCmd::None;
        };
        let items: [(u32, String, bool, bool); 6] = [
            (CMD_OPEN, tr.tray_open().to_string(), false, true),
            (CMD_EMPTY, tr.tray_empty().to_string(), false, false),
            (CMD_SETTINGS, tr.tray_panel().to_string(), false, true),
            (
                CMD_AUTOSTART,
                tr.tray_autostart().to_string(),
                autostart,
                false,
            ),
            (CMD_CENTER, tr.tray_center().to_string(), false, true),
            (CMD_EXIT, tr.tray_exit().to_string(), false, true),
        ];
        for (id, label, checked, sep_before) in items {
            if sep_before {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let wide = to_wide(&label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr()));
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            owner,
            None,
        );
        let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match chosen.0 as u32 {
            CMD_OPEN => TrayCmd::Open,
            CMD_EMPTY => TrayCmd::Empty,
            CMD_SETTINGS => TrayCmd::Settings,
            CMD_AUTOSTART => TrayCmd::Autostart,
            CMD_CENTER => TrayCmd::Center,
            CMD_EXIT => TrayCmd::Exit,
            _ => TrayCmd::None,
        }
    }
}
