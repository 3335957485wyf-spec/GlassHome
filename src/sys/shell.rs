//! Recycle Bin operations through the shell (query, open, empty, recycle).

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn shell_query() -> Option<(u64, u64)> {
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    let hr = unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) };
    if hr.is_ok() {
        Some((info.i64NumItems.max(0) as u64, info.i64Size.max(0) as u64))
    } else {
        None
    }
}

/// `S-1-5-21-...` of the current user's token (resolved once).
fn user_sid() -> Option<&'static str> {
    use std::sync::OnceLock;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    static SID: OnceLock<Option<String>> = OnceLock::new();
    SID.get_or_init(|| unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        if len == 0 {
            let _ = windows::Win32::Foundation::CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            len,
            &mut len,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = user.User.Sid;
        if sid.is_invalid() {
            return None;
        }
        let rev = *sid.0.cast::<u8>();
        let count = *sid.0.cast::<u8>().add(1) as usize;
        if count > 15 {
            return None;
        }
        let authority = std::slice::from_raw_parts(sid.0.cast::<u8>().add(2), 6);
        let mut auth: u64 = 0;
        for b in authority {
            auth = (auth << 8) | *b as u64;
        }
        let mut out = format!("S-{rev}-{auth}");
        let subs = std::slice::from_raw_parts(sid.0.cast::<u8>().add(8) as *const u32, count);
        for sub in subs {
            out.push('-');
            out.push_str(&sub.to_string());
        }
        Some(out)
    })
    .as_deref()
}

/// Folders that hold the current user's recycle bin entries, one per drive.
pub fn bin_dirs() -> Vec<PathBuf> {
    let Some(sid) = user_sid() else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for letter in b'A'..=b'Z' {
        let bin = PathBuf::from(format!("{}:\\$Recycle.Bin", letter as char)).join(sid);
        if bin.is_dir() {
            dirs.push(bin);
        }
    }
    dirs
}

/// Cheap fingerprint of the bin folders: changes whenever entries are added
/// or removed, so the watcher can skip expensive rescans while nothing moves.
pub fn bin_stamp(dirs: &[PathBuf]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for d in dirs {
        if let Ok(t) = std::fs::metadata(d).and_then(|m| m.modified()) {
            if let Ok(dur) = t.duration_since(std::time::UNIX_EPOCH) {
                h ^= dur.as_nanos() as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    h
}

fn fast_count_in(dirs: &[PathBuf]) -> Option<(u64, u64)> {
    use std::collections::HashMap;
    let mut count = 0u64;
    let mut total = 0u64;
    let mut any_dir = false;
    for bin in dirs {
        let Ok(rd) = std::fs::read_dir(bin) else {
            continue;
        };
        any_dir = true;
        // $I files carry the original size; $R files carry the payload. Shell
        // counts only entries where both exist (orphaned $I files are ignored).
        let mut meta: HashMap<String, PathBuf> = HashMap::new();
        let mut payload: Vec<String> = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if let Some(rest) = lower.strip_prefix("$i") {
                meta.insert(rest.to_string(), entry.path());
            } else if let Some(rest) = lower.strip_prefix("$r") {
                payload.push(rest.to_string());
            }
        }
        for suffix in payload {
            let Some(path) = meta.get(&suffix) else {
                continue;
            };
            count += 1;
            if let Ok(mut f) = std::fs::File::open(path) {
                use std::io::Read;
                let mut head = [0u8; 16];
                if f.read_exact(&mut head).is_ok() {
                    total += u64::from_le_bytes(head[8..16].try_into().unwrap_or([0; 8]));
                }
            }
        }
    }
    if any_dir && count > 0 {
        Some((count, total))
    } else {
        None
    }
}

/// Fast count for known bin folders; falls back to the shell when empty or
/// when the folder layout is not the modern one.
pub fn query_in(dirs: &[PathBuf]) -> Option<(u64, u64)> {
    fast_count_in(dirs).or_else(shell_query)
}

/// Opens a file / protocol / executable through the shell.
pub fn shell_open(file: &str, args: Option<&str>) {
    let file_w = crate::sys::to_wide(file);
    let args_w = args.map(crate::sys::to_wide);
    unsafe {
        let r = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file_w.as_ptr()),
            args_w
                .as_ref()
                .map(|a| PCWSTR(a.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as isize <= 32 {
            crate::log_info!("shell_open failed ({:?}) for {}", r.0 as isize, file);
        }
    }
}

/// Launches an executable / shortcut elevated via the UAC "runas" verb.
pub fn shell_open_elevated(file: &str) -> bool {
    let file_w = crate::sys::to_wide(file);
    let ok = unsafe {
        let r = ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(file_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        r.0 as isize > 32
    };
    if !ok {
        crate::log_info!("shell_open_elevated failed for {file}");
    }
    ok
}

/// Opens the Recycle Bin in Explorer.
pub fn open_bin() {
    shell_open("explorer.exe", Some("shell:RecycleBinFolder"));
}

/// Launches a dock target: a file path / `.lnk`, a `shell:` or `::{CLSID}`
/// namespace target (routed through Explorer), or a protocol such as
/// `ms-settings:`.
pub fn launch_target(target: &str) -> bool {
    let t = target.trim();
    if t.is_empty() {
        return false;
    }
    if t.starts_with("shell:") || t.starts_with("::{") {
        shell_open("explorer.exe", Some(t));
    } else {
        shell_open(t, None);
    }
    true
}

/// Asks the shell to empty the Recycle Bin (blocking; call from a worker thread).
pub fn empty_blocking() -> bool {
    const FLAGS: u32 = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), FLAGS).is_ok() }
}

/// Sends files/folders to the Recycle Bin with Undo support (blocking).
pub fn recycle_blocking(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    unsafe {
        let mut op = SHFILEOPSTRUCTW {
            hwnd: HWND::default(),
            wFunc: FO_DELETE,
            pFrom: PCWSTR(list.as_ptr()),
            pTo: PCWSTR::null(),
            fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0)
                as u16,
            ..Default::default()
        };
        SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_returns_sane_numbers() {
        let dirs = bin_dirs();
        println!("bin query = {:?}", query_in(&dirs));
        if let Some((count, size)) = query_in(&dirs) {
            // Sanity only: any real bin satisfies these invariants.
            if count == 0 {
                assert_eq!(size, 0);
            }
        }
    }
}
