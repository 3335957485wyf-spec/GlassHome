//! Windows platform layer: windows, tray, drag & drop, recycle bin, autostart.

pub mod appbar;
pub mod appicon;
pub mod dnd;
pub mod fullscreen;
pub mod icon;
pub mod log;
pub mod media;
pub mod quick_actions;
pub mod shell;
pub mod lunar;
pub mod shelf;
pub mod stacking;
pub mod startup;
pub mod sysmon;
pub mod taskbar;
pub mod tz;
pub mod weather;
pub mod tray;
pub mod tray_icons;
pub mod win;
pub mod window_list;

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Atomically replaces `dst` with `src` (same volume).
pub fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let s = to_wide(&src.to_string_lossy());
    let d = to_wide(&dst.to_string_lossy());
    let ok = unsafe {
        MoveFileExW(
            PCWSTR(s.as_ptr()),
            PCWSTR(d.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok.is_ok() {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Hands the process's free pages back to the OS. Called after closing
/// transient surfaces (the app library with its icon atlas) so the peak
/// working set does not stay resident while the app idles.
pub fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Serialises memory-sensitive tests (font loading, shell image lists).
#[cfg(test)]
pub static HEAVY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// (working set, private bytes) in MiB — used by tests to guard memory use.
#[cfg(test)]
pub fn mem_mb() -> (f32, f32) {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb);
    }
    (
        pmc.WorkingSetSize as f32 / 1_048_576.0,
        pmc.PagefileUsage as f32 / 1_048_576.0,
    )
}
