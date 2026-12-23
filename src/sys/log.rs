//! Logging: a tiny append-only file log plus a panic hook, so a crash in the
//! field always leaves a readable trace in `%LOCALAPPDATA%\RecycleGlass`.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::SystemInformation::GetLocalTime;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn init() {
    if ENABLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Never leave the user without a Windows taskbar if the UI panics.
        let _ = crate::sys::taskbar::set_hidden(false);
        let mut msg = String::from("panic: ");
        let _ = writeln!(msg, "{info}");
        write_line(&msg);
        default_hook(info);
    }));
}

fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn write_line(msg: &str) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let path = crate::config::log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let line = format!("{}  {}\n", timestamp(), msg.trim_end());
        let _ = f.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        if $crate::sys::log::is_enabled() {
            $crate::sys::log::write_line(&format!($($arg)*));
        }
    };
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}
