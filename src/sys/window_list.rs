//! Foreground/top-level window service for the desktop shell (dock, top bar,
//! window switcher): snapshot polling, window actions, target matching and
//! thumbnail capture.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tiny_skia::{IntSize, Pixmap};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetWindowDC, ReleaseDC,
    SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HDC, SRCCOPY,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Controls::{PBM_GETPOS, PBM_GETRANGE};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, PeekMessageW, PostMessageW, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, SwitchToThisWindow, GWL_EXSTYLE, GW_OWNER, MSG, PM_NOREMOVE,
    SMTO_ABORTIFHUNG, SW_MINIMIZE, SW_RESTORE, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};


/// Poll period of the watcher thread.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Our own console window class; every other `RecycleGlass*` class is a shell
/// surface (dock, widgets, helpers) that must never appear as an app window.
const CONSOLE_CLASS: &str = "RecycleGlassConsoleRust";

/// System shell windows that are never user applications.
const SHELL_CLASSES: [&str; 6] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
    "ApplicationManager_ImmersiveShellWindow",
];

// `PrintWindow` lives in `Win32::Storage::Xps` in windows-rs (feature
// `Win32_Storage_Xps`, not enabled), so bind user32 directly. The signature
// matches the one in windows-rs.
#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: HWND, hdcblt: HDC, nflags: u32) -> BOOL;
}

/// One top-level application window, in z-order terms (top of the list is the
/// topmost window).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub class: String,
    pub pid: u32,
    /// Full exe path, lower-cased with backslash separators (empty if unknown).
    pub exe: String,
    /// File name part of `exe` (lower-cased).
    pub exe_name: String,
    pub minimized: bool,
    pub foreground: bool,
    /// Screen rectangle `(left, top, right, bottom)`.
    pub rect: (i32, i32, i32, i32),
}

/// Immutable view of the window list at one point in time.
#[derive(Clone, Debug, Default)]
pub struct WindowSnapshot {
    /// Incremented only when the window list, titles, foreground or
    /// minimized state change.
    pub seq: u64,
    /// Current foreground window handle (even if it is filtered out).
    pub foreground: Option<isize>,
    /// Filtered app windows, in EnumWindows z-order (top to bottom).
    pub windows: Vec<WindowInfo>,
}

/// Synchronous scan of the current top-level windows (`seq` is always 0).
pub fn snapshot_current() -> WindowSnapshot {
    let mut cache = ScanCache::default();
    scan_windows(&mut cache)
}

// ---------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------

struct WatcherShared {
    snapshot: Mutex<WindowSnapshot>,
    wake: Mutex<u64>,
    wake_cv: Condvar,
    stop: AtomicBool,
}

/// Background window poller: keeps an up-to-date [`WindowSnapshot`] and bumps
/// its `seq` only when something the shell cares about actually changed.
pub struct WindowWatcher {
    shared: Arc<WatcherShared>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl WindowWatcher {
    /// Starts the watcher thread (`rg-windows`). The initial snapshot is taken
    /// synchronously so `snapshot()` is populated as soon as this returns.
    pub fn start() -> Self {
        let mut cache = ScanCache::default();
        let mut first = scan_windows(&mut cache);
        first.seq = 1;
        let shared = Arc::new(WatcherShared {
            snapshot: Mutex::new(first.clone()),
            wake: Mutex::new(0),
            wake_cv: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("rg-windows".to_string())
            .spawn(move || watcher_loop(thread_shared, first, cache))
            .ok();
        Self {
            shared,
            handle: Mutex::new(handle),
        }
    }

    /// Clones the latest snapshot; the lock is held only for the clone.
    pub fn snapshot(&self) -> WindowSnapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Wakes the background thread so it rescans immediately.
    pub fn refresh(&self) {
        let mut wake = self.shared.wake.lock().unwrap_or_else(|e| e.into_inner());
        *wake = wake.wrapping_add(1);
        self.shared.wake_cv.notify_all();
    }
}

impl Drop for WindowWatcher {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.refresh();
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

fn watcher_loop(shared: Arc<WatcherShared>, mut last: WindowSnapshot, mut cache: ScanCache) {
    let mut seen_wake = 0u64;
    loop {
        {
            let mut wake = shared.wake.lock().unwrap_or_else(|e| e.into_inner());
            if *wake == seen_wake && !shared.stop.load(Ordering::Acquire) {
                let (guard, _) = shared
                    .wake_cv
                    .wait_timeout(wake, POLL_INTERVAL)
                    .unwrap_or_else(|e| e.into_inner());
                wake = guard;
            }
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            seen_wake = *wake;
        }
        let fresh = scan_windows(&mut cache);
        let changed = !same_window_state(&last, &fresh);
        let seq = if changed {
            last.seq.wrapping_add(1)
        } else {
            last.seq
        };
        let next = WindowSnapshot {
            seq,
            foreground: fresh.foreground,
            windows: fresh.windows,
        };
        // Rectangle / AUMID changes update the snapshot without bumping seq.
        let dirty = changed || next.windows != last.windows;
        last = next;
        if dirty {
            let mut guard = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            *guard = last.clone();
        }
    }
}

/// Fields whose change bumps `seq`: window list/order, titles, foreground,
/// minimized state (plus the identity fields that go with a list entry).
fn same_window_state(a: &WindowSnapshot, b: &WindowSnapshot) -> bool {
    a.foreground == b.foreground
        && a.windows.len() == b.windows.len()
        && a.windows.iter().zip(&b.windows).all(|(x, y)| {
            x.hwnd == y.hwnd
                && x.pid == y.pid
                && x.title == y.title
                && x.class == y.class
                && x.exe == y.exe
                && x.minimized == y.minimized
        })
}

// ---------------------------------------------------------------------------
// Scanning and filtering
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ScanCache {
    exe: HashMap<u32, String>,
}

impl ScanCache {
    fn exe_for(&mut self, pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        if let Some(p) = self.exe.get(&pid) {
            return p.clone();
        }
        if self.exe.len() > 1024 {
            self.exe.clear();
        }
        let p = process_exe_path(pid);
        self.exe.insert(pid, p.clone());
        p
    }

}

struct ScanCtx {
    own_pid: u32,
    foreground: HWND,
    cache: *mut ScanCache,
    windows: Vec<WindowInfo>,
    pids: HashSet<u32>,
}

fn scan_windows(cache: &mut ScanCache) -> WindowSnapshot {
    let _com = ComGuard::new();
    let foreground = unsafe { GetForegroundWindow() };
    let mut ctx = ScanCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        foreground,
        cache: cache as *mut ScanCache,
        windows: Vec::new(),
        pids: HashSet::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_window_proc),
            LPARAM(&mut ctx as *mut ScanCtx as isize),
        );
    }
    let ScanCtx { windows, pids, .. } = ctx;
    // Drop cache entries for processes that went away, so recycled PIDs
    // cannot inherit stale executable paths.
    cache.exe.retain(|pid, _| pids.contains(pid));
    let foreground = if foreground.0.is_null() {
        None
    } else {
        Some(foreground.0 as isize)
    };
    WindowSnapshot {
        seq: 0,
        foreground,
        windows,
    }
}

extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut ScanCtx) };
    if let Some(info) = window_info_of(hwnd, ctx) {
        ctx.windows.push(info);
    }
    BOOL(1)
}

fn is_shell_class(class: &str) -> bool {
    SHELL_CLASSES
        .iter()
        .any(|c| class.eq_ignore_ascii_case(c))
}

/// Shell surfaces of our own process (dock, widgets, helpers); only the
/// console window is a regular app window.
fn is_own_shell_class(class: &str) -> bool {
    class.starts_with("RecycleGlass") && !class.eq_ignore_ascii_case(CONSOLE_CLASS)
}

fn window_info_of(hwnd: HWND, ctx: &mut ScanCtx) -> Option<WindowInfo> {
    let own_pid = ctx.own_pid;
    let fg = ctx.foreground;
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let class = window_class_name(hwnd);
        if is_shell_class(&class) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own_pid && is_own_shell_class(&class) {
            return None;
        }
        if is_cloaked(hwnd) {
            return None;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let tool_window = (ex & WS_EX_TOOLWINDOW.0 as isize) != 0;
        let app_window = (ex & WS_EX_APPWINDOW.0 as isize) != 0;
        if tool_window && !app_window {
            return None;
        }
        // Owned windows are dialogs/popups of their owner and stay out of the
        // taskbar/switcher unless explicitly marked as app windows.
        if !app_window {
            if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                if !owner.0.is_null() {
                    return None;
                }
            }
        }
        let title = window_title(hwnd);
        if title.is_empty() {
            return None;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let minimized = IsIconic(hwnd).as_bool();

        let hwnd_key = hwnd.0 as isize;
        let cache = &mut *ctx.cache;
        ctx.pids.insert(pid);
        let mut exe = cache.exe_for(pid);
        let mut exe_name = file_name_of(&exe);
        // UWP apps are hosted by ApplicationFrameHost.exe; take the executable
        // from the real app: either the CoreWindow child, or (on newer builds)
        // a top-level CoreWindow process sharing the frame's title.
        if exe_name == "applicationframehost.exe" {
            let real_pid = uwp_child_pid(hwnd, pid).or_else(|| uwp_title_pid(&title, pid));
            if let Some(real_pid) = real_pid {
                ctx.pids.insert(real_pid);
                let real_exe = cache.exe_for(real_pid);
                if !real_exe.is_empty() && file_name_of(&real_exe) != "applicationframehost.exe" {
                    exe = real_exe;
                    exe_name = file_name_of(&exe);
                }
            }
        }
        Some(WindowInfo {
            hwnd: hwnd_key,
            title,
            class,
            pid,
            exe,
            exe_name,
            minimized,
            foreground: !fg.0.is_null() && hwnd.0 == fg.0,
            rect: (r.left, r.top, r.right, r.bottom),
        })
    }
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

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize + 1).min(4096)];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
            .trim()
            .to_string()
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

/// PID of the real UWP app hosting `hwnd` (the CoreWindow child of an
/// ApplicationFrameWindow), if there is one.
fn uwp_child_pid(hwnd: HWND, frame_pid: u32) -> Option<u32> {
    let child = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowExW(
            hwnd,
            HWND::default(),
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        )
    }
    .ok()?;
    if child.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(child, Some(&mut pid));
    }
    (pid != 0 && pid != frame_pid).then_some(pid)
}

/// PID of the real UWP app behind an ApplicationFrameHost window on builds
/// where the app's CoreWindow is a separate top-level window rather than a
/// child (e.g. Windows Settings): matched by identical title and excluding
/// known shell-host processes.
fn uwp_title_pid(title: &str, frame_pid: u32) -> Option<u32> {
    if title.is_empty() {
        return None;
    }
    struct Ctx<'a> {
        title: &'a str,
        frame_pid: u32,
        found: Option<u32>,
    }
    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if ctx.found.is_some() {
            return BOOL(0);
        }
        let class = window_class_name(hwnd);
        if !class.eq_ignore_ascii_case("Windows.UI.Core.CoreWindow") {
            return BOOL(1);
        }
        if window_title(hwnd) != ctx.title {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.frame_pid {
            return BOOL(1);
        }
        let exe = process_exe_path(pid);
        let name = file_name_of(&exe);
        const SHELL_HOSTS: [&str; 5] = [
            "applicationframehost.exe",
            "shellexperiencehost.exe",
            "startmenuexperiencehost.exe",
            "searchhost.exe",
            "lockapp.exe",
        ];
        if name.is_empty() || SHELL_HOSTS.contains(&name.as_str()) {
            return BOOL(1);
        }
        ctx.found = Some(pid);
        BOOL(0)
    }
    let mut ctx = Ctx {
        title,
        frame_pid,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

/// Full executable path of `pid`, lower-cased and normalized, or empty.
fn process_exe_path(pid: u32) -> String {
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
            && len > 0;
        let _ = CloseHandle(proc);
        if ok {
            normalize_path(&String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            String::new()
        }
    }
}

// ---------------------------------------------------------------------------
// Window actions
// ---------------------------------------------------------------------------

fn hwnd_from(value: isize) -> HWND {
    HWND(value as *mut c_void)
}

fn is_foreground(hwnd: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    !fg.0.is_null() && fg.0 == hwnd.0
}

/// Makes `hwnd` the foreground window, restoring it first when minimized.
/// Attaches to the foreground/target input queues so the foreground lock does
/// not reject `SetForegroundWindow`, and retries briefly.
pub fn activate_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let h = hwnd_from(hwnd);
    unsafe {
        if !IsWindow(h).as_bool() {
            return false;
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    for attempt in 0..4 {
        if is_foreground(h) {
            return true;
        }
        if attempt > 0 {
            thread::sleep(Duration::from_millis(15 * attempt as u64));
            unsafe {
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
            }
        }
        unsafe {
            let _ = BringWindowToTop(h);
        }
        if set_foreground_attached(h) && is_foreground(h) {
            return true;
        }
        if attempt >= 1 {
            unsafe {
                SwitchToThisWindow(h, true);
            }
            if is_foreground(h) {
                return true;
            }
        }
    }
    is_foreground(h)
}

fn set_foreground_attached(h: HWND) -> bool {
    unsafe {
        // A thread without a message queue cannot attach input; make sure one exists.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_NOREMOVE);
        let cur = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let target_tid = GetWindowThreadProcessId(h, None);
        let mut attached_fg = false;
        let mut attached_target = false;
        if fg_tid != 0 && fg_tid != cur {
            attached_fg = AttachThreadInput(cur, fg_tid, true).as_bool();
        }
        if target_tid != 0 && target_tid != cur && target_tid != fg_tid {
            attached_target = AttachThreadInput(cur, target_tid, true).as_bool();
        }
        let ok = SetForegroundWindow(h).as_bool();
        if ok {
            let _ = BringWindowToTop(h);
        }
        if attached_target {
            let _ = AttachThreadInput(cur, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur, fg_tid, false);
        }
        ok
    }
}

/// Minimizes `hwnd`; returns whether the window is iconic afterwards.
pub fn minimize_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let h = hwnd_from(hwnd);
    unsafe {
        if !IsWindow(h).as_bool() {
            return false;
        }
        let _ = ShowWindow(h, SW_MINIMIZE);
        IsIconic(h).as_bool()
    }
}

/// Posts `WM_CLOSE` to `hwnd` (never terminates the process forcibly).
pub fn close_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let h = hwnd_from(hwnd);
    unsafe {
        if !IsWindow(h).as_bool() {
            return false;
        }
        PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok()
    }
}

/// Minimizes `hwnd` when it is the active, non-minimized window; otherwise
/// activates it.
pub fn toggle_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let h = hwnd_from(hwnd);
    let minimize = unsafe {
        if !IsWindow(h).as_bool() {
            return false;
        }
        let fg = GetForegroundWindow();
        !fg.0.is_null() && fg.0 == h.0 && !IsIconic(h).as_bool()
    };
    if minimize {
        minimize_window(hwnd)
    } else {
        activate_window(hwnd)
    }
}

// ---------------------------------------------------------------------------
// Progress bars
// ---------------------------------------------------------------------------

/// Sends `msg` to `hwnd` with `SMTO_ABORTIFHUNG` and a short timeout, returning
/// the message result or `None` when the window is hung or the call fails.
fn send_message_timeout(hwnd: HWND, msg: u32, wparam: usize) -> Option<usize> {
    unsafe {
        let mut result = 0usize;
        let ok = SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(wparam),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut result),
        );
        (ok.0 != 0).then_some(result)
    }
}

/// Returns the completion percentage (`0..=100`) of the first visible
/// standard progress bar among the children/descendants of `hwnd`, or `None`
/// when `hwnd` is invalid or has no visible progress bar.
pub fn progress_bar_percent(hwnd: isize) -> Option<u32> {
    if hwnd == 0 {
        return None;
    }
    let parent = hwnd_from(hwnd);
    if unsafe { !IsWindow(parent).as_bool() } {
        return None;
    }

    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn find_progress_bar(child: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if ctx.found.is_some() {
            return BOOL(0);
        }
        if !IsWindowVisible(child).as_bool() {
            return BOOL(1);
        }
        let class = window_class_name(child);
        if class.eq_ignore_ascii_case("msctls_progress32") || class.eq_ignore_ascii_case("Progress")
        {
            ctx.found = Some(child);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut ctx = Ctx { found: None };
    unsafe {
        let _ = EnumChildWindows(
            parent,
            Some(find_progress_bar),
            LPARAM(&mut ctx as *mut Ctx as isize),
        );
    }
    let bar = ctx.found?;

    let pos = send_message_timeout(bar, PBM_GETPOS, 0).unwrap_or(0) as i128;
    // PBM_GETRANGE: wParam = TRUE (1) returns the low limit, FALSE (0) returns
    // the high limit; lParam = 0 returns only the requested limit.
    let (lo, hi) = match (
        send_message_timeout(bar, PBM_GETRANGE, 1),
        send_message_timeout(bar, PBM_GETRANGE, 0),
    ) {
        (Some(lo), Some(hi)) => (lo as i128, hi as i128),
        _ => (0, 100),
    };
    let (lo, hi) = if hi <= lo { (0, 100) } else { (lo, hi) };
    let pct = ((pos - lo) * 100 / (hi - lo)).clamp(0, 100) as u32;
    Some(pct)
}

// ---------------------------------------------------------------------------
// Target resolution and matching
// ---------------------------------------------------------------------------

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Lower-cases, switches `/` to `\` and strips `\\?\` prefixes.
fn normalize_path(s: &str) -> String {
    let mut p = s.trim().replace('/', "\\");
    loop {
        if let Some(rest) = p.strip_prefix("\\\\?\\UNC\\") {
            p = format!("\\\\{rest}");
        } else if let Some(rest) = p.strip_prefix("\\\\?\\") {
            p = rest.to_string();
        } else {
            break;
        }
    }
    p.to_ascii_lowercase()
}

fn file_name_of(path: &str) -> String {
    let norm = normalize_path(path);
    norm.rsplit('\\').next().unwrap_or("").to_string()
}

/// Matches a window to an executable path: equal normalized full paths, or
/// equal `exe_name` ignoring case. Empty inputs never match.
pub fn match_window_to_exe(win: &WindowInfo, exe_path: &str) -> bool {
    if win.exe.is_empty() && win.exe_name.is_empty() {
        return false;
    }
    let want = normalize_path(exe_path);
    if want.is_empty() {
        return false;
    }
    let win_exe = normalize_path(&win.exe);
    if !win_exe.is_empty() && win_exe == want {
        return true;
    }
    let win_name = if win.exe_name.is_empty() {
        file_name_of(&win.exe)
    } else {
        win.exe_name.to_ascii_lowercase()
    };
    let want_name = file_name_of(&want);
    !win_name.is_empty() && !want_name.is_empty() && win_name == want_name
}

// ---------------------------------------------------------------------------
// Thumbnail capture
// ---------------------------------------------------------------------------

/// 32-bit top-down DIBSection + memory DC; cleans up GDI objects on drop.
struct MemDib {
    dc: HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
    w: u32,
    h: u32,
}

impl MemDib {
    fn new(w: u32, h: u32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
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
            let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            Some(Self {
                dc,
                bmp,
                old,
                bits: bits as *mut u8,
                w,
                h,
            })
        }
    }
}

impl Drop for MemDib {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp);
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Captures the content of `hwnd` on the calling thread (PrintWindow with
/// `PW_RENDERFULLCONTENT`, BitBlt fallback) as an opaque premultiplied RGBA
/// pixmap scaled down to fit `max_w` x `max_h` while keeping the aspect ratio.
/// Minimized windows, invalid rectangles and failed captures return `None`.
pub fn capture_window(hwnd: isize, max_w: u32, max_h: u32) -> Option<Pixmap> {
    if hwnd == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let h = hwnd_from(hwnd);
    unsafe {
        if !IsWindow(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() {
            return None;
        }
        let (rw, rh) = (r.right - r.left, r.bottom - r.top);
        if rw <= 0 || rh <= 0 || rw > 16384 || rh > 16384 {
            return None;
        }
        let (w, ht) = (rw as u32, rh as u32);
        let scale = (max_w as f64 / w as f64)
            .min(max_h as f64 / ht as f64)
            .min(1.0);
        let dw = ((w as f64 * scale).round() as u32).clamp(1, max_w);
        let dh = ((ht as f64 * scale).round() as u32).clamp(1, max_h);

        let src = MemDib::new(w, ht)?;
        // PW_RENDERFULLCONTENT = 2 (captures DirectComposition / DWM content).
        let mut ok = PrintWindow(h, src.dc, 2).as_bool();
        if !ok {
            let wdc = GetWindowDC(h);
            if !wdc.is_invalid() {
                ok = BitBlt(src.dc, 0, 0, rw, rh, wdc, 0, 0, SRCCOPY).is_ok();
                let _ = ReleaseDC(h, wdc);
            }
        }
        if !ok {
            return None;
        }

        let scaled = if dw != w || dh != ht {
            let dst = MemDib::new(dw, dh)?;
            SetStretchBltMode(dst.dc, HALFTONE);
            let _ = SetBrushOrgEx(dst.dc, 0, 0, None);
            if !StretchBlt(
                dst.dc,
                0,
                0,
                dw as i32,
                dh as i32,
                src.dc,
                0,
                0,
                rw,
                rh,
                SRCCOPY,
            )
            .as_bool()
            {
                return None;
            }
            Some(dst)
        } else {
            None
        };
        let dib = scaled.as_ref().unwrap_or(&src);
        dib_to_pixmap(dib)
    }
}

/// Converts a 32-bit BGRA DIB to an opaque RGBA pixmap. An all-black buffer
/// means the window painted nothing (PrintWindow failure) and yields `None`.
fn dib_to_pixmap(dib: &MemDib) -> Option<Pixmap> {
    let count = (dib.w as usize).checked_mul(dib.h as usize)?;
    let src = unsafe { std::slice::from_raw_parts(dib.bits, count * 4) };
    let mut data = vec![0u8; count * 4];
    let mut any = false;
    let (s4, _) = src.as_chunks::<4>();
    let (d4, _) = data.as_chunks_mut::<4>();
    for (s, d) in s4.iter().zip(d4.iter_mut()) {
        let (b, g, r) = (s[0], s[1], s[2]);
        if (r | g | b) != 0 {
            any = true;
        }
        *d = [r, g, b, 255];
    }
    if !any {
        return None;
    }
    Pixmap::from_vec(data, IntSize::from_wh(dib.w, dib.h)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win_info(exe: &str, exe_name: &str) -> WindowInfo {
        WindowInfo {
            hwnd: 1,
            title: "t".to_string(),
            class: "c".to_string(),
            pid: 42,
            exe: exe.to_string(),
            exe_name: exe_name.to_string(),
            minimized: false,
            foreground: false,
            rect: (0, 0, 10, 10),
        }
    }

    #[test]
    fn snapshot_current_is_well_formed() {
        let snap = snapshot_current();
        assert_eq!(snap.seq, 0);
        let mut fg_count = 0;
        let mut seen = HashSet::new();
        for w in &snap.windows {
            assert_ne!(w.hwnd, 0);
            assert!(!w.title.trim().is_empty(), "window with empty title: {w:?}");
            assert!(!is_shell_class(&w.class), "shell window leaked: {w:?}");
            assert!(
                !(w.pid == unsafe { GetCurrentProcessId() } && is_own_shell_class(&w.class)),
                "own shell window leaked: {w:?}"
            );
            assert!(seen.insert(w.hwnd), "duplicate hwnd in snapshot: {w:?}");
            if !w.exe.is_empty() {
                assert_eq!(w.exe, w.exe.to_ascii_lowercase());
                assert!(!w.exe.contains('/'));
                assert_eq!(w.exe_name, file_name_of(&w.exe));
            }
            if w.foreground {
                fg_count += 1;
                assert_eq!(snap.foreground, Some(w.hwnd));
            }
        }
        assert!(fg_count <= 1);
        if let Some(fg) = snap.foreground {
            assert_eq!(fg_count, snap.windows.iter().filter(|w| w.hwnd == fg).count());
        }
    }

    #[test]
    fn shell_and_own_shell_classes_are_filtered() {
        for c in SHELL_CLASSES {
            assert!(is_shell_class(c), "{c} should be a shell class");
        }
        assert!(is_shell_class("progman"));
        assert!(!is_shell_class("Notepad"));
        assert!(!is_shell_class("ApplicationFrameWindow"));

        for c in [
            "RecycleGlassOwnerRust",
            "RecycleGlassStackHelper",
            "RecycleGlassDockRust",
            "RecycleGlassCardRust",
            "RecycleGlassDeskWidget",
            "RecycleGlassDeskEditHost",
            "RecycleGlassSnapHint",
            "RecycleGlassLauncherRust",
            "RecycleGlassMenuRust",
        ] {
            assert!(is_own_shell_class(c), "{c} should be hidden");
        }
        assert!(!is_own_shell_class(CONSOLE_CLASS));
        assert!(!is_own_shell_class("Notepad"));
    }

    #[test]
    fn normalize_path_handles_prefixes_and_separators() {
        assert_eq!(normalize_path("C:/Foo/Bar.EXE"), "c:\\foo\\bar.exe");
        assert_eq!(normalize_path("  C:\\Foo\\Bar.exe "), "c:\\foo\\bar.exe");
        assert_eq!(normalize_path("\\\\?\\C:\\Foo\\Bar.exe"), "c:\\foo\\bar.exe");
        assert_eq!(
            normalize_path("\\\\?\\UNC\\Server\\Share\\App.exe"),
            "\\\\server\\share\\app.exe"
        );
        assert_eq!(file_name_of("C:\\Foo\\Bar.exe"), "bar.exe");
        assert_eq!(file_name_of(""), "");
    }

    #[test]
    fn match_window_to_exe_by_path_or_name() {
        let w = win_info("c:\\program files\\app\\app.exe", "app.exe");
        assert!(match_window_to_exe(&w, "C:\\Program Files\\App\\App.exe"));
        assert!(match_window_to_exe(&w, "C:/Program Files/App/App.exe"));
        assert!(match_window_to_exe(&w, "d:\\elsewhere\\APP.EXE"));
        assert!(!match_window_to_exe(&w, "C:\\Program Files\\App\\other.exe"));
        assert!(!match_window_to_exe(&w, ""));

        let empty = win_info("", "");
        assert!(!match_window_to_exe(&empty, "c:\\app\\app.exe"));
        assert!(!match_window_to_exe(&empty, ""));

        // Name-only windows still match by file name.
        let name_only = win_info("", "notepad.exe");
        assert!(match_window_to_exe(&name_only, "c:\\windows\\notepad.exe"));
        // Full path fallback when exe_name was not filled in.
        let path_only = win_info("c:\\tools\\tool.exe", "");
        assert!(match_window_to_exe(&path_only, "c:\\tools\\tool.exe"));
    }

    #[test]
    fn capture_window_rejects_invalid_inputs() {
        assert!(capture_window(0, 64, 64).is_none());
        assert!(capture_window(-12345, 64, 64).is_none());
        let snap = snapshot_current();
        if let Some(w) = snap.windows.first() {
            assert!(capture_window(w.hwnd, 0, 64).is_none());
            assert!(capture_window(w.hwnd, 64, 0).is_none());
        }
    }

    #[test]
    fn progress_bar_percent_rejects_zero_and_invalid_hwnd() {
        assert_eq!(progress_bar_percent(0), None);
        assert_eq!(progress_bar_percent(0xdead_beef), None);
        assert_eq!(progress_bar_percent(-1), None);
    }

    #[test]
    fn progress_bar_percent_reads_real_progress_bar() {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::Controls::{
            InitCommonControlsEx, ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, PBM_SETPOS,
            PBM_SETRANGE32,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, HMENU, SW_HIDE, WS_CHILD, WS_POPUP,
            WS_VISIBLE, WINDOW_EX_STYLE,
        };

        unsafe {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_PROGRESS_CLASS,
            };
            let _ = InitCommonControlsEx(&icc);

            // Off-screen visible host window: `IsWindowVisible` requires the
            // parent chain to be visible too.
            let Ok(host) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_VISIBLE,
                -32000,
                -32000,
                120,
                40,
                HWND::default(),
                HMENU::default(),
                HINSTANCE::default(),
                None,
            ) else {
                return;
            };

            // A plain window without any progress bar child.
            assert_eq!(progress_bar_percent(host.0 as isize), None);

            let Ok(bar) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("msctls_progress32"),
                w!(""),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                100,
                20,
                host,
                HMENU::default(),
                HINSTANCE::default(),
                None,
            ) else {
                let _ = DestroyWindow(host);
                return;
            };

            let _ = SendMessageW(bar, PBM_SETRANGE32, WPARAM(0), LPARAM(250));
            let _ = SendMessageW(bar, PBM_SETPOS, WPARAM(100), LPARAM(0));
            assert_eq!(progress_bar_percent(host.0 as isize), Some(40));

            // Out-of-range positions clamp to 0..=100.
            let _ = SendMessageW(bar, PBM_SETPOS, WPARAM(999), LPARAM(0));
            assert_eq!(progress_bar_percent(host.0 as isize), Some(100));
            let _ = SendMessageW(bar, PBM_SETPOS, WPARAM(0), LPARAM(0));
            assert_eq!(progress_bar_percent(host.0 as isize), Some(0));

            // A hidden progress bar is ignored.
            let _ = ShowWindow(bar, SW_HIDE);
            assert_eq!(progress_bar_percent(host.0 as isize), None);

            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn watcher_start_snapshot_refresh_and_stop() {
        let watcher = WindowWatcher::start();
        let first = watcher.snapshot();
        assert!(first.seq >= 1);
        for w in &first.windows {
            assert_ne!(w.hwnd, 0);
            assert!(!w.title.trim().is_empty());
        }
        // Manual wake must not lose state or bump seq spuriously.
        watcher.refresh();
        thread::sleep(Duration::from_millis(120));
        let second = watcher.snapshot();
        assert!(second.seq >= first.seq);
        assert_eq!(second.windows.len(), first.windows.len());
        // Dropping stops and joins the background thread promptly.
        let t0 = std::time::Instant::now();
        drop(watcher);
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn same_window_state_ignores_rect_but_detects_title_and_foreground() {
        let mut a = WindowSnapshot {
            seq: 1,
            foreground: Some(1),
            windows: vec![win_info("c:\\a\\a.exe", "a.exe")],
        };
        let mut b = a.clone();
        b.seq = 99;
        assert!(same_window_state(&a, &b));
        b.windows[0].rect = (5, 5, 50, 50);
        assert!(same_window_state(&a, &b));
        b.windows[0].title = "changed".to_string();
        assert!(!same_window_state(&a, &b));
        let mut c = a.clone();
        c.windows[0].minimized = true;
        assert!(!same_window_state(&a, &c));
        let mut d = a.clone();
        d.foreground = Some(2);
        assert!(!same_window_state(&a, &d));
        a.windows.clear();
        assert!(!same_window_state(&a, &b));
    }
}
