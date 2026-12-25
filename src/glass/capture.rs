//! Screen capture into an opaque RGB plane.
//!
//! The widget's own windows are excluded from capture (`WDA_EXCLUDEFROMCAPTURE`)
//! so a grab of the rectangle under the card is the real desktop; when the user
//! wants the widget visible in screenshots, [`crate::glass::unblend`] subtracts
//! our own composited surfaces from the grab instead.

use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// A captured rectangle of the desktop, opaque `0x00RRGGBB` pixels.
#[derive(Clone)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    /// Screen position (physical virtual-screen pixels) of the top-left pixel.
    pub x: i32,
    pub y: i32,
    pub px: Vec<u32>,
    pub gen: u64,
}

pub fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

const FALLBACK: u32 = 0x001A1F29;

pub struct Capturer {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    w: usize,
    h: usize,
}

// The GDI objects are only ever used from the thread that owns the Capturer.
unsafe impl Send for Capturer {}

impl Capturer {
    pub fn new() -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            Some(Self {
                dc,
                bmp: HBITMAP::default(),
                old: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                w: 0,
                h: 0,
            })
        }
    }

    fn resize(&mut self, w: usize, h: usize) -> bool {
        if self.w == w && self.h == h {
            return true;
        }
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp);
                self.bmp = HBITMAP::default();
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(self.dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return false;
            };
            if bits.is_null() {
                return false;
            }
            self.old = SelectObject(self.dc, bmp);
            self.bmp = bmp;
            self.bits = bits;
            self.w = w;
            self.h = h;
            true
        }
    }

    /// Grabs the screen rectangle `(x, y, w, h)` into `dst` (resized to `w*h`).
    /// Parts outside the virtual screen are filled by extending the edge pixels.
    pub fn grab(&mut self, x: i32, y: i32, w: usize, h: usize, dst: &mut Vec<u32>) -> bool {
        if w == 0 || h == 0 || !self.resize(w, h) {
            return false;
        }

        let (vx, vy, vw, vh) = virtual_screen();
        // Fast path: the whole rectangle is on screen. BitBlt straight into
        // the DIB and copy it out in one pass (no per-pixel filler, no row
        // copies, no edge extension).
        if x >= vx && y >= vy && x + w as i32 <= vx + vw && y + h as i32 <= vy + vh {
            unsafe {
                let screen = GetDC(None);
                let ok = BitBlt(
                    self.dc,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    screen,
                    x,
                    y,
                    ROP_CODE(0x4000_0000 | 0x00CC_0020),
                )
                .is_ok();
                ReleaseDC(None, screen);
                if !ok {
                    return false;
                }
                let src = std::slice::from_raw_parts(self.bits as *const u32, w * h);
                dst.clear();
                dst.extend_from_slice(src);
            }
            return true;
        }

        dst.clear();
        dst.resize(w * h, FALLBACK);
        let ix0 = x.max(vx);
        let iy0 = y.max(vy);
        let ix1 = (x + w as i32).min(vx + vw);
        let iy1 = (y + h as i32).min(vy + vh);
        if ix1 <= ix0 || iy1 <= iy0 {
            return false;
        }
        let dx = (ix0 - x) as usize;
        let dy = (iy0 - y) as usize;
        let iw = (ix1 - ix0) as usize;
        let ih = (iy1 - iy0) as usize;
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(
                self.dc,
                dx as i32,
                dy as i32,
                iw as i32,
                ih as i32,
                screen,
                ix0,
                iy0,
                ROP_CODE(0x4000_0000 | 0x00CC_0020),
            )
            .is_ok();
            ReleaseDC(None, screen);
            if !ok {
                return false;
            }
            let src = std::slice::from_raw_parts(self.bits as *const u32, w * h);
            for row in 0..ih {
                let s = (dy + row) * w + dx;
                let d = (dy + row) * w + dx;
                dst[d..d + iw].copy_from_slice(&src[s..s + iw]);
            }
        }
        // Edge extension so blur / refraction never sees flat filler.
        for row in 0..dy {
            let src = dy * w + dx;
            let copy: Vec<u32> = dst[src..src + iw].to_vec();
            dst[row * w + dx..row * w + dx + iw].copy_from_slice(&copy);
        }
        for row in (dy + ih)..h {
            let src = (dy + ih - 1) * w + dx;
            let copy: Vec<u32> = dst[src..src + iw].to_vec();
            dst[row * w + dx..row * w + dx + iw].copy_from_slice(&copy);
        }
        for row in 0..h {
            let base = row * w;
            let left = dst[base + dx];
            for c in 0..dx {
                dst[base + c] = left;
            }
            let right = dst[base + dx + iw - 1];
            for c in (dx + iw)..w {
                dst[base + c] = right;
            }
        }
        true
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp);
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Monitor work area (physical px) containing the given point's nearest monitor.
pub fn work_area_near(x: i32, y: i32) -> RECT {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_grab_timings() {
        if std::env::var_os("RG_BENCH").is_none() {
            return;
        }
        let Some(mut cap) = Capturer::new() else { return };
        let mut px = Vec::new();
        for (w, h) in [(64usize, 64usize), (256, 128), (492, 243), (548, 327), (800, 600), (1920, 1080)] {
            let t0 = std::time::Instant::now();
            let n = 30;
            for i in 0..n {
                let ok = cap.grab(200 + i, 200, w, h, &mut px);
                assert!(ok);
            }
            let ms = t0.elapsed().as_secs_f64() * 1e3 / n as f64;
            println!("grab {w}x{h}: {ms:.2} ms");
        }
        // repeated same-rect grabs, with thread CPU time
        let cpu_ms = || -> f64 {
            unsafe {
                use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
                let mut c = windows::Win32::Foundation::FILETIME::default();
                let mut e = windows::Win32::Foundation::FILETIME::default();
                let mut k = windows::Win32::Foundation::FILETIME::default();
                let mut u = windows::Win32::Foundation::FILETIME::default();
                let _ = GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u);
                let f = |ft: windows::Win32::Foundation::FILETIME| {
                    ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) as f64 / 1e4
                };
                f(k) + f(u)
            }
        };
        let t0 = std::time::Instant::now();
        let c0 = cpu_ms();
        for _ in 0..30 {
            let _ = cap.grab(300, 300, 492, 243, &mut px);
        }
        let c1 = cpu_ms();
        println!(
            "same-rect 492x243: wall {:.2} ms, cpu {:.2} ms per grab",
            t0.elapsed().as_secs_f64() * 1e3 / 30.0,
            (c1 - c0) / 30.0
        );
    }

    #[test]
    fn captures_primary_screen_pixels() {
        let Some(mut cap) = Capturer::new() else {
            return;
        };
        let mut px = Vec::new();
        let ok = cap.grab(0, 0, 64, 64, &mut px);
        assert!(ok);
        assert_eq!(px.len(), 64 * 64);
        // A fully off-screen rectangle falls back without panicking.
        let mut far = Vec::new();
        let _ = cap.grab(-50000, -50000, 32, 32, &mut far);
        assert_eq!(far.len(), 32 * 32);
    }
}
