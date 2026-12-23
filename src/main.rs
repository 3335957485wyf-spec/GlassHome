//! Glass Home — a live-glass desktop suite (recycle bin widget, dock, desktop
//! widgets, app library) for Windows, in Rust.
//!
//! `GlassHome.exe` runs the suite. `--version` / `--help` print to the parent
//! console.

#![windows_subsystem = "windows"]

mod anim;
mod app;
mod color;
mod config;
mod gfx;
mod glass;
mod i18n;
mod render;
mod sys;
mod theme;
mod widgets;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--version") | Some("-V") => print_cli(&format!("Glass Home {}", config::VERSION)),
        Some("--help") | Some("-h") => print_cli(
            "Glass Home — live glass desktop suite\n\nUSAGE:\n    GlassHome.exe [--autostart]\n\n  --autostart    started by Windows at sign-in (accepted and ignored)\n  --version      print version\n  --help         show this help\n\nControls: click the buttons, drag the card anywhere, right-click the card or the dial button for settings, drop files onto the card to recycle them.",
        ),
        Some("--taskbar-watchdog") => {
            // Internal helper: waits for the main process to exit and restores
            // the Windows taskbar even after a crash or force-kill.
            if let Some(pid) = args.get(2).and_then(|s| s.parse::<u32>().ok()) {
                sys::taskbar::run_watchdog(pid);
            }
            std::process::exit(0);
        }
        _ => app::App::run(),
    }
}

fn print_cli(msg: &str) {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    println!("{msg}");
}
