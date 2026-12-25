//! Safe, reversible Windows quick actions for the Control Center: display
//! brightness, master output volume / mute, desktop icons, and shortcuts to
//! the native Windows UI for casting, snipping, Wi-Fi, Bluetooth and the sound
//! mixer.
//!
//! Every entry point is best-effort and failure-tolerant: unsupported hardware
//! or denied access yields `None` / `false`, never a panic.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{w, PCWSTR};
use windows::Win32::Devices::Display::{
    DISPLAY_BRIGHTNESS, IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS, IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_K, VK_LWIN,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, IsWindowVisible, ShowWindow, SW_HIDE,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
};

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

fn clamp_percent(pct: u8) -> u8 {
    pct.min(100)
}

/// Converts a Core Audio scalar (0.0..=1.0) to a rounded 0..=100 percentage.
fn scalar_to_percent(scalar: f32) -> u8 {
    if !scalar.is_finite() {
        return 0;
    }
    (scalar.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// Converts a 0..=100 percentage to a Core Audio scalar in 0.0..=1.0.
fn percent_to_scalar(pct: u8) -> f32 {
    f32::from(clamp_percent(pct)) / 100.0
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

// ---------------------------------------------------------------------------
// Display brightness (\\.\LCD + IOCTL_VIDEO_*_DISPLAY_BRIGHTNESS)
// ---------------------------------------------------------------------------

fn open_lcd() -> Option<HANDLE> {
    let path = crate::sys::to_wide(r"\\.\LCD");
    unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        )
        .ok()
    }
}

/// Display brightness 0..=100, if the panel supports it.
pub fn brightness_percent() -> Option<u8> {
    let handle = open_lcd()?;
    let mut reading = DISPLAY_BRIGHTNESS {
        ucDisplayPolicy: 0,
        ucACBrightness: 0,
        ucDCBrightness: 0,
    };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some(&mut reading as *mut DISPLAY_BRIGHTNESS as *mut c_void),
            size_of::<DISPLAY_BRIGHTNESS>() as u32,
            Some(&mut returned),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_ok() {
        Some(clamp_percent(reading.ucACBrightness))
    } else {
        None
    }
}

/// Set display brightness 0..=100; returns true on success.
pub fn set_brightness_percent(pct: u8) -> bool {
    let pct = clamp_percent(pct);
    let Some(handle) = open_lcd() else {
        return false;
    };

    // Read the current policy so the write keeps the driver's display policy.
    let mut current = DISPLAY_BRIGHTNESS {
        ucDisplayPolicy: 0,
        ucACBrightness: pct,
        ucDCBrightness: pct,
    };
    let mut returned = 0u32;
    unsafe {
        let _ = DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some(&mut current as *mut DISPLAY_BRIGHTNESS as *mut c_void),
            size_of::<DISPLAY_BRIGHTNESS>() as u32,
            Some(&mut returned),
            None,
        );
    }

    let request = DISPLAY_BRIGHTNESS {
        ucDisplayPolicy: current.ucDisplayPolicy,
        ucACBrightness: pct,
        ucDCBrightness: pct,
    };
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            Some(&request as *const DISPLAY_BRIGHTNESS as *const c_void),
            size_of::<DISPLAY_BRIGHTNESS>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.is_ok()
}

// ---------------------------------------------------------------------------
// Master output volume / mute (Core Audio IAudioEndpointVolume)
// ---------------------------------------------------------------------------

/// Runs `f` against the default render endpoint's volume interface. COM is
/// initialized for the call and balanced with `CoUninitialize` if this call
/// initialized it; failures at any step yield `None`.
fn with_endpoint_volume<R>(f: impl FnOnce(&IAudioEndpointVolume) -> Option<R>) -> Option<R> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
            f(&volume)
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Master output volume 0..=100.
pub fn volume_percent() -> Option<u8> {
    with_endpoint_volume(|volume| unsafe {
        volume
            .GetMasterVolumeLevelScalar()
            .ok()
            .map(scalar_to_percent)
    })
}

pub fn set_volume_percent(pct: u8) -> bool {
    let scalar = percent_to_scalar(pct);
    with_endpoint_volume(|volume| unsafe {
        volume
            .SetMasterVolumeLevelScalar(scalar, std::ptr::null())
            .ok()
    })
    .is_some()
}

pub fn is_muted() -> Option<bool> {
    with_endpoint_volume(|volume| unsafe { volume.GetMute().ok().map(|muted| muted.as_bool()) })
}

pub fn set_muted(muted: bool) -> bool {
    with_endpoint_volume(|volume| unsafe {
        volume.SetMute(BOOL::from(muted), std::ptr::null()).ok()
    })
    .is_some()
}

// ---------------------------------------------------------------------------
// Desktop icons (SHELLDLL_DefView's SysListView32 / DefView)
// ---------------------------------------------------------------------------

unsafe extern "system" fn find_defview_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut HWND);
    if let Ok(defview) = FindWindowExW(
        hwnd,
        HWND::default(),
        w!("SHELLDLL_DefView"),
        PCWSTR::null(),
    ) {
        if !defview.0.is_null() {
            *out = defview;
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// Finds the icon host window: the `SysListView32` inside `SHELLDLL_DefView`,
/// or `SHELLDLL_DefView` itself if the list view is absent. `SHELLDLL_DefView`
/// lives under `Progman` normally, or under a top-level `WorkerW` when a
/// wallpaper slideshow is active, so both locations are searched.
unsafe fn find_desktop_view() -> Option<HWND> {
    let mut defview = HWND::default();
    if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
        if !progman.0.is_null() {
            if let Ok(view) = FindWindowExW(
                progman,
                HWND::default(),
                w!("SHELLDLL_DefView"),
                PCWSTR::null(),
            ) {
                if !view.0.is_null() {
                    defview = view;
                }
            }
        }
    }

    if defview.0.is_null() {
        let mut found = HWND::default();
        let _ = EnumWindows(
            Some(find_defview_proc),
            LPARAM(&mut found as *mut HWND as isize),
        );
        defview = found;
    }

    if defview.0.is_null() {
        return None;
    }

    if let Ok(list) = FindWindowExW(
        defview,
        HWND::default(),
        w!("SysListView32"),
        w!("FolderView"),
    ) {
        if !list.0.is_null() {
            return Some(list);
        }
    }
    Some(defview)
}

/// Desktop icons visibility (SHELLDLL_DefView's SysListView32 / DefView).
pub fn desktop_icons_hidden() -> bool {
    unsafe {
        match find_desktop_view() {
            Some(hwnd) => !IsWindowVisible(hwnd).as_bool(),
            None => false,
        }
    }
}

pub fn set_desktop_icons_hidden(hidden: bool) -> bool {
    unsafe {
        let Some(hwnd) = find_desktop_view() else {
            return false;
        };
        let cmd = if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE };
        let _ = ShowWindow(hwnd, cmd);
        IsWindowVisible(hwnd).as_bool() != hidden
    }
}

// ---------------------------------------------------------------------------
// Native UI shortcuts
// ---------------------------------------------------------------------------

fn shell_execute(uri: &str) -> bool {
    let wide = crate::sys::to_wide(uri);
    unsafe {
        let result = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        result.0 as isize > 32
    }
}

/// Opens Windows "Cast" (Win+K), falling back to display settings if the
/// synthetic key chord could not be injected.
pub fn open_cast() -> bool {
    let keys = [
        key_input(VK_LWIN, false),
        key_input(VK_K, false),
        key_input(VK_K, true),
        key_input(VK_LWIN, true),
    ];
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
    if sent == keys.len() as u32 {
        return true;
    }
    shell_execute("ms-settings:display")
}

/// Snipping Tool overlay (`ms-screenclip:`).
pub fn open_snipping() -> bool {
    shell_execute("ms-screenclip:")
}

pub fn open_wifi_settings() -> bool {
    shell_execute("ms-settings:network-wifi")
}

pub fn open_bluetooth_settings() -> bool {
    shell_execute("ms-settings:bluetooth")
}

/// Starts the Windows Start menu through the Win key (works even while the
/// native taskbar window is hidden by Glass Home).
pub fn open_start_menu() -> bool {
    let keys = [key_input(VK_LWIN, false), key_input(VK_LWIN, true)];
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
    sent == keys.len() as u32
}

/// Sound mixer (`ms-settings:apps-volume`).
pub fn open_sound_mixer() -> bool {
    shell_execute("ms-settings:apps-volume")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_is_clamped_to_supported_range() {
        assert_eq!(clamp_percent(0), 0);
        assert_eq!(clamp_percent(55), 55);
        assert_eq!(clamp_percent(100), 100);
        assert_eq!(clamp_percent(101), 100);
        assert_eq!(clamp_percent(u8::MAX), 100);
    }

    #[test]
    fn scalar_maps_to_rounded_percent() {
        assert_eq!(scalar_to_percent(0.0), 0);
        assert_eq!(scalar_to_percent(0.5), 50);
        assert_eq!(scalar_to_percent(0.504), 50);
        assert_eq!(scalar_to_percent(0.506), 51);
        assert_eq!(scalar_to_percent(1.0), 100);
        assert_eq!(scalar_to_percent(-0.25), 0);
        assert_eq!(scalar_to_percent(1.25), 100);
        assert_eq!(scalar_to_percent(f32::NAN), 0);
        assert_eq!(scalar_to_percent(f32::INFINITY), 0);
    }

    #[test]
    fn percent_maps_to_clamped_scalar() {
        assert_eq!(percent_to_scalar(0), 0.0);
        assert_eq!(percent_to_scalar(50), 0.5);
        assert_eq!(percent_to_scalar(100), 1.0);
        assert_eq!(percent_to_scalar(200), 1.0);
    }

    #[test]
    fn key_input_encodes_keyboard_events() {
        let down = key_input(VK_LWIN, false);
        assert_eq!(down.r#type, INPUT_KEYBOARD);
        let up = key_input(VK_K, true);
        assert_eq!(up.r#type, INPUT_KEYBOARD);
        unsafe {
            assert_eq!(down.Anonymous.ki.wVk, VK_LWIN);
            assert_eq!(down.Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(up.Anonymous.ki.wVk, VK_K);
            assert_eq!(up.Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
    }
}
