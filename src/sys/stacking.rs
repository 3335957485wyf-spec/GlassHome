//! Where the desktop widgets go in the z-order: below every app window on
//! their monitor, above the desktop; on Show desktop (Win+D) the desktop host
//! is raised above our bottom-pinned sentinel and the widgets come to the top
//! like Atrium's widgets do.
//!
//! The logic is a Rust port of Atrium Desktop's `widget_stacking.cpp` (MIT).

use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetWindowPos,
    GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SWP_SHOWWINDOW, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
};

const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

#[derive(Clone, Debug, Default)]
pub struct StackWindow {
    pub hwnd: HWND,
    pub cls: String,
    pub rect: RECT,
    pub visible: bool,
    pub cloaked: bool,
    pub iconic: bool,
    pub topmost: bool,
    pub toolwindow: bool,
    pub owned: bool,
    pub app_window: bool,
    pub click_through: bool,
    pub has_caption: bool,
    pub has_title: bool,
    pub has_def_view: bool,
    pub ours: bool,
    pub widget: bool,
    pub sentinel: bool,
}

#[derive(Clone, Debug)]
pub struct WidgetStackPlan {
    pub after: HWND,
    pub lowest_app: HWND,
    pub desktop_host: HWND,
    pub desktop_class: String,
    pub lowest_class: String,
    pub show_desktop: bool,
    pub desktop_raised: bool,
    pub topmost_floor: bool,
    pub already_ordered: bool,
    pub sentinel_at_bottom: bool,
    /// Visible, non-cloaked, non-widget, non-desktop WS_EX_TOPMOST windows
    /// ordered backmost-to-frontmost.
    pub topmost_anchors: Vec<HWND>,
    /// The non-topmost windows right above the desktop host, nearest first
    /// (widgets and helpers skipped): the widgets go below the first that
    /// accepts them, so directly above the desktop.
    pub above_desktop: Vec<HWND>,
}

impl Default for WidgetStackPlan {
    fn default() -> Self {
        Self {
            after: HWND_BOTTOM,
            lowest_app: HWND::default(),
            desktop_host: HWND::default(),
            desktop_class: String::new(),
            lowest_class: String::new(),
            show_desktop: false,
            desktop_raised: false,
            topmost_floor: false,
            already_ordered: false,
            sentinel_at_bottom: false,
            topmost_anchors: Vec::new(),
            above_desktop: Vec::new(),
        }
    }
}

fn is_same(a: HWND, b: HWND) -> bool {
    a.0 == b.0
}

fn is_null(h: HWND) -> bool {
    h.0.is_null()
}

fn rects_intersect(a: &RECT, b: &RECT) -> bool {
    let ow = (a.right.min(b.right) - a.left.max(b.left)) as i64;
    let oh = (a.bottom.min(b.bottom) - a.top.max(b.top)) as i64;
    ow > 0 && oh > 0
}

fn is_widget_helper(cls: &str) -> bool {
    cls == "RecycleGlassStackHelper"
}

fn is_shell_surface(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Xaml_WindowedPopupClass"
            | "XamlExplorerHostIslandWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameWindow"
            | "ForegroundStaging"
            | "MultitaskingViewFrame"
            | "Shell_InputSwitchTopLevelWindow"
    )
}

fn is_real_desktop_host(w: &StackWindow, monitor: &RECT) -> bool {
    w.visible
        && !w.cloaked
        && !w.topmost
        && (w.cls == "Progman" || (w.cls == "WorkerW" && w.has_def_view))
        && rects_intersect(&w.rect, monitor)
}

fn is_topmost_anchor(w: &StackWindow) -> bool {
    w.visible
        && !w.cloaked
        && w.topmost
        && !w.widget
        && !w.sentinel
        && !is_widget_helper(&w.cls)
        && w.cls != "Progman"
        && w.cls != "WorkerW"
}

fn is_app_on_monitor(w: &StackWindow, monitor: &RECT) -> bool {
    if !w.visible
        || w.cloaked
        || w.iconic
        || w.topmost
        || w.toolwindow
        || w.owned
        || w.click_through
        || w.ours
        || w.widget
        || is_widget_helper(&w.cls)
    {
        return false;
    }
    if matches!(
        w.cls.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    ) {
        return false;
    }
    if !rects_intersect(&w.rect, monitor) {
        return false;
    }
    let ow = (w.rect.right.min(monitor.right) - w.rect.left.max(monitor.left)) as i64;
    let oh = (w.rect.bottom.min(monitor.bottom) - w.rect.top.max(monitor.top)) as i64;
    w.has_caption || (ow >= 64 && oh >= 64) || w.has_title || w.app_window
}

/// Whether a WinEvent should trigger a restack (Atrium's rule).
pub fn should_restack_on_event(
    event: u32,
    is_ours: bool,
    topmost: bool,
    toolwindow: bool,
    owned: bool,
    click_through: bool,
    in_show_desktop: bool,
) -> bool {
    if is_ours {
        return false;
    }
    if event == EVENT_SYSTEM_FOREGROUND || event == EVENT_SYSTEM_MINIMIZESTART || event == EVENT_SYSTEM_MINIMIZEEND {
        return true;
    }
    if event == EVENT_OBJECT_SHOW || event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_CLOAKED || event == EVENT_OBJECT_UNCLOAKED {
        if in_show_desktop && event == EVENT_OBJECT_SHOW && !click_through {
            return true;
        }
        return !topmost && !toolwindow && !owned && !click_through;
    }
    false
}

fn windows_already_ordered(
    windows: &[StackWindow],
    plan: &WidgetStackPlan,
    desktop_idx: usize,
    lowest_overall_idx: usize,
    leaving_show_desktop: bool,
) -> bool {
    let mut min_widget = usize::MAX;
    let mut max_widget = 0usize;
    let mut has_widget = false;
    for (i, w) in windows.iter().enumerate() {
        if !w.widget {
            continue;
        }
        if !w.visible || w.iconic || w.topmost != plan.topmost_floor {
            return false;
        }
        has_widget = true;
        min_widget = min_widget.min(i);
        max_widget = max_widget.max(i);
    }
    if !has_widget {
        return false;
    }
    if plan.topmost_floor {
        for w in windows.iter().skip(min_widget + 1) {
            if is_topmost_anchor(w) {
                return false;
            }
        }
        return true;
    }
    if !is_null(plan.desktop_host) && !leaving_show_desktop {
        if desktop_idx < windows.len() && max_widget >= desktop_idx {
            return false;
        }
        if plan.above_desktop.is_empty() {
            for i in (0..max_widget).rev() {
                let w = &windows[i];
                if !w.widget && !w.sentinel && !is_widget_helper(&w.cls) && !w.topmost {
                    return false;
                }
            }
            return true;
        }
        return plan.above_desktop.iter().all(|ah| windows.iter().take(min_widget).any(|w| is_same(w.hwnd, *ah)));
    }
    if lowest_overall_idx < windows.len() {
        return min_widget > lowest_overall_idx;
    }
    windows
        .iter()
        .skip(max_widget + 1)
        .all(|w| !(w.visible && !w.cloaked && !w.widget && !w.sentinel && !is_widget_helper(&w.cls)))
}

/// Computes the z-order plan from a top-to-bottom window snapshot.
pub fn compute_plan(
    windows: &[StackWindow],
    monitor_rect: RECT,
    fg_root: HWND,
    fg_is_ours: bool,
    was_show_desktop: bool,
) -> WidgetStackPlan {
    let mut plan = WidgetStackPlan::default();
    let mut sentinel_idx = usize::MAX;
    let mut def_view_idx = usize::MAX;
    let mut fallback_idx = usize::MAX;
    let mut fg_is_host = false;
    for (i, w) in windows.iter().enumerate() {
        if sentinel_idx == usize::MAX && w.sentinel {
            sentinel_idx = i;
        }
        if is_topmost_anchor(w) {
            plan.topmost_anchors.push(w.hwnd);
        }
        if !is_real_desktop_host(w, &monitor_rect) {
            continue;
        }
        if !is_null(fg_root) && is_same(w.hwnd, fg_root) {
            fg_is_host = true;
        }
        if w.has_def_view && def_view_idx == usize::MAX {
            def_view_idx = i;
        } else if fallback_idx == usize::MAX {
            fallback_idx = i;
        }
    }
    let desktop_idx = if def_view_idx < windows.len() { def_view_idx } else { fallback_idx };
    if desktop_idx < windows.len() {
        plan.desktop_host = windows[desktop_idx].hwnd;
        plan.desktop_class = windows[desktop_idx].cls.clone();
    }
    plan.topmost_anchors.reverse();

    // Scan apps on the monitor.
    let mut lowest_above = HWND::default();
    let mut lowest_overall = HWND::default();
    let mut lowest_above_class = String::new();
    let mut lowest_overall_class = String::new();
    let mut lowest_overall_idx = usize::MAX;
    let mut fg_is_app_on_monitor = false;
    for (i, w) in windows.iter().enumerate() {
        if !is_app_on_monitor(w, &monitor_rect) {
            continue;
        }
        if i < desktop_idx && is_null(lowest_above) {
            lowest_above = w.hwnd;
            lowest_above_class = w.cls.clone();
        }
        lowest_overall = w.hwnd;
        lowest_overall_class = w.cls.clone();
        lowest_overall_idx = i;
        if !is_null(fg_root) && is_same(w.hwnd, fg_root) {
            fg_is_app_on_monitor = true;
        }
    }
    plan.lowest_app = if !is_null(lowest_above) { lowest_above } else { lowest_overall };
    plan.lowest_class = if !is_null(lowest_above) {
        lowest_above_class
    } else {
        lowest_overall_class
    };

    let has_sentinel = sentinel_idx < windows.len();
    plan.sentinel_at_bottom = has_sentinel && (is_null(plan.desktop_host) || sentinel_idx > desktop_idx);
    let raised_by_sentinel = !is_null(plan.desktop_host) && has_sentinel && desktop_idx < sentinel_idx;
    let raised_by_app = !is_null(plan.desktop_host)
        && !has_sentinel
        && !is_null(lowest_overall)
        && desktop_idx < lowest_overall_idx
        && (fg_is_host || (was_show_desktop && fg_is_ours));
    plan.desktop_raised = raised_by_sentinel || raised_by_app;

    let mut fg_idx = usize::MAX;
    for (i, w) in windows.iter().enumerate() {
        if !is_null(fg_root) && is_same(w.hwnd, fg_root) {
            fg_idx = i;
            break;
        }
    }
    let fg_is_helper = fg_idx < windows.len() && is_widget_helper(&windows[fg_idx].cls);
    let fg_is_app = fg_idx < windows.len()
        && !fg_is_host
        && !fg_is_ours
        && !windows[fg_idx].ours
        && !fg_is_helper
        && !is_shell_surface(&windows[fg_idx].cls);
    plan.show_desktop = plan.desktop_raised && is_null(lowest_above) && !fg_is_app_on_monitor && !fg_is_app;
    plan.topmost_floor = plan.show_desktop;

    // Directly above the desktop host: whatever can be seen is above it.
    let from = if desktop_idx < windows.len() { desktop_idx } else { 0 };
    for i in (0..from).rev() {
        let w = &windows[i];
        if w.widget || w.sentinel || is_widget_helper(&w.cls) {
            continue;
        }
        if w.topmost {
            break;
        }
        plan.above_desktop.push(w.hwnd);
    }

    let leaving_show_desktop = plan.desktop_raised && fg_is_app_on_monitor && fg_idx > desktop_idx && !is_null(lowest_overall);
    plan.after = if plan.topmost_floor {
        HWND_TOP
    } else if !is_null(plan.desktop_host) && !leaving_show_desktop {
        plan.above_desktop.first().copied().unwrap_or(HWND_TOP)
    } else if !is_null(lowest_overall) {
        lowest_overall
    } else {
        HWND_BOTTOM
    };
    plan.already_ordered = windows_already_ordered(windows, &plan, desktop_idx, lowest_overall_idx, leaving_show_desktop);
    plan
}

pub fn window_class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// Top-to-bottom snapshot of every top-level window.
pub fn collect_stack_snapshot(widget_hwnds: &[HWND], sentinel_hwnd: HWND) -> Vec<StackWindow> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetTopWindow, GetWindowTextW, GW_HWNDNEXT};
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut windows = Vec::with_capacity(128);
    let mut h = unsafe { GetTopWindow(None) }.unwrap_or_default();
    while !is_null(h) {
        let cls = window_class_of(h);
        let mut sw = StackWindow {
            hwnd: h,
            cls,
            sentinel: !is_null(sentinel_hwnd) && is_same(h, sentinel_hwnd),
            widget: widget_hwnds.iter().any(|w| is_same(*w, h)),
            ..Default::default()
        };
        sw.visible = unsafe { IsWindowVisible(h).as_bool() };
        let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) };
        sw.topmost = (ex & WS_EX_TOPMOST.0 as isize) != 0;
        if sw.visible {
            let mut cloaked: u32 = 0;
            unsafe {
                let _ = DwmGetWindowAttribute(
                    h,
                    DWMWA_CLOAKED,
                    &mut cloaked as *mut u32 as *mut c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) };
            let mut title = [0u16; 2];
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(h, Some(&mut pid));
            }
            sw.cloaked = cloaked != 0;
            sw.iconic = unsafe { IsIconic(h).as_bool() };
            sw.toolwindow = (ex & WS_EX_TOOLWINDOW.0 as isize) != 0;
            sw.app_window = (ex & WS_EX_APPWINDOW.0 as isize) != 0;
            let owner = unsafe { GetWindow(h, GW_OWNER) }.unwrap_or_default();
            sw.owned = !is_null(owner) && !sw.app_window;
            sw.click_through = (ex & ((WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize))
                == ((WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize);
            sw.has_caption = (style & WS_CAPTION.0 as isize) == WS_CAPTION.0 as isize;
            let n = unsafe { GetWindowTextW(h, &mut title) };
            sw.has_title = n > 0;
            if sw.cls == "Progman" || sw.cls == "WorkerW" {
                let def = unsafe { FindWindowExW(h, HWND::default(), windows::core::w!("SHELLDLL_DefView"), windows::core::PCWSTR::null()) };
                sw.has_def_view = def.map(|d| !is_null(d)).unwrap_or(false);
            }
            sw.ours = pid == own_pid;
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
                sw.rect = r;
            }
        }
        windows.push(sw);
        h = unsafe { GetWindow(h, GW_HWNDNEXT) }.unwrap_or_default();
    }
    windows
}

const FLAGS: u32 = SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0;
const HELPER_FLAGS: u32 = FLAGS | SWP_NOSENDCHANGING.0;

fn is_topmost_win(h: HWND) -> bool {
    if is_null(h) {
        return false;
    }
    (unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } & WS_EX_TOPMOST.0 as isize) != 0
}

fn set_pos(hwnd: HWND, after: HWND, flags: u32) -> bool {
    unsafe { SetWindowPos(hwnd, after, 0, 0, 0, 0, windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(flags)).is_ok() }
}

fn resolve_topmost_floor_after(anchors: &[HWND], topmost_floor: HWND) -> HWND {
    for anchor in anchors {
        if !unsafe { IsWindow(*anchor).as_bool() } {
            continue;
        }
        if is_null(topmost_floor) {
            return *anchor;
        }
        if !is_topmost_win(topmost_floor) {
            set_pos(topmost_floor, HWND_TOPMOST, HELPER_FLAGS);
        }
        if set_pos(topmost_floor, *anchor, HELPER_FLAGS) && is_topmost_win(topmost_floor) {
            return *anchor;
        }
    }
    HWND::default()
}

fn apply_topmost_floor(widget_hwnds: &[HWND], plan: &WidgetStackPlan, topmost_floor: HWND, swp_err: &mut u32) {
    let mut after = resolve_topmost_floor_after(&plan.topmost_anchors, topmost_floor);
    for &hw in widget_hwnds {
        if !is_topmost_win(hw) && !set_pos(hw, HWND_TOPMOST, FLAGS) {
            *swp_err = unsafe { windows::Win32::Foundation::GetLastError().0 };
            continue;
        }
        if !is_null(after) && is_topmost_win(after) && !set_pos(hw, after, FLAGS) {
            *swp_err = unsafe { windows::Win32::Foundation::GetLastError().0 };
        }
        after = hw;
    }
}

fn place_non_topmost(hw: HWND, after: &mut HWND, plan: &WidgetStackPlan, swp_err: &mut u32) {
    if after.0 == HWND_TOP.0 {
        let topmost = is_topmost_win(hw);
        let placed = set_pos(hw, if topmost { HWND_NOTOPMOST } else { HWND_TOP }, FLAGS);
        if placed && !is_topmost_win(hw) {
            *after = hw;
            return;
        }
        let mut err = if placed { 0 } else { unsafe { windows::Win32::Foundation::GetLastError().0 } };
        if is_topmost_win(hw) {
            let cleared = set_pos(hw, HWND_NOTOPMOST, FLAGS);
            if cleared && !is_topmost_win(hw) {
                *after = hw;
                return;
            }
            if !cleared {
                err = unsafe { windows::Win32::Foundation::GetLastError().0 };
            }
        }
        *swp_err = err;
        return;
    }
    let placed = set_pos(hw, *after, FLAGS);
    if placed && !is_topmost_win(hw) {
        *after = hw;
        return;
    }
    let err = if placed { 0 } else { unsafe { windows::Win32::Foundation::GetLastError().0 } };
    if is_topmost_win(hw) {
        set_pos(hw, HWND_NOTOPMOST, FLAGS);
    }
    // A window of a higher integrity level refuses to be the anchor (UIPI):
    // try the next window up above the desktop.
    if let Some(pos) = plan.above_desktop.iter().position(|a| is_same(*a, *after)) {
        for a in plan.above_desktop.iter().skip(pos + 1) {
            if set_pos(hw, *a, FLAGS) && !is_topmost_win(hw) {
                *after = hw;
                return;
            }
        }
    }
    if !is_null(plan.lowest_app)
        && !is_same(*after, plan.lowest_app)
        && set_pos(hw, plan.lowest_app, FLAGS)
        && !is_topmost_win(hw)
    {
        *after = hw;
        return;
    }
    if is_null(plan.desktop_host)
        && !plan.desktop_raised
        && after.0 != HWND_BOTTOM.0
        && err == windows::Win32::Foundation::ERROR_ACCESS_DENIED.0
        && set_pos(hw, HWND_BOTTOM, FLAGS)
    {
        *after = hw;
        return;
    }
    *swp_err = err;
}

fn apply_non_topmost_order(widget_hwnds: &[HWND], plan: &WidgetStackPlan, topmost_floor: HWND, swp_err: &mut u32) {
    if !is_null(topmost_floor) && is_topmost_win(topmost_floor) {
        set_pos(topmost_floor, HWND_BOTTOM, HELPER_FLAGS);
    }
    let mut after = plan.after;
    for &hw in widget_hwnds {
        place_non_topmost(hw, &mut after, plan, swp_err);
    }
}

/// Applies the plan: `Ok(restored_visibility)` — whether any widget had to be
/// shown or restored from minimized.
pub fn apply_z_order(widget_hwnds: &[HWND], plan: &WidgetStackPlan, topmost_floor: HWND) -> (u32, bool) {
    if widget_hwnds.is_empty() {
        return (0, false);
    }
    let all_shown = widget_hwnds
        .iter()
        .all(|&h| unsafe { IsWindowVisible(h).as_bool() } && !unsafe { IsIconic(h).as_bool() });
    let floor_clear = plan.topmost_floor || is_null(topmost_floor) || !is_topmost_win(topmost_floor);
    if plan.already_ordered && all_shown && floor_clear {
        return (0, false);
    }
    let mut restored = false;
    for &hw in widget_hwnds {
        if unsafe { IsIconic(hw).as_bool() } {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    hw,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
                );
            }
            restored = true;
        }
    }
    let mut swp_err = 0u32;
    if plan.topmost_floor {
        apply_topmost_floor(widget_hwnds, plan, topmost_floor, &mut swp_err);
    } else {
        apply_non_topmost_order(widget_hwnds, plan, topmost_floor, &mut swp_err);
    }
    for &hw in widget_hwnds {
        if !unsafe { IsWindowVisible(hw).as_bool() } {
            let _ = set_pos(hw, HWND::default(), FLAGS | SWP_NOZORDER.0 | SWP_SHOWWINDOW.0);
            restored = true;
        }
        if unsafe { IsIconic(hw).as_bool() } {
            restored = true;
        }
    }
    (swp_err, restored)
}

/// Pins the sentinel helper at the bottom of the non-topmost band.
pub fn pin_sentinel_bottom(sentinel: HWND) {
    if !is_null(sentinel) {
        set_pos(sentinel, HWND_BOTTOM, HELPER_FLAGS);
    }
}

/// Moves the topmost-floor helper out of the way (hidden behind everything,
/// still topmost so it can be an anchor when Show desktop is active).
pub fn park_topmost_floor(floor: HWND) {
    if !is_null(floor) {
        let _ = set_pos(floor, HWND_NOTOPMOST, HELPER_FLAGS | SWP_NOZORDER.0);
    }
}

/// The foreground window's root ancestor.
pub fn foreground_root() -> HWND {
    let fg = unsafe { GetForegroundWindow() };
    if is_null(fg) {
        return HWND::default();
    }
    unsafe { GetAncestor(fg, GA_ROOT) }
}

/// Installs the WinEvent hooks that trigger a restack; `host` receives
/// `msg` when an event matters.
pub fn install_hooks(host: isize, msg: u32) -> Vec<isize> {
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    static HOST: AtomicIsize = AtomicIsize::new(0);
    static MSG: AtomicU32 = AtomicU32::new(0);
    HOST.store(host, Ordering::Release);
    MSG.store(msg, Ordering::Release);
    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        let host = HOST.load(Ordering::Acquire);
        if host == 0 {
            return;
        }
        let mut relevant = true;
        if event != EVENT_SYSTEM_FOREGROUND && event != EVENT_SYSTEM_MINIMIZESTART && event != EVENT_SYSTEM_MINIMIZEEND {
            let ex = if is_null(hwnd) { 0 } else { unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } };
            let topmost = (ex & WS_EX_TOPMOST.0 as isize) != 0;
            let toolwindow = (ex & WS_EX_TOOLWINDOW.0 as isize) != 0;
            let app_window = (ex & WS_EX_APPWINDOW.0 as isize) != 0;
            let owner = if is_null(hwnd) { HWND::default() } else { unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default() };
            let owned = !is_null(owner) && !app_window;
            let click_through =
                (ex & ((WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize)) == ((WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize);
            // WINEVENT_SKIPOWNPROCESS: our own windows never reach this hook.
            relevant = should_restack_on_event(event, false, topmost, toolwindow, owned, click_through, false);
        }
        if relevant {
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    HWND(host as *mut c_void),
                    MSG.load(Ordering::Acquire),
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                )
            };
        }
    }
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let mut hooks = Vec::new();
    for (lo, hi) in [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ] {
        let h = unsafe { SetWinEventHook(lo, hi, None, Some(on_event), 0, 0, flags) };
        if !h.0.is_null() {
            hooks.push(h.0 as isize);
        }
    }
    hooks
}

pub fn uninstall_hooks(hooks: &mut Vec<isize>) {
    for h in hooks.drain(..) {
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(h as *mut c_void));
        }
    }
}

/// Full rectangle of the primary monitor in physical pixels.
pub fn primary_monitor_rect() -> RECT {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcMonitor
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

#[cfg(test)]
mod tests {
    use super::*;

    fn hwnd(n: isize) -> HWND {
        HWND(n as *mut c_void)
    }

    fn full_monitor() -> RECT {
        RECT { left: 0, top: 0, right: 2560, bottom: 1600 }
    }

    fn base_windows(widget: HWND, sentinel: HWND) -> Vec<StackWindow> {
        // top-to-bottom: a normal app window, a topmost app, then the desktop host, the widget, sentinel
        vec![
            StackWindow { hwnd: hwnd(10), cls: "App".into(), visible: true, topmost: true, has_caption: true, rect: RECT { left: 100, top: 100, right: 900, bottom: 700 }, ..Default::default() },
            StackWindow { hwnd: hwnd(20), cls: "Notepad".into(), visible: true, has_caption: true, rect: RECT { left: 100, top: 100, right: 900, bottom: 700 }, ..Default::default() },
            StackWindow { hwnd: sentinel, cls: "RecycleGlassStackHelper".into(), visible: true, sentinel: true, rect: RECT { left: 0, top: 0, right: 1, bottom: 1 }, ..Default::default() },
            StackWindow { hwnd: widget, cls: "RecycleGlassDeskWidget".into(), visible: true, widget: true, rect: RECT { left: 40, top: 40, right: 380, bottom: 200 }, ..Default::default() },
            StackWindow { hwnd: hwnd(30), cls: "Progman".into(), visible: true, has_def_view: true, rect: full_monitor(), ..Default::default() },
        ]
    }

    #[test]
    fn normal_desktop_goes_above_desktop_below_apps() {
        let (w, s) = (hwnd(100), hwnd(200));
        let plan = compute_plan(&base_windows(w, s), full_monitor(), hwnd(20), false, false);
        assert!(!plan.show_desktop);
        assert!(!plan.topmost_floor);
        assert!(is_same(plan.desktop_host, hwnd(30)));
        assert!(is_same(plan.lowest_app, hwnd(20)));
        assert!(!plan.desktop_raised);
        assert!(plan.already_ordered, "widget directly above desktop, below app: ordered");
    }

    #[test]
    fn raised_desktop_host_is_show_desktop() {
        let (w, s) = (hwnd(100), hwnd(200));
        let mut wins = base_windows(w, s);
        // Win+D: the shell raises Progman above our sentinel and the widgets; no app window left.
        wins.retain(|x| x.hwnd.0 != hwnd(20).0 && x.hwnd.0 != hwnd(10).0);
        // order: Progman, sentinel, widget
        let prog = wins.pop().unwrap();
        wins.insert(0, prog);
        let fg = hwnd(30);
        let plan = compute_plan(&wins, full_monitor(), fg, false, false);
        assert!(plan.desktop_raised, "sentinel above desktop -> raised");
        assert!(plan.desktop_host.0 == hwnd(30).0);
        assert!(plan.show_desktop, "frontmost is the desktop host -> Show desktop: {plan:?}");
        assert!(plan.topmost_floor);
        assert!(is_same(plan.after, HWND_TOP));
        assert!(!plan.already_ordered);
    }

    #[test]
    fn events_that_trigger_restack() {
        assert!(should_restack_on_event(EVENT_SYSTEM_FOREGROUND, false, false, false, false, false, false));
        assert!(!should_restack_on_event(EVENT_SYSTEM_FOREGROUND, true, false, false, false, false, false));
        assert!(should_restack_on_event(EVENT_OBJECT_SHOW, false, false, false, false, false, false));
        assert!(!should_restack_on_event(EVENT_OBJECT_SHOW, false, true, false, false, false, false));
        assert!(!should_restack_on_event(EVENT_OBJECT_SHOW, false, false, true, false, false, false));
        assert!(should_restack_on_event(EVENT_OBJECT_SHOW, false, true, false, false, false, true));
        assert!(!should_restack_on_event(EVENT_OBJECT_HIDE, false, true, false, false, false, true));
        assert!(should_restack_on_event(EVENT_OBJECT_UNCLOAKED, false, false, false, false, false, false));
    }
}
