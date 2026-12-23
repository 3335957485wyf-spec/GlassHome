//! Real application icons for the dock + the native "add app" picker.
//!
//! Icons are pulled from the shell's jumbo image list (256 px, extracted from
//! the `.exe` / `.lnk` itself), so dock items look exactly like they do on the
//! taskbar and start menu.

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;

use tiny_skia::{IntSize, Pixmap};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use crate::sys::to_wide;

const RECYCLE_CLSID: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
const THIS_PC_CLSID: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// Stock shell icons for the built-in dock targets.
fn stock_icon(target: &str) -> Option<SHSTOCKICONID> {
    match target {
        "shell:RecycleBinFolder" | RECYCLE_CLSID => Some(SIID_RECYCLER),
        "shell:MyComputerFolder" | THIS_PC_CLSID => Some(SIID_DESKTOPPC),
        "ms-settings:" => Some(SIID_SETTINGS),
        _ => None,
    }
}

const MAIN_SEP: char = std::path::MAIN_SEPARATOR;

/// System image-list index for a filesystem path (`.exe`, `.lnk`, …).
fn path_image_index(path: &str) -> Option<i32> {
    let wide = to_wide(path);
    let mut sh = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut sh),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        )
    };
    (ok != 0).then_some(sh.iIcon)
}

/// System image-list index of a dock target (file, `.lnk`, shell namespace or
/// protocol), resolved through the shell the same way Explorer does.
fn sys_image_index(target: &str) -> Option<i32> {
    if target.starts_with("rg:") || target.starts_with("http:") || target.starts_with("https:") {
        return None;
    }
    // The Settings app's own executable icon is richer than its stock entry.
    if target == "ms-settings:" {
        if let Ok(root) = std::env::var("SystemRoot") {
            let exe = format!("{root}{}ImmersiveControlPanel{}SystemSettings.exe", MAIN_SEP, MAIN_SEP);
            if let Some(idx) = path_image_index(&exe) {
                return Some(idx);
            }
        }
    }
    if let Some(siid) = stock_icon(target) {
        let mut info = SHSTOCKICONINFO {
            cbSize: size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if unsafe { SHGetStockIconInfo(siid, SHGSI_SYSICONINDEX, &mut info) }.is_ok() {
            return Some(info.iSysImageIndex);
        }
    }
    if !target.starts_with("::{") && !target.starts_with("shell:") {
        if let Some(idx) = path_image_index(target) {
            return Some(idx);
        }
    }
    let wide = to_wide(target);
    // shell namespace target: resolve it to a PIDL and ask again
    let mut pidl: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();
    let parsed = unsafe {
        SHParseDisplayName(
            PCWSTR(wide.as_ptr()),
            None::<&windows::Win32::System::Com::IBindCtx>,
            &mut pidl,
            0,
            None,
        )
    };
    if parsed.is_ok() && !pidl.is_null() {
        let mut sh = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(pidl as *const u16),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut sh),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_PIDL | SHGFI_SYSICONINDEX,
            )
        };
        unsafe {
            ILFree(Some(pidl as *const _));
        }
        if ok != 0 {
            return Some(sh.iIcon);
        }
    }
    None
}

/// Extracts the 256 px application icon for a dock target.
pub fn load_icon(target: &str) -> Option<Pixmap> {
    let index = sys_image_index(target)?;
    let list: IImageList = unsafe {
        SHGetImageList(SHIL_JUMBO as i32)
            .or_else(|_| SHGetImageList(SHIL_EXTRALARGE as i32))
            .ok()?
    };
    let hicon: HICON = unsafe { list.GetIcon(index, ILD_TRANSPARENT.0).ok()? };
    let pix = hicon_to_pixmap(hicon);
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    pix
}

/// Extracts an application icon at a size close to `px` physical pixels: the
/// smallest system image list covering it (16 / 32 / 48 / 256 px), falling
/// back to the nearest list that is available. The returned pixmap is the
/// icon as that list holds it.
pub fn load_icon_sized(target: &str, px: u32) -> Option<Pixmap> {
    let index = sys_image_index(target)?;
    let lists: [u32; 4] = if px <= 16 {
        [SHIL_SMALL, SHIL_LARGE, SHIL_EXTRALARGE, SHIL_JUMBO]
    } else if px <= 32 {
        [SHIL_LARGE, SHIL_EXTRALARGE, SHIL_SMALL, SHIL_JUMBO]
    } else if px <= 48 {
        [SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL]
    } else {
        [SHIL_JUMBO, SHIL_EXTRALARGE, SHIL_LARGE, SHIL_SMALL]
    };
    for shil in lists {
        let Ok(list) = (unsafe { SHGetImageList::<IImageList>(shil as i32) }) else {
            continue;
        };
        let Ok(hicon) = (unsafe { list.GetIcon(index, ILD_TRANSPARENT.0) }) else {
            continue;
        };
        let pix = hicon_to_pixmap(hicon);
        unsafe {
            let _ = DestroyIcon(hicon);
        }
        if pix.is_some() {
            return pix;
        }
    }
    None
}

/// Shell thumbnail of a file (pictures, videos, PDFs with previews). Returns
/// `None` when the shell has no thumbnail for it, so callers fall back to the
/// normal icon.
pub fn load_thumbnail(path: &str, px: u32) -> Option<Pixmap> {
    let wide = to_wide(path);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(
            PCWSTR(wide.as_ptr()),
            None::<&windows::Win32::System::Com::IBindCtx>,
        )
        .ok()?;
        let hbm = factory
            .GetImage(
                SIZE {
                    cx: px.max(16) as i32,
                    cy: px.max(16) as i32,
                },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK | SIIGBF_CROPTOSQUARE,
            )
            .ok()?;
        let pix = color_bitmap_to_pixmap(hbm);
        let _ = DeleteObject(hbm);
        pix
    }
}

/// Converts an HICON (32-bit colour + alpha) into a premultiplied pixmap.
fn hicon_to_pixmap(hicon: HICON) -> Option<Pixmap> {
    let mut info = ICONINFO::default();
    unsafe {
        GetIconInfo(hicon, &mut info).ok()?;
    }
    let result = color_bitmap_to_pixmap(info.hbmColor);
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask);
        }
    }
    result
}

fn color_bitmap_to_pixmap(hbm: HBITMAP) -> Option<Pixmap> {
    if hbm.is_invalid() {
        return None;
    }
    let mut bmp = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbm,
            size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut BITMAP as *mut c_void),
        )
    };
    if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bmp.bmWidth as usize, bmp.bmHeight as usize);
    if w > 512 || h > 512 {
        return None;
    }
    let dc = unsafe { GetDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = vec![0u32; w * h];
    let lines = unsafe {
        GetDIBits(
            dc,
            hbm,
            0,
            h as u32,
            Some(bits.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        ReleaseDC(None, dc);
    }
    if lines == 0 {
        return None;
    }
    let any_alpha = bits.iter().any(|&p| (p >> 24) != 0);
    let any_colour = bits.iter().any(|&p| p & 0x00FF_FFFF != 0);
    if !any_alpha && !any_colour {
        return None;
    }
    let mut data = vec![0u8; w * h * 4];
    for (i, &p) in bits.iter().enumerate() {
        let b = (p & 0xFF) as u8;
        let g = ((p >> 8) & 0xFF) as u8;
        let r = ((p >> 16) & 0xFF) as u8;
        let a = if any_alpha {
            ((p >> 24) & 0xFF) as u8
        } else if r | g | b != 0 {
            255
        } else {
            0
        };
        let i4 = i * 4;
        data[i4] = ((r as u32 * a as u32 + 127) / 255) as u8;
        data[i4 + 1] = ((g as u32 * a as u32 + 127) / 255) as u8;
        data[i4 + 2] = ((b as u32 * a as u32 + 127) / 255) as u8;
        data[i4 + 3] = a;
    }
    Pixmap::from_vec(data, IntSize::from_wh(w as u32, h as u32)?)
}

/// Shows the native Windows open dialog (multi-select) and returns the chosen
/// application files. Empty when cancelled.
pub fn pick_apps(owner: HWND) -> Vec<PathBuf> {
    unsafe {
        let Ok(dialog) = CoCreateInstance::<_, IFileOpenDialog>(
            &FileOpenDialog,
            None,
            CLSCTX_INPROC_SERVER,
        ) else {
            return Vec::new();
        };
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(
            opts | FOS_ALLOWMULTISELECT
                | FOS_FILEMUSTEXIST
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST,
        );
        let title = to_wide("添加到 Dock");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        let name_apps = to_wide("应用程序");
        let spec_apps = to_wide("*.exe;*.lnk;*.bat;*.cmd;*.url");
        let name_all = to_wide("所有文件");
        let spec_all = to_wide("*.*");
        let filters = [
            windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_apps.as_ptr()),
                pszSpec: PCWSTR(spec_apps.as_ptr()),
            },
            windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_all.as_ptr()),
                pszSpec: PCWSTR(spec_all.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        if dialog.Show(owner).is_err() {
            return Vec::new();
        }
        let Ok(results) = dialog.GetResults() else {
            return Vec::new();
        };
        let count = results.GetCount().unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..count {
            let Ok(item) = results.GetItemAt(i) else { continue };
            let Ok(pw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            out.push(pwstr_to_path(pw));
        }
        out
    }
}

unsafe fn pwstr_to_path(pw: PWSTR) -> PathBuf {
    let s = pw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pw.0 as *const c_void));
    PathBuf::from(s)
}

/// What a `.lnk` points at (empty strings when the shortcut resolves to a
/// shell namespace item such as "This PC" instead of a file).
struct LnkInfo {
    target: String,
    args: String,
    work_dir: String,
}

/// Reads target / arguments / working directory of a `.lnk` via IShellLink.
fn read_lnk(path: &str) -> Option<LnkInfo> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide = to_wide(path);
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let read = |get: &dyn Fn(&mut [u16]) -> bool| -> String {
            let mut buf = [0u16; 1024];
            if get(&mut buf) {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..n])
            } else {
                String::new()
            }
        };
        let target = read(&|b| link.GetPath(b, std::ptr::null_mut(), 0).is_ok());
        let args = read(&|b| link.GetArguments(b).is_ok());
        let work_dir = read(&|b| link.GetWorkingDirectory(b).is_ok());
        Some(LnkInfo {
            target,
            args,
            work_dir,
        })
    }
}

/// File extensions that can actually be "run" from a shortcut target.
fn launchable_target(target: &str) -> bool {
    let ext = std::path::Path::new(target)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "exe" | "com" | "bat" | "cmd" | "msc" | "lnk" | "appref-ms"
    )
}

fn norm_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// A few MSI installers (the "Craft" suite on this machine, for example)
/// write Start Menu shortcuts whose target is an icon inside
/// `C://Windows//Installer//{GUID}` instead of the application itself. Such a
/// shortcut cannot be launched by a plain ShellExecute, but its working
/// directory is the install folder — find the real executable there.
fn resolve_from_workdir(work_dir: &str, name: &str) -> Option<String> {
    let dir = std::path::Path::new(work_dir);
    if !dir.is_dir() {
        return None;
    }
    let want = norm_token(name);
    if want.is_empty() {
        return None;
    }
    let mut best: Option<(u32, String)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let is_exe = p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let low = stem.to_ascii_lowercase();
        if ["unins", "setup", "update", "crash", "report", "helper"]
            .iter()
            .any(|k| low.contains(k))
        {
            continue;
        }
        let tok = norm_token(stem);
        if tok.len() < 3 {
            continue;
        }
        // The application exe carries the product name ("cadcraft"), the tool
        // variants end in "-cli" / "-server" and score lower.
        let score = if tok == want {
            100
        } else if want.contains(&tok) || tok.contains(&want) {
            60
        } else {
            0
        } - if low.ends_with("-cli") || low.ends_with("-server") {
            50
        } else {
            0
        };
        if score > 0 {
            let s = p.to_string_lossy().into_owned();
            if best.as_ref().is_none_or(|(b, _)| score > *b) {
                best = Some((score, s));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// True when a shortcut should be offered as an application in the library.
/// Returns the path to launch (normally the `.lnk` itself; for shortcuts
/// whose target is only an icon stub it is the resolved real executable).
fn classify_shortcut(path: &std::path::Path) -> Option<String> {
    let target_str = path.to_string_lossy();
    let info = read_lnk(&target_str).unwrap_or(LnkInfo {
        target: String::new(),
        args: String::new(),
        work_dir: String::new(),
    });
    let t = info.target.trim();
    let t_low = t.to_ascii_lowercase();
    // Control-panel folder shortcuts ("Administrative Tools" -> control.exe
    // /name Microsoft.AdministrativeTools) open a folder of applets that are
    // already listed individually, and protocol activation stubs (args with
    // "scheme://") are features of an app rather than apps of their own.
    if t_low.ends_with("\\control.exe") {
        return None;
    }
    if info.args.contains("://") {
        return None;
    }
    if t.is_empty() {
        // Shell namespace shortcut (This PC, Run, Control Panel...): keep.
        return Some(target_str.into_owned());
    }
    // Targets inside C:////Windows////Installer////{GUID}//// are MSI cache artefacts
    // (icon files, or tiny "…Icon.exe" stubs such as PhotoCraft's), never the
    // application itself.
    let installer_store = t_low.contains("\\windows\\installer\\");
    if !installer_store && launchable_target(t) {
        return Some(target_str.into_owned());
    }
    // Broken-looking target (an .ico / stub exe in the Installer store):
    // try the real application from the shortcut's working directory.
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    resolve_from_workdir(&info.work_dir, stem)
}

struct Candidate {
    name: String,
    /// Parent folder inside the Start Menu ("微信输入法"), empty at root.
    folder: String,
    /// What to launch (lnk path or resolved exe).
    launch: String,
    /// Target executable for sibling detection (lowercase).
    exe_key: String,
}

fn collect_candidates(dir: &std::path::Path, depth: usize, out: &mut Vec<Candidate>) {
    const SKIP: [&str; 11] = [
        "uninstall", "卸载", "readme", "帮助", "help", "license", "website", "官网", "文档",
        "administrative tools", "管理工具",
    ];
    if depth > 4 || out.len() > 500 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            collect_candidates(&p, depth + 1, out);
            continue;
        }
        let is_lnk = p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let name = stem.trim().to_string();
        let low = name.to_lowercase();
        if name.is_empty() || SKIP.iter().any(|k| low.contains(k)) {
            continue;
        }
        let Some(launch) = classify_shortcut(&p) else {
            continue;
        };
        let exe_key = read_lnk(&p.to_string_lossy())
            .map(|i| {
                if launchable_target(&i.target) {
                    i.target.to_ascii_lowercase()
                } else {
                    launch.to_ascii_lowercase()
                }
            })
            .unwrap_or_default();
        let folder = if depth == 0 {
            String::new()
        } else {
            dir.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string()
        };
        out.push(Candidate {
            name,
            folder,
            launch,
            exe_key,
        });
    }
}

/// Applications installed in the Start Menu: `(display name, path to launch)`,
/// sorted case-insensitively by name and de-duplicated by name.
///
/// Sources are the two Start Menu "Programs" folders (per-user first, then
/// all-users). Entries are filtered so the library only offers real apps:
/// uninstallers / help / readme / website shortcuts and the "Administrative
/// Tools" folder shortcut are dropped, shortcuts that point at an icon file
/// are resolved to the real executable in their working directory (or
/// dropped when there is none), and inside a vendor folder only one shortcut
/// per executable is kept — the one named after the folder itself, dropping
/// feature stubs such as WeType's "AI 录音笔" / "隔空传送" that all launch the
/// same updater binary with different flags.
pub fn start_menu_apps() -> Vec<(String, String)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(p).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Ok(p) = std::env::var("ProgramData") {
        roots.push(PathBuf::from(p).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    let mut cands: Vec<Candidate> = Vec::new();
    for root in &roots {
        collect_candidates(root, 0, &mut cands);
    }
    // Vendor-folder siblings sharing one executable: keep the folder-named one.
    let mut drop_idx: Vec<bool> = vec![false; cands.len()];
    for i in 0..cands.len() {
        if cands[i].folder.is_empty() || cands[i].exe_key.is_empty() {
            continue;
        }
        let group: Vec<usize> = (0..cands.len())
            .filter(|&k| {
                cands[k].folder.eq_ignore_ascii_case(&cands[i].folder)
                    && cands[k].exe_key == cands[i].exe_key
            })
            .collect();
        let has_folder_named = group
            .iter()
            .any(|&k| cands[k].name.eq_ignore_ascii_case(&cands[k].folder));
        if group.len() > 1 && has_folder_named && !cands[i].name.eq_ignore_ascii_case(&cands[i].folder)
        {
            drop_idx[i] = true;
        }
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (i, c) in cands.into_iter().enumerate() {
        if drop_idx[i] {
            continue;
        }
        let low = c.name.to_lowercase();
        if seen.contains(&low) {
            continue;
        }
        seen.push(low);
        out.push((c.name, c.launch));
    }
    out.sort_by_cached_key(|a| a.0.to_lowercase());
    out.truncate(260);
    out
}

/// Whether an extracted icon is worth showing as an app tile: icons that are
/// (almost) empty or only a tiny emblem floating in a 256 px canvas — the
/// updater stubs of some apps ship no real 256 px artwork — look broken at
/// tile size, so the library falls back to a letter tile instead.
pub fn icon_is_usable(pm: &Pixmap) -> bool {
    let (w, h) = (pm.width(), pm.height());
    if w == 0 || h == 0 {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0u32, 0u32);
    let mut opaque = 0u64;
    for (i, px) in pm.data().as_chunks::<4>().0.iter().enumerate() {
        if px[3] > 24 {
            let x = i as u32 % w;
            let y = i as u32 / w;
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
            opaque += 1;
        }
    }
    let area = (w * h) as f32;
    if opaque == 0 {
        return false;
    }
    if opaque as f32 / area < 0.035 {
        return false;
    }
    let bw = (x1 - x0 + 1) as f32;
    let bh = (y1 - y0 + 1) as f32;
    bw >= w as f32 * 0.42 && bh >= h as f32 * 0.42
}

/// Real executable path behind a dock target (lower-cased), used for the
/// "app is running" indicator. Shell namespace targets, protocols and the
/// built-in console entry return `None`.
pub fn target_exe_path(target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty()
        || t.starts_with("rg:")
        || t.starts_with("shell:")
        || t.starts_with("ms-")
        || t.starts_with("::{")
        || t.starts_with("http:")
        || t.starts_with("https:")
    {
        return None;
    }
    let p = std::path::Path::new(t);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "exe" {
        return Some(t.to_ascii_lowercase());
    }
    if ext == "lnk" {
        let info = read_lnk(t)?;
        let tt = info.target.trim();
        if launchable_target(tt) && !tt.to_ascii_lowercase().contains("\\windows\\installer\\") {
            return Some(tt.to_ascii_lowercase());
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        return resolve_from_workdir(&info.work_dir, stem).map(|s| s.to_ascii_lowercase());
    }
    None
}

/// Full image paths (lower-cased) of every running process the current user
/// is allowed to query. Called from a background thread for the dock's
/// running-app dots.
pub fn running_exe_paths() -> Vec<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut pe).is_ok();
        while ok {
            let pid = pe.th32ProcessID;
            if pid != 0 {
                if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let mut buf = [0u16; 520];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(
                        proc,
                        PROCESS_NAME_FORMAT(0),
                        PWSTR(buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok()
                        && len > 0
                    {
                        out.push(
                            String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase(),
                        );
                    }
                    let _ = CloseHandle(proc);
                }
            }
            pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            ok = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_stub_shortcuts_resolve_to_the_real_executable() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        // The "Craft" suite writes Start Menu shortcuts whose stored target is
        // an icon in C://Windows//Installer; they must resolve to the app exe
        // inside the shortcut's working directory (skipped on machines where
        // the suite is not installed).
        let base = std::env::var("ProgramData").unwrap_or_default();
        for (lnk, exe) in [
            ("CADCraft.lnk", "cadcraft.exe"),
            ("FilmCraft.lnk", "filmcraft.exe"),
            ("LightCraft.lnk", "lightcraft.exe"),
            ("PhotoCraft.lnk", "photocraft.exe"),
        ] {
            let p = PathBuf::from(&base)
                .join("Microsoft\\Windows\\Start Menu\\Programs")
                .join(lnk);
            if !p.exists() {
                continue;
            }
            let got = classify_shortcut(&p);
            let Some(got) = got else {
                panic!("{lnk}: no launch target resolved");
            };
            assert!(
                got.to_ascii_lowercase().ends_with(exe),
                "{lnk} resolved to {got}, expected *{exe}"
            );
        }
    }

    #[test]
    fn built_in_targets_resolve_to_an_icon() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let notepad = std::env::var("SystemRoot")
            .map(|r| format!("{r}{}notepad.exe", std::path::MAIN_SEPARATOR))
            .unwrap_or_default();
        for t in [
            "shell:RecycleBinFolder",
            "shell:MyComputerFolder",
            "ms-settings:",
            &notepad,
        ] {
            let idx = sys_image_index(t);
            let pm = load_icon(t);
            let Some(pm) = pm else { panic!("no icon for {t}") };
            let opaque = pm.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 128).count();
            eprintln!("{t}: index={idx:?} icon={}x{} opaque_px={opaque}", pm.width(), pm.height());
            assert!(opaque > 400, "icon for {t} is blank ({opaque} px)");
        }
        assert!(load_icon("rg:console").is_none(), "console uses the embedded app icon");
    }

    #[test]
    fn sized_icons_come_from_the_matching_system_image_list() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let notepad = std::env::var("SystemRoot")
            .map(|r| format!("{r}{}notepad.exe", std::path::MAIN_SEPARATOR))
            .unwrap_or_default();
        for (px, want) in [(16u32, 16u32), (32, 32), (48, 48), (96, 256)] {
            let Some(pm) = load_icon_sized(&notepad, px) else {
                panic!("no icon for {notepad} at {px} px");
            };
            assert_eq!(
                (pm.width(), pm.height()),
                (want, want),
                "icon for {px} px came out {}x{}",
                pm.width(),
                pm.height()
            );
        }
    }
}
