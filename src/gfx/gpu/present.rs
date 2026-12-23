//! DirectComposition presentation of the GPU glass widgets.
//!
//! A widget window on the GPU path is the same kind of non-activating
//! `WS_POPUP` as the layered one, created with [`composition_ex_style`]
//! instead of `WS_EX_LAYERED`: `WS_EX_NOREDIRECTIONBITMAP` removes the
//! redirection surface and DWM composes a DirectComposition visual tree
//! straight into the window's client area. The tree is one visual that shows a
//! premultiplied-alpha flip-sequential swap chain ([`Presenter`]), so the
//! widget keeps per-pixel transparency without `UpdateLayeredWindow`, and the
//! window rect stays the hit-test region.
//!
//! One [`Dcomp`] device serves every widget. A [`Presenter`] owns the swap
//! chain, the visual and the target of one `HWND` and holds its own references
//! to them, so nothing has to outlive anything else. It never keeps a
//! reference to a back buffer between calls, which is what lets
//! [`Presenter::resize`] recreate the buffers at any time.

use std::ffi::c_void;

use windows::core::Interface;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_TEXTURE2D_DESC, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
    IDCompositionVisual3,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput, IDXGISwapChain1, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP,
};

use super::core::{Gpu, BGRA};

/// Buffers of every widget swap chain.
const BUFFERS: u32 = 2;

/// Window ex-style for the glass widgets on the GPU path: not layered, no
/// redirection bitmap (DirectComposition supplies the pixels).
pub fn composition_ex_style(ex: WINDOW_EX_STYLE) -> WINDOW_EX_STYLE {
    (ex & !WS_EX_LAYERED) | WS_EX_NOREDIRECTIONBITMAP
}

/// One DirectComposition device for all widgets.
pub struct Dcomp {
    /// The device every [`Presenter`] builds its visual tree with.
    pub device: IDCompositionDevice,
}

impl Dcomp {
    pub fn new(gpu: &Gpu) -> Result<Self, String> {
        unsafe {
            let dxdev: IDXGIDevice = gpu
                .device
                .cast()
                .map_err(|e| format!("ID3D11Device -> IDXGIDevice: {e}"))?;
            let device: IDCompositionDevice = DCompositionCreateDevice(&dxdev)
                .map_err(|e| format!("DCompositionCreateDevice: {e}"))?;
            Ok(Self { device })
        }
    }
}

/// A composition swap chain shown in one popup window through a visual tree.
pub struct Presenter {
    /// The window this swap chain is shown in (kept for diagnostics).
    #[allow(dead_code)]
    pub hwnd: HWND,
    pub w: u32,
    pub h: u32,
    swap: IDXGISwapChain1,
    /// Kept alive with the presenter: the visual is what the target shows.
    #[allow(dead_code)]
    visual: IDCompositionVisual,
    target: IDCompositionTarget,
    dcomp: IDCompositionDevice,
    /// Own reference to the immediate context (multi-thread protected), so
    /// presenting needs no access to the shared [`Gpu`]: the callers are in
    /// the middle of borrowing the app state it lives in.
    ctx: ID3D11DeviceContext,
}

impl Presenter {
    /// `hwnd` must already be created with `composition_ex_style`. Creates the
    /// swap chain (`w x h`, B8G8R8A8_UNORM, premultiplied alpha, flip sequential,
    /// 2 buffers, `DXGI_SCALING_STRETCH`), the visual tree and commits it.
    pub fn new(gpu: &Gpu, dcomp: &Dcomp, hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            // A BGRA swap chain needs a BGRA-capable device; say so here
            // instead of failing deep inside DXGI.
            if gpu.device.GetCreationFlags() & D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 == 0 {
                return Err("Presenter::new: the device was created without D3D11_CREATE_DEVICE_BGRA_SUPPORT"
                    .to_string());
            }
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: BGRA,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: BUFFERS,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap: IDXGISwapChain1 = gpu
                .factory
                .CreateSwapChainForComposition(&gpu.device, &desc, None::<&IDXGIOutput>)
                .map_err(|e| format!("IDXGIFactory2::CreateSwapChainForComposition: {e}"))?;
            let visual = dcomp
                .device
                .CreateVisual()
                .map_err(|e| format!("IDCompositionDevice::CreateVisual: {e}"))?;
            visual
                .SetContent(&swap)
                .map_err(|e| format!("IDCompositionVisual::SetContent: {e}"))?;
            // `topmost`: the tree goes over the window's child HWNDs.
            let target = dcomp
                .device
                .CreateTargetForHwnd(hwnd, BOOL::from(true))
                .map_err(|e| format!("IDCompositionDevice::CreateTargetForHwnd: {e}"))?;
            target
                .SetRoot(&visual)
                .map_err(|e| format!("IDCompositionTarget::SetRoot: {e}"))?;
            let p = Self {
                hwnd,
                w,
                h,
                swap,
                visual,
                target,
                dcomp: dcomp.device.clone(),
                ctx: gpu.ctx.clone(),
            };
            p.dcomp
                .Commit()
                .map_err(|e| format!("IDCompositionDevice::Commit: {e}"))?;
            Ok(p)
        }
    }

    /// Window-level opacity for fade animations (0 = hidden, 1 = opaque).
    /// Applies to the DirectComposition visual so every presented frame fades
    /// together without touching pixels.
    pub fn set_opacity(&self, opacity: f32) {
        let o = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        unsafe {
            if let Ok(v3) = self.visual.cast::<IDCompositionVisual3>() {
                let _ = v3.SetOpacity2(o);
                let _ = self.dcomp.Commit();
            }
        }
    }

    /// Recreates the buffers when the size differs (keep the same swap chain).
    /// The visual keeps showing the chain, stretched over the client area by
    /// `DXGI_SCALING_STRETCH` until the window is resized to match.
    pub fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) {
            return Ok(());
        }
        // No reference to a back buffer is ever kept between calls, so there
        // is nothing to release before the resize.
        unsafe {
            self.swap
                .ResizeBuffers(BUFFERS, w, h, BGRA, DXGI_SWAP_CHAIN_FLAG(0))
                .map_err(|e| format!("IDXGISwapChain::ResizeBuffers({w}x{h}): {e}"))?;
        }
        self.w = w;
        self.h = h;
        Ok(())
    }

    /// Copies `src` (B8G8R8A8_UNORM, `w x h`) into the back buffer and presents it
    /// without waiting for vblank.
    pub fn present(&mut self, src: &ID3D11Texture2D) -> Result<(), String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        if desc.Width != self.w || desc.Height != self.h || desc.Format != BGRA {
            return Err(format!(
                "Presenter::present: source is {}x{} (format {}), expected {}x{} B8G8R8A8_UNORM",
                desc.Width, desc.Height, desc.Format.0, self.w, self.h
            ));
        }
        self.copy_in(src)?;
        self.submit()
    }

    /// CPU fallback: uploads premultiplied BGRA bytes (tight rows, `w * h * 4`)
    /// into the back buffer and presents. Resizes the buffers when `(w, h)`
    /// differs from the swap chain.
    pub fn present_bgra(&mut self, w: u32, h: u32, bytes: &[u8]) -> Result<(), String> {
        let (w, h) = (w.max(1), h.max(1));
        let need = w as usize * h as usize * 4;
        if bytes.len() < need {
            return Err(format!(
                "Presenter::present_bgra: {w}x{h} needs {need} bytes, got {}",
                bytes.len()
            ));
        }
        self.resize(w, h)?;
        let back = self.back_buffer()?;
        unsafe {
            self.ctx.UpdateSubresource(
                &back,
                0,
                None,
                bytes.as_ptr() as *const c_void,
                w * 4,
                0,
            );
        }
        drop(back);
        self.submit()
    }

    fn back_buffer(&self) -> Result<ID3D11Texture2D, String> {
        unsafe { self.swap.GetBuffer(0) }.map_err(|e| format!("IDXGISwapChain::GetBuffer(0): {e}"))
    }

    /// Copies a same-size BGRA texture into the back buffer (the first half of
    /// [`Presenter::present`]).
    fn copy_in(&self, src: &ID3D11Texture2D) -> Result<(), String> {
        let back = self.back_buffer()?;
        unsafe {
            self.ctx.CopyResource(&back, src);
        }
        drop(back);
        Ok(())
    }

    /// `Present(0, 0)`: queues the frame for the next desktop composition.
    fn submit(&mut self) -> Result<(), String> {
        let hr = unsafe { self.swap.Present(0, DXGI_PRESENT(0)) };
        // "Still drawing" is the status of a present that does not wait, not a
        // failure; every other failure (device removed, invalid call...) is.
        if hr.is_ok() || hr.0 == DXGI_ERROR_WAS_STILL_DRAWING.0 {
            Ok(())
        } else {
            Err(format!(
                "IDXGISwapChain::Present: {}",
                windows::core::Error::from(hr)
            ))
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        // Take the committed tree down, so a window that outlives its
        // presenter shows nothing instead of its last frame.
        unsafe {
            let _ = self.target.SetRoot(None::<&IDCompositionVisual>);
            let _ = self.dcomp.Commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::gpu::core::Rt;
    use crate::glass::capture::Capturer;
    use crate::sys::win::{module_instance, register_class, window_rect};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindow, MA_NOACTIVATE, SetWindowPos,
        ShowWindow, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SW_HIDE,
        SW_SHOWNOACTIVATE, WM_MOUSEACTIVATE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    /// `[r, g, b]` as the screen grab sees it.
    type Rgb = [i32; 3];

    /// Premultiplied bytes `(b, g, r, a)` of the opaque test colours.
    const B_MAGENTA: [u8; 4] = [255, 0, 255, 255];
    const B_YELLOW: [u8; 4] = [0, 255, 255, 255];
    const MAGENTA: Rgb = [255, 0, 255];
    const YELLOW: Rgb = [255, 255, 0];
    /// Screen colour of the cleared texture of `present_copies_a_texture`
    /// (`clear [51/255, 204/255, 102/255, 1]`).
    const GREEN: Rgb = [51, 204, 102];
    /// Screen border grabbed around a window.
    const MARGIN: usize = 8;
    /// Per-channel tolerance of the colour checks.
    const TOL: i32 = 2;

    /// The window tests share the screen: one test window at a time.
    static SCREEN: Mutex<()> = Mutex::new(());

    fn screen_lock() -> MutexGuard<'static, ()> {
        SCREEN.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn gpu_or_skip() -> Option<Gpu> {
        match Gpu::new() {
            Ok(g) => Some(g),
            Err(e) => {
                println!("skip: Gpu::new failed: {e}");
                None
            }
        }
    }

    /// Puts the test thread on per-monitor-aware V2, the context `App::run`
    /// asks for the process: window rects and screen grabs are physical px.
    struct ThreadDpi(DPI_AWARENESS_CONTEXT);

    impl ThreadDpi {
        fn per_monitor_v2() -> Self {
            unsafe { Self(SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)) }
        }
    }

    impl Drop for ThreadDpi {
        fn drop(&mut self) {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }

    const CLASS: PCWSTR = w!("RecycleGlassPresentTest");

    unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // A click on a test window must never activate it.
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    /// Registers the class once per process (no background brush).
    fn ensure_class() -> Result<(), String> {
        static ONCE: OnceLock<bool> = OnceLock::new();
        if !*ONCE.get_or_init(|| register_class(CLASS, test_proc)) {
            return Err("RegisterClassW failed".to_string());
        }
        Ok(())
    }

    /// A composition popup that destroys its window when dropped, so a failed
    /// assertion never leaves one behind.
    struct TestWindow(HWND);

    impl TestWindow {
        fn create(w: u32, h: u32) -> Result<Self, String> {
            ensure_class()?;
            let ex = composition_ex_style(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST);
            let hwnd = unsafe {
                CreateWindowExW(
                    ex,
                    CLASS,
                    CLASS,
                    WS_POPUP,
                    0,
                    0,
                    w.max(1) as i32,
                    h.max(1) as i32,
                    None,
                    None,
                    module_instance(),
                    None,
                )
            }
            .map_err(|e| format!("CreateWindowExW: {e}"))?;
            Ok(Self(hwnd))
        }

        /// Moves and resizes without activating or changing the z-order.
        fn place(&self, x: i32, y: i32, w: u32, h: u32) {
            unsafe {
                SetWindowPos(
                    self.0,
                    HWND::default(),
                    x,
                    y,
                    w.max(1) as i32,
                    h.max(1) as i32,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                )
            }
            .expect("SetWindowPos");
        }

        fn show(&self) {
            unsafe {
                let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
            }
        }

        fn hide(&self) {
            unsafe {
                let _ = ShowWindow(self.0, SW_HIDE);
            }
        }

        /// Physical screen rectangle `(x, y, w, h)`.
        fn rect(&self) -> (i32, i32, i32, i32) {
            window_rect(self.0)
        }

        fn destroy(self) {
            let hwnd = self.0;
            drop(self);
            assert!(
                !unsafe { IsWindow(hwnd) }.as_bool(),
                "the test window survived its destruction"
            );
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    /// One screen grab: `0x00RRGGBB` words of the rectangle `(x, y, w, h)`.
    struct Grab {
        x: i32,
        y: i32,
        w: usize,
        px: Vec<u32>,
    }

    impl Grab {
        fn take(cap: &mut Capturer, x: i32, y: i32, w: usize, h: usize) -> Option<Self> {
            let mut px = Vec::new();
            if !cap.grab(x, y, w, h, &mut px) {
                return None;
            }
            Some(Self { x, y, w, px })
        }

        /// `(r, g, b)` of the screen point `(sx, sy)`; black outside the grab.
        fn at(&self, sx: i32, sy: i32) -> Rgb {
            let i = (sy - self.y) as isize * self.w as isize + (sx - self.x) as isize;
            let c = usize::try_from(i)
                .ok()
                .and_then(|i| self.px.get(i).copied())
                .unwrap_or(0);
            [c as i32 >> 16 & 0xFF, c as i32 >> 8 & 0xFF, c as i32 & 0xFF]
        }
    }

    fn close(a: Rgb, b: Rgb) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() <= TOL)
    }

    /// A solid frame of premultiplied `(b, g, r, a)` pixels.
    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
        bgra.iter()
            .copied()
            .cycle()
            .take(w as usize * h as usize * 4)
            .collect()
    }

    /// Waits for the screen under the window: `DwmFlush` plus a ~150 ms sleep,
    /// then a faster poll for up to 3 s. `represent` runs once after the first
    /// miss (a frame presented before the window was shown can need a second
    /// one). Returns the last grab, the grab count and the wait; the caller
    /// asserts.
    fn settle(
        cap: &mut Capturer,
        win: &TestWindow,
        mut done: impl FnMut(Rgb) -> bool,
        mut represent: impl FnMut(),
    ) -> (Grab, u32, Duration) {
        let t0 = Instant::now();
        let (x, y, w, h) = win.rect();
        let (cx, cy) = (x + w / 2, y + h / 2);
        let (gx, gy, gw, gh) = (
            x - MARGIN as i32,
            y - MARGIN as i32,
            w as usize + 2 * MARGIN,
            h as usize + 2 * MARGIN,
        );
        let mut grabs = 0u32;
        loop {
            unsafe {
                let _ = DwmFlush();
            }
            std::thread::sleep(if grabs == 0 {
                Duration::from_millis(150)
            } else {
                Duration::from_millis(40)
            });
            let Some(g) = Grab::take(cap, gx, gy, gw, gh) else {
                assert!(t0.elapsed() < Duration::from_secs(3), "the screen grab failed");
                continue;
            };
            grabs += 1;
            if done(g.at(cx, cy)) || t0.elapsed() > Duration::from_secs(3) {
                return (g, grabs, t0.elapsed());
            }
            if grabs == 1 {
                represent();
            }
        }
    }

    #[test]
    fn presenter_ex_style_is_not_layered() {
        let ex = composition_ex_style(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST);
        assert_eq!(ex & WS_EX_LAYERED, WINDOW_EX_STYLE(0));
        assert_ne!(ex & WS_EX_NOREDIRECTIONBITMAP, WINDOW_EX_STYLE(0));
        assert_eq!(
            ex & !(WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP),
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST
        );
        // A style without `WS_EX_LAYERED` only gains the flag.
        assert_eq!(
            composition_ex_style(WS_EX_TOOLWINDOW),
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP
        );
    }

    #[test]
    fn presenter_shows_pixels_on_screen() {
        let Some(gpu) = gpu_or_skip() else {
            return;
        };
        let _dpi = ThreadDpi::per_monitor_v2();
        let _screen = screen_lock();
        let Some(mut cap) = Capturer::new() else {
            println!("skip: no screen capturer");
            return;
        };
        let (w, h) = (240u32, 120u32);
        let win = TestWindow::create(w, h).expect("test window");
        win.place(200, 200, w, h);
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        let mut p = Presenter::new(&gpu, &dcomp, win.0, w, h).expect("Presenter");
        assert_eq!(p.hwnd, win.0);
        assert_eq!((p.w, p.h), (w, h));
        // Opaque premultiplied magenta, presented while the window is hidden.
        let magenta = solid(w, h, B_MAGENTA);
        p.present_bgra(w, h, &magenta)
            .expect("present_bgra on a hidden window");
        win.show();
        let (g, grabs, wait) = settle(
            &mut cap,
            &win,
            |c| close(c, MAGENTA),
            || p.present_bgra(w, h, &magenta).expect("present_bgra"),
        );
        let (x, y, rw, rh) = win.rect();
        let dpi = unsafe { GetDpiForSystem() };
        println!(
            "presenter_shows_pixels_on_screen: window {x},{y} {rw}x{rh} physical px \
             ({dpi} dpi thread), magenta after {grabs} grab(s), {:.0} ms",
            wait.as_secs_f64() * 1e3
        );
        let centre = g.at(x + rw / 2, y + rh / 2);
        assert!(close(centre, MAGENTA), "centre {centre:?} is not {MAGENTA:?}");
        for (px, py) in [
            (x + 20, y + 20),
            (x + rw - 20, y + 20),
            (x + 20, y + rh - 20),
            (x + rw - 20, y + rh - 20),
        ] {
            let c = g.at(px, py);
            assert!(close(c, MAGENTA), "({px}, {py}) is {c:?}");
        }
        let outside = g.at(x - 6, y + rh / 2);
        assert!(
            !close(outside, MAGENTA),
            "6 px left of the window is {outside:?}"
        );

        // Evidence for the integration notes: how long a presented frame
        // takes to reach the screen, and whether Present ever blocks.
        let mut probe = Capturer::new().expect("probe capturer");
        let (cx, cy) = (x + rw / 2, y + rh / 2);
        let yellow = solid(w, h, B_YELLOW);
        let mut latency = Vec::new();
        for i in 0..12 {
            let (want, frame) = if i % 2 == 0 {
                (YELLOW, &yellow)
            } else {
                (MAGENTA, &magenta)
            };
            let t = Instant::now();
            p.present_bgra(w, h, frame).expect("present_bgra");
            loop {
                let seen = Grab::take(&mut probe, cx, cy, 1, 1).is_some_and(|g| close(g.at(cx, cy), want));
                if seen || t.elapsed() > Duration::from_secs(2) {
                    latency.push(t.elapsed().as_secs_f64() * 1e3);
                    if !seen {
                        println!("present -> screen: a {want:?} frame never showed up");
                    }
                    break;
                }
            }
        }
        latency.sort_by(f64::total_cmp);
        println!(
            "present -> visible: min {:.2} / median {:.2} / max {:.2} ms ({} colour changes)",
            latency[0],
            latency[latency.len() / 2],
            latency[latency.len() - 1],
            latency.len()
        );
        let t = Instant::now();
        for _ in 0..20 {
            p.present_bgra(w, h, &magenta).expect("present_bgra");
        }
        println!(
            "present_bgra, shown window: {:.3} ms per call (20 back-to-back)",
            t.elapsed().as_secs_f64() * 1e3 / 20.0
        );
        drop(p);
        win.destroy();
    }

    #[test]
    fn resize_keeps_presenting() {
        let Some(gpu) = gpu_or_skip() else {
            return;
        };
        let _dpi = ThreadDpi::per_monitor_v2();
        let _screen = screen_lock();
        let Some(mut cap) = Capturer::new() else {
            println!("skip: no screen capturer");
            return;
        };
        let (w, h) = (240u32, 120u32);
        let win = TestWindow::create(w, h).expect("test window");
        win.place(200, 200, w, h);
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        let mut p = Presenter::new(&gpu, &dcomp, win.0, w, h).expect("Presenter");
        let magenta = solid(w, h, B_MAGENTA);
        p.present_bgra(w, h, &magenta)
            .expect("present_bgra");
        win.show();
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, MAGENTA),
            || p.present_bgra(w, h, &magenta).expect("present_bgra"),
        );
        let (x, y, ..) = win.rect();
        let first = g.at(x + w as i32 / 2, y + h as i32 / 2);
        assert!(close(first, MAGENTA), "first frame: {first:?}");

        // The same swap chain with bigger buffers, in a bigger window.
        let (w2, h2) = (300u32, 160u32);
        win.place(200, 200, w2, h2);
        p.resize(w2, h2).expect("resize");
        assert_eq!((p.w, p.h), (w2, h2));
        let yellow = solid(w2, h2, B_YELLOW);
        p.present_bgra(w2, h2, &yellow)
            .expect("present_bgra");
        let (g, grabs, wait) = settle(
            &mut cap,
            &win,
            |c| close(c, YELLOW),
            || p.present_bgra(w2, h2, &yellow).expect("present_bgra"),
        );
        let (x, y, ww, hh) = win.rect();
        println!(
            "resize_keeps_presenting: {w}x{h} -> {ww}x{hh}, yellow after {grabs} grab(s), \
             {:.0} ms",
            wait.as_secs_f64() * 1e3
        );
        assert_eq!((ww, hh), (w2 as i32, h2 as i32));
        let centre = g.at(x + ww / 2, y + hh / 2);
        assert!(close(centre, YELLOW), "centre after the resize: {centre:?}");
        // A point in the band that did not exist before the resize.
        let band = g.at(x + w as i32 + 15, y + hh / 2);
        assert!(close(band, YELLOW), "old right edge + 15: {band:?}");
        let corner = g.at(x + ww - 20, y + hh - 20);
        assert!(close(corner, YELLOW), "bottom-right corner: {corner:?}");

        // A frame of the old size is refused instead of uploaded.
        let err = p
            .present_bgra(w2, h2, &magenta)
            .expect_err("a short frame must not present");
        assert!(err.contains("bytes"), "{err}");
        // A no-op resize keeps the chain as it is.
        p.resize(w2, h2).expect("resize");
        assert_eq!((p.w, p.h), (w2, h2));

        // And back down.
        win.place(200, 200, w, h);
        p.resize(w, h).expect("resize");
        assert_eq!((p.w, p.h), (w, h));
        p.present_bgra(w, h, &magenta)
            .expect("present_bgra");
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, MAGENTA),
            || p.present_bgra(w, h, &magenta).expect("present_bgra"),
        );
        let (x, y, ww, hh) = win.rect();
        assert_eq!((ww, hh), (w as i32, h as i32));
        let centre = g.at(x + ww / 2, y + hh / 2);
        assert!(close(centre, MAGENTA), "centre after shrinking: {centre:?}");
        let gone = g.at(x + w as i32 + 15, y + hh / 2);
        assert!(!close(gone, MAGENTA), "outside the shrunk window: {gone:?}");
        drop(p);
        win.destroy();
    }

    #[test]
    fn present_copies_a_texture() {
        let Some(mut gpu) = gpu_or_skip() else {
            return;
        };
        let _dpi = ThreadDpi::per_monitor_v2();
        let _screen = screen_lock();
        let Some(mut cap) = Capturer::new() else {
            println!("skip: no screen capturer");
            return;
        };
        let (w, h) = (64u32, 32u32);
        let win = TestWindow::create(w, h).expect("test window");
        win.place(520, 200, w, h);
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        // Created at another size, so `resize` really recreates the buffers.
        let mut p = Presenter::new(&gpu, &dcomp, win.0, 240, 120).expect("Presenter");
        let rt = Rt::new(&gpu.device, w, h, BGRA, true, true).expect("Rt");
        gpu.clear(rt.rtv(), [51.0 / 255.0, 204.0 / 255.0, 102.0 / 255.0, 1.0]);
        p.resize(w, h).expect("resize");
        assert_eq!((p.w, p.h), (w, h));
        // The copy of `present` on its own, read back from the back buffer.
        p.copy_in(&rt.tex).expect("copy_in");
        let back = p.back_buffer().expect("back buffer");
        let mut words = Vec::new();
        gpu.read_words(&back, w, h, BGRA, &mut words)
            .expect("read_words");
        drop(back);
        assert_eq!(
            words,
            vec![0xFF33_CC66u32; (w * h) as usize],
            "back buffer after the copy"
        );
        p.submit().expect("submit");
        win.show();
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, GREEN),
            || p.present(&rt.tex).expect("present"),
        );
        let (x, y, ..) = win.rect();
        let seen = g.at(x + w as i32 / 2, y + h as i32 / 2);
        assert!(close(seen, GREEN), "cleared texture on screen: {seen:?}");
        // The public path on the same chain.
        p.present(&rt.tex).expect("present");
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, GREEN),
            || p.present(&rt.tex).expect("present"),
        );
        let seen = g.at(x + w as i32 / 2, y + h as i32 / 2);
        assert!(close(seen, GREEN), "after present(): {seen:?}");
        // A source of another size is refused instead of copied.
        let small = Rt::new(&gpu.device, 16, 16, BGRA, true, true).expect("Rt");
        let err = p.present(&small.tex).expect_err("a 16x16 source");
        assert!(err.contains("Presenter::present"), "{err}");
        // The other drop order (window first, presenter last) is fine too.
        win.destroy();
        drop(p);
    }

    /// What the integration must know about a window that moves, hides and
    /// shows again: the target follows the `HWND` and keeps its last frame.
    #[test]
    fn presenter_follows_move_and_hide() {
        let Some(gpu) = gpu_or_skip() else {
            return;
        };
        let _dpi = ThreadDpi::per_monitor_v2();
        let _screen = screen_lock();
        let Some(mut cap) = Capturer::new() else {
            println!("skip: no screen capturer");
            return;
        };
        let (w, h) = (240u32, 120u32);
        let win = TestWindow::create(w, h).expect("test window");
        win.place(200, 200, w, h);
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        let mut p = Presenter::new(&gpu, &dcomp, win.0, w, h).expect("Presenter");
        let magenta = solid(w, h, B_MAGENTA);
        let yellow = solid(w, h, B_YELLOW);
        p.present_bgra(w, h, &magenta)
            .expect("present_bgra");
        win.show();
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, MAGENTA),
            || p.present_bgra(w, h, &magenta).expect("present_bgra"),
        );
        let (x, y, ..) = win.rect();
        let seen = g.at(x + w as i32 / 2, y + h as i32 / 2);
        assert!(close(seen, MAGENTA), "before the move: {seen:?}");

        // Move far enough that the old and the new rect do not overlap.
        let (x2, y2) = (x + 480, y);
        win.place(x2, y2, w, h);
        let (g, grabs, wait) = settle(&mut cap, &win, |c| close(c, MAGENTA), || {});
        let moved = g.at(x2 + w as i32 / 2, y2 + h as i32 / 2);
        // A second grab covers the old place.
        let old_grab = Grab::take(&mut cap, x, y, w as usize, h as usize)
            .expect("grab of the old place");
        let old = old_grab.at(x + w as i32 / 2, y + h as i32 / 2);
        println!(
            "move: the visual is at the new place after {grabs} grab(s), {:.0} ms",
            wait.as_secs_f64() * 1e3
        );
        assert!(close(moved, MAGENTA), "after SetWindowPos: {moved:?}");
        assert!(!close(old, MAGENTA), "the old place still shows it: {old:?}");

        // Hide: gone without a re-present, and presenting is still accepted.
        win.hide();
        let (g, grabs, wait) = settle(&mut cap, &win, |c| !close(c, MAGENTA), || {});
        let hidden = g.at(x2 + w as i32 / 2, y2 + h as i32 / 2);
        println!(
            "hide: off the screen after {grabs} grab(s), {:.0} ms",
            wait.as_secs_f64() * 1e3
        );
        assert!(!close(hidden, MAGENTA), "hidden window still visible: {hidden:?}");
        let r = p.present_bgra(w, h, &yellow);
        println!("present while hidden: {}", if r.is_ok() { "Ok" } else { "Err" });
        r.expect("present_bgra on a hidden window");

        // Show again: the frame presented while hidden is there, no commit.
        win.show();
        let (g, grabs, wait) = settle(
            &mut cap,
            &win,
            |c| close(c, YELLOW),
            || p.present_bgra(w, h, &yellow).expect("present_bgra"),
        );
        let again = g.at(x2 + w as i32 / 2, y2 + h as i32 / 2);
        println!(
            "show: the last frame is back after {grabs} grab(s), {:.0} ms",
            wait.as_secs_f64() * 1e3
        );
        assert!(close(again, YELLOW), "after SW_SHOWNOACTIVATE: {again:?}");
        drop(p);
        win.destroy();
    }

    /// The point of the composition path: transparent pixels are the desktop,
    /// a half-transparent pixel is `src + desktop * (255 - a) / 255` on the
    /// 8-bit sRGB values (what the capture path assumes when it un-blends a
    /// frame).
    #[test]
    fn presenter_transparent_pixels_show_the_desktop() {
        let Some(gpu) = gpu_or_skip() else {
            return;
        };
        let _dpi = ThreadDpi::per_monitor_v2();
        let _screen = screen_lock();
        let Some(mut cap) = Capturer::new() else {
            println!("skip: no screen capturer");
            return;
        };
        let (w, h) = (240u32, 120u32);
        let win = TestWindow::create(w, h).expect("test window");
        win.place(200, 200, w, h);
        let (x, y, ww, hh) = win.rect();
        // The desktop under the window, before anything is shown.
        let Some(base) = Grab::take(&mut cap, x, y, ww as usize, hh as usize) else {
            panic!("baseline grab failed");
        };
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        let mut p = Presenter::new(&gpu, &dcomp, win.0, w, h).expect("Presenter");
        // Left third opaque magenta, middle third nothing, right third
        // half-transparent yellow: premultiplied `(b, g, r, a) =
        // (0, 128, 128, 128)`, i.e. `src = [128, 128, 0]` in r, g, b.
        const HALF: Rgb = [128, 128, 0];
        let mut bytes = Vec::with_capacity(w as usize * h as usize * 4);
        for _ in 0..h {
            for px in 0..w {
                bytes.extend_from_slice(match px / (w / 3) {
                    0 => &B_MAGENTA,
                    1 => &[0, 0, 0, 0],
                    _ => &[0, 128, 128, 128],
                });
            }
        }
        p.present_bgra(w, h, &bytes)
            .expect("present_bgra");
        win.show();
        let (g, ..) = settle(
            &mut cap,
            &win,
            |c| close(c, MAGENTA),
            || p.present_bgra(w, h, &bytes).expect("present_bgra"),
        );
        let (x, y, ..) = win.rect();
        let mut worst_clear = 0;
        let mut worst_half = 0;
        for py in [30, 60, 90] {
            // Pixel-exact: the colour boundaries of the chain land between the
            // same screen pixels (the visual does not scale it).
            let left = g.at(x + 79, y + py);
            let clear0 = g.at(x + 80, y + py);
            assert!(close(left, MAGENTA), "last magenta pixel: {left:?}");
            assert!(
                close(clear0, base.at(x + 80, y + py)),
                "first clear pixel: {clear0:?}"
            );
            let clear1 = g.at(x + 159, y + py);
            assert!(
                close(clear1, base.at(x + 159, y + py)),
                "last clear pixel: {clear1:?}"
            );
            // Middle third: exactly the desktop.
            for px in [110, 120, 130] {
                let (got, was) = (g.at(x + px, y + py), base.at(x + px, y + py));
                worst_clear = worst_clear.max((0..3).map(|k| (got[k] - was[k]).abs()).max().unwrap());
                assert!(close(got, was), "clear pixel ({px}, {py}): {got:?}, desktop is {was:?}");
            }
            // Right third: `src + desktop * (255 - a) / 255`, a = 128.
            for px in [180, 200, 220] {
                let (got, was) = (g.at(x + px, y + py), base.at(x + px, y + py));
                let want: Rgb = std::array::from_fn(|k| HALF[k] + was[k] * 127 / 255);
                worst_half = worst_half.max((0..3).map(|k| (got[k] - want[k]).abs()).max().unwrap());
                assert!(
                    (0..3).all(|k| (got[k] - want[k]).abs() <= TOL),
                    "half-transparent pixel ({px}, {py}): {got:?}, desktop {was:?}, want {want:?}"
                );
            }
        }
        println!(
            "transparency: alpha 0 vs desktop worst channel diff {worst_clear}, \
             alpha 128 vs src + desktop * 127/255 worst {worst_half}"
        );
        drop(p);
        win.destroy();
    }
}
