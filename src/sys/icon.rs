//! Builds HICON handles (tray / window icon) from the embedded app mark.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

use crate::gfx::brand::BrandMark;

/// Renders the app mark at `px`×`px` into an HICON.
pub fn make_icon(mark: &BrandMark, px: u32) -> Option<HICON> {
    let pix = mark.render_px(px)?;
    unsafe {
        let (cdc, cbmp, cbits) = create_dib(px, 32)?;
        // straight (non-premultiplied) BGRA, top-down
        let dst = std::slice::from_raw_parts_mut(cbits as *mut u8, (px * px * 4) as usize);
        for (i, p) in pix.pixels().iter().enumerate() {
            let c = p.demultiply();
            dst[i * 4] = c.blue();
            dst[i * 4 + 1] = c.green();
            dst[i * 4 + 2] = c.red();
            dst[i * 4 + 3] = c.alpha();
        }
        let (mdc, mbmp, _mbits) = create_dib(px, 1)?;
        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mbmp,
            hbmColor: cbmp,
        };
        let hicon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(cbmp);
        let _ = DeleteDC(cdc);
        let _ = DeleteObject(mbmp);
        let _ = DeleteDC(mdc);
        hicon
    }
}

unsafe fn create_dib(px: u32, bpp: u16) -> Option<(HDC, HBITMAP, *mut std::ffi::c_void)> {
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: px as i32,
            biHeight: -(px as i32),
            biPlanes: 1,
            biBitCount: bpp,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    Some((dc, bmp, bits))
}

pub fn destroy_icon(icon: HICON) {
    unsafe {
        let _ = DestroyIcon(icon);
    }
}
