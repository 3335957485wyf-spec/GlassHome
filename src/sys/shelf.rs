//! What lies on the desktop (the user's and the public one), for the
//! organizer widgets: each file and folder with its kind and its icon.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tiny_skia::Pixmap;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{BOOL, FILETIME, HANDLE, HGLOBAL, HWND, LPARAM};
use windows::Win32::Globalization::{
    CompareStringEx, CSTR_GREATER_THAN, CSTR_LESS_THAN, NORM_IGNORECASE, SORT_DIGITSASNUMBERS,
};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindFirstFileW, FindNextFileW, GetFileAttributesExW, GetFileExInfoStandard,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{
    DragQueryFileW, FileOpenDialog, IFileOpenDialog, IShellItem, IShellLinkW, SHCreateItemFromParsingName,
    ShellLink,
    SHFileOperationW, SHGetKnownFolderPath, ShellExecuteExW, ShellExecuteW, DROPFILES, FO_COPY,
    FO_DELETE, FO_MOVE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOLDERID_Desktop,
    FOF_RENAMEONCOLLISION, FOLDERID_PublicDesktop, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, HDROP, KF_FLAG_DEFAULT,
    SEE_MASK_INVOKEIDLIST,
    SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::sys::{appicon, to_wide};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShelfKind {
    App,
    Document,
    Picture,
    Folder,
    Archive,
    #[default]
    Other,
}

/// What a user added to an organizer: an app (its shortcut, or
/// `shell:AppsFolder\<id>`) or a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfPin {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct ShelfItem {
    /// As the desktop shows it (no `.lnk`, `.url`).
    pub name: String,
    pub path: String,
    /// Added to an organizer, not on the desktop.
    pub pinned: bool,
    pub kind: ShelfKind,
    /// FILETIME ticks.
    pub modified: i64,
    /// File size in bytes (0 for folders / shell namespace entries).
    pub size: u64,
    /// Null until read.
    pub icon: Option<Arc<Pixmap>>,
    /// True when `icon` is a shell thumbnail rather than an icon.
    pub thumbnail: bool,
}

/// The kind of a desktop entry, by what it is and its extension.
pub fn shelf_kind_of(name: &str, folder: bool) -> ShelfKind {
    if folder {
        return ShelfKind::Folder;
    }
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    const APPS: &[&str] = &["lnk", "url", "exe", "appref-ms", "website", "msc"];
    const PICTURES: &[&str] = &[
        "jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "heif", "tif", "tiff", "svg", "ico",
        "raw", "avif",
    ];
    const ARCHIVES: &[&str] = &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso", "cab"];
    const DOCUMENTS: &[&str] = &[
        "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pdf", "txt", "md", "rtf", "csv", "wps", "et",
        "dps", "odt", "ods", "odp", "pages", "numbers", "key", "epub", "xmind",
    ];
    if APPS.contains(&ext) {
        ShelfKind::App
    } else if PICTURES.contains(&ext) {
        ShelfKind::Picture
    } else if ARCHIVES.contains(&ext) {
        ShelfKind::Archive
    } else if DOCUMENTS.contains(&ext) {
        ShelfKind::Document
    } else {
        ShelfKind::Other
    }
}

/// The name a desktop entry shows: shortcuts drop their `.lnk` / `.url`.
fn display_name(file_name: &str, folder: bool) -> &str {
    if folder {
        return file_name;
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        &file_name[..file_name.len() - 4]
    } else {
        file_name
    }
}

/// Canonical lookup key of a selected folder (slash-normalized, lower case,
/// no trailing separator).
pub fn folder_key(folder: &str) -> String {
    folder
        .trim()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

/// The folders that make up the desktop: the user's, then the public one.
pub fn desktop_dirs() -> Vec<String> {
    let mut out = Vec::new();
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        if let Some(p) = known_folder(id) {
            if Path::new(&p).is_dir() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn known_folder(id: &windows::core::GUID) -> Option<String> {
    unsafe {
        let pw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE(std::ptr::null_mut())).ok()?;
        let s = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.0 as *const c_void));
        (!s.is_empty()).then_some(s)
    }
}

/// The desktop's entries (both folders by default), by name as Explorer would
/// show them: no hidden or system files (`desktop.ini`), earlier entries
/// taking precedence for the same name.
///
/// Then the organizer's pins, once each: an app by its AppsFolder id, or a
/// file while it is still there.
///
/// Each item's icon is loaded at `icon_px` physical pixels (skipped when 0).
/// The caller may be a worker thread, so COM is initialised here when needed.
pub fn read_desktop_items(pins: &[ShelfPin], icon_px: u32) -> Vec<ShelfItem> {
    read_items(&desktop_dirs(), pins, icon_px)
}

/// Reads the entries of one chosen folder (plus the organizer's pins).
pub fn read_folder_items(folder: &str, pins: &[ShelfPin], icon_px: u32) -> Vec<ShelfItem> {
    read_items(&[folder.to_string()], pins, icon_px)
}

/// Reads `dirs` as a file organizer's source list, then appends the pins and
/// loads each entry's icon (or thumbnail for pictures).
pub fn read_items(dirs: &[String], pins: &[ShelfPin], icon_px: u32) -> Vec<ShelfItem> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut out = enumerate_dirs(dirs);
    append_pins(&mut out, pins);
    if icon_px > 0 {
        for it in &mut out {
            if it.kind == ShelfKind::Picture && !it.path.to_ascii_lowercase().starts_with("shell:")
            {
                if let Some(pm) = appicon::load_thumbnail(&it.path, icon_px) {
                    it.icon = Some(Arc::new(pm));
                    it.thumbnail = true;
                    continue;
                }
            }
            if let Some(pm) = appicon::load_icon_sized(&it.path, icon_px) {
                it.icon = Some(Arc::new(pm));
            }
        }
    }
    if com.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
    out
}

fn enumerate_dirs(dirs: &[String]) -> Vec<ShelfItem> {
    let mut out: Vec<ShelfItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for dir in dirs {
        if dir.is_empty() {
            continue;
        }
        let pattern = to_wide(&format!("{dir}\\*"));
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = (unsafe { FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut fd) }) else {
            continue;
        };
        loop {
            let file_name = wide_string(&fd.cFileName);
            let attrs = fd.dwFileAttributes;
            let hidden = attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0;
            let skip = file_name.is_empty()
                || file_name == "."
                || file_name == ".."
                || hidden
                || file_name.eq_ignore_ascii_case("desktop.ini");
            if !skip {
                let folder = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                let name = display_name(&file_name, folder).to_string();
                let mut key = name.to_ascii_lowercase();
                if folder {
                    key.push('/');
                }
                if seen.insert(key) {
                    out.push(ShelfItem {
                        name,
                        path: format!("{dir}\\{file_name}"),
                        pinned: false,
                        kind: shelf_kind_of(&file_name, folder),
                        modified: filetime_ticks(&fd.ftLastWriteTime),
                        size: if folder {
                            0
                        } else {
                            ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64
                        },
                        icon: None,
                        thumbnail: false,
                    });
                }
            }
            if unsafe { FindNextFileW(h, &mut fd) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = FindClose(h);
        }
    }
    out.sort_by(|a, b| compare_names(&a.name, &b.name));
    out
}

fn append_pins(out: &mut Vec<ShelfItem>, pins: &[ShelfPin]) {
    let mut seen: HashSet<String> = out.iter().map(|it| it.path.to_ascii_lowercase()).collect();
    for pin in pins {
        if pin.path.is_empty() || !seen.insert(pin.path.to_ascii_lowercase()) {
            continue;
        }
        let file = pin.path.rsplit(['\\', '/']).next().unwrap_or(&pin.path);
        let mut it = ShelfItem {
            path: pin.path.clone(),
            pinned: true,
            ..Default::default()
        };
        if pin.path.to_ascii_lowercase().starts_with("shell:") {
            it.kind = ShelfKind::App;
        } else {
            let wide = to_wide(&pin.path);
            let mut fa = WIN32_FILE_ATTRIBUTE_DATA::default();
            let ok = unsafe {
                GetFileAttributesExW(
                    PCWSTR(wide.as_ptr()),
                    GetFileExInfoStandard,
                    &mut fa as *mut WIN32_FILE_ATTRIBUTE_DATA as *mut c_void,
                )
            };
            if ok.is_err() {
                continue; // gone: shown again if it comes back
            }
            let folder = fa.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            it.kind = shelf_kind_of(file, folder);
            it.modified = filetime_ticks(&fa.ftLastWriteTime);
            it.size = if folder {
                0
            } else {
                ((fa.nFileSizeHigh as u64) << 32) | fa.nFileSizeLow as u64
            };
        }
        it.name = if pin.name.is_empty() {
            display_name(file, false).to_string()
        } else {
            pin.name.clone()
        };
        out.push(it);
    }
}

fn wide_string(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn filetime_ticks(ft: &FILETIME) -> i64 {
    (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64) as i64
}

fn compare_names(a: &str, b: &str) -> Ordering {
    let wa: Vec<u16> = a.encode_utf16().collect();
    let wb: Vec<u16> = b.encode_utf16().collect();
    let r = unsafe {
        CompareStringEx(
            PCWSTR::null(),
            NORM_IGNORECASE | SORT_DIGITSASNUMBERS,
            &wa,
            &wb,
            None,
            None,
            LPARAM(0),
        )
    };
    if r == CSTR_LESS_THAN {
        Ordering::Less
    } else if r == CSTR_GREATER_THAN {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// Opens a desktop item (a file, a shortcut or a shell id such as
/// `shell:AppsFolder\...`) with its default action.
pub fn open_item(path: &str) {
    let file = to_wide(path);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Shows the native open dialog (multi-select, files only) and returns the
/// chosen paths; empty when cancelled or on failure. Used by the desktop
/// organizers' "add tile" click to pick files and apps to pin.
pub fn pick_files(owner: HWND) -> Vec<String> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut out = Vec::new();
    unsafe {
        if let Ok(dialog) =
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        {
            let opts = dialog.GetOptions().unwrap_or_default();
            let _ = dialog.SetOptions(
                opts | FOS_ALLOWMULTISELECT
                    | FOS_FILEMUSTEXIST
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST,
            );
            let title = to_wide("选择文件");
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
            if dialog.Show(owner).is_ok() {
                if let Ok(results) = dialog.GetResults() {
                    let count = results.GetCount().unwrap_or(0);
                    for i in 0..count {
                        let Ok(item) = results.GetItemAt(i) else {
                            continue;
                        };
                        let Ok(pw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                            continue;
                        };
                        let s = pw.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(pw.0 as *const c_void));
                        if !s.is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
        }
    }
    if com.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
    out
}

/// Shows a file in its Explorer folder, selected.
pub fn reveal_item(path: &str) {
    let exe = to_wide("explorer.exe");
    let args = to_wide(&format!("/select,\"{path}\""));
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Shows the native folder picker; returns the chosen folder path.
pub fn choose_folder(owner: HWND, start: &str) -> Option<String> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut out = None;
    unsafe {
        if let Ok(dialog) =
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        {
            let opts = dialog.GetOptions().unwrap_or_default();
            let _ = dialog.SetOptions(
                opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
            );
            let title = to_wide("选择文件夹");
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
            if !start.is_empty() && Path::new(start).is_dir() {
                let wide = to_wide(start);
                if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                    PCWSTR(wide.as_ptr()),
                    None::<&windows::Win32::System::Com::IBindCtx>,
                ) {
                    let _ = dialog.SetFolder(&folder);
                }
            }
            if dialog.Show(owner).is_ok() {
                if let Ok(item) = dialog.GetResult() {
                    if let Ok(pw) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                        let s = pw.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(pw.0 as *const c_void));
                        if !s.is_empty() {
                            out = Some(s);
                        }
                    }
                }
            }
        }
    }
    if com.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
    out
}

fn alloc_clipboard(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// Puts file paths on the clipboard as CF_HDROP (`cut` marks them for a move).
pub fn copy_paths_to_clipboard(owner: HWND, paths: &[String], cut: bool) -> bool {
    let paths: Vec<&String> = paths.iter().filter(|p| !p.trim().is_empty()).collect();
    if paths.is_empty() {
        return false;
    }
    let header = std::mem::size_of::<DROPFILES>();
    let mut list: Vec<u16> = Vec::new();
    for p in &paths {
        list.extend(p.encode_utf16());
        list.push(0);
    }
    list.push(0);
    let mut bytes = vec![0u8; header + list.len() * 2];
    let df = DROPFILES {
        pFiles: header as u32,
        fWide: BOOL(1),
        ..Default::default()
    };
    unsafe {
        std::ptr::write_unaligned(bytes.as_mut_ptr() as *mut DROPFILES, df);
        std::ptr::copy_nonoverlapping(
            list.as_ptr() as *const u8,
            bytes.as_mut_ptr().add(header),
            list.len() * 2,
        );
    }
    unsafe {
        if OpenClipboard(owner).is_err() {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard().is_ok() {
            if let Some(h) = alloc_clipboard(&bytes) {
                if SetClipboardData(CF_HDROP.0 as u32, HANDLE(h.0)).is_ok() {
                    ok = true;
                }
            }
            let name = to_wide("Preferred DropEffect");
            let fmt = RegisterClipboardFormatW(PCWSTR(name.as_ptr()));
            if fmt != 0 {
                let effect: u32 = if cut { 2 } else { 1 }; // DROPEFFECT_MOVE / COPY
                if let Some(h) = alloc_clipboard(&effect.to_le_bytes()) {
                    let _ = SetClipboardData(fmt, HANDLE(h.0));
                }
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Reads the file list currently on the clipboard (CF_HDROP).
pub fn clipboard_paths() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return out;
        }
        if let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) {
            let drop = HDROP(h.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(drop, i, None) as usize;
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len + 1];
                let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                if n > 0 {
                    out.push(String::from_utf16_lossy(&buf[..n]));
                }
            }
        }
        let _ = CloseClipboard();
    }
    out
}

fn clipboard_is_cut() -> bool {
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return false;
        }
        let mut cut = false;
        let name = to_wide("Preferred DropEffect");
        let fmt = RegisterClipboardFormatW(PCWSTR(name.as_ptr()));
        if fmt != 0 {
            if let Ok(h) = GetClipboardData(fmt) {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                if !p.is_null() {
                    cut = std::ptr::read_unaligned(p) & 2 != 0;
                    let _ = GlobalUnlock(HGLOBAL(h.0));
                }
            }
        }
        let _ = CloseClipboard();
        cut
    }
}

fn double_null(paths: &[String]) -> Vec<u16> {
    let mut v = Vec::new();
    for p in paths {
        v.extend(p.encode_utf16());
        v.push(0);
    }
    v.push(0);
    v
}

fn shell_file_op(owner: HWND, op: u32, from: &[String], to: &str, undo: bool) -> bool {
    if from.is_empty() {
        return false;
    }
    let mut src = double_null(from);
    let dst = if to.is_empty() {
        Vec::new()
    } else {
        let dir = if to.ends_with(['\\', '/']) {
            to.to_string()
        } else {
            format!("{to}\\")
        };
        let mut v: Vec<u16> = dir.encode_utf16().collect();
        v.push(0);
        v.push(0);
        v
    };
    let mut flags = FOF_NOCONFIRMATION | FOF_NOERRORUI;
    if op != FO_DELETE {
        flags |= FOF_RENAMEONCOLLISION;
    }
    if undo {
        flags |= FOF_ALLOWUNDO;
    }
    let mut fs = SHFILEOPSTRUCTW {
        hwnd: owner,
        wFunc: op,
        pFrom: PCWSTR(src.as_mut_ptr()),
        pTo: if dst.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(dst.as_ptr())
        },
        fFlags: flags.0 as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut fs) };
    if rc != 0 {
        crate::log_info!("shell file operation failed: code {rc}");
    }
    rc == 0
}

/// Sends files to the recycle bin.
pub fn delete_to_recycle_bin(owner: HWND, paths: &[String]) -> bool {
    shell_file_op(owner, FO_DELETE, paths, "", true)
}

/// Pastes clipboard files into `folder` (copy, or move when cut).
pub fn paste_clipboard_into(owner: HWND, folder: &str) -> bool {
    let paths = clipboard_paths();
    if paths.is_empty() || folder.trim().is_empty() {
        return false;
    }
    let cut = clipboard_is_cut();
    let op = if cut { FO_MOVE } else { FO_COPY };
    shell_file_op(owner, op, &paths, folder, true)
}

pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
    unsafe {
        if OpenClipboard(owner).is_err() {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard().is_ok() {
            if let Some(h) = alloc_clipboard(&bytes) {
                ok = SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(h.0)).is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Opens a text file in Notepad.
pub fn open_in_notepad(path: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("notepad.exe")
        .arg(path)
        .creation_flags(0x0800_0000)
        .spawn();
}

/// Opens the Windows "Open with" picker for `path`.
pub fn open_with_dialog(path: &str) {
    let file = to_wide(path);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("openas"),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn unique_dest(dir: &Path, stem: &str, ext: &str) -> std::path::PathBuf {
    let mut name = format!("{stem}.{ext}");
    let mut cand = dir.join(&name);
    let mut n = 2;
    while cand.exists() {
        name = format!("{stem} ({n}).{ext}");
        cand = dir.join(&name);
        n += 1;
    }
    cand
}

/// Leaves a `.lnk` shortcut next to `path`.
pub fn create_shortcut(path: &str) -> bool {
    let src = Path::new(path);
    let Some(parent) = src.parent() else {
        return false;
    };
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Shortcut");
    let dest = unique_dest(parent, &format!("{stem} - 快捷方式"), "lnk");
    let dest_s = dest.to_string_lossy().to_string();
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let ok = unsafe {
        if let Ok(link) =
            CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER)
        {
            let wide_src = to_wide(path);
            let wide_dst = to_wide(&dest_s);
            let _ = link.SetPath(PCWSTR(wide_src.as_ptr()));
            if let Some(dir) = parent.to_str() {
                let wide_dir = to_wide(dir);
                let _ = link.SetWorkingDirectory(PCWSTR(wide_dir.as_ptr()));
            }
            if let Ok(pf) = link.cast::<IPersistFile>() {
                pf.Save(PCWSTR(wide_dst.as_ptr()), true).is_ok()
            } else {
                false
            }
        } else {
            false
        }
    };
    if com.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
    ok
}

/// Compresses selected files with Windows' built-in bsdtar (`zip` / `tar.gz`).
pub fn compress_paths(paths: &[String], format: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let paths: Vec<&String> = paths.iter().filter(|p| !p.trim().is_empty()).collect();
    if paths.is_empty() {
        return false;
    }
    let Some(first_parent) = Path::new(paths[0].as_str()).parent() else {
        return false;
    };
    let stem = Path::new(paths[0].as_str())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let ext = match format {
        "tar.gz" => "tar.gz",
        _ => "zip",
    };
    let dest = unique_dest(first_parent, stem, ext);
    let same_parent = paths.iter().all(|p| {
        Path::new(p.as_str()).parent() == Some(first_parent)
    });
    let mut cmd = std::process::Command::new("tar.exe");
    cmd.arg("-a").arg("-c").arg("-f").arg(&dest);
    if same_parent {
        cmd.arg("-C").arg(first_parent);
        for p in &paths {
            if let Some(name) = Path::new(p.as_str()).file_name() {
                cmd.arg(name);
            }
        }
    } else {
        for p in &paths {
            cmd.arg(p.as_str());
        }
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Moves files into the user's desktop folder.
pub fn move_to_desktop(owner: HWND, paths: &[String]) -> bool {
    let Some(desktop) = desktop_dirs().into_iter().next() else {
        return false;
    };
    let movable: Vec<String> = paths
        .iter()
        .filter(|p| {
            let parent = Path::new(p.as_str()).parent().and_then(|x| x.to_str()).unwrap_or("");
            !parent.eq_ignore_ascii_case(&desktop)
        })
        .cloned()
        .collect();
    if movable.is_empty() {
        return false;
    }
    shell_file_op(owner, FO_MOVE, &movable, &desktop, true)
}

/// Opens a terminal in `dir`.
pub fn open_terminal(dir: &str) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.current_dir(dir).args(["/C", "start", "", "cmd.exe"]).creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.spawn();
}

/// Opens the shell "Properties" dialog for a file/folder.
pub fn show_properties(owner: HWND, path: &str) {
    let verb = to_wide("properties");
    let file = to_wide(path);
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            hwnd: owner,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(shelf_kind_of("Chrome.lnk", false), ShelfKind::App);
        assert_eq!(shelf_kind_of("photo.JPG", false), ShelfKind::Picture);
        assert_eq!(shelf_kind_of("report.docx", false), ShelfKind::Document);
        assert_eq!(shelf_kind_of("pack.zip", false), ShelfKind::Archive);
        assert_eq!(shelf_kind_of("Projects", true), ShelfKind::Folder);
        assert_eq!(shelf_kind_of("notes.xyz", false), ShelfKind::Other);
        // The lists follow Atrium's desktop shelf.
        assert_eq!(shelf_kind_of("site.website", false), ShelfKind::App);
        assert_eq!(shelf_kind_of("console.msc", false), ShelfKind::App);
        assert_eq!(shelf_kind_of("phone.heic", false), ShelfKind::Picture);
        assert_eq!(shelf_kind_of("photo.heif", false), ShelfKind::Picture);
        assert_eq!(shelf_kind_of("scan.avif", false), ShelfKind::Picture);
        assert_eq!(shelf_kind_of("book.epub", false), ShelfKind::Document);
        assert_eq!(shelf_kind_of("map.xmind", false), ShelfKind::Document);
        assert_eq!(shelf_kind_of("sheet.et", false), ShelfKind::Document);
        assert_eq!(shelf_kind_of("slides.dps", false), ShelfKind::Document);
        assert_eq!(shelf_kind_of("README", false), ShelfKind::Other);
    }

    #[test]
    fn shortcut_names_drop_their_extension() {
        assert_eq!(display_name("Chrome.lnk", false), "Chrome");
        assert_eq!(display_name("Site.URL", false), "Site");
        assert_eq!(display_name("photo.jpg", false), "photo.jpg");
        assert_eq!(display_name("Projects.lnk", true), "Projects.lnk");
        assert_eq!(display_name(".lnk", false), "");
        assert_eq!(display_name("数据", false), "数据");
        assert_eq!(display_name("报告.docx", false), "报告.docx");
    }

    #[test]
    fn desktop_dirs_are_existing_folders() {
        for d in desktop_dirs() {
            assert!(Path::new(&d).is_dir(), "{d} is not a folder");
        }
    }

    #[test]
    fn reading_the_desktops_without_icons_is_safe() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let items = read_desktop_items(&[], 0);
        let mut seen = HashSet::new();
        for it in &items {
            assert!(!it.name.is_empty());
            assert!(!it.pinned);
            assert!(it.icon.is_none());
            assert!(seen.insert(it.path.to_ascii_lowercase()), "duplicate {}", it.path);
            assert!(!it.path.to_ascii_lowercase().ends_with("desktop.ini"));
        }
    }

    #[test]
    fn pins_are_appended_once_and_missing_files_are_dropped() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pin = ShelfPin {
            path: "shell:AppsFolder\\Example.Test_123!App".into(),
            name: "Example".into(),
        };
        let items = read_desktop_items(std::slice::from_ref(&pin), 0);
        let last = items.last().expect("at least the pin");
        assert_eq!(last.name, "Example");
        assert_eq!(last.path, pin.path);
        assert_eq!(last.kind, ShelfKind::App);
        assert!(last.pinned);
        assert!(last.icon.is_none());

        let twice = read_desktop_items(&[pin.clone(), pin], 0);
        assert_eq!(twice.iter().filter(|it| it.pinned).count(), 1);

        let gone = ShelfPin {
            path: "C:\\recycleglass-no-such-dir-7d1f\\nope.txt".into(),
            name: String::new(),
        };
        let items = read_desktop_items(&[gone], 0);
        assert!(!items.iter().any(|it| it.pinned));
    }

    #[test]
    fn desktop_items_are_sorted_by_name() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let items = read_desktop_items(&[], 0);
        for pair in items.windows(2) {
            assert_ne!(
                compare_names(&pair[0].name, &pair[1].name),
                Ordering::Greater,
                "{} sorts after {}",
                pair[0].name,
                pair[1].name
            );
        }
    }
}
