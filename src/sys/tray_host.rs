//! System tray host (learned from Atrium's `shell/tray_host.*`, MIT).
//!
//! Windows apps call `Shell_NotifyIcon`, which sends a `WM_COPYDATA` message to
//! the first top-level window of class `Shell_TrayWnd` in the z-order. Explorer
//! normally owns it. We register our own hidden `Shell_TrayWnd` ahead of
//! Explorer's, keep a copy of every live icon (bitmap, tooltip, callback
//! message and protocol version) and pass each call on to Explorer unchanged,
//! so Windows' tray stays complete and takes over again the moment our window
//! is gone.
//!
//! Clicks in our tray panel are sent to the app as the notification-area
//! callback messages the shell itself would send (left, right, middle, double,
//! hover, rich-tooltip popup). Right-clicking therefore opens the app's own
//! native context menu directly, with no synthetic cursor movement and no
//! foreground jump.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tiny_skia::Pixmap;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::sys::appicon;
use crate::sys::win;

const SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0x0;
const NIM_MODIFY: u32 = 0x1;
const NIM_DELETE: u32 = 0x2;
const NIM_SETVERSION: u32 = 0x4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_INFO: u32 = 0x10;
const NIF_GUID: u32 = 0x20;
const NIF_SHOWTIP: u32 = 0x80;
const NIS_HIDDEN: u32 = 0x1;
const NOTIFYICON_VERSION_4: u32 = 4;

const NIN_SELECT: u32 = 0x0400;
const NIN_POPUPOPEN: u32 = 0x0406;
const NIN_POPUPCLOSE: u32 = 0x0407;

const WM_CONTEXTMENU: u32 = 0x007B;
const WM_APP_MSG: u32 = 0x8000;

const KEEP_TIMER: usize = 1;
const RECOLLECT_TIMER: usize = 2;
const RECOLLECT_MS: u32 = 1500;

const WM_APP_ACTION: u32 = WM_APP_MSG + 0x41;
const WM_APP_HOVER: u32 = WM_APP_MSG + 0x42;

/// The shell's wire format (`WM_COPYDATA` dwData 1): handles are 32-bit values
/// for both 32- and 64-bit apps.
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconData32 {
    cb_size: u32,
    hwnd: u32,
    uid: u32,
    uflags: u32,
    ucallback_message: u32,
    hicon: u32,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: GUID,
    h_balloon_icon: u32,
}

impl Default for NotifyIconData32 {
    fn default() -> Self {
        Self {
            cb_size: 0,
            hwnd: 0,
            uid: 0,
            uflags: 0,
            ucallback_message: 0,
            hicon: 0,
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: GUID::default(),
            h_balloon_icon: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TrayNotifyData {
    signature: u32,
    message: u32,
    nid: NotifyIconData32,
}

/// `Shell_NotifyIconGetRect` (`WM_COPYDATA` dwData 3).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NotifyIconIdentifier32 {
    signature: u32,
    message: u32,
    cb_size: u32,
    padding: u32,
    hwnd: u32,
    uid: u32,
    guid_item: GUID,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAction {
    Left,
    Right,
    Middle,
    Double,
    DoubleContinuation,
    HoverIn,
    PopupOpen,
    PopupClose,
    Open,
}

/// Notification sequence the shell sends to an icon of protocol `version`.
/// Pure; mirrors Atrium's `tray::CallbackSequence`.
pub fn callback_sequence(action: HostAction, version: u32) -> Vec<u32> {
    let v3 = version >= 3;
    let v4 = version >= 4;
    match action {
        HostAction::HoverIn => vec![WM_MOUSEMOVE],
        HostAction::PopupOpen | HostAction::PopupClose => {
            if !v4 {
                vec![]
            } else if action == HostAction::PopupOpen {
                vec![NIN_POPUPOPEN]
            } else {
                vec![NIN_POPUPCLOSE]
            }
        }
        HostAction::Right => {
            if v3 {
                vec![WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU]
            } else {
                vec![WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP]
            }
        }
        HostAction::Middle => vec![WM_MOUSEMOVE, WM_MBUTTONDOWN, WM_MBUTTONUP],
        HostAction::Open => {
            if v3 {
                vec![WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT]
            } else {
                vec![WM_LBUTTONDOWN, WM_LBUTTONUP]
            }
        }
        HostAction::DoubleContinuation => vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP],
        HostAction::Double => {
            if v3 {
                vec![
                    WM_MOUSEMOVE,
                    WM_LBUTTONDOWN,
                    WM_LBUTTONUP,
                    NIN_SELECT,
                    WM_LBUTTONDBLCLK,
                    WM_LBUTTONUP,
                ]
            } else {
                vec![
                    WM_MOUSEMOVE,
                    WM_LBUTTONDOWN,
                    WM_LBUTTONUP,
                    WM_LBUTTONDBLCLK,
                    WM_LBUTTONUP,
                ]
            }
        }
        HostAction::Left => {
            if v3 {
                vec![WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT]
            } else {
                vec![WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP]
            }
        }
    }
}

/// Encodes one callback message: version 4 carries the pointer position in
/// `wParam` and the icon id in `lParam`'s high word.
fn encode_callback(version: u32, uid: u32, notification: u32, at: POINT) -> (usize, isize) {
    let wp = if version >= 4 {
        (((at.x as u16) as u32) | (((at.y as u16) as u32) << 16)) as usize
    } else {
        uid as usize
    };
    let lp = if version >= 4 {
        (((notification as u16) as u32) | (((uid as u16) as u32) << 16)) as i32 as isize
    } else {
        notification as i32 as isize
    };
    (wp, lp)
}

fn guid_is_zero(g: &GUID) -> bool {
    g.data1 == 0 && g.data2 == 0 && g.data3 == 0 && g.data4 == [0; 8]
}

fn handle_from_wire(value: u32) -> HWND {
    HWND(value as usize as *mut c_void)
}

fn icon_from_wire(value: u32) -> HICON {
    HICON(value as usize as *mut c_void)
}

fn key_of(hwnd: HWND, uid: u32, guid: &GUID) -> String {
    if !guid_is_zero(guid) {
        format!(
            "guid:{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            guid.data1,
            guid.data2,
            guid.data3,
            guid.data4[0],
            guid.data4[1],
            guid.data4[2],
            guid.data4[3],
            guid.data4[4],
            guid.data4[5],
            guid.data4[6],
            guid.data4[7]
        )
    } else {
        format!("hwnd:{:x}:{}", hwnd.0 as usize, uid)
    }
}

fn decode_utf16(slot: &[u16]) -> String {
    let len = slot.iter().position(|&c| c == 0).unwrap_or(slot.len());
    String::from_utf16_lossy(&slot[..len])
}

fn pid_of(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn exe_of_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc);
        if ok && len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

fn exe_of_window(hwnd: HWND) -> (u32, String) {
    let pid = pid_of(hwnd);
    let exe = exe_of_pid(pid);
    (pid, exe)
}

fn is_explorer_exe(exe: &str) -> bool {
    exe.to_ascii_lowercase().ends_with("\\explorer.exe")
}

/// A live tray icon owned by a running application.
#[derive(Clone, Debug)]
pub struct HostTrayIcon {
    pub key: String,
    pub tip: String,
    pub exe: String,
    pub icon: Option<Pixmap>,
    pub added: u64,
}

struct HostIcon {
    key: String,
    hwnd: HWND,
    uid: u32,
    callback: u32,
    version: u32,
    version_explicit: bool,
    show_tip: bool,
    hidden: bool,
    tip: String,
    exe: String,
    pid: u32,
    image: Option<Pixmap>,
    image_version: u64,
    added: u64,
}

impl HostIcon {
    fn public(&self) -> HostTrayIcon {
        HostTrayIcon {
            key: self.key.clone(),
            tip: self.tip.clone(),
            exe: self.exe.clone(),
            icon: self.image.clone(),
            added: self.added,
        }
    }
}

#[derive(Default)]
struct State {
    icons: Vec<HostIcon>,
    next_added: u64,
    next_image: u64,
    version: u64,
    hover_key: String,
    hover_rect: RECT,
    clicked_key: String,
    clicked_rect: RECT,
    anchor: RECT,
    hover_sent: String,
    popup_key: String,
}

impl State {
    fn find(&self, key: &str) -> Option<usize> {
        self.icons.iter().position(|i| i.key == key)
    }

    fn find_fallback(&self, hwnd: HWND, uid: u32) -> Option<usize> {
        self.icons
            .iter()
            .position(|i| i.hwnd == hwnd && i.uid == uid)
    }
}

enum HostRequest {
    Action {
        key: String,
        action: HostAction,
        at: POINT,
        cell: RECT,
    },
    Hover {
        key: String,
        at: POINT,
        cell: RECT,
    },
}

struct HostShared {
    state: Mutex<State>,
    pending: Mutex<VecDeque<HostRequest>>,
    hwnd: AtomicIsize,
    thread_id: AtomicU32,
    stop: AtomicBool,
    taskbar_created: u32,
    our_pid: u32,
    started: std::time::Instant,
    broadcast_ms: AtomicU64,
}

// The state is only touched under its mutex; Win32 window handles and
// COPYDATASTRUCT chunks are plain values that may be sent between threads.
unsafe impl Send for HostShared {}
unsafe impl Sync for HostShared {}

static HOST_PTR: AtomicPtr<HostShared> = AtomicPtr::new(ptr::null_mut());

/// Enumerates top-level `Shell_TrayWnd` windows; returns the first one not
/// owned by this process. Explorer's taskbar is normally the only other one,
/// but another taskbar replacement (Atrium, RetroBar, …) may also be present.
fn other_tray_window(own: HWND) -> Option<HWND> {
    struct Ctx {
        own: HWND,
        our_pid: u32,
        found: Option<(HWND, bool)>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        let mut cls = [0u16; 32];
        let n = GetClassNameW(hwnd, &mut cls);
        if n > 0 {
            let name = String::from_utf16_lossy(&cls[..n as usize]);
            if name.eq_ignore_ascii_case("Shell_TrayWnd") && hwnd != ctx.own {
                let pid = pid_of(hwnd);
                if pid != ctx.our_pid {
                    let explorer = is_explorer_exe(&exe_of_pid(pid));
                    if explorer {
                        ctx.found = Some((hwnd, true));
                        return windows::Win32::Foundation::BOOL(0);
                    }
                    if ctx.found.is_none() {
                        ctx.found = Some((hwnd, false));
                    }
                }
            }
        }
        windows::Win32::Foundation::BOOL(1)
    }
    let mut ctx = Ctx {
        own,
        our_pid: std::process::id(),
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found.map(|(h, _)| h)
}

fn explorer_tray(own: HWND) -> Option<HWND> {
    other_tray_window(own)
}

fn forward_copy_data(shell: HWND, w: WPARAM, cds: *const COPYDATASTRUCT) -> isize {
    if shell.0.is_null() {
        return 0;
    }
    unsafe {
        let mut result = 0usize;
        let ok = SendMessageTimeoutW(
            shell,
            WM_COPYDATA,
            w,
            LPARAM(cds as isize),
            SMTO_ABORTIFHUNG,
            4000,
            Some(&mut result),
        );
        if ok.0 != 0 {
            result as isize
        } else {
            0
        }
    }
}

fn forward_message(shell: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if shell.0.is_null() {
        return LRESULT(0);
    }
    unsafe {
        let _ = PostMessageW(shell, m, w, l);
    }
    LRESULT(0)
}

fn decide_forward_result(
    message: u32,
    shell_present: bool,
    forward_result: isize,
    known: bool,
    valid_window: bool,
) -> isize {
    if forward_result != 0 {
        return forward_result;
    }
    if message == NIM_DELETE && known {
        return 1;
    }
    if !shell_present {
        return if message != NIM_DELETE { 1 } else { 0 };
    }
    if message == NIM_ADD && valid_window {
        return 1;
    }
    if (message == NIM_MODIFY || message == NIM_SETVERSION) && known {
        return 1;
    }
    0
}

fn update_version(icon: &mut HostIcon, message: u32, flags: u32, has_version: bool, u_version: u32) {
    if message == NIM_SETVERSION {
        if has_version {
            icon.version = u_version;
            icon.version_explicit = true;
        }
        return;
    }
    if icon.version_explicit || (message != NIM_ADD && message != NIM_MODIFY) {
        return;
    }
    if flags & NIF_SHOWTIP != 0 {
        icon.version = NOTIFYICON_VERSION_4;
    } else if has_version
        && (flags & NIF_INFO) == 0
        && (u_version == 3 || u_version == NOTIFYICON_VERSION_4)
    {
        icon.version = u_version;
    }
}

fn apply_record(
    icon: &mut HostIcon,
    message: u32,
    nid: &NotifyIconData32,
    has_version: bool,
    image: Option<Pixmap>,
    next_image: &mut u64,
) {
    icon.uid = nid.uid;
    if nid.uflags & NIF_MESSAGE != 0 {
        icon.callback = nid.ucallback_message;
    }
    if nid.uflags & NIF_ICON != 0 {
        if let Some(img) = image {
            *next_image = next_image.wrapping_add(1);
            icon.image_version = *next_image;
            icon.image = Some(img);
        }
    }
    if nid.uflags & NIF_TIP != 0 {
        let tip = decode_utf16(&nid.sz_tip);
        if !tip.is_empty() || icon.tip.is_empty() {
            icon.tip = tip;
        }
    }
    icon.show_tip |= nid.uflags & NIF_SHOWTIP != 0;
    update_version(icon, message, nid.uflags, has_version, nid.u_version);
    if nid.uflags & NIF_STATE != 0 && nid.dw_state_mask & NIS_HIDDEN != 0 {
        icon.hidden = nid.dw_state & NIS_HIDDEN != 0;
    }
}

fn keep_first(shared: &HostShared) {
    let raw = shared.hwnd.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    unsafe {
        // Shell_NotifyIcon sends to the first Shell_TrayWnd in the z-order.
        // If we are not first (Explorer's taskbar re-shown, another host, …)
        // move back to the top of the topmost band.
        if FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) != Ok(hwnd) {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOOWNERZORDER,
            );
        }
    }
}

fn broadcast_taskbar_created(shared: &HostShared) {
    let msg = shared.taskbar_created;
    if msg != 0 {
        shared
            .broadcast_ms
            .store(shared.started.elapsed().as_millis() as u64, Ordering::Release);
        unsafe {
            let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn on_icon_rect(shared: &HostShared, own: HWND, w: WPARAM, cds: *const COPYDATASTRUCT) -> LRESULT {
    unsafe {
        if cds.is_null() {
            return LRESULT(0);
        }
        let cds = &*cds;
        if cds.dwData != 3 || cds.lpData.is_null() || cds.cbData < size_of::<NotifyIconIdentifier32>() as u32 {
            return LRESULT(forward_copy_data(explorer_tray(own).unwrap_or_default(), w, cds));
        }
        let mut id = NotifyIconIdentifier32::default();
        ptr::copy_nonoverlapping(
            cds.lpData as *const u8,
            &mut id as *mut NotifyIconIdentifier32 as *mut u8,
            size_of::<NotifyIconIdentifier32>(),
        );
        if id.signature != SIGNATURE || (id.message != 1 && id.message != 2) {
            return LRESULT(forward_copy_data(explorer_tray(own).unwrap_or_default(), w, cds));
        }
        let hwnd = handle_from_wire(id.hwnd);
        let has_guid = !guid_is_zero(&id.guid_item);
        let zero_guid = GUID::default();
        let key = key_of(hwnd, id.uid, if has_guid { &id.guid_item } else { &zero_guid });
        let rect = {
            let Ok(st) = shared.state.lock() else {
                return LRESULT(0);
            };
            let found = st.find(&key).is_some()
                || st.find_fallback(hwnd, id.uid).is_some();
            if !found {
                None
            } else if st.clicked_key == key && !is_empty_rect(&st.clicked_rect) {
                Some(st.clicked_rect)
            } else if st.hover_key == key && !is_empty_rect(&st.hover_rect) {
                Some(st.hover_rect)
            } else if !is_empty_rect(&st.anchor) {
                Some(st.anchor)
            } else {
                None
            }
        };
        let Some(r) = rect else {
            return LRESULT(forward_copy_data(explorer_tray(own).unwrap_or_default(), w, cds));
        };
        if id.message == 1 {
            LRESULT((((r.left as i16 as u16) as u32) | (((r.top as i16 as u16) as u32) << 16)) as isize)
        } else {
            let cx = r.right - r.left;
            let cy = r.bottom - r.top;
            LRESULT((((cx as i16 as u16) as u32) | (((cy as i16 as u16) as u32) << 16)) as isize)
        }
    }
}

fn is_empty_rect(r: &RECT) -> bool {
    r.right <= r.left || r.bottom <= r.top
}

fn on_notify_icon(shared: &HostShared, own: HWND, w: WPARAM, cds: *const COPYDATASTRUCT) -> LRESULT {
    unsafe {
        if cds.is_null() {
            return LRESULT(0);
        }
        let cds = &*cds;
        if cds.lpData.is_null() || cds.cbData < 8 + offset_of!(NotifyIconData32, sz_info) as u32 {
            return LRESULT(forward_copy_data(explorer_tray(own).unwrap_or_default(), w, cds));
        }
        let raw = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
        let mut data = TrayNotifyData::default();
        let n = raw.len().min(size_of::<TrayNotifyData>());
        ptr::copy_nonoverlapping(raw.as_ptr(), &mut data as *mut TrayNotifyData as *mut u8, n);
        if data.signature != SIGNATURE {
            return LRESULT(forward_copy_data(explorer_tray(own).unwrap_or_default(), w, cds));
        }
        let message = data.message;
        let nid = &data.nid;
        let has_guid = nid.uflags & NIF_GUID != 0
            && raw.len() >= offset_of!(TrayNotifyData, nid) + offset_of!(NotifyIconData32, guid_item) + size_of::<GUID>()
            && !guid_is_zero(&nid.guid_item);
        let has_version = raw.len() >= offset_of!(TrayNotifyData, nid) + offset_of!(NotifyIconData32, sz_info_title);
        let hwnd = handle_from_wire(nid.hwnd);
        let guid = if has_guid { nid.guid_item } else { GUID::default() };
        let key = key_of(hwnd, nid.uid, &guid);

        // The picture belongs to the app: copy it now, while the app is blocked
        // in Shell_NotifyIcon waiting for our answer.
        let image = if (message == NIM_ADD || message == NIM_MODIFY)
            && nid.uflags & NIF_ICON != 0
            && nid.hicon != 0
        {
            appicon::hicon_to_pixmap_pub(icon_from_wire(nid.hicon))
        } else {
            None
        };

        // Explorer first: its answer is what the app is told.
        let shell = explorer_tray(own);
        let mut forward_result = forward_copy_data(shell.unwrap_or_default(), w, cds);
        if message == NIM_ADD && forward_result == 0 && shell.is_some() {
            // Our own TaskbarCreated broadcast (not an Explorer restart):
            // Explorer already has this icon and refuses a second add. Send it
            // as a modify so Explorer keeps its tooltip/callback up to date too.
            let mut copy = raw.to_vec();
            if copy.len() >= 8 {
                let modified = TrayNotifyData {
                    signature: SIGNATURE,
                    message: NIM_MODIFY,
                    nid: data.nid,
                };
                let m = copy.len().min(size_of::<TrayNotifyData>());
                ptr::copy_nonoverlapping(&modified as *const TrayNotifyData as *const u8, copy.as_mut_ptr(), m);
                // Apps re-adding on TaskbarCreated often leave the tooltip empty;
                // keep Explorer's existing tooltip instead of erasing it.
                let again = &mut *(copy.as_mut_ptr() as *mut TrayNotifyData);
                if again.nid.uflags & NIF_TIP != 0 && again.nid.sz_tip[0] == 0 {
                    again.nid.uflags &= !NIF_TIP;
                }
                if again.nid.uflags & NIF_MESSAGE != 0 && again.nid.ucallback_message == 0 {
                    again.nid.uflags &= !NIF_MESSAGE;
                }
                let again_cds = COPYDATASTRUCT {
                    dwData: cds.dwData,
                    cbData: cds.cbData,
                    lpData: copy.as_mut_ptr() as *mut c_void,
                };
                forward_result = forward_copy_data(shell.unwrap_or_default(), w, &again_cds);
            }
        }
        let (pid, exe) = exe_of_window(hwnd);
        let (known, known_pid) = {
            let Ok(st) = shared.state.lock() else {
                return LRESULT(forward_result);
            };
            let idx = st.find(&key).or_else(|| st.find_fallback(hwnd, nid.uid));
            (idx.is_some(), idx.map(|i| st.icons[i].pid).unwrap_or(0))
        };
        let valid_window = !hwnd.0.is_null()
            && IsWindow(hwnd).as_bool()
            && pid != 0
            && pid != shared.our_pid;
        let result = decide_forward_result(message, shell.is_some(), forward_result, known, valid_window);
        if result == 0 {
            return LRESULT(0);
        }

        if let Ok(mut st) = shared.state.lock() {
            let mut idx = st.find(&key).or_else(|| st.find_fallback(hwnd, nid.uid));
            if message == NIM_DELETE {
                if let Some(i) = idx {
                    st.icons.remove(i);
                    st.version = st.version.wrapping_add(1);
                }
                return LRESULT(result);
            }
            if message == NIM_SETVERSION {
                if let Some(i) = idx {
                    if has_version {
                        st.icons[i].version = nid.u_version;
                        st.icons[i].version_explicit = true;
                        st.version = st.version.wrapping_add(1);
                    }
                }
                return LRESULT(result);
            }
            if message != NIM_ADD && message != NIM_MODIFY {
                return LRESULT(result);
            }
            if idx.is_none() {
                // Only record real app icons, never Explorer's own system icons
                // (volume, network, …).
                let shell_pid = pid_of(explorer_tray(own).unwrap_or_default());
                if pid == 0 || pid == shell_pid || pid == shared.our_pid || is_explorer_exe(&exe) {
                    return LRESULT(result);
                }
                st.next_added = st.next_added.wrapping_add(1);
                let added = st.next_added;
                let icon = HostIcon {
                    key: key.clone(),
                    hwnd,
                    uid: nid.uid,
                    callback: 0,
                    version: 0,
                    version_explicit: false,
                    show_tip: false,
                    hidden: false,
                    tip: String::new(),
                    exe: exe.clone(),
                    pid,
                    image: None,
                    image_version: 0,
                    added,
                };
                st.icons.push(icon);
                idx = Some(st.icons.len() - 1);
            }
            let i = idx.unwrap();
            // Owner identity may change when an app recycles its message window.
            if st.icons[i].pid != pid && (pid != 0 || known_pid == 0) {
                st.icons[i].pid = pid;
                st.icons[i].exe = exe.clone();
            }
            if st.icons[i].hwnd != hwnd {
                st.icons[i].hwnd = hwnd;
            }
            let mut next_image = st.next_image;
            apply_record(&mut st.icons[i], message, nid, has_version, image, &mut next_image);
            st.next_image = next_image;
            st.version = st.version.wrapping_add(1);
        }
        // Reclaim first place before returning NIM_ADD / NIM_MODIFY so an
        // immediate NIM_SETVERSION does not go past the host to Explorer.
        if message == NIM_ADD || message == NIM_MODIFY {
            keep_first(shared);
        }
        LRESULT(result)
    }
}

fn drain_requests(shared: &HostShared) -> LRESULT {
    let requests: Vec<HostRequest> = shared
        .pending
        .lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default();
    for req in requests {
        match req {
            HostRequest::Action {
                key,
                action,
                at,
                cell,
            } => {
                let _ = send_action_inner(shared, &key, action, at, cell);
            }
            HostRequest::Hover { key, at, cell } => hover_inner(shared, &key, at, cell),
        }
    }
    LRESULT(0)
}

fn send_action_inner(shared: &HostShared, key: &str, action: HostAction, at: POINT, cell: RECT) -> bool {
    let click = !matches!(
        action,
        HostAction::HoverIn | HostAction::PopupOpen | HostAction::PopupClose
    );
    let (hwnd, uid, callback, version, pid) = {
        let Ok(mut st) = shared.state.lock() else {
            return false;
        };
        let Some(i) = st.find(key) else {
            return false;
        };
        let icon = &st.icons[i];
        let tuple = (icon.hwnd, icon.uid, icon.callback, icon.version, icon.pid);
        if click {
            st.clicked_key = key.to_string();
            st.clicked_rect = if !is_empty_rect(&cell) {
                cell
            } else {
                RECT {
                    left: at.x - 16,
                    top: at.y - 16,
                    right: at.x + 16,
                    bottom: at.y + 16,
                }
            };
        }
        tuple
    };
    if callback == 0 || hwnd.0.is_null() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        if click {
            // Our popup has the user's click: allow the tray app to take the
            // foreground for its window or native menu.
            let _ = AllowSetForegroundWindow(pid);
        }
        let seq = callback_sequence(action, version);
        let mut sent = 0usize;
        for note in &seq {
            let (wp, lp) = encode_callback(version, uid, *note, at);
            if SendNotifyMessageW(hwnd, callback, WPARAM(wp), LPARAM(lp)).is_ok() {
                sent += 1;
            } else {
                break;
            }
        }
        let _ = (action, key, callback, version);
        sent > 0 && sent == seq.len()
    }
}

fn hover_inner(shared: &HostShared, key: &str, at: POINT, cell: RECT) {
    let (send_move, popup) = {
        let Ok(mut st) = shared.state.lock() else {
            return;
        };
        if key.is_empty() {
            st.hover_key.clear();
            st.hover_sent.clear();
            let popup = std::mem::take(&mut st.popup_key);
            (None, if popup.is_empty() { None } else { Some(popup) })
        } else {
            let changed = st.hover_sent != key;
            st.hover_key = key.to_string();
            st.hover_rect = cell;
            if changed {
                st.hover_sent = key.to_string();
                let popup = std::mem::take(&mut st.popup_key);
                (Some(key.to_string()), if popup.is_empty() { None } else { Some(popup) })
            } else {
                (None, None)
            }
        }
    };
    if let Some(old) = popup {
        let _ = send_action_inner(shared, &old, HostAction::PopupClose, at, RECT::default());
    }
    if let Some(k) = send_move {
        let _ = send_action_inner(shared, &k, HostAction::HoverIn, at, cell);
    }
}

unsafe extern "system" fn host_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let raw = HOST_PTR.load(Ordering::Acquire);
    if raw.is_null() {
        return DefWindowProcW(h, m, w, l);
    }
    let shared = &*raw;
    match m {
        WM_COPYDATA => {
            let cds = l.0 as *const COPYDATASTRUCT;
            if cds.is_null() {
                return LRESULT(0);
            }
            let dw = (*cds).dwData;
            if dw == 1 {
                on_notify_icon(shared, h, w, cds)
            } else if dw == 3 {
                on_icon_rect(shared, h, w, cds)
            } else {
                LRESULT(forward_copy_data(explorer_tray(h).unwrap_or_default(), w, cds))
            }
        }
        WM_TIMER => {
            if w.0 == KEEP_TIMER {
                keep_first(shared);
            } else if w.0 == RECOLLECT_TIMER {
                let _ = KillTimer(h, RECOLLECT_TIMER);
                keep_first(shared);
                broadcast_taskbar_created(shared);
            }
            LRESULT(0)
        }
        WM_APP_ACTION | WM_APP_HOVER => drain_requests(shared),
        WM_POWERBROADCAST => {
            keep_first(shared);
            LRESULT(1)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            keep_first(shared);
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGING => {
            if l.0 != 0 {
                let pos = &mut *(l.0 as *mut WINDOWPOS);
                pos.flags &= !SWP_SHOWWINDOW;
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ if m == shared.taskbar_created => {
            // Our own broadcast comes back here. Only a TaskbarCreated that we
            // did not send within the last 3 s means Explorer restarted; its
            // new taskbar may have taken the icons for a moment, so ask the
            // apps once more shortly after reclaiming first. Without this guard
            // our own broadcast would re-broadcast in a 1.5 s feedback loop.
            let now = shared.started.elapsed().as_millis() as u64;
            let ours = now.saturating_sub(shared.broadcast_ms.load(Ordering::Acquire)) < 3000;
            if !ours {
                crate::log_info!("tray host: Explorer restarted; recollecting icons");
                keep_first(shared);
                unsafe {
                    let _ = SetTimer(h, RECOLLECT_TIMER, RECOLLECT_MS, None);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND | WM_SYSCOMMAND => {
            if let Some(shell) = explorer_tray(h) {
                forward_message(shell, m, w, l)
            } else {
                LRESULT(0)
            }
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

/// Handle to the running tray host. Cheap to keep on `App`; dropping stops the
/// host thread and restores Windows' own tray ownership.
pub struct TrayHost {
    shared: Arc<HostShared>,
    join: Option<JoinHandle<()>>,
    alive: Arc<AtomicBool>,
}

unsafe impl Send for TrayHost {}
unsafe impl Sync for TrayHost {}

impl TrayHost {
    /// Starts the hidden `Shell_TrayWnd` host on its own thread. Returns `None`
    /// if the window or thread could not be created (the caller then falls back
    /// to the registry tray list).
    pub fn start() -> Option<Self> {
        if !HOST_PTR.load(Ordering::Acquire).is_null() {
            return None;
        }
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let shared = Arc::new(HostShared {
            state: Mutex::new(State::default()),
            pending: Mutex::new(VecDeque::new()),
            hwnd: AtomicIsize::new(0),
            thread_id: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            taskbar_created,
            our_pid: std::process::id(),
            started: std::time::Instant::now(),
            broadcast_ms: AtomicU64::new(0),
        });
        let alive = Arc::new(AtomicBool::new(false));
        let th_shared = Arc::clone(&shared);
        let th_alive = Arc::clone(&alive);
        let join = std::thread::Builder::new()
            .name("glasshome-tray-host".into())
            .spawn(move || {
                run_host(th_shared, th_alive);
            })
            .ok()?;
        // Wait briefly for the host window to be created and the broadcast
        // queued; the thread itself then runs the message loop until dropped.
        let deadline = std::time::Instant::now() + Duration::from_millis(1200);
        while std::time::Instant::now() < deadline {
            if alive.load(Ordering::Acquire) {
                break;
            }
            if join.is_finished() {
                let _ = join.join();
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !alive.load(Ordering::Acquire) {
            let _ = join.join();
            return None;
        }
        Some(Self {
            shared,
            join: Some(join),
            alive,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Current live app icons (newest state copy, hidden/own icons removed),
    /// ordered by arrival like a freshly rebuilt tray.
    pub fn snapshot(&self) -> Vec<HostTrayIcon> {
        let Ok(st) = self.shared.state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<HostTrayIcon> = st
            .icons
            .iter()
            .filter(|i| !i.hidden && !i.exe.to_ascii_lowercase().ends_with("\\glasshome.exe"))
            .map(|i| i.public())
            .collect();
        out.sort_by_key(|i| i.added);
        out
    }

    pub fn version(&self) -> u64 {
        self.shared.state.lock().map(|s| s.version).unwrap_or(0)
    }

    /// Tells the host where the tray entry is on screen. `Shell_NotifyIconGetRect`
    /// answers with this rect for icons hosted here, so apps anchor tooltips
    /// and menus near the bar rather than at Explorer's hidden taskbar.
    pub fn set_anchor(&self, rect: RECT) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.anchor = rect;
        }
    }

    /// Sends an app callback (left/right/middle/double…) on the host thread so
    /// the caller's UI thread never blocks on a cross-process send. `at` is the
    /// pointer position in screen pixels; `cell` is the icon's screen rect.
    pub fn send(&self, key: &str, action: HostAction, at: POINT, cell: RECT) -> bool {
        let hwnd = HWND(self.shared.hwnd.load(Ordering::Acquire) as *mut c_void);
        if hwnd.0.is_null() {
            return false;
        }
        if let Ok(mut q) = self.shared.pending.lock() {
            q.push_back(HostRequest::Action {
                key: key.to_string(),
                action,
                at,
                cell,
            });
        } else {
            return false;
        }
        unsafe { PostMessageW(hwnd, WM_APP_ACTION, WPARAM(0), LPARAM(0)).is_ok() }
    }

    pub fn hover(&self, key: Option<&str>, at: POINT, cell: RECT) {
        let hwnd = HWND(self.shared.hwnd.load(Ordering::Acquire) as *mut c_void);
        if hwnd.0.is_null() {
            return;
        }
        if let Ok(mut q) = self.shared.pending.lock() {
            q.push_back(HostRequest::Hover {
                key: key.unwrap_or("").to_string(),
                at,
                cell,
            });
        }
        let _ = unsafe { PostMessageW(hwnd, WM_APP_HOVER, WPARAM(0), LPARAM(0)) };
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let tid = self.shared.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let hwnd = self.shared.hwnd.swap(0, Ordering::AcqRel);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(HWND(hwnd as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let cur = HOST_PTR.load(Ordering::Acquire);
        if std::ptr::eq(cur, Arc::as_ptr(&self.shared)) {
            HOST_PTR.store(ptr::null_mut(), Ordering::Release);
        }
    }
}

fn run_host(shared: Arc<HostShared>, alive: Arc<AtomicBool>) -> bool {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: win::module_instance(),
            lpszClassName: w!("Shell_TrayWnd"),
            ..Default::default()
        };
        let registered = RegisterClassW(&wc) != 0;
        if !registered {
            return false;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        };
        if let Some(shell) = other_tray_window(HWND::default()) {
            let _ = GetWindowRect(shell, &mut rect);
        }
        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("Shell_TrayWnd"),
            w!(""),
            WS_POPUP,
            rect.left,
            rect.top,
            (rect.right - rect.left).max(1),
            (rect.bottom - rect.top).max(1),
            None,
            None,
            win::module_instance(),
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = UnregisterClassW(w!("Shell_TrayWnd"), win::module_instance());
                return false;
            }
        };
        HOST_PTR.store(Arc::as_ptr(&shared) as *mut HostShared, Ordering::Release);
        shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
        shared
            .thread_id
            .store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::Release);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        if shared.taskbar_created != 0 {
            let _ = ChangeWindowMessageFilterEx(hwnd, shared.taskbar_created, MSGFLT_ALLOW, None);
        }
        keep_first(&shared);
        let _ = SetTimer(hwnd, KEEP_TIMER, 100, None);
        alive.store(true, Ordering::Release);
        crate::log_info!(
            "tray host: window={:?} taskbarCreated=0x{:X}",
            hwnd.0,
            shared.taskbar_created
        );
        broadcast_taskbar_created(&shared);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        alive.store(false, Ordering::Release);
        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        let _ = UnregisterClassW(w!("Shell_TrayWnd"), win::module_instance());
        shared.hwnd.store(0, Ordering::Release);
        true
    }
}

/// Testing helpers exposed for the unit tests below.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_struct_layout_matches_windows_copy_data() {
        assert_eq!(size_of::<NotifyIconData32>(), 956);
        assert_eq!(offset_of!(TrayNotifyData, nid), 8);
        assert_eq!(offset_of!(NotifyIconData32, sz_tip), 24);
        assert_eq!(offset_of!(NotifyIconData32, sz_info), 288);
        assert_eq!(offset_of!(NotifyIconData32, u_version), 800);
        assert_eq!(offset_of!(NotifyIconData32, sz_info_title), 804);
        assert_eq!(offset_of!(NotifyIconData32, guid_item), 936);
        assert_eq!(offset_of!(TrayNotifyData, nid) + offset_of!(NotifyIconData32, guid_item) + size_of::<GUID>(), 960);
        assert_eq!(size_of::<NotifyIconIdentifier32>(), 40);
    }

    #[test]
    fn callback_sequences_follow_notifyicon_versions() {
        assert_eq!(callback_sequence(HostAction::Right, 0), vec![0x200, 0x204, 0x205]);
        assert_eq!(
            callback_sequence(HostAction::Right, 3),
            vec![0x200, 0x204, 0x205, WM_CONTEXTMENU]
        );
        assert_eq!(
            callback_sequence(HostAction::Left, 4),
            vec![0x200, 0x201, 0x202, NIN_SELECT]
        );
        assert_eq!(
            callback_sequence(HostAction::Double, 0),
            vec![0x200, 0x201, 0x202, 0x203, 0x202]
        );
        assert_eq!(callback_sequence(HostAction::Middle, 4), vec![0x200, 0x207, 0x208]);
        assert_eq!(callback_sequence(HostAction::HoverIn, 4), vec![0x200]);
        assert_eq!(callback_sequence(HostAction::PopupOpen, 3), Vec::<u32>::new());
        assert_eq!(callback_sequence(HostAction::PopupOpen, 4), vec![NIN_POPUPOPEN]);
        assert_eq!(callback_sequence(HostAction::PopupClose, 4), vec![NIN_POPUPCLOSE]);
        assert_eq!(callback_sequence(HostAction::Open, 0), vec![0x201, 0x202]);
    }

    #[test]
    fn callback_encoding_uses_pointer_for_v4_and_id_for_older() {
        let at = POINT { x: 120, y: 340 };
        let (wp, lp) = encode_callback(4, 7, WM_CONTEXTMENU, at);
        assert_eq!(wp as u32, 120 | (340 << 16));
        assert_eq!((lp as usize as u32) & 0xFFFF, WM_CONTEXTMENU);
        assert_eq!(((lp as usize as u32) >> 16) & 0xFFFF, 7);
        let (wp, lp) = encode_callback(3, 7, WM_RBUTTONUP, at);
        assert_eq!(wp, 7);
        assert_eq!(lp, WM_RBUTTONUP as isize);
    }

    #[test]
    fn forward_result_prefers_explorer_and_accepts_live_windows() {
        assert_eq!(decide_forward_result(NIM_ADD, true, 1, false, true), 1);
        assert_eq!(decide_forward_result(NIM_ADD, true, 0, false, false), 0);
        assert_eq!(decide_forward_result(NIM_ADD, true, 0, false, true), 1);
        assert_eq!(decide_forward_result(NIM_MODIFY, true, 0, false, true), 0);
        assert_eq!(decide_forward_result(NIM_MODIFY, true, 0, true, true), 1);
        assert_eq!(decide_forward_result(NIM_DELETE, false, 0, true, false), 1);
        assert_eq!(decide_forward_result(NIM_DELETE, false, 0, false, false), 0);
        assert_eq!(decide_forward_result(NIM_ADD, false, 0, false, false), 1);
    }

    #[test]
    fn key_prefers_guid_and_falls_back_to_window_and_id() {
        let g = GUID {
            data1: 0x1122_3344,
            ..Default::default()
        };
        let k = key_of(HWND(0x1234 as *mut c_void), 9, &g);
        assert!(k.starts_with("guid:11223344"), "{k}");
        let k = key_of(HWND(0x1234 as *mut c_void), 9, &GUID::default());
        assert_eq!(k, "hwnd:1234:9");
    }

    #[test]
    fn version_updates_like_the_shell() {
        let mut icon = HostIcon {
            key: String::new(),
            hwnd: HWND::default(),
            uid: 1,
            callback: 0,
            version: 0,
            version_explicit: false,
            show_tip: false,
            hidden: false,
            tip: String::new(),
            exe: String::new(),
            pid: 0,
            image: None,
            image_version: 0,
            added: 0,
        };
        update_version(&mut icon, NIM_ADD, NIF_SHOWTIP, false, 0);
        assert_eq!(icon.version, 4);
        let mut icon2 = HostIcon { version_explicit: false, ..icon };
        icon2.version = 0;
        update_version(&mut icon2, NIM_SETVERSION, 0, true, 3);
        assert_eq!((icon2.version, icon2.version_explicit), (3, true));
        update_version(&mut icon2, NIM_ADD, 0, true, 0);
        assert_eq!(icon2.version, 3, "explicit version wins");
    }
}
