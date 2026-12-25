//! Lightweight Wi-Fi / Bluetooth status poller for the top status bar.
//!
//! * Wi-Fi: WLAN API (`wlanapi.dll`) current-connection SSID.
//! * Bluetooth: WinRT `Windows.Devices.Radios.Radio` (falling back to the
//!   `RadioManagement\…\BluetoothRadioState` registry value when WinRT is not
//!   available in the current process).
//!
//! Queries run on a small background thread every two seconds so the UI
//! thread never blocks on WLAN / WinRT asynchronous calls.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    wlan_interface_state_connected, wlan_intf_opcode_current_connection, WlanCloseHandle,
    WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
    WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST, WLAN_OPCODE_VALUE_TYPE,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetSnapshot {
    pub wifi_connected: bool,
    pub wifi_ssid: String,
    pub bluetooth_on: bool,
    pub bluetooth_present: bool,
}

pub struct NetInfo {
    shared: Arc<Mutex<NetSnapshot>>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl NetInfo {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(NetSnapshot::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let th_shared = Arc::clone(&shared);
        let th_stop = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("glasshome-netinfo".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                while !th_stop.load(Ordering::Relaxed) {
                    let snap = query();
                    if let Ok(mut g) = th_shared.lock() {
                        *g = snap;
                    }
                    for _ in 0..10 {
                        if th_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            })
            .ok();
        Self {
            shared,
            stop,
            join,
        }
    }

    pub fn snapshot(&self) -> NetSnapshot {
        self.shared
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

impl Drop for NetInfo {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn query() -> NetSnapshot {
    let (wifi_connected, wifi_ssid) = query_wifi().unwrap_or((false, String::new()));
    let (bluetooth_on, bluetooth_present) = query_bluetooth();
    NetSnapshot {
        wifi_connected,
        wifi_ssid,
        bluetooth_on,
        bluetooth_present,
    }
}

/// Current Wi-Fi connection through the WLAN API. `None` when the WLAN
/// service / adapter is unavailable.
fn query_wifi() -> Option<(bool, String)> {
    unsafe {
        let mut negotiated = 0u32;
        let mut handle = HANDLE::default();
        if WlanOpenHandle(2, None, &mut negotiated, &mut handle) != 0 {
            return None;
        }
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = ptr::null_mut();
        let res = WlanEnumInterfaces(handle, None, &mut list);
        if res != 0 || list.is_null() {
            let _ = WlanCloseHandle(handle, None);
            return None;
        }
        let count = (*list).dwNumberOfItems as usize;
        let base = ptr::addr_of!((*list).InterfaceInfo[0]);
        let mut connected = false;
        let mut ssid_out = String::new();
        for i in 0..count {
            let info = &*base.add(i);
            if info.isState == wlan_interface_state_connected {
                connected = true;
            }
            let mut size = 0u32;
            let mut data: *mut c_void = ptr::null_mut();
            let mut opcode = WLAN_OPCODE_VALUE_TYPE(0);
            let q = WlanQueryInterface(
                handle,
                &info.InterfaceGuid,
                wlan_intf_opcode_current_connection,
                None,
                &mut size,
                &mut data,
                Some(&mut opcode),
            );
            if q == 0 && !data.is_null() && size as usize >= std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                let ca = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                let assoc = &ca.wlanAssociationAttributes;
                let len = (assoc.dot11Ssid.uSSIDLength as usize).min(assoc.dot11Ssid.ucSSID.len());
                let bytes = &assoc.dot11Ssid.ucSSID[..len];
                if len > 0 {
                    let name = String::from_utf8_lossy(bytes).trim().to_string();
                    if !name.is_empty() {
                        ssid_out = name;
                        connected = ca.isState == wlan_interface_state_connected;
                    }
                }
                WlanFreeMemory(data as *const c_void);
            }
            if connected && !ssid_out.is_empty() {
                break;
            }
        }
        WlanFreeMemory(list as *const c_void);
        let _ = WlanCloseHandle(handle, None);
        if !connected && ssid_out.is_empty() {
            // The adapter may be present but disconnected: report that as a
            // known "not connected" state rather than "unavailable".
            return Some((false, String::new()));
        }
        Some((connected, ssid_out))
    }
}

/// Bluetooth radio state via WinRT Radios; falls back to the radio-manager
/// registry value if WinRT is unavailable.
fn query_bluetooth() -> (bool, bool) {
    if let Some(res) = (|| -> Option<(bool, bool)> {
        let radios = Radio::GetRadiosAsync().ok()?.get().ok()?;
        let mut present = false;
        let mut on = false;
        for radio in radios {
            let kind = radio.Kind().ok()?;
            if kind == RadioKind::Bluetooth {
                present = true;
                if let Ok(state) = radio.State() {
                    if state == RadioState::On {
                        on = true;
                    }
                }
            }
        }
        Some((on, present))
    })() {
        return res;
    }
    let reg_on = registry_bluetooth_on();
    (reg_on, reg_on)
}

fn registry_bluetooth_on() -> bool {
    use windows::core::w;
    unsafe {
        let mut val: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\RadioManagement\\{afd198ac-5f30-4e89-a789-5ddf60a69366}\\BluetoothRadioState"),
            PCWSTR::null(),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        if ok.is_ok() {
            return val == 0;
        }
    }
    // Conservative fallback: if there is no radio manager state at all, keep
    // the Bluetooth chip hidden as "off" instead of claiming a state.
    false
}
