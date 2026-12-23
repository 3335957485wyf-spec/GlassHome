//! System data for the monitor widgets: battery and power state, CPU /
//! memory / disk use, the link's traffic rates (GetIfTable2) and the
//! batteries of connected Bluetooth devices (SetupAPI).

use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, DIGCF_ALLCLASSES, DIGCF_PRESENT, HDEVINFO,
    MAX_DEVICE_ID_LEN, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPROPKEY, DEVPROPTYPE, DEVPKEY_DeviceContainer_Category, DEVPKEY_Device_Class,
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_FriendlyName, DEVPKEY_NAME, DEVPROP_TYPE_STRING,
    DEVPROP_TYPE_STRING_LIST, DEVPROP_TRUE,
};
use windows::Win32::Foundation::{FILETIME, HWND, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::MediaConnectStateConnected;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetTickCount64, GetWindowsDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Clone, Debug, Default)]
pub struct SystemStatus {
    pub battery: bool,
    pub battery_percent: i32,
    pub charging: bool,
}

/// Battery and AC state through `GetSystemPowerStatus`, as Atrium's
/// `QuerySystemStatus` reads it: a machine without a battery reports
/// `battery = false` and `battery_percent = -1`; `charging` is the AC line
/// state (`ACLineStatus == 1`) and is only meaningful while a battery exists.
pub fn system_status() -> SystemStatus {
    let mut ps = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut ps) }.is_err() {
        return SystemStatus::default();
    }
    // 128: no system battery; 255: unknown.
    let battery = ps.BatteryFlag != 128 && ps.BatteryFlag != 255 && ps.BatteryLifePercent <= 100;
    SystemStatus {
        battery,
        battery_percent: if battery {
            i32::from(ps.BatteryLifePercent)
        } else {
            -1
        },
        charging: ps.ACLineStatus == 1,
    }
}

/// One reading of the processor, memory and system disk, for the System widget.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResourceSample {
    /// CPU busy fraction, 0..1.
    pub cpu: f32,
    /// Memory in use fraction, 0..1.
    pub memory: f32,
    /// System disk used fraction, 0..1.
    pub disk: f32,
    /// Memory in use, GB.
    pub memory_gb: f64,
    /// Installed memory, GB.
    pub memory_total_gb: f64,
    /// Free space on the system drive, GB.
    pub disk_free_gb: f64,
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn filetime_u64(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

/// CPU, memory and disk sampler. CPU use is the busy fraction of the
/// `GetSystemTimes` deltas since the previous sample (0 on the first sample);
/// memory and disk are read on every call.
#[derive(Debug, Default)]
pub struct ResourceMonitor {
    cpu_idle: u64,
    cpu_total: u64,
    cpu_sampled: bool,
}

impl ResourceMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self) -> ResourceSample {
        let mut out = ResourceSample::default();
        unsafe {
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let idle_now = filetime_u64(idle);
                // Kernel time includes idle time.
                let total_now = filetime_u64(kernel) + filetime_u64(user);
                if self.cpu_sampled && total_now > self.cpu_total {
                    let total_delta = total_now - self.cpu_total;
                    let idle_delta = idle_now.saturating_sub(self.cpu_idle).min(total_delta);
                    out.cpu = ((total_delta - idle_delta) as f64 / total_delta as f64).clamp(0.0, 1.0) as f32;
                }
                self.cpu_idle = idle_now;
                self.cpu_total = total_now;
                self.cpu_sampled = true;
            }

            let mut ms = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut ms).is_ok() && ms.ullTotalPhys > 0 {
                let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
                out.memory = (used as f64 / ms.ullTotalPhys as f64).clamp(0.0, 1.0) as f32;
                out.memory_gb = used as f64 / GIB;
                out.memory_total_gb = ms.ullTotalPhys as f64 / GIB;
            }

            let mut dir = [0u16; 260];
            let len = GetWindowsDirectoryW(Some(&mut dir)) as usize;
            let root: String = if len > 0 && len < dir.len() {
                String::from_utf16_lossy(&dir[..len]).chars().take(3).collect()
            } else {
                "C:\\".to_string()
            };
            let root_wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let mut avail = 0u64;
            let mut total = 0u64;
            let mut free = 0u64;
            if GetDiskFreeSpaceExW(
                PCWSTR(root_wide.as_ptr()),
                Some(&mut avail),
                Some(&mut total),
                Some(&mut free),
            )
            .is_ok()
                && total > 0
            {
                out.disk = (1.0 - free as f64 / total as f64).clamp(0.0, 1.0) as f32;
                // Atrium reports the space available to the caller, as Explorer does.
                out.disk_free_gb = avail as f64 / GIB;
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkRate {
    pub down: f32,
    pub up: f32,
}

pub const NETWORK_POINTS: usize = 60;

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub linked: bool,
    pub name: String,
    /// Negotiated link speed in Mbps (0 when Windows does not say).
    pub link_mbps: f64,
    pub down_bps: f64,
    pub up_bps: f64,
    pub down_bytes: f64,
    pub up_bytes: f64,
    /// Last minute of rates, one point a second (oldest first).
    pub history: Vec<NetworkRate>,
}

/// NDIS_LINK_SPEED_UNKNOWN (~0) means Windows does not report a speed.
fn link_speed_mbps(bits_per_second: u64) -> f64 {
    if bits_per_second == u64::MAX {
        0.0
    } else {
        bits_per_second as f64 / 1_000_000.0
    }
}

/// A longer silence than this: the counters start again.
const GAP_MS: u64 = 3000;

#[derive(Clone, Copy, Debug, Default)]
struct Traffic {
    in_octets: u64,
    out_octets: u64,
}

/// The link's traffic, sampled once a second while a network widget is up.
/// Port of Atrium's `NetworkMonitor` over `GetIfTable2`: the counters the
/// kernel keeps for every interface, with no capture and no service.
#[derive(Debug, Default)]
pub struct NetworkMonitor {
    active: bool,
    linked: bool,
    name: String,
    link_mbps: f64,
    down_bps: f64,
    up_bps: f64,
    down_bytes: f64,
    up_bytes: f64,
    history: Vec<NetworkRate>,
    /// The interface shown, kept while it is still the one carrying traffic.
    luid: u64,
    /// Tick count of the previous reading (0: none yet).
    last_ms: u64,
    /// Every usable interface's counters at that reading.
    last: HashMap<u64, Traffic>,
}

/// The link itself, not something stacked on it: every filter driver on an
/// adapter (WFP layers, QoS scheduler, Wi-Fi Direct) reports as its own
/// interface with the same counters, and so does a Hyper-V switch. Counting
/// them too would multiply the rates.
fn usable(row: &MIB_IF_ROW2) -> bool {
    if row.MediaConnectState != MediaConnectStateConnected {
        return false;
    }
    // InterfaceAndOperStatusFlags: HardwareInterface = bit 0, FilterInterface = bit 1.
    let flags = row.InterfaceAndOperStatusFlags._bitfield;
    flags & 0x01 != 0 && flags & 0x02 == 0
}

fn row_luid(row: &MIB_IF_ROW2) -> u64 {
    unsafe { row.InterfaceLuid.Value }
}

/// Picks the interface to show: the one that carried the most bytes since the
/// last reading; the one already shown while nothing moved; else the one that
/// carried the most since the machine started. Fills `next` with every usable
/// interface's current counters.
fn pick_interface(
    rows: &[MIB_IF_ROW2],
    current_luid: u64,
    before: &HashMap<u64, Traffic>,
    next: &mut HashMap<u64, Traffic>,
) -> Option<usize> {
    let mut busiest: Option<usize> = None;
    let mut biggest: Option<usize> = None;
    let mut shown: Option<usize> = None;
    let mut busiest_bytes = 0u64;
    let mut biggest_bytes = 0u64;
    for (idx, row) in rows.iter().enumerate() {
        if !usable(row) {
            continue;
        }
        let luid = row_luid(row);
        next.insert(
            luid,
            Traffic {
                in_octets: row.InOctets,
                out_octets: row.OutOctets,
            },
        );
        let mut moved = 0u64;
        if let Some(t) = before.get(&luid) {
            if row.InOctets >= t.in_octets && row.OutOctets >= t.out_octets {
                moved = (row.InOctets - t.in_octets).saturating_add(row.OutOctets - t.out_octets);
            }
        }
        if moved > busiest_bytes {
            busiest_bytes = moved;
            busiest = Some(idx);
        }
        let total = row.InOctets.saturating_add(row.OutOctets);
        if total > biggest_bytes {
            biggest_bytes = total;
            biggest = Some(idx);
        }
        if luid == current_luid {
            shown = Some(idx);
        }
    }
    busiest.or(shown).or(biggest)
}

fn wide_to_string(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}

impl NetworkMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read only while a widget shows the link; turning it off makes the next
    /// sample a new baseline, so a gap never reads as one huge burst.
    pub fn set_active(&mut self, on: bool) {
        self.active = on;
        if !on {
            self.last_ms = 0;
        }
    }

    #[cfg(test)]
    pub fn active(&self) -> bool {
        self.active
    }

    /// One reading, about once a second. The first sample (or the first after
    /// a gap of more than three seconds) only records the counters' baseline.
    pub fn sample(&mut self) {
        if !self.active {
            return;
        }
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) } != NO_ERROR || table.is_null() {
            return;
        }
        let now = unsafe { GetTickCount64() };
        let fresh = self.last_ms == 0 || now <= self.last_ms || now - self.last_ms > GAP_MS;
        let dt = if fresh {
            0.0
        } else {
            (now - self.last_ms) as f64 / 1000.0
        };
        // The counters of the reading before this one: the deltas are taken
        // from them, and the ones of an interface that has just appeared are
        // unknown, so its first second reads as nothing.
        let before = std::mem::take(&mut self.last);
        let mut next = HashMap::new();
        let (count, rows_ptr) = unsafe { ((*table).NumEntries as usize, (*table).Table.as_ptr()) };
        let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };

        if let Some(idx) = pick_interface(rows, self.luid, &before, &mut next) {
            let row = &rows[idx];
            let luid = row_luid(row);
            self.linked = true;
            self.luid = luid;
            let alias = wide_to_string(&row.Alias);
            self.name = if alias.is_empty() {
                wide_to_string(&row.Description)
            } else {
                alias
            };
            self.link_mbps = link_speed_mbps(row.ReceiveLinkSpeed);
            self.compute_rates(row, luid, &before, dt);
        } else {
            self.linked = false;
            self.luid = 0;
            self.name.clear();
            self.link_mbps = 0.0;
            self.down_bps = 0.0;
            self.up_bps = 0.0;
        }
        self.last = next;
        if fresh {
            // A link that is new to the widget, or a silence: the graph starts over.
            self.history.clear();
        }
        self.last_ms = now;
        unsafe { FreeMibTable(table as *const c_void) };
    }

    fn compute_rates(
        &mut self,
        row: &MIB_IF_ROW2,
        luid: u64,
        before: &HashMap<u64, Traffic>,
        dt: f64,
    ) {
        self.down_bps = 0.0;
        self.up_bps = 0.0;
        if dt <= 0.0 {
            return;
        }
        if let Some(t) = before.get(&luid) {
            // A counter that went backwards is an adapter that came back, not a huge burst.
            if row.InOctets >= t.in_octets {
                self.down_bps = (row.InOctets - t.in_octets) as f64 / dt;
            }
            if row.OutOctets >= t.out_octets {
                self.up_bps = (row.OutOctets - t.out_octets) as f64 / dt;
            }
        }
        self.down_bytes += self.down_bps * dt;
        self.up_bytes += self.up_bps * dt;
        self.history.push(NetworkRate {
            down: self.down_bps as f32,
            up: self.up_bps as f32,
        });
        if self.history.len() > NETWORK_POINTS {
            self.history.remove(0);
        }
    }

    /// A link is connected and carrying traffic (or at least present).
    #[cfg(test)]
    pub fn linked(&self) -> bool {
        self.linked
    }

    pub fn snapshot(&self) -> NetworkSnapshot {
        NetworkSnapshot {
            linked: self.linked,
            name: self.name.clone(),
            link_mbps: self.link_mbps,
            down_bps: self.down_bps,
            up_bps: self.up_bps,
            down_bytes: self.down_bytes,
            up_bytes: self.up_bytes,
            history: self.history.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BluetoothKind {
    #[default]
    Other,
    Headset,
    Gamepad,
    Keyboard,
    Mouse,
    Pen,
    Phone,
}

#[derive(Clone, Debug, Default)]
pub struct BluetoothBattery {
    pub name: String,
    pub kind: BluetoothKind,
    pub percent: i32,
}

// The battery level Windows keeps for a Bluetooth device (a byte, 0..100):
// on the device of a Bluetooth LE device, on the hands-free service of a
// classic headset.
const BLUETOOTH_BATTERY_LEVEL: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};
// Whether a Bluetooth device is connected now (a paired one keeps its last
// level while it is not).
const BLUETOOTH_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};

#[derive(Default)]
struct Container {
    name: String,
    device: bool,
    connected: bool,
    percent: i32,
    category: String,
    keyboard: bool,
    mouse: bool,
}

/// Atrium's `KindOf`: the PnP container category of a Bluetooth device, plus
/// its HID keyboard / mouse class for devices that do not carry a category.
fn kind_of(c: &Container) -> BluetoothKind {
    let k = c.category.as_str();
    if k.starts_with("Communication.Headset")
        || k.starts_with("Multimedia.Headphone")
        || k.starts_with("Multimedia.Speaker")
        || k.contains("Audio")
    {
        BluetoothKind::Headset
    } else if k.starts_with("Input.Gaming") {
        BluetoothKind::Gamepad
    } else if k.starts_with("Input.Pen") {
        BluetoothKind::Pen
    } else if k.starts_with("Communication.Phone") {
        BluetoothKind::Phone
    } else if k.starts_with("Input.Keyboard") || c.keyboard {
        BluetoothKind::Keyboard
    } else if k.starts_with("Input.Mouse") || k.starts_with("Input.Touchpad") || c.mouse {
        BluetoothKind::Mouse
    } else {
        BluetoothKind::Other
    }
}

/// Classifies a Bluetooth device by its name, for devices whose PnP container
/// carries no category (or in tests). Audio devices first, so an "Xbox
/// Wireless Headset" is a headset rather than a gamepad.
pub fn classify_bluetooth_name(name: &str) -> BluetoothKind {
    let lower = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&[
        "headset", "headphone", "earbud", "airpods", "buds", "speaker", "soundbar", "audio",
    ]) {
        BluetoothKind::Headset
    } else if has(&[
        "gamepad",
        "game pad",
        "controller",
        "xbox",
        "dualshock",
        "dualsense",
        "joy-con",
        "joycon",
        "8bitdo",
    ]) {
        BluetoothKind::Gamepad
    } else if has(&["stylus", "pencil", "s pen", "s-pen"])
        || lower
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|token| token == "pen")
    {
        BluetoothKind::Pen
    } else if has(&[
        "phone",
        "iphone",
        "android",
        "smartphone",
        "mobile",
        "pixel",
    ]) {
        BluetoothKind::Phone
    } else if has(&["keyboard"]) {
        BluetoothKind::Keyboard
    } else if has(&["mouse", "trackpad", "touchpad"]) {
        BluetoothKind::Mouse
    } else {
        BluetoothKind::Other
    }
}

unsafe fn property_bytes(set: HDEVINFO, d: &SP_DEVINFO_DATA, key: &DEVPROPKEY, buf: &mut [u8]) -> bool {
    let mut ty = DEVPROPTYPE(0);
    SetupDiGetDevicePropertyW(set, d, key, &mut ty, Some(buf), None, 0).is_ok()
}

unsafe fn property_u8(set: HDEVINFO, d: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<u8> {
    let mut value = 0u8;
    let buf = std::slice::from_raw_parts_mut(&mut value as *mut u8, 1);
    property_bytes(set, d, key, buf).then_some(value)
}

unsafe fn text_property(set: HDEVINFO, d: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> String {
    let mut ty = DEVPROPTYPE(0);
    let mut size = 0u32;
    let _ = SetupDiGetDevicePropertyW(set, d, key, &mut ty, None, Some(&mut size), 0);
    if size == 0 || (ty != DEVPROP_TYPE_STRING && ty != DEVPROP_TYPE_STRING_LIST) {
        return String::new();
    }
    let mut buf = vec![0u8; size as usize];
    let mut ty2 = DEVPROPTYPE(0);
    if SetupDiGetDevicePropertyW(set, d, key, &mut ty2, Some(&mut buf), None, 0).is_err() {
        return String::new();
    }
    // Stop at the first NUL: the first string of a list.
    let units: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// The batteries of the Bluetooth devices connected now, by name. A port of
/// Atrium's `ReadBluetoothBatteries`: every device present is grouped by its
/// container (the physical thing it belongs to); the Bluetooth device itself
/// gives the name and whether it is connected, any of its parts the battery,
/// its keyboard or mouse (HID) parts what it is. Returns empty when there is
/// no Bluetooth stack or SetupAPI is denied. Slowish (tens of ms), so run it
/// off the UI thread.
fn scan_bluetooth_containers() -> Vec<Container> {
    let mut containers: HashMap<GUID, Container> = HashMap::new();
    unsafe {
        let set = match SetupDiGetClassDevsW(
            None,
            PCWSTR::null(),
            HWND::default(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        ) {
            Ok(set) => set,
            Err(_) => return Vec::new(),
        };
        let mut index = 0u32;
        loop {
            let mut d = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ClassGuid: GUID::zeroed(),
                DevInst: 0,
                Reserved: 0,
            };
            if SetupDiEnumDeviceInfo(set, index, &mut d).is_err() {
                break;
            }
            index += 1;
            let mut guid_bytes = [0u8; 16];
            if !property_bytes(set, &d, &DEVPKEY_Device_ContainerId, &mut guid_bytes) {
                continue;
            }
            let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
            if SetupDiGetDeviceInstanceIdW(set, &d, Some(&mut id), None).is_err() {
                continue;
            }
            let container: GUID = std::ptr::read_unaligned(guid_bytes.as_ptr().cast::<GUID>());
            let instance = wide_to_string(&id);
            let bluetooth = instance.starts_with("BTHENUM\\")
                || instance.starts_with("BTHLE\\")
                || instance.starts_with("BTHLEDEVICE\\");
            if !bluetooth && !instance.starts_with("HID\\") {
                continue;
            }
            let c = containers.entry(container).or_insert_with(|| Container {
                percent: -1,
                ..Default::default()
            });
            if bluetooth {
                if let Some(level) = property_u8(set, &d, &BLUETOOTH_BATTERY_LEVEL) {
                    if level <= 100 {
                        c.percent = c.percent.max(i32::from(level));
                    }
                }
            }
            if instance.starts_with("BTHENUM\\DEV_") || instance.starts_with("BTHLE\\DEV_") {
                c.device = true;
                if property_u8(set, &d, &BLUETOOTH_CONNECTED) == Some(DEVPROP_TRUE.0) {
                    c.connected = true;
                }
                let mut name = text_property(set, &d, &DEVPKEY_Device_FriendlyName);
                if name.is_empty() {
                    name = text_property(set, &d, &DEVPKEY_NAME);
                }
                if !name.is_empty() {
                    c.name = name;
                }
                let category = text_property(set, &d, &DEVPKEY_DeviceContainer_Category);
                if !category.is_empty() {
                    c.category = category;
                }
            }
            let class = text_property(set, &d, &DEVPKEY_Device_Class);
            c.keyboard |= class == "Keyboard";
            c.mouse |= class == "Mouse";
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    containers.into_values().collect()
}

/// Connected Bluetooth devices with a battery reading (desktop widget list).
pub fn read_bluetooth_batteries() -> Vec<BluetoothBattery> {
    let mut out: Vec<BluetoothBattery> = scan_bluetooth_containers()
        .into_iter()
        .filter(|c| c.device && c.connected && c.percent >= 0 && !c.name.is_empty())
        .map(|c| {
            let mut kind = kind_of(&c);
            if kind == BluetoothKind::Other {
                kind = classify_bluetooth_name(&c.name);
            }
            BluetoothBattery {
                name: c.name,
                kind,
                percent: c.percent,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_defaults_are_idle() {
        let n = NetworkSnapshot::default();
        assert!(!n.linked);
        assert_eq!(n.history.len(), 0);
        assert!(!SystemStatus::default().battery);
    }

    #[test]
    fn link_speed_conversion() {
        assert_eq!(link_speed_mbps(u64::MAX), 0.0);
        assert!((link_speed_mbps(1_000_000_000) - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn bluetooth_kinds_by_name() {
        assert_eq!(classify_bluetooth_name("WH-1000XM5 Headphones"), BluetoothKind::Headset);
        assert_eq!(classify_bluetooth_name("Galaxy Buds Pro"), BluetoothKind::Headset);
        assert_eq!(classify_bluetooth_name("Xbox Wireless Controller"), BluetoothKind::Gamepad);
        assert_eq!(classify_bluetooth_name("DualSense Wireless Controller"), BluetoothKind::Gamepad);
        assert_eq!(classify_bluetooth_name("Xbox Wireless Headset"), BluetoothKind::Headset);
        assert_eq!(classify_bluetooth_name("MX Keys Keyboard"), BluetoothKind::Keyboard);
        assert_eq!(classify_bluetooth_name("MX Master 3 Mouse"), BluetoothKind::Mouse);
        assert_eq!(classify_bluetooth_name("Apple Pencil"), BluetoothKind::Pen);
        assert_eq!(classify_bluetooth_name("Surface Pen"), BluetoothKind::Pen);
        assert_eq!(classify_bluetooth_name("Pixel 8 Phone"), BluetoothKind::Phone);
        assert_eq!(classify_bluetooth_name("Pixel Buds"), BluetoothKind::Headset);
        assert_eq!(classify_bluetooth_name("Unknown Speaker"), BluetoothKind::Headset);
        assert_eq!(classify_bluetooth_name("Mystery Device"), BluetoothKind::Other);
    }

    #[test]
    fn resource_monitor_first_sample_is_sane() {
        let mut monitor = ResourceMonitor::new();
        let s = monitor.sample();
        assert_eq!(s.cpu, 0.0, "the first sample is the CPU baseline");
        assert!((0.0..=1.0).contains(&s.memory));
        assert!((0.0..=1.0).contains(&s.disk));
        assert!(s.memory_total_gb > 0.0);
        assert!(s.memory_gb >= 0.0 && s.memory_gb <= s.memory_total_gb + 0.01);
        assert!(s.disk_free_gb > 0.0);
        let second = monitor.sample();
        assert!((0.0..=1.0).contains(&second.cpu));
        assert!(second.cpu.is_finite());
        assert!(second.memory_total_gb > 0.0);
        assert!(second.disk_free_gb > 0.0);
    }

    #[test]
    fn network_monitor_baseline_is_quiet() {
        let mut monitor = NetworkMonitor::new();
        assert!(!monitor.linked());
        monitor.sample(); // inactive: no-op
        assert!(!monitor.linked());
        assert_eq!(monitor.snapshot().history.len(), 0);

        monitor.set_active(true);
        assert!(monitor.active());
        monitor.sample();
        let first = monitor.snapshot();
        assert_eq!(first.down_bps, 0.0);
        assert_eq!(first.up_bps, 0.0);
        assert_eq!(first.down_bytes, 0.0);
        assert_eq!(first.up_bytes, 0.0);
        assert_eq!(first.history.len(), 0);

        monitor.sample();
        let second = monitor.snapshot();
        assert!(second.down_bps.is_finite() && second.down_bps >= 0.0);
        assert!(second.up_bps.is_finite() && second.up_bps >= 0.0);
        assert!(second.down_bytes >= 0.0 && second.up_bytes >= 0.0);
        assert!(second.history.len() <= NETWORK_POINTS);
        for rate in &second.history {
            assert!(rate.down.is_finite() && rate.down >= 0.0);
            assert!(rate.up.is_finite() && rate.up >= 0.0);
        }

        monitor.set_active(false);
        assert!(!monitor.active());
        monitor.sample(); // inactive again: leaves the last reading alone
        assert_eq!(monitor.snapshot().down_bps, second.down_bps);

        // Turning it back on makes the next sample a new baseline, with no burst.
        monitor.set_active(true);
        monitor.sample();
        let restarted = monitor.snapshot();
        assert_eq!(restarted.down_bps, 0.0);
        assert_eq!(restarted.up_bps, 0.0);
        assert_eq!(restarted.history.len(), 0);
    }

    #[test]
    fn system_status_is_consistent() {
        let s = system_status();
        if s.battery {
            assert!((0..=100).contains(&s.battery_percent));
        } else {
            assert_eq!(s.battery_percent, -1);
        }
    }
}
