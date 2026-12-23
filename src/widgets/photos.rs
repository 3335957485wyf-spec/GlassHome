//! The Photos widget's picture: a folder (the Pictures known folder unless
//! the user chose one) whose newest picture is cropped to fill the cell.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tiny_skia::{IntSize, Pixmap};
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HANDLE, HWND};
use windows::Win32::Graphics::Imaging::{
    IWICBitmapSource, IWICImagingFactory, IWICPalette, CLSID_WICImagingFactory,
    GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom,
    WICBitmapTransformRotate0, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
    WICBitmapTransformRotate90, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, ShellExecuteW, FOLDERID_Pictures, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::sys::to_wide;
use crate::widgets::WidgetContent;

/// The folder the widget is reading from (the chosen one, else Pictures).
pub fn folder_to_use(content: &WidgetContent) -> String {
    if !content.folder.is_empty() && Path::new(&content.folder).is_dir() {
        return content.folder.clone();
    }
    known_folder(&FOLDERID_Pictures)
        .filter(|p| Path::new(p).is_dir())
        .unwrap_or_default()
}

/// Makes sure `content.image` is the current picture cropped for a
/// `w` × `h` physical widget; returns true when the image changed.
pub fn ensure_image(content: &mut WidgetContent, w: u32, h: u32) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let folder = folder_to_use(content);
    let path = pick_photo_file(Path::new(&folder), &content.photo);
    let path_str = path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = format!("{path_str}|{w}x{h}");
    if content.image_key == key {
        return false;
    }
    match path.as_deref().and_then(|p| read_photo(p, w, h)) {
        Some(pix) => {
            content.image = Some(Arc::new(pix));
            content.image_key = key;
            true
        }
        None => {
            // Remember the attempt so a missing or undecodable picture is not
            // retried on every frame.
            content.image = None;
            content.image_key = key;
            false
        }
    }
}

/// Lets the user pick a photo folder; returns its path.
pub fn choose_folder(owner: HWND) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let title = to_wide("选择照片文件夹");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        pwstr_to_string(item.GetDisplayName(SIGDN_FILESYSPATH).ok()?)
    }
}

/// Lets the user pick a single photo; returns its path.
pub fn choose_photo(owner: HWND, start_folder: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().unwrap_or_default();
        let _ =
            dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let title = to_wide("选择照片");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        let name_img = to_wide("图片");
        let spec_img = to_wide("*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.webp;*.tif;*.tiff;*.heic");
        let name_all = to_wide("所有文件");
        let spec_all = to_wide("*.*");
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_img.as_ptr()),
                pszSpec: PCWSTR(spec_img.as_ptr()),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_all.as_ptr()),
                pszSpec: PCWSTR(spec_all.as_ptr()),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        if !start_folder.is_empty() && Path::new(start_folder).is_dir() {
            let start = to_wide(start_folder);
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR(start.as_ptr()),
                None::<&windows::Win32::System::Com::IBindCtx>,
            ) {
                let _ = dialog.SetFolder(&folder);
            }
        }
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        pwstr_to_string(item.GetDisplayName(SIGDN_FILESYSPATH).ok()?)
    }
}

/// Opens a photo in the default viewer.
pub fn open_photo(path: &str) {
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

fn known_folder(id: &windows::core::GUID) -> Option<String> {
    unsafe {
        let pw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE(std::ptr::null_mut())).ok()?;
        let s = pw.to_string().ok();
        CoTaskMemFree(Some(pw.0 as *const c_void));
        s.filter(|s| !s.is_empty())
    }
}

unsafe fn pwstr_to_string(pw: PWSTR) -> Option<String> {
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.0 as *const c_void));
    s.filter(|s| !s.is_empty())
}

/// The picture to show: the chosen one (an absolute path, or a file name in
/// `dir`) when it exists, else the newest picture in `dir`.
fn pick_photo_file(dir: &Path, chosen: &str) -> Option<PathBuf> {
    if !chosen.is_empty() {
        let c = Path::new(chosen);
        if c.is_absolute() && c.is_file() {
            return Some(c.to_path_buf());
        }
        if !dir.as_os_str().is_empty() {
            let p = dir.join(c);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    newest_photo(dir)
}

fn newest_photo(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    scan_photos(dir, 0, &mut best);
    best.map(|(_, p)| p)
}

/// Scans `dir` (and up to two levels of subfolders, as Atrium lists them) for
/// the most recently modified picture, ignoring hidden and system entries.
fn scan_photos(dir: &Path, depth: usize, best: &mut Option<(SystemTime, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Ok(meta) = e.metadata() else {
            continue;
        };
        let attrs = std::os::windows::fs::MetadataExt::file_attributes(&meta);
        if attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0 {
            continue;
        }
        let path = e.path();
        if meta.is_dir() {
            if depth < 2 && !meta.file_type().is_symlink() {
                scan_photos(&path, depth + 1, best);
            }
            continue;
        }
        let name = e.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_image_file(name) {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let better = match best {
            None => true,
            Some((t, p)) => modified > *t || (modified == *t && path < *p),
        };
        if better {
            *best = Some((modified, path));
        }
    }
}

fn is_image_file(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "bmp" | "gif" | "webp" | "tif" | "tiff" | "heic"
    )
}

/// Decodes a picture into a premultiplied RGBA pixmap cropped to fill `w` × `h`
/// and turned upright per its EXIF orientation.
fn read_photo(path: &Path, w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 {
        return None;
    }
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let pix = unsafe { decode_photo(path, w, h) };
    if com.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
    pix
}

unsafe fn decode_photo(path: &Path, w: u32, h: u32) -> Option<Pixmap> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let wide = to_wide(&path.to_string_lossy());
    let decoder = factory
        .CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
        .ok()?;
    let frame = decoder.GetFrame(0).ok()?;

    // Phone pictures are often stored sideways; follow the EXIF orientation.
    let mut turn = WICBitmapTransformRotate0;
    if let Ok(meta) = frame.GetMetadataQueryReader() {
        let mut v = windows_core::PROPVARIANT::default();
        if meta.GetMetadataByName(w!("System.Photo.Orientation"), &mut v).is_ok() {
            if let Ok(o) = u16::try_from(&v) {
                turn = match o {
                    3 => WICBitmapTransformRotate180,
                    6 => WICBitmapTransformRotate90,
                    8 => WICBitmapTransformRotate270,
                    _ => WICBitmapTransformRotate0,
                };
            }
        }
    }
    let mut src: IWICBitmapSource = frame.cast().ok()?;
    if turn != WICBitmapTransformRotate0 {
        if let Ok(rot) = factory.CreateBitmapFlipRotator() {
            if rot.Initialize(&src, turn).is_ok() {
                src = rot.cast().ok()?;
            }
        }
    }

    let (mut sw, mut sh) = (0u32, 0u32);
    src.GetSize(&mut sw, &mut sh).ok()?;
    if sw == 0 || sh == 0 {
        return None;
    }
    let k = (w as f64 / sw as f64).max(h as f64 / sh as f64);
    let cw = sw.min((w as f64 / k).round() as u32).max(1);
    let ch = sh.min((h as f64 / k).round() as u32).max(1);
    let crop = WICRect {
        X: ((sw - cw) / 2) as i32,
        Y: ((sh - ch) / 2) as i32,
        Width: cw as i32,
        Height: ch as i32,
    };
    let clipper = factory.CreateBitmapClipper().ok()?;
    clipper.Initialize(&src, &crop).ok()?;
    let scaler = factory.CreateBitmapScaler().ok()?;
    scaler
        .Initialize(&clipper, w, h, WICBitmapInterpolationModeHighQualityCubic)
        .or_else(|_| scaler.Initialize(&clipper, w, h, WICBitmapInterpolationModeFant))
        .ok()?;
    let conv = factory.CreateFormatConverter().ok()?;
    conv.Initialize(
        &scaler,
        &GUID_WICPixelFormat32bppPBGRA,
        WICBitmapDitherTypeNone,
        None::<&IWICPalette>,
        0.0,
        WICBitmapPaletteTypeCustom,
    )
    .ok()?;
    let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
    conv.CopyPixels(std::ptr::null(), w * 4, &mut data).ok()?;
    // WIC PBGRA is premultiplied BGRA; tiny-skia wants premultiplied RGBA.
    for px in data.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Pixmap::from_vec(data, IntSize::from_wh(w, h)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let mut p = std::env::temp_dir();
            p.push(format!("recycleglass_photos_{tag}_{}_{nanos}", std::process::id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn set_modified(path: &Path, t: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn write_test_png(path: &Path, rows: &[[u8; 4]]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = png::Encoder::new(
            std::io::BufWriter::new(file),
            4,
            u32::try_from(rows.len()).unwrap(),
        );
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let mut data = Vec::with_capacity(rows.len() * 4 * 4);
        for row in rows {
            for _ in 0..4 {
                data.extend_from_slice(row);
            }
        }
        writer.write_image_data(&data).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn folder_to_use_prefers_an_existing_chosen_folder() {
        let mut content = WidgetContent {
            folder: std::env::temp_dir().to_string_lossy().into_owned(),
            ..Default::default()
        };
        assert_eq!(folder_to_use(&content), content.folder);

        content.folder = "C:\\recycleglass-no-such-folder-7d1f".into();
        let fallback = folder_to_use(&content);
        assert_ne!(fallback, content.folder);
        assert!(fallback.is_empty() || Path::new(&fallback).is_dir());
    }

    #[test]
    fn image_extensions_are_recognised() {
        for name in [
            "a.jpg", "b.JPEG", "c.png", "d.bmp", "e.gif", "f.webp", "g.tif", "h.TIFF", "i.heic",
        ] {
            assert!(is_image_file(name), "{name}");
        }
        for name in ["notes.txt", "noext", "archive.png.zip", "heic", ".jpg.txt"] {
            assert!(!is_image_file(name), "{name}");
        }
    }

    #[test]
    fn pick_photo_prefers_the_chosen_photo_else_the_newest() {
        let tmp = TempDir::new("pick");
        let dir = tmp.path();
        let older = dir.join("older.png");
        let newer = dir.join("newer.jpg");
        std::fs::write(&older, b"x").unwrap();
        std::fs::write(&newer, b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        set_modified(&older, base);
        set_modified(&newer, base + std::time::Duration::from_secs(60));

        assert_eq!(pick_photo_file(dir, ""), Some(newer.clone()));
        assert_eq!(pick_photo_file(dir, "older.png"), Some(older.clone()));
        assert_eq!(
            pick_photo_file(dir, &older.to_string_lossy()),
            Some(older.clone())
        );
        assert_eq!(pick_photo_file(dir, "missing.png"), Some(newer.clone()));

        let empty = TempDir::new("pick_empty");
        std::fs::write(empty.path().join("readme.txt"), b"x").unwrap();
        assert_eq!(pick_photo_file(empty.path(), ""), None);
        assert_eq!(pick_photo_file(empty.path(), "missing.png"), None);
        assert_eq!(pick_photo_file(Path::new(""), "missing.png"), None);
    }

    #[test]
    fn ensure_image_decodes_a_png_and_caches_it() {
        let tmp = TempDir::new("wic");
        let file = tmp.path().join("stripe.png");
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        // Four rows of four pixels: the middle two are blue, so a 2x1 crop
        // must take the blue rows and leave out the red ones.
        write_test_png(&file, &[red, blue, blue, red]);

        let mut content = WidgetContent {
            folder: tmp.path().to_string_lossy().into_owned(),
            photo: file.to_string_lossy().into_owned(),
            ..Default::default()
        };
        assert!(ensure_image(&mut content, 2, 1));
        let img = content.image.as_ref().expect("decoded image");
        assert_eq!((img.width(), img.height()), (2, 1));
        let px = &img.data()[..4];
        assert!(
            px[0] <= 3 && px[1] <= 3 && px[2] >= 252 && px[3] >= 252,
            "cropped pixel should be blue, got {px:?}"
        );
        assert!(content.image_key.contains("2x1"));
        assert!(!ensure_image(&mut content, 2, 1), "second call is cached");

        // A new size re-reads the picture.
        assert!(ensure_image(&mut content, 2, 2));
        assert_eq!(
            content
                .image
                .as_ref()
                .map(|p| (p.width(), p.height())),
            Some((2, 2))
        );

        // An undecodable picture clears the image once and stays cached.
        let broken = tmp.path().join("broken.png");
        std::fs::write(&broken, b"not a png").unwrap();
        content.photo = broken.to_string_lossy().into_owned();
        assert!(!ensure_image(&mut content, 2, 1));
        assert!(content.image.is_none());
        let key = content.image_key.clone();
        assert!(key.contains("broken.png"));
        assert!(!ensure_image(&mut content, 2, 1));
        assert_eq!(content.image_key, key);
    }
}
