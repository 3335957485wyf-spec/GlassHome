//! Hiding / restoring the native Windows taskbar while RecycleGlass's own
//! Dock is the active desktop taskbar. Uses the standard `Shell_TrayWnd` /
//! `Shell_SecondaryTrayWnd` top-level windows; fully reversible via
//! [`set_hidden`].

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, IsWindowVisible, ShowWindow, SW_HIDE, SW_SHOWNOACTIVATE,
};

/// True once the detached watchdog helper process has been spawned.
static WATCHDOG: AtomicBool = AtomicBool::new(false);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

fn is_taskbar_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("Shell_TrayWnd") || class.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

struct Ctx {
    hidden: bool,
    found: usize,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut Ctx);
    if is_taskbar_class(&class_of(hwnd)) {
        ctx.found += 1;
        let _ = ShowWindow(hwnd, if ctx.hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
    }
    BOOL(1)
}

/// Shows or hides every native Windows taskbar window (primary and secondary
/// monitors). Returns true when at least one taskbar window was found.
pub fn set_hidden(hidden: bool) -> bool {
    let mut ctx = Ctx {
        hidden,
        found: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found > 0
}

/// Ensures a detached watchdog process is watching this process. If this
/// process crashes, is killed, or aborts, the watchdog immediately shows the
/// native Windows taskbar again. Returns false if the helper cannot start
/// (in which case the caller must not hide the taskbar at all).
pub fn ensure_watchdog() -> bool {
    if WATCHDOG.load(Ordering::Acquire) {
        return true;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let pid = std::process::id();
    let spawned = Command::new(exe)
        .arg("--taskbar-watchdog")
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .is_ok();
    if spawned {
        WATCHDOG.store(true, Ordering::Release);
    }
    spawned
}

/// Watchdog entry point (`GlassHome.exe --taskbar-watchdog <parent-pid>`):
/// waits for the main process to exit — normally, by crash, or by force-kill —
/// then restores the native Windows taskbar and exits.
pub fn run_watchdog(parent_pid: u32) -> ! {
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) } {
        unsafe {
            let _ = WaitForSingleObject(handle, u32::MAX);
            let _ = CloseHandle(handle);
        }
    }
    // Parent is gone (or never existed): always make sure the taskbar is shown.
    let _ = set_hidden(false);
    std::process::exit(0);
}

/// True when any native taskbar window is currently visible.
pub fn any_visible() -> bool {
    struct VisCtx {
        visible: bool,
    }
    unsafe extern "system" fn vis_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut VisCtx);
        if !ctx.visible && is_taskbar_class(&class_of(hwnd)) && IsWindowVisible(hwnd).as_bool() {
            ctx.visible = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = VisCtx { visible: false };
    unsafe {
        let _ = EnumWindows(Some(vis_proc), LPARAM(&mut ctx as *mut VisCtx as isize));
    }
    ctx.visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_classes_are_recognised() {
        assert!(is_taskbar_class("Shell_TrayWnd"));
        assert!(is_taskbar_class("shell_traywnd"));
        assert!(is_taskbar_class("Shell_SecondaryTrayWnd"));
        assert!(!is_taskbar_class("RecycleGlassDockRust"));
        assert!(!is_taskbar_class(""));
    }
}
