//! Layered-window plumbing: creation, presenting premultiplied surfaces and
//! small Win32 helpers.

use std::ffi::c_void;

use tiny_skia::Pixmap;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::canvas::pixmap_to_bgra;

pub type WndProcFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// Window class of the Atrium-style desktop widget windows.
pub const DESKTOP_WIDGET_CLASS: PCWSTR = w!("RecycleGlassDeskWidget");
/// Window class of the invisible z-order helper windows (sentinel, topmost floor).
pub const STACK_HELPER_CLASS: PCWSTR = w!("RecycleGlassStackHelper");
/// Window class of the invisible edit host that holds keyboard focus while a
/// widget's note or reminder is being edited.
pub const EDIT_HOST_CLASS: PCWSTR = w!("RecycleGlassDeskEditHost");
/// Window class of the click-through glowing snap-target hint popup.
pub const HINT_CLASS: PCWSTR = w!("RecycleGlassSnapHint");
/// Window class of the Atrium-style custom Start menu.
pub const START_CLASS: PCWSTR = w!("RecycleGlassStartMenu");

pub fn module_instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default() }
}

pub fn register_class(name: PCWSTR, proc: WndProcFn) -> bool {
    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc),
            hInstance: module_instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassW(&wc) != 0
    }
}

/// Creates a layered, non-activating popup window. The returned window is not
/// shown yet; present a first frame and call [`show_no_activate`].
pub fn create_layered_window(
    class: PCWSTR,
    title: PCWSTR,
    ex: WINDOW_EX_STYLE,
    w: i32,
    h: i32,
    param: *mut c_void,
) -> Option<HWND> {
    unsafe {
        let hwnd = CreateWindowExW(
            ex | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            title,
            WS_POPUP,
            0,
            0,
            w.max(1),
            h.max(1),
            None,
            None,
            module_instance(),
            Some(param),
        )
        .ok()?;
        Some(hwnd)
    }
}

/// Set once, before the first glass widget window exists: on the GPU path the
/// widgets are DirectComposition windows (no redirection surface, pixels
/// supplied by a composition swap chain) instead of layered windows.
static COMPOSITION_WINDOWS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_composition_windows(on: bool) {
    COMPOSITION_WINDOWS.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn composition_windows() -> bool {
    COMPOSITION_WINDOWS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Creates the window of a glass widget (recycle card, dock, desktop widget):
/// a DirectComposition window when the GPU path is active, otherwise the
/// layered popup every other surface uses.
pub fn create_widget_window(
    class: PCWSTR,
    title: PCWSTR,
    ex: WINDOW_EX_STYLE,
    w: i32,
    h: i32,
    param: *mut c_void,
) -> Option<HWND> {
    let mut style = ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if composition_windows() {
        style = crate::gfx::gpu::present::composition_ex_style(style);
    } else {
        style |= WS_EX_LAYERED;
    }
    unsafe {
        let hwnd = CreateWindowExW(
            style,
            class,
            title,
            WS_POPUP,
            0,
            0,
            w.max(1),
            h.max(1),
            None,
            None,
            module_instance(),
            Some(param),
        )
        .ok()?;
        Some(hwnd)
    }
}

/// Creates the console window: a layered top-level app window that shows up
/// in the taskbar and can be activated (unlike the desktop widgets).
pub fn create_app_window(
    class: PCWSTR,
    title: PCWSTR,
    w: i32,
    h: i32,
    param: *mut c_void,
) -> Option<HWND> {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_APPWINDOW,
            class,
            title,
            WS_POPUP,
            0,
            0,
            w.max(1),
            h.max(1),
            None,
            None,
            module_instance(),
            Some(param),
        )
        .ok()?;
        Some(hwnd)
    }
}

pub fn window_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    let _ = POINT::default();
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

pub fn show_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

pub fn hide_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

pub const Z_TOPMOST: HWND = HWND(-1isize as *mut c_void);
pub const Z_NOTOPMOST: HWND = HWND(-2isize as *mut c_void);

/// Moves a window without activating or resizing it.
pub fn move_window(hwnd: HWND, x: i32, y: i32, insert_after: Option<HWND>) {
    unsafe {
        let flags = SWP_NOSIZE
            | SWP_NOACTIVATE
            | match insert_after {
                Some(_) => SWP_NOOWNERZORDER,
                None => SWP_NOZORDER | SWP_NOOWNERZORDER,
            };
        let _ = SetWindowPos(hwnd, insert_after.unwrap_or_default(), x, y, 0, 0, flags);
    }
}

pub fn resize_window(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, insert_after: Option<HWND>) {
    unsafe {
        let flags = SWP_NOACTIVATE
            | match insert_after {
                Some(_) => SWP_NOOWNERZORDER,
                None => SWP_NOZORDER | SWP_NOOWNERZORDER,
            };
        let _ = SetWindowPos(hwnd, insert_after.unwrap_or_default(), x, y, w, h, flags);
    }
}

pub fn dpi_of_window(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub fn async_key_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

/// Pointer shape of a desktop widget: 0 arrow, 1 hand, 2 bottom-right resize.
pub fn set_pointer_cursor(kind: u8) {
    unsafe {
        let id = match kind {
            1 => IDC_HAND,
            2 => IDC_SIZENWSE,
            _ => IDC_ARROW,
        };
        if let Ok(c) = LoadCursorW(None, id) {
            SetCursor(c);
        }
    }
}

/// Delivers a message through the sent-message queue (higher priority than
/// queued paint/capture notifications, so a frame tick cannot be starved).
pub fn send_notify(hwnd: HWND, msg: u32, wp: usize, lp: isize) {
    unsafe {
        let _ = SendNotifyMessageW(hwnd, msg, WPARAM(wp), LPARAM(lp));
    }
}

pub fn post(hwnd: HWND, msg: u32, wp: usize, lp: isize) {
    unsafe {
        let _ = PostMessageW(hwnd, msg, WPARAM(wp), LPARAM(lp));
    }
}

/// Scales every premultiplied channel (including alpha) by `opacity`. This
/// fades the whole layered surface when DWM ignores SourceConstantAlpha.
fn scale_premul_bgra(bgra: &mut [u8], opacity: f32) {
    if !opacity.is_finite() || opacity >= 0.999 {
        return;
    }
    let o = opacity.clamp(0.0, 1.0);
    for b in bgra {
        *b = (*b as f32 * o + 0.5) as u8;
    }
}

/// The layered window's premultiplied BGRA DIB plus its last uploaded surface.
pub struct LayeredSurface {
    pub hwnd: HWND,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    pub w: usize,
    pub h: usize,
    pub bgra: Vec<u8>,
    /// Global window opacity (0..1) applied as SourceConstantAlpha.
    pub opacity: f32,
    last_pos: Option<(i32, i32)>,
}

impl LayeredSurface {
    /// Placeholder for the period between `App` allocation and window creation.
    pub fn empty() -> Self {
        Self {
            hwnd: HWND::default(),
            dc: HDC::default(),
            bmp: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            bgra: Vec::new(),
            opacity: 1.0,
            last_pos: None,
        }
    }

    pub fn new(hwnd: HWND, w: usize, h: usize) -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return None;
        }
        let mut s = Self {
            hwnd,
            dc,
            bmp: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            bgra: Vec::new(),
            opacity: 1.0,
            last_pos: None,
        };
        if !s.resize(w, h) {
            return None;
        }
        Some(s)
    }

    pub fn resize(&mut self, w: usize, h: usize) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        if self.w == w && self.h == h && !self.bmp.is_invalid() {
            return true;
        }
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp);
                self.bmp = HBITMAP::default();
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(self.dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return false;
            };
            if bits.is_null() {
                return false;
            }
            self.old = SelectObject(self.dc, bmp);
            self.bmp = bmp;
            self.bits = bits;
            self.w = w;
            self.h = h;
            self.bgra.clear();
            true
        }
    }

    /// Converts `pix` to premultiplied BGRA, uploads it and places the window
    /// at `(x, y)`. When `keep_snapshot` is set the uploaded surface is also
    /// returned as `0xAARRGGBB` words so the capture thread can un-blend it.
    pub fn present(
        &mut self,
        pix: &Pixmap,
        x: i32,
        y: i32,
        keep_snapshot: bool,
    ) -> Option<Vec<u32>> {
        let opacity = self.opacity;
        self.present_scaled(pix, x, y, keep_snapshot, opacity)
    }

    /// Like [`present`], but applies `opacity` to the whole layered surface by
    /// scaling the premultiplied pixels. `SourceConstantAlpha` alone is ignored
    /// by DWM for per-pixel-alpha layered windows, so fades must be baked into
    /// the uploaded surface to actually show up.
    pub fn present_scaled(
        &mut self,
        pix: &Pixmap,
        x: i32,
        y: i32,
        keep_snapshot: bool,
        opacity: f32,
    ) -> Option<Vec<u32>> {
        if (pix.width() as usize != self.w || pix.height() as usize != self.h)
            && !self.resize(pix.width() as usize, pix.height() as usize)
        {
            return None;
        }
        self.opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        pixmap_to_bgra(pix, &mut self.bgra);
        if self.bgra.len() != self.w * self.h * 4 {
            return None;
        }
        scale_premul_bgra(&mut self.bgra, self.opacity);
        self.upload(x, y)?;
        self.last_pos = Some((x, y));
        if keep_snapshot {
            let (chunks, _) = self.bgra.as_chunks::<4>();
            Some(chunks.iter().map(|c| u32::from_le_bytes(*c)).collect())
        } else {
            None
        }
    }

    /// Fuses "ui over base" compositing with the premultiplied BGRA conversion
    /// and upload, so a settings frame costs one pixel pass instead of three.
    pub fn present_over(
        &mut self,
        base: &Pixmap,
        ui: &Pixmap,
        x: i32,
        y: i32,
        keep_snapshot: bool,
    ) -> Option<Vec<u32>> {
        let (w, h) = (base.width() as usize, base.height() as usize);
        if w == 0
            || h == 0
            || ui.width() as usize != w
            || ui.height() as usize != h
            || ((w != self.w || h != self.h) && !self.resize(w, h))
        {
            return None;
        }
        self.bgra.resize(w * h * 4, 0);
        let b = base.data();
        let u = ui.data();
        let (dst, _) = self.bgra.as_chunks_mut::<4>();
        for (i, d) in dst.iter_mut().enumerate() {
            let j = i * 4;
            let sa = u[j + 3] as u32;
            let (r, g, bl, a) = if sa == 0 {
                (b[j], b[j + 1], b[j + 2], b[j + 3])
            } else if sa == 255 {
                (u[j], u[j + 1], u[j + 2], 255)
            } else {
                let inv = 255 - sa;
                let c = |s: u8, d: u8| -> u8 {
                    ((s as u32 * 255 + d as u32 * inv + 127) / 255).min(255) as u8
                };
                (
                    c(u[j], b[j]),
                    c(u[j + 1], b[j + 1]),
                    c(u[j + 2], b[j + 2]),
                    (sa + (b[j + 3] as u32 * inv + 127) / 255).min(255) as u8,
                )
            };
            *d = [bl, g, r, a];
        }
        scale_premul_bgra(&mut self.bgra, self.opacity);
        self.upload(x, y)?;
        self.last_pos = Some((x, y));
        if keep_snapshot {
            let (chunks, _) = self.bgra.as_chunks::<4>();
            Some(chunks.iter().map(|c| u32::from_le_bytes(*c)).collect())
        } else {
            None
        }
    }

    /// Copies the prepared BGRA buffer into the DIB and uploads it.
    fn upload(&mut self, x: i32, y: i32) -> Option<()> {
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.bgra.as_ptr(),
                self.bits as *mut u8,
                self.bgra.len(),
            );
            let dst = POINT { x, y };
            let size = SIZE {
                cx: self.w as i32,
                cy: self.h as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                // Opacity is already baked into the premultiplied pixels by
                // `present_scaled` / `present_over` (SourceConstantAlpha is
                // ignored by DWM with AC_SRC_ALPHA).
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                self.dc,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .ok()?;
        }
        Some(())
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp);
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

pub fn work_area_rect(hwnd: HWND) -> RECT {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

pub const CARD_CLASS: PCWSTR = w!("RecycleGlassCardRust");
pub const CONSOLE_CLASS: PCWSTR = w!("RecycleGlassConsoleRust");
pub const DOCK_CLASS: PCWSTR = w!("RecycleGlassDockRust");
pub const OWNER_CLASS: PCWSTR = w!("RecycleGlassOwnerRust");
pub const MENU_CLASS: PCWSTR = w!("RecycleGlassMenuRust");
pub const LAUNCHER_CLASS: PCWSTR = w!("RecycleGlassLauncherRust");
pub const STATUS_CLASS: PCWSTR = w!("RecycleGlassStatusBar");
pub const PREVIEW_CLASS: PCWSTR = w!("RecycleGlassDockPreview");
pub const TOP_PANEL_CLASS: PCWSTR = w!("RecycleGlassTopPanel");
pub const SWITCHER_CLASS: PCWSTR = w!("RecycleGlassWindowSwitcher");
pub const CONTROL_CLASS: PCWSTR = w!("RecycleGlassControlCenter");
pub const TRAY_PANEL_CLASS: PCWSTR = w!("RecycleGlassTrayPanel");

/// Registers a global hotkey with `hwnd` (WM_HOTKEY will be posted to it).
pub fn register_hotkey(hwnd: HWND, id: i32, mods: u32, vk: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, HOT_KEY_MODIFIERS};
    unsafe {
        RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods), vk).is_ok()
    }
}

pub fn unregister_hotkey(hwnd: HWND, id: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
    unsafe {
        let _ = UnregisterHotKey(hwnd, id);
    }
}
