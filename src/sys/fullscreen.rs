//! Foreground fullscreen-application detection using pure Win32 APIs.
//!
//! A foreground window counts as fullscreen when it is visible, not minimised,
//! not a shell/desktop window of ours or the system shell, and its window
//! rectangle covers the complete `rcMonitor` rectangle of the monitor it is
//! on (not merely `rcWork`). All coordinates are absolute physical screen
//! pixels: `GetWindowRect` and `GetMonitorInfoW` agree on them as long as the
//! process is DPI aware, so no DPI conversion is needed.

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible,
};

/// Maximum distance (in pixels) an edge of the window rectangle may fall short
/// of the corresponding monitor edge and still count as fullscreen.
pub const FULLSCREEN_TOLERANCE_PX: i32 = 2;

/// Window classes of the desktop and system shell (never user applications).
const SHELL_CLASSES: [&str; 6] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
    "ApplicationManager_ImmersiveShellWindow",
];

/// Prefix shared by every window class created by this process (console, dock,
/// widgets, popups and invisible helpers).
const OWN_CLASS_PREFIX: &str = "RecycleGlass";

/// Returns `true` when the current foreground window is a fullscreen
/// application: visible, not minimised, not the desktop/shell or one of our
/// own windows, and covering the whole `rcMonitor` of its monitor within
/// [`FULLSCREEN_TOLERANCE_PX`] pixels.
///
/// A normal maximised window leaves the taskbar exposed, so its rectangle
/// only reaches `rcWork` and it is not reported. A borderless fullscreen
/// window (games, video players, Edge/Chrome F11) covers `rcMonitor` and is
/// reported. Note that when the taskbar is set to auto-hide, a maximised
/// window can geometrically cover `rcMonitor` too; geometry alone cannot
/// distinguish that from real borderless fullscreen.
pub fn foreground_fullscreen() -> bool {
    foreground_fullscreen_on_monitor().is_some()
}

/// If the foreground window is fullscreen (see [`foreground_fullscreen`]),
/// returns the rectangle `(left, top, right, bottom)` of the monitor it fully
/// covers, in absolute screen pixels. Otherwise returns `None`.
pub fn foreground_fullscreen_on_monitor() -> Option<(i32, i32, i32, i32)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
    }
    if !is_application_window(hwnd) {
        return None;
    }
    let window = window_rect(hwnd)?;
    let monitor = monitor_rect(hwnd)?;
    rect_covers_monitor(window, monitor).then_some(monitor)
}

/// Screen rectangles of every visible, non-minimised application window that
/// intersects `area` (`(left, top, right, bottom)` in physical pixels).
/// Used by the top status bar to keep app windows out of its glass backdrop
/// (otherwise a white window near the bar flashes the glass white and leaves
/// a stale patch behind when it is snapped away). Shell and own windows are
/// ignored.
pub fn visible_app_window_rects(area: (i32, i32, i32, i32)) -> Vec<(i32, i32, i32, i32)> {
    struct Ctx {
        area: (i32, i32, i32, i32),
        out: Vec<(i32, i32, i32, i32)>,
    }
    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        if !is_application_window(hwnd) {
            return BOOL(1);
        }
        let Some((l, t, r, b)) = window_rect(hwnd) else {
            return BOOL(1);
        };
        let (al, at, ar, ab) = ctx.area;
        if r > l && b > t && l < ar && r > al && t < ab && b > at {
            ctx.out.push((l, t, r, b));
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        area,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// Full monitor rectangle `(left, top, right, bottom)` in physical pixels for
/// the monitor nearest to `(x, y)`.
pub fn monitor_rect_at(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::POINT;
    unsafe {
        let monitor: HMONITOR = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        Some((r.left, r.top, r.right, r.bottom))
    }
}

/// Pure geometry test: does `window` cover `monitor` within the allowed
/// fullscreen tolerance?
///
/// Both rectangles are `(left, top, right, bottom)` in the same absolute
/// coordinate space (negative coordinates are valid for monitors left of or
/// above the primary monitor). A window may overhang the monitor (maximised
/// windows have invisible resize borders) and may span several monitors; it
/// only has to cover every edge of `monitor`.
pub fn rect_covers_monitor(
    window: (i32, i32, i32, i32),
    monitor: (i32, i32, i32, i32),
) -> bool {
    let (wl, wt, wr, wb) = window;
    let (ml, mt, mr, mb) = monitor;
    // Reject empty or inverted rectangles.
    if mr <= ml || mb <= mt || wr <= wl || wb <= wt {
        return false;
    }
    let tol = FULLSCREEN_TOLERANCE_PX;
    wl <= ml.saturating_add(tol)
        && wt <= mt.saturating_add(tol)
        && wr >= mr.saturating_sub(tol)
        && wb >= mb.saturating_sub(tol)
}

fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some((r.left, r.top, r.right, r.bottom))
}

fn monitor_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        Some((r.left, r.top, r.right, r.bottom))
    }
}

/// Filters out windows that must never count as a fullscreen application:
/// desktop/shell classes, every window belonging to this process, and DWM
/// cloaked (hidden/suspended UWP) windows.
fn is_application_window(hwnd: HWND) -> bool {
    let class = window_class_name(hwnd);
    if is_ignored_class(&class) {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid != 0 && pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    !is_cloaked(hwnd)
}

fn is_ignored_class(class: &str) -> bool {
    class.starts_with(OWN_CLASS_PREFIX)
        || SHELL_CLASSES
            .iter()
            .any(|shell| class.eq_ignore_ascii_case(shell))
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    }
    .is_ok();
    ok && cloaked != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: (i32, i32, i32, i32) = (0, 0, 1920, 1080);

    #[test]
    fn exact_monitor_rect_is_fullscreen() {
        assert!(rect_covers_monitor((0, 0, 1920, 1080), PRIMARY));
        // Higher-resolution / portrait monitors.
        assert!(rect_covers_monitor((0, 0, 2560, 1600), (0, 0, 2560, 1600)));
        assert!(rect_covers_monitor((0, 0, 1080, 1920), (0, 0, 1080, 1920)));
    }

    #[test]
    fn tolerance_allows_one_and_two_pixels_but_not_three() {
        // 1px short on every edge.
        assert!(rect_covers_monitor((1, 1, 1919, 1079), PRIMARY));
        // 2px short on every edge (the tolerance limit).
        assert!(rect_covers_monitor((2, 2, 1918, 1078), PRIMARY));
        // 3px short on the right edge only exceeds the tolerance.
        assert!(!rect_covers_monitor((0, 0, 1917, 1080), PRIMARY));
        // 3px short on the bottom edge only.
        assert!(!rect_covers_monitor((0, 0, 1920, 1077), PRIMARY));
        // 3px offset on the left edge only.
        assert!(!rect_covers_monitor((3, 0, 1920, 1080), PRIMARY));
    }

    #[test]
    fn borderless_fullscreen_may_overhang_monitor() {
        // Maximised / borderless windows often extend 8px beyond the monitor
        // because of invisible resize borders.
        assert!(rect_covers_monitor((-8, -8, 1928, 1088), PRIMARY));
        // A borderless fullscreen window spanning two monitors covers the
        // monitor it is associated with.
        assert!(rect_covers_monitor((0, 0, 3840, 1080), PRIMARY));
    }

    #[test]
    fn maximised_work_area_with_taskbar_is_not_fullscreen() {
        // Bottom taskbar: rcWork height is 1040 instead of 1080.
        assert!(!rect_covers_monitor((0, 0, 1920, 1040), PRIMARY));
        // Taskbar with invisible border overhang: still stops at rcWork.
        assert!(!rect_covers_monitor((-8, -8, 1928, 1048), PRIMARY));
        // Left taskbar.
        assert!(!rect_covers_monitor((0, 0, 1860, 1080), PRIMARY));
        // Top taskbar.
        assert!(!rect_covers_monitor((0, 60, 1920, 1080), PRIMARY));
    }

    #[test]
    fn small_windows_are_not_fullscreen() {
        assert!(!rect_covers_monitor((100, 100, 900, 700), PRIMARY));
        assert!(!rect_covers_monitor((0, 0, 800, 600), PRIMARY));
        assert!(!rect_covers_monitor((0, 0, 1910, 600), PRIMARY));
    }

    #[test]
    fn negative_coordinates_left_and_above_primary() {
        // Secondary monitor to the left of the primary: [-1920, 0) x [0, 1080).
        let left: (i32, i32, i32, i32) = (-1920, 0, 0, 1080);
        assert!(rect_covers_monitor((-1920, 0, 0, 1080), left));
        assert!(rect_covers_monitor((-1922, -2, 2, 1082), left));
        assert!(!rect_covers_monitor((-1917, 0, 0, 1080), left));
        assert!(!rect_covers_monitor((-1920, 0, -60, 1080), left));

        // Monitor above the primary: [0, 1920) x [-1080, 0).
        let above: (i32, i32, i32, i32) = (0, -1080, 1920, 0);
        assert!(rect_covers_monitor((0, -1080, 1920, 0), above));
        assert!(!rect_covers_monitor((0, -1080, 1920, -40), above));
        // Primary monitor rect must not match the negative-coordinate one.
        assert!(!rect_covers_monitor((0, 0, 1920, 1080), left));
        assert!(!rect_covers_monitor((-1920, 0, 0, 1080), PRIMARY));
    }

    #[test]
    fn multi_monitor_with_vertical_offset() {
        // Secondary monitor to the right, shifted up by 200px.
        let right: (i32, i32, i32, i32) = (1920, -200, 3840, 880);
        assert!(rect_covers_monitor((1920, -200, 3840, 880), right));
        assert!(rect_covers_monitor((1918, -202, 3842, 882), right));
        assert!(!rect_covers_monitor((1920, -200, 3840, 840), right));
        assert!(!rect_covers_monitor((1920, -160, 3840, 880), right));
        // A window exactly on the primary does not cover the right monitor.
        assert!(!rect_covers_monitor((0, 0, 1920, 1080), right));
    }

    #[test]
    fn degenerate_rectangles_are_rejected() {
        assert!(!rect_covers_monitor((0, 0, 1920, 1080), (0, 0, 0, 1080)));
        assert!(!rect_covers_monitor((0, 0, 1920, 1080), (0, 0, 1920, 0)));
        assert!(!rect_covers_monitor((1920, 1080, 0, 0), PRIMARY));
        assert!(!rect_covers_monitor((0, 0, 0, 0), PRIMARY));
    }

    #[test]
    fn shell_and_own_classes_are_ignored() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
            "ApplicationManager_ImmersiveShellWindow",
            "progman", // case-insensitive
        ] {
            assert!(is_ignored_class(class), "{class} should be ignored");
        }
        for class in [
            "RecycleGlassCardRust",
            "RecycleGlassConsoleRust",
            "RecycleGlassDockRust",
        ] {
            assert!(is_ignored_class(class), "{class} should be ignored");
        }
        for class in ["Chrome_WidgetWin_1", "ApplicationFrameWindow", "Notepad", "UnityWndClass"] {
            assert!(!is_ignored_class(class), "{class} should be accepted");
        }
    }
}
