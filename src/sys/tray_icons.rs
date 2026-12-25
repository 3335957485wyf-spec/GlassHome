//! Enumerates the hidden (overflow) notification-area applications without
//! touching the native taskbar.
//!
//! Windows stores one subkey per notification icon under
//! `HKCU\Control Panel\NotifyIconSettings` with the executable path, the
//! tooltip text and an `IsPromoted` flag (1 = shown directly on the taskbar,
//! 0 = inside the hidden-icons overflow). Cross-referencing those entries with
//! the currently running processes yields the same background apps that the
//! native overflow flyout would display, so our own top-bar tray panel can
//! open instantly with no taskbar reveal and no cursor capture.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use tiny_skia::Pixmap;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_DWORD, REG_VALUE_TYPE,
};

use crate::sys::{appicon, to_wide};

const SETTINGS_KEY: &str = "Control Panel\\NotifyIconSettings";

pub struct TrayAppEntry {
    pub name: String,
    /// Expanded, lower-cased executable path.
    pub exe: String,
    pub icon: Option<Pixmap>,
    /// Present for icons received through our `Shell_TrayWnd` tray host; the
    /// key addresses the live app icon for native callback clicks.
    pub host_key: Option<String>,
}

fn close(key: HKEY) {
    unsafe {
        let _ = RegCloseKey(key);
    }
}

fn query_string(key: HKEY, value: &str) -> Option<String> {
    let name = to_wide(value);
    let mut ty = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS || size == 0 || ty != windows::Win32::System::Registry::REG_SZ {
        return None;
    }
    let mut buf = vec![0u8; size as usize + 2];
    let rc = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let mut chars: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    while chars.last() == Some(&0) {
        chars.pop();
    }
    Some(String::from_utf16_lossy(&chars))
}

fn query_dword(key: HKEY, value: &str) -> Option<u32> {
    let name = to_wide(value);
    let mut ty = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    if rc == ERROR_SUCCESS && ty == REG_DWORD {
        Some(data)
    } else {
        None
    }
}

fn env_dir(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// Expands the environment variables and KNOWNFOLDERID prefixes that the
/// shell writes into `ExecutablePath`.
pub fn expand_executable_path(raw: &str) -> String {
    let mut p = raw.trim().to_string();
    if p.is_empty() {
        return p;
    }
    let program_files = env_dir("ProgramFiles");
    let program_files_x86 = env_dir("ProgramFiles(x86)");
    let windows = env_dir("SystemRoot");
    let local_app = env_dir("LOCALAPPDATA");
    let roaming_app = env_dir("APPDATA");
    let profile = env_dir("USERPROFILE");
    let system32 = format!("{windows}\\System32");
    let mappings: [(&str, &str); 8] = [
        ("{6D809377-6AF0-444B-8957-A3773F02200E}", program_files.as_str()),
        ("{905e63b6-c1bf-494e-b29c-65b732d3d21a}", program_files.as_str()),
        ("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", program_files_x86.as_str()),
        ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}", windows.as_str()),
        ("{5E6C858F-0E22-4760-9AFE-EA3317B67173}", profile.as_str()),
        ("{3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}", roaming_app.as_str()),
        ("{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}", local_app.as_str()),
        ("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}", system32.as_str()),
    ];
    let lower = p.to_ascii_lowercase();
    for (prefix, repl) in mappings {
        if repl.is_empty() {
            continue;
        }
        let pl = prefix.to_ascii_lowercase();
        if lower.starts_with(&pl) {
            let rest = &p[prefix.len()..];
            p = format!("{repl}{rest}");
            break;
        }
    }
    // Environment variables (%SystemRoot%, %windir%, ...); case-insensitive.
    for var in [
        "SystemRoot",
        "windir",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
    ] {
        if let Ok(val) = std::env::var(var) {
            let token = format!("%{var}%");
            let lower_p = p.to_ascii_lowercase();
            let lower_t = token.to_ascii_lowercase();
            if let Some(pos) = lower_p.find(&lower_t) {
                p.replace_range(pos..pos + token.len(), &val);
            }
        }
    }
    p
}

/// First non-empty tooltip line (or the executable stem) as a short label.
pub fn friendly_name_from_tip(tooltip: &str, exe: &str) -> String {
    friendly_name(tooltip, exe)
}

fn friendly_name(tooltip: &str, exe: &str) -> String {
    let line = tooltip
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if !line.is_empty() {
        return line.chars().take(48).collect();
    }
    let stem = Path::new(exe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("App");
    if stem.eq_ignore_ascii_case("glasshome") {
        "Glass Home".to_string()
    } else {
        stem.to_string()
    }
}

/// Returns the currently running hidden tray applications, strongest match
/// per executable path, sorted by display name.
pub fn list_hidden_tray_apps() -> Vec<TrayAppEntry> {
    let root_path = to_wide(SETTINGS_KEY);
    let mut root = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(root_path.as_ptr()),
            0,
            KEY_READ,
            &mut root,
        )
    };
    if rc != ERROR_SUCCESS {
        return Vec::new();
    }
    let running = appicon::running_exe_paths();
    let running_exact: HashSet<String> = running.into_iter().collect();

    let mut by_exe: HashMap<String, (String, bool)> = HashMap::new();
    let mut index = 0u32;
    loop {
        let mut buf = [0u16; 260];
        let rc = unsafe { RegEnumKeyW(root, index, Some(&mut buf)) };
        if rc != ERROR_SUCCESS {
            break;
        }
        index += 1;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let sub = String::from_utf16_lossy(&buf[..end]);
        if sub.is_empty() {
            continue;
        }
        let sub_path = to_wide(&format!("{SETTINGS_KEY}\\{sub}"));
        let mut key = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub_path.as_ptr()),
                0,
                KEY_READ,
                &mut key,
            )
        } != ERROR_SUCCESS
        {
            continue;
        }
        let exe_raw = query_string(key, "ExecutablePath");
        let tip = query_string(key, "InitialTooltip").unwrap_or_default();
        let promoted = query_dword(key, "IsPromoted").unwrap_or(0);
        close(key);
        let Some(raw) = exe_raw else { continue };
        let exe = expand_executable_path(&raw).to_ascii_lowercase();
        if exe.is_empty() || exe.ends_with("\\explorer.exe") {
            continue;
        }
        if promoted == 1 {
            continue;
        }
        let base = Path::new(&exe)
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if base.is_empty() || base == "explorer.exe" {
            continue;
        }
        // Require an exact path match: stale registry entries from older
        // installs share the same file name and must not show up as live.
        if !running_exact.contains(&exe) {
            continue;
        }
        let name = friendly_name(&tip, &exe);
        let has_tip = !tip.trim().is_empty();
        match by_exe.get_mut(&exe) {
            Some((old_name, old_has_tip)) => {
                if has_tip && !*old_has_tip {
                    *old_name = name;
                    *old_has_tip = true;
                }
            }
            None => {
                by_exe.insert(exe, (name, has_tip));
            }
        }
    }
    close(root);

    let mut entries: Vec<TrayAppEntry> = by_exe
        .into_iter()
        .map(|(exe, (name, _))| {
            let icon = if exe.ends_with("\\glasshome.exe") {
                crate::gfx::brand::BrandMark::taskbar()
                    .and_then(|m| m.render_px(64))
                    .or_else(|| crate::gfx::brand::BrandMark::build().render_px(64))
            } else {
                appicon::load_icon(&exe)
            };
            TrayAppEntry {
                name,
                exe,
                icon,
                host_key: None,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    entries
}

/// Ends every running process whose image path matches `exe`. Used by the
/// tray panel's right-click "Exit" action for background tray apps that have
/// no visible window to close.
pub fn terminate_tray_app(exe: &str) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    let target = exe.trim().to_ascii_lowercase();
    if target.is_empty() || target.ends_with("\\explorer.exe") {
        return false;
    }
    let mut killed = false;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut pe).is_ok();
        while ok {
            let pid = pe.th32ProcessID;
            if pid != 0 && pid != std::process::id() {
                if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let mut buf = [0u16; 520];
                    let mut len = buf.len() as u32;
                    let matched = QueryFullProcessImageNameW(
                        proc,
                        PROCESS_NAME_FORMAT(0),
                        windows::core::PWSTR(buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok()
                        && len > 0
                        && String::from_utf16_lossy(&buf[..len as usize])
                            .to_ascii_lowercase()
                            == target;
                    let _ = CloseHandle(proc);
                    if matched {
                        if let Ok(proc) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                            if TerminateProcess(proc, 0).is_ok() {
                                killed = true;
                            }
                            let _ = CloseHandle(proc);
                        }
                    }
                }
            }
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            ok = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    killed
}

/// Launches/focuses an entry: activates an existing application window when
/// one exists, otherwise starts the executable.
pub fn activate_tray_app(exe: &str) {
    if exe.ends_with("\\glasshome.exe") {
        return;
    }
    let snap = crate::sys::window_list::snapshot_current();
    let exe_l = exe.to_ascii_lowercase();
    if let Some(win) = snap
        .windows
        .iter()
        .find(|w| !w.exe.is_empty() && w.exe.eq_ignore_ascii_case(&exe_l))
    {
        if crate::sys::window_list::activate_window(win.hwnd) {
            return;
        }
    }
    unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let w = to_wide(exe);
        let _ = ShellExecuteW(
            None,
            windows::core::w!("open"),
            PCWSTR(w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
