//! Per-app GPU state for the glass widgets: each widget's textures (glass
//! layer, UI overlay, snap flash, final composite), the ring of its presented
//! frames, the desktop grabs and the glue to the capture passes.

use std::collections::VecDeque;

use tiny_skia::Pixmap;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::capture::{RingFrame, TargetCapture, Unblend, RING};
use super::core::{Gpu, Rt, BGRA};
use super::glass::{GpuBlur, GpuGlass};
use super::grabber::{GrabSpecs, Grabber};
use super::present::{Dcomp, Presenter};
use crate::gfx::canvas::pixmap_to_bgra;
use crate::glass::capture::{Capturer, Plane};
use crate::glass::worker::{TARGET_COUNT, TARGET_DESKTOP_BASE};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuMode {
    /// GPU un-blend, blur, glass shader, composite and DirectComposition.
    Full,
    /// The CPU glass pipeline presenting through the composition swap chains
    /// (the GPU shader stack is unavailable).
    CpuOnDcomp,
}

/// Outcome of probing one widget against a desktop grab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pump {
    NotAttached,
    /// The grab failed or no presented frame explains the screen (the widget
    /// is covered, or its frame is still in flight).
    Missed,
    Unchanged,
    Published,
}

/// GPU state of one glass widget.
pub struct WidgetGpu {
    pub cap: TargetCapture,
    pub blur: GpuBlur,
    /// Glass layer (premultiplied), the cached result of the glass pass.
    pub glass: Rt,
    /// UI overlay (premultiplied), uploaded from the tiny-skia UI pixmap.
    pub ui: Rt,
    /// Snap-flash overlay; empty unless a flash is showing.
    pub fx: Rt,
    /// The last composite — exactly what was presented.
    pub out: Rt,
    /// Presented frames, newest first (what the capture subtracts).
    pub ring: VecDeque<RingFrame>,
    pub w: u32,
    pub h: u32,
    /// Window position the ring frames are tagged with.
    pub pos: (i32, i32),
    pub glass_key: u64,
    pub ui_valid: bool,
    pub fx_valid: bool,
    bgra: Vec<u8>,
}

impl WidgetGpu {
    pub fn new(dev: &ID3D11Device) -> Self {
        let t = || Rt::new(dev, 1, 1, BGRA, true, true).expect("1x1 render target");
        Self {
            cap: TargetCapture::new(dev),
            blur: GpuBlur::new(dev),
            glass: t(),
            ui: t(),
            fx: t(),
            out: t(),
            ring: VecDeque::new(),
            w: 1,
            h: 1,
            pos: (0, 0),
            glass_key: 0,
            ui_valid: false,
            fx_valid: false,
            bgra: Vec::new(),
        }
    }

    /// Recreates the layer textures when the window size changed. The
    /// presented frames stay: until a plane of the new size exists they are
    /// what the screen shows (scaled), so they still explain it and the last
    /// one can be reused instead of the fallback.
    pub fn ensure(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<(), String> {
        if self.w == w.max(1) && self.h == h.max(1) && self.out.w == w.max(1) {
            return Ok(());
        }
        let (w, h) = (w.max(1), h.max(1));
        let tex = || Rt::new(&gpu.device, w, h, BGRA, true, true);
        self.glass = tex()?;
        self.ui = tex()?;
        self.fx = tex()?;
        self.out = tex()?;
        for t in [&self.glass, &self.ui, &self.fx, &self.out] {
            gpu.clear(t.rtv(), [0.0; 4]);
        }
        self.w = w;
        self.h = h;
        self.ui_valid = false;
        self.fx_valid = false;
        self.bgra.clear();
        // The cached glass layer belonged to the old size.
        self.glass_key = 0;
        Ok(())
    }

    fn upload(&mut self, gpu: &Gpu, pix: &Pixmap, flash: bool) {
        pixmap_to_bgra(pix, &mut self.bgra);
        if self.bgra.len() != self.w as usize * self.h as usize * 4 {
            return;
        }
        let bgra = &self.bgra;
        let dst = if flash { &self.fx } else { &self.ui };
        dst.upload(&gpu.ctx, bgra, self.w as usize * 4);
        if flash {
            self.fx_valid = true;
        } else {
            self.ui_valid = true;
        }
    }

    pub fn upload_ui(&mut self, gpu: &Gpu, pix: &Pixmap) {
        self.upload(gpu, pix, false);
    }

    pub fn upload_fx(&mut self, gpu: &Gpu, pix: &Pixmap) {
        self.upload(gpu, pix, true);
    }

    pub fn clear_fx(&mut self, gpu: &Gpu) {
        if self.fx_valid {
            gpu.clear(self.fx.rtv(), [0.0; 4]);
        }
        self.fx_valid = false;
    }

    /// `out` = glass layer, then the UI overlay, then the snap flash.
    pub fn composite(&mut self, gpu: &Gpu, u: &mut Unblend) {
        gpu.copy(&self.out.tex, &self.glass.tex);
        self.overlays(gpu, u);
    }

    /// `out` = the UI overlay, then the snap flash, over what is already there
    /// (the tail of [`WidgetGpu::reuse_last`]).
    pub fn overlays(&mut self, gpu: &Gpu, u: &mut Unblend) {
        if self.ui_valid {
            let srv = self.ui.srv().clone();
            u.blit(gpu, &self.out, &srv, false, true);
        }
        self.overlay_fx(gpu, u);
    }

    /// `out` = the snap flash over what is already there. For a reused frame
    /// the UI is part of that frame already.
    pub fn overlay_fx(&mut self, gpu: &Gpu, u: &mut Unblend) {
        if self.fx_valid {
            let srv = self.fx.srv().clone();
            u.blit(gpu, &self.out, &srv, false, true);
        }
    }

    /// Makes the last presented frame the composite (linearly scaled when the
    /// window was just resized) — the GPU twin of `blit_last_frame`. Call
    /// [`WidgetGpu::overlays`] afterwards for the layers that go on top.
    pub fn reuse_last(&mut self, gpu: &Gpu, u: &mut Unblend) -> bool {
        let Some(f) = self.ring.front() else {
            return false;
        };
        // Only a frame of the current window size may be reused: stretching a
        // previous shape (full recycle card <-> dock bubble) into a resized
        // window would show the old UI squeezed for a frame.
        if f.w != self.w as i32 || f.h != self.h as i32 {
            return false;
        }
        let srv = f.rt.srv().clone();
        u.blit(gpu, &self.out, &srv, true, false);
        true
    }

    /// Whether a presented frame of the current size can be reused.
    pub fn has_last(&self) -> bool {
        self.ring
            .front()
            .is_some_and(|f| f.w == self.w as i32 && f.h == self.h as i32)
    }
}

/// The inputs of one glass pass on the GPU: the published plane of a widget
/// and its cached blur.
pub struct GpuBackdrop {
    pub srv: ID3D11ShaderResourceView,
    pub w: usize,
    pub h: usize,
    pub gen: u64,
    /// Plane origin on screen (the window rect grown by the capture margin).
    pub x: i32,
    pub y: i32,
    pub blurred: ID3D11ShaderResourceView,
    pub bw: usize,
    pub bh: usize,
    pub bk: f32,
}

impl GpuBackdrop {
    /// A plane that stands in for this backdrop inside a `GlassSpec` on the
    /// GPU path: only its rectangle is meaningful (the glass shader reads the
    /// pixels from the textures), so `px` stays empty.
    pub fn spec_plane(&self) -> Plane {
        Plane {
            w: self.w,
            h: self.h,
            x: self.x,
            y: self.y,
            px: Vec::new(),
            gen: self.gen,
        }
    }
}

pub struct GpuSys {
    pub gpu: Gpu,
    pub dcomp: Dcomp,
    pub glass: Option<GpuGlass>,
    u: Option<Unblend>,
    pub mode: GpuMode,
    pub widgets: [Option<WidgetGpu>; TARGET_COUNT],
    /// Consecutive grab rounds that failed with a GPU error.
    pub errors: u32,
    pub grabs: u64,
    pub published: u64,
    /// The grab thread of the glass widgets: GDI reads of their plane
    /// rectangles (the UI thread never blocks on a grab).
    grabber: Grabber,
    /// Its own grab thread for the desktop widgets, so their (calmer, often
    /// skipped) reads never delay the glass widgets' cadence.
    desk_grabber: Grabber,
    /// Sequence number of the grab last uploaded per widget.
    seen_seq: [u64; TARGET_COUNT],
    /// Synchronous grab for dragging frames.
    capturer: Option<Capturer>,
    words: Vec<u32>,
}

impl GpuSys {
    /// Probes everything the GPU path needs before the first widget window
    /// exists: the D3D11 device, the DirectComposition device and a throwaway
    /// swap chain. The caller creates composition windows only when this
    /// succeeds.
    pub fn probe() -> Result<(Gpu, Dcomp), String> {
        let gpu = Gpu::new()?;
        // The GPU pipeline mirrors the primary output only: on a multi-monitor
        // desktop the widgets on the other monitors would lose their
        // backdrop, so those desktops keep the CPU pipeline (and its layered
        // windows).
        if gpu.outputs > 1 {
            return Err(format!(
                "{} desktop outputs are attached; the GPU pipeline covers the primary output only",
                gpu.outputs
            ));
        }
        let dcomp = Dcomp::new(&gpu)?;
        // Prove the whole presentation stack on a throwaway hidden window:
        // once the widget windows exist as composition windows there is no
        // way back to layered ones.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                crate::sys::win::module_instance(),
                None,
            )
        }
        .map_err(|e| format!("probe window: {e}"))?;
        let shown = Presenter::new(&gpu, &dcomp, hwnd, 1, 1).map(|_| ());
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        shown.map_err(|e| format!("DirectComposition swap chain: {e}"))?;
        Ok((gpu, dcomp))
    }

    /// Starts the GPU pipeline state. The widget windows are already
    /// composition windows, so presentation always goes through the swap
    /// chains; the un-blend passes and the glass shader decide between
    /// [`GpuMode::Full`] and [`GpuMode::CpuOnDcomp`]. The grab thread posts
    /// [`WM_GRAB_READY`](super::grabber::WM_GRAB_READY) to `hwnd`.
    pub fn start(gpu: Gpu, dcomp: Dcomp, hwnd: HWND) -> Self {
        let u = Unblend::new(&gpu);
        let glass = GpuGlass::new(&gpu);
        let mode = match (&u, &glass) {
            (Ok(_), Ok(_)) => GpuMode::Full,
            _ => GpuMode::CpuOnDcomp,
        };
        let capturer = if mode == GpuMode::Full {
            Capturer::new()
        } else {
            None
        };
        crate::log_info!(
            "gpu pipeline: mode={mode:?} adapter={} output=({},{}) {}x{} unblend={} glass={}",
            gpu.adapter,
            gpu.out.0,
            gpu.out.1,
            gpu.out.2,
            gpu.out.3,
            u.as_ref()
                .map(|_| "ok".to_string())
                .unwrap_or_else(|e| e.clone()),
            glass
                .as_ref()
                .map(|_| "ok".to_string())
                .unwrap_or_else(|e| e.clone())
        );
        Self {
            gpu,
            dcomp,
            glass: glass.ok(),
            u: u.ok(),
            mode,
            widgets: std::array::from_fn(|_| None),
            errors: 0,
            grabs: 0,
            published: 0,
            grabber: Grabber::start(hwnd),
            desk_grabber: Grabber::start(hwnd),
            seen_seq: [0; TARGET_COUNT],
            capturer,
            words: Vec::new(),
        }
    }

    /// The plane rectangles the grab threads should read from now on: the
    /// glass widgets go to the main grab thread, the desktop widgets to their
    /// own.
    pub fn set_specs(&self, specs: GrabSpecs) {
        let (main, desk): (GrabSpecs, GrabSpecs) = specs
            .into_iter()
            .partition(|s| s.0 < TARGET_DESKTOP_BASE);
        self.grabber.set_specs(main);
        self.desk_grabber.set_specs(desk);
    }

    pub fn set_busy(&self, busy: bool) {
        self.grabber.set_busy(busy);
        self.desk_grabber.set_busy(busy);
    }

    pub fn set_live(&self, live: bool) {
        self.grabber.set_live(live);
        self.desk_grabber.set_live(live);
    }

    /// Grab as soon as possible (one round even with the live backdrop off).
    pub fn request(&self) {
        self.grabber.request();
        self.desk_grabber.request();
    }

    /// The desktop behind a glass widget changed: keep the fast cadence.
    pub fn boost(&self) {
        self.grabber.boost();
    }

    /// Pauses / resumes both grab threads (the drag loop takes over the
    /// screen reads while a card or widget is dragged).
    pub fn set_desk_paused(&self, paused: bool) {
        self.grabber.set_paused(paused);
        self.desk_grabber.set_paused(paused);
    }

    /// Stops the grab threads (before their windows go).
    pub fn stop_grabber(&mut self) {
        self.grabber.stop();
        self.desk_grabber.stop();
    }

    pub fn full(&self) -> bool {
        self.mode == GpuMode::Full
    }

    /// Switches to the CPU glass pipeline (presenting through the swap
    /// chains) after GPU errors.
    pub fn degrade(&mut self, reason: &str) {
        if self.mode == GpuMode::CpuOnDcomp {
            return;
        }
        crate::log_info!("gpu pipeline degraded to the CPU glass pipeline: {reason}");
        self.mode = GpuMode::CpuOnDcomp;
        self.capturer = None;
        for w in self.widgets.iter_mut().flatten() {
            w.cap.drop_plane();
        }
    }

    /// Releases the GPU state of a widget whose window is gone.
    pub fn detach(&mut self, target: usize) {
        self.widgets[target] = None;
    }

    /// Brings the widget's textures to its window size and returns its
    /// published plane together with the cached blur of that plane (the GPU
    /// twin of `valid_plane` + `BlurCache::get`). `None` when the widget has
    /// no matching plane (yet): the caller paints the fallback glass.
    pub fn backdrop(
        &mut self,
        target: usize,
        rect: (i32, i32, i32, i32),
        size: (u32, u32),
        sigma: f32,
    ) -> Result<Option<GpuBackdrop>, String> {
        let Some(w) = self.widgets[target].as_mut() else {
            return Ok(None);
        };
        w.ensure(&self.gpu, size.0, size.1)?;
        let Some(p) = w.cap.plane_at(rect) else {
            return Ok(None);
        };
        let Some(glass) = self.glass.as_mut() else {
            return Ok(None);
        };
        let (blurred, (bw, bh), bk) = w.blur.get(
            &self.gpu,
            glass,
            &p.srv,
            p.w,
            p.h,
            p.gen,
            sigma,
        )?;
        Ok(Some(GpuBackdrop {
            srv: p.srv.clone(),
            w: p.w,
            h: p.h,
            gen: p.gen,
            x: p.x,
            y: p.y,
            blurred,
            bw,
            bh,
            bk,
        }))
    }

    /// Adaptive ink of a widget's text, sampled from its blurred plane on the
    /// GPU (the twin of `card_text_light` / `glass_text_light`).
    #[allow(clippy::too_many_arguments)]
    pub fn ink(
        &mut self,
        blur: &ID3D11ShaderResourceView,
        bw: usize,
        bh: usize,
        bk: f32,
        plane_xy: (i32, i32),
        band1: [f32; 4],
        band2: Option<[f32; 4]>,
        tint_a: f32,
        tint_luma: f32,
    ) -> Result<[f32; 2], String> {
        let Some(u) = self.u.as_mut() else {
            return Ok([0.0; 2]);
        };
        u.ink(
            &mut self.gpu, blur, bw, bh, bk, plane_xy, band1, band2, tint_a, tint_luma,
        )
    }

    /// Runs one frame of a widget: `paint` fills its glass layer (or makes the
    /// last presented frame the composite and says so), then the overlays go
    /// on top and the result is composited. Returns the composite — exactly
    /// the texture to present and to record with [`GpuSys::frame_presented`].
    ///
    /// `ui` is uploaded when `ui_dirty` or after a resize; `fx` (the snap
    /// flash) is uploaded whenever it is given and cleared otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        target: usize,
        ui: Option<&Pixmap>,
        fx: Option<&Pixmap>,
        ui_dirty: bool,
        paint: impl FnOnce(&Gpu, &mut WidgetGpu, &GpuGlass, &mut Unblend) -> Result<bool, String>,
    ) -> Result<ID3D11Texture2D, String> {
        let w = self.widgets[target]
            .as_mut()
            .ok_or("widget not attached to the GPU")?;
        let glass = self.glass.as_ref().ok_or("glass shader unavailable")?;
        let u = self.u.as_mut().ok_or("desktop capture unavailable")?;
        let gpu = &self.gpu;
        let reused = paint(gpu, w, glass, u)?;
        if ui_dirty || !w.ui_valid {
            if let Some(ui) = ui {
                w.upload_ui(gpu, ui);
            }
        }
        match fx {
            Some(fx) => w.upload_fx(gpu, fx),
            None => w.clear_fx(gpu),
        }
        if reused {
            // The reused frame is a finished composite: only the flash goes on top.
            w.overlay_fx(gpu, u);
        } else {
            w.composite(gpu, u);
        }
        Ok(w.out.tex.clone())
    }

    /// Creates the GPU state of a widget window (composition swap chain
    /// included). Called right after the window exists.
    pub fn attach(&mut self, hwnd: HWND, w: u32, h: u32) -> Result<(WidgetGpu, Presenter), String> {
        let wg = WidgetGpu::new(&self.gpu.device);
        let presenter = Presenter::new(&self.gpu, &self.dcomp, hwnd, w, h)?;
        Ok((wg, presenter))
    }

    /// Creates the swap chain of a widget window.
    pub fn presenter(&self, hwnd: HWND, w: u32, h: u32) -> Result<Presenter, String> {
        Presenter::new(&self.gpu, &self.dcomp, hwnd, w, h)
    }

    /// Probes the newest desktop grab of `target` (uploaded by the grab
    /// thread) against the ring of presented frames and publishes the plane
    /// when the desktop changed. `Pump::Unchanged` also when there is no
    /// fresh grab yet.
    /// Tells the capture ring where the window's presented frame currently
    /// sits on screen. Normally this equals the capture rect, but the status
    /// bar keeps its capture rect pinned at the resting top-edge position while
    /// its window slides in/out, so the ring must track the real window pos.
    pub fn set_ring_pos(&mut self, target: usize, pos: (i32, i32)) {
        let Some(w) = self.widgets[target].as_mut() else {
            return;
        };
        if w.pos != pos {
            w.pos = pos;
            // Only the newest frame can still be on screen after a move.
            if let Some(f) = w.ring.front_mut() {
                f.x = pos.0;
                f.y = pos.1;
            }
            w.ring.truncate(1);
        }
    }

    pub fn pump_slot(
        &mut self,
        target: usize,
        pos: (i32, i32),
        size: (u32, u32),
        margin: i32,
        occluders: &[(i32, i32, i32, i32)],
        defer_publish: bool,
    ) -> Result<Pump, String> {
        if self.mode != GpuMode::Full || self.widgets[target].is_none() {
            return Ok(Pump::NotAttached);
        }
        let rect = (
            pos.0 - margin,
            pos.1 - margin,
            size.0 as i32 + 2 * margin,
            size.1 as i32 + 2 * margin,
        );
        let (w, h) = (rect.2.max(0) as u32, rect.3.max(0) as u32);
        let slots = if target >= TARGET_DESKTOP_BASE {
            self.desk_grabber.slots()
        } else {
            self.grabber.slots()
        };
        let slot = &slots[target];
        let s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if s.seq == 0 || s.w != w || s.h != h {
            return Ok(Pump::Unchanged);
        }
        let seq = s.seq;
        if seq != self.seen_seq[target] {
            // Always consume and upload the grab even when publishing is
            // deferred: each slot carries only the delta since the previous
            // grab, so skipping uploads would lose those deltas from the
            // cached screen texture.
            let mut s = s;
            super::capture::mask_occluders(&mut s.words, rect, occluders);
            let wg = self.widgets[target].as_mut().expect("checked above");
            wg.ensure(&self.gpu, size.0, size.1)?;
            let uploaded = match s.dirty {
                None => wg.cap.upload_words(&self.gpu, s.w, s.h, &s.words),
                Some(b) => wg.cap.upload_box(&self.gpu, s.w, s.h, &s.words, b),
            };
            if !uploaded {
                return Ok(Pump::Unchanged);
            }
            drop(s);
            self.seen_seq[target] = seq;
        } else {
            drop(s);
        }
        if defer_publish {
            return Ok(Pump::Unchanged);
        }
        self.after_upload(target, pos, rect)
    }

    /// Synchronous grab (dragging frames): grabs the desktop under the widget
    /// right now, probes and publishes.
    pub fn pump_sync(
        &mut self,
        target: usize,
        pos: (i32, i32),
        size: (u32, u32),
        margin: i32,
        occluders: &[(i32, i32, i32, i32)],
    ) -> Result<Pump, String> {
        if self.mode != GpuMode::Full || self.widgets[target].is_none() {
            return Ok(Pump::NotAttached);
        }
        let rect = (
            pos.0 - margin,
            pos.1 - margin,
            size.0 as i32 + 2 * margin,
            size.1 as i32 + 2 * margin,
        );
        let Some(cap) = self.capturer.as_mut() else {
            return Ok(Pump::NotAttached);
        };
        let wg = self.widgets[target].as_mut().expect("checked above");
        wg.ensure(&self.gpu, size.0, size.1)?;
        if !wg.cap.grab(&self.gpu, cap, rect, &mut self.words, occluders) {
            wg.cap.misses = wg.cap.misses.saturating_add(1);
            return Ok(Pump::Missed);
        }
        self.after_upload(target, pos, rect)
    }

    /// Probes the upload sitting in the widget's screen texture and publishes
    /// the plane when the desktop changed.
    fn after_upload(
        &mut self,
        target: usize,
        _pos: (i32, i32),
        rect: (i32, i32, i32, i32),
    ) -> Result<Pump, String> {
        let Some(u) = self.u.as_mut() else {
            return Ok(Pump::NotAttached);
        };
        let Some(w) = self.widgets[target].as_mut() else {
            return Ok(Pump::NotAttached);
        };
        let ring = [w.ring.front(), w.ring.get(1), w.ring.get(2)];
        let probe = u.probe(&mut self.gpu, &mut w.cap, rect, ring)?;
        self.grabs += 1;
        if std::env::var_os("RG_GPU_DEBUG").is_some() {
            crate::log_info!(
                "gpu probe t{target} {rect:?}: pick={:?} consistent={} changed={} pixels={} d={:?}",
                probe.pick,
                probe.consistent,
                probe.changed,
                probe.stats[3][3],
                &probe.stats[3][..3]
            );
        }
        match probe.pick {
            None => {
                w.cap.misses = w.cap.misses.saturating_add(1);
                Ok(Pump::Missed)
            }
            Some(k) => {
                w.cap.misses = 0;
                if probe.consistent && probe.changed {
                    u.publish(&self.gpu, &mut w.cap, k)?;
                    self.published += 1;
                    Ok(Pump::Published)
                } else {
                    Ok(Pump::Unchanged)
                }
            }
        }
    }

    /// Records the composite of a widget as presented (it is the next frame
    /// the capture may have to subtract).
    pub fn frame_presented(
        &mut self,
        target: usize,
        pos: (i32, i32),
        size: (u32, u32),
    ) -> Result<(), String> {
        let Some(w) = self.widgets[target].as_mut() else {
            return Ok(());
        };
        let mut entry = w.ring.pop_back().unwrap_or_else(|| RingFrame {
            rt: Rt::new(&self.gpu.device, 1, 1, BGRA, false, true).expect("ring texture"),
            x: pos.0,
            y: pos.1,
            w: size.0 as i32,
            h: size.1 as i32,
        });
        entry.rt.ensure(&self.gpu.device, size.0, size.1, BGRA)?;
        self.gpu.copy(&entry.rt.tex, &w.out.tex);
        entry.x = pos.0;
        entry.y = pos.1;
        entry.w = size.0 as i32;
        entry.h = size.1 as i32;
        w.ring.push_front(entry);
        while w.ring.len() > RING {
            w.ring.pop_back();
        }
        w.pos = pos;
        Ok(())
    }
}
