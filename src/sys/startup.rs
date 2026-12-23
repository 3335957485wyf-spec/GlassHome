//! "Start with Windows": the classic HKCU Run key.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;

use crate::sys::to_wide;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "GlassHome";
const LEGACY_VALUE_NAME: &str = "RecycleGlass";

fn open_run_key(access: REG_SAM_FLAGS) -> Option<HKEY> {
    let path = to_wide(RUN_KEY);
    let mut key = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            0,
            access,
            &mut key,
        )
    };
    if rc == ERROR_SUCCESS {
        Some(key)
    } else {
        None
    }
}

fn close(key: HKEY) {
    unsafe {
        let _ = RegCloseKey(key);
    }
}

/// Returns the command currently registered for auto-start, if any.
pub fn registered_command() -> Option<String> {
    let key = open_run_key(KEY_READ)?;
    let name = to_wide(VALUE_NAME);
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
    if rc != ERROR_SUCCESS || size == 0 {
        close(key);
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
    close(key);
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

pub fn is_enabled() -> bool {
    registered_command().map(|c| !c.is_empty()).unwrap_or(false)
}

/// Enables or disables auto-start for `exe_path`.
pub fn set_enabled(exe_path: &str, enable: bool) -> bool {
    let Some(key) = open_run_key(KEY_READ | KEY_SET_VALUE) else {
        return false;
    };
    let name = to_wide(VALUE_NAME);
    let legacy = to_wide(LEGACY_VALUE_NAME);
    let _ = unsafe { RegDeleteValueW(key, PCWSTR(legacy.as_ptr())) };
    let ok = if enable {
        let cmd = to_wide(&format!("\"{exe_path}\" --autostart"));
        let bytes: Vec<u8> = cmd.iter().flat_map(|c| c.to_le_bytes()).collect();
        let rc = unsafe { RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(&bytes)) };
        rc == ERROR_SUCCESS
    } else {
        let rc = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };
        rc == ERROR_SUCCESS || rc == WIN32_ERROR(2) // ERROR_FILE_NOT_FOUND
    };
    close(key);
    ok
}

/// Current executable path.
pub fn current_exe() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_registry_without_panicking() {
        let _ = is_enabled();
        let _ = current_exe();
    }
}
