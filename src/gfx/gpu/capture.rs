//! Desktop capture for the GPU glass pipeline.
//!
//! The desktop under each widget is grabbed with GDI into a per-widget screen
//! texture: the small plane rectangle around the window, read straight from
//! the compositor exactly like the CPU pipeline always did. That grab is in
//! the gamma space the widgets draw in on every desktop — on an HDR desktop
//! it is the only source that holds the SDR desktop the widgets live in (the
//! duplication API hands out HDR-mapped or linear-light composites instead).
//!
//! Everything after the grab runs on the GPU:
//!
//! 1. `probe`: un-blend the three most recently presented frames of the
//!    widget out of that grab in one pass, reduce the per-pixel statistics
//!    (opaque-pixel match, consistency, change count) and read them back in
//!    one go — the GPU twin of `choose_snapshot` / `unblend_consistent` /
//!    `plane_changed` in `glass/worker.rs`.
//! 2. `publish`: fill the holes of the chosen candidate (twin of the
//!    diffusion in `glass/unblend.rs`) and make it the widget's plane.
//!
//! Because the decision is made on the CPU, a grab that changes nothing
//! costs no publish and no present.

use windows::Win32::Graphics::Direct3D11::*;

use crate::glass::capture::Capturer;

use super::core::{Draw, Gpu, Rt, BGRA, RGBA16F, RGBA32F};

/// Maximum mean channel-sum error for an opaque-pixel snapshot match
/// (`worker::MATCH_TOL`).
const MATCH_TOL: f32 = 12.0;
/// Un-blended plane tolerance (`worker::PLANE_TOL`).
const PLANE_TOL: f32 = 14.0;
/// Reduction block of `capture.hlsl` (`BLOCK`).
const BLOCK: u32 = 16;
/// Candidates per probe (newest presented frame first).
pub const RING: usize = 3;

const SRC: &str = include_str!("capture.hlsl");

/// A presented widget frame the capture can subtract from the desktop:
/// the composite that was presented, and where its window was.
pub struct RingFrame {
    pub rt: Rt,
    /// Window rect in virtual-screen px.
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The un-blended desktop under one widget, on the GPU.
pub struct PlaneGpu {
    pub srv: ID3D11ShaderResourceView,
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub gen: u64,
}

/// Per-widget working set of the un-blend passes.
///
/// The per-pixel textures stay compact so a wide status bar / Dock capture
/// doesn't hold tens of megabytes of float scratch per widget: the candidate
/// error masks `m` and the change map `d` are RGBA16F (`m.x` is quarter-scaled
/// by the shader and rescaled on readback), and hole filling reuses the two
/// un-chosen candidate estimates instead of keeping a dedicated `fill` pair.
/// Only `screen` (the grab) and `plane_rt` (the published backdrop) live for
/// the lifetime of the widget.
pub struct TargetCapture {
    /// The desktop grab of the plane rectangle (BGRA8).
    screen: Rt,
    est: [Rt; RING],
    m: [Rt; RING],
    d: Rt,
    small: [Rt; 4],
    last: [Rt; 4],
    /// The four statistic rows packed into one texture for a single readback.
    stats: Rt,
    avg: Rt,
    plane_rt: Rt,
    pub plane: Option<PlaneGpu>,
    /// Plane rect (virtual-screen px) of the last probe.
    pub rect: (i32, i32, i32, i32),
    pub gen: u64,
    /// Consecutive grabs in which no candidate matched the screen.
    pub misses: u32,
}

impl TargetCapture {
    pub fn new(dev: &ID3D11Device) -> Self {
        let f16 = || Rt::new(dev, 1, 1, RGBA16F, true, true).expect("1x1 render target");
        let f32 = || Rt::new(dev, 1, 1, RGBA32F, true, true).expect("1x1 render target");
        Self {
            screen: Rt::new(dev, 1, 1, BGRA, false, true).expect("1x1 texture"),
            est: [f16(), f16(), f16()],
            // Quarter-scaled error sums fit half floats even after block reduction.
            m: [f16(), f16(), f16()],
            d: f16(),
            small: [f32(), f32(), f32(), f32()],
            last: [f32(), f32(), f32(), f32()],
            stats: Rt::new(dev, 1, 4, RGBA32F, true, false).expect("1x4 render target"),
            avg: f32(),
            plane_rt: Rt::new(dev, 1, 1, BGRA, true, true).expect("1x1 render target"),
            plane: None,
            rect: (0, 0, 0, 0),
            gen: 0,
            misses: 0,
        }
    }

    fn ensure(&mut self, dev: &ID3D11Device, w: u32, h: u32) -> Result<(), String> {
        for t in self.est.iter_mut() {
            t.ensure(dev, w, h, RGBA16F)?;
        }
        for t in self.m.iter_mut() {
            t.ensure(dev, w, h, RGBA16F)?;
        }
        self.d.ensure(dev, w, h, RGBA16F)?;
        let (sw, sh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
        for t in self.small.iter_mut() {
            t.ensure(dev, sw, sh, RGBA32F)?;
        }
        Ok(())
    }

    /// Reuses the two candidate estimates that were not picked as the hole
    /// fill ping-pong pair. Valid because `publish` runs immediately after the
    /// `probe` that chose `k`, and the next probe overwrites all three `est`
    /// targets anyway.
    fn fill_scratch(k: usize) -> (usize, usize) {
        ((k + 1) % RING, (k + 2) % RING)
    }

    /// Uploads a desktop grab (`0xAARRGGBB` words, `w x h`) into the widget's
    /// screen texture — the GPU twin of the CPU pump's per-target grab.
    pub fn upload_words(&mut self, gpu: &Gpu, w: u32, h: u32, words: &[u32]) -> bool {
        if w == 0 || h == 0 || words.len() < (w * h) as usize {
            return false;
        }
        if self.screen.ensure(&gpu.device, w, h, BGRA).is_err() {
            return false;
        }
        // `0xAARRGGBB` words are laid out B, G, R, A in little-endian memory
        // (BGRA8), so upload them in place instead of copying into a staging
        // Vec. The texture upload accepts `words.len() * 4` bytes with pitch w*4.
        let n = (w * h) as usize * 4;
        let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, n) };
        self.screen.upload(&gpu.ctx, bytes, w as usize * 4);
        true
    }

    /// Uploads only the box `(x0, y0, x1, y1)` of a grab (`0xAARRGGBB` words,
    /// `w x h`) into the widget's screen texture: the rest of the texture
    /// still holds the previous grab.
    pub fn upload_box(
        &mut self,
        gpu: &Gpu,
        w: u32,
        h: u32,
        words: &[u32],
        b: (u32, u32, u32, u32),
    ) -> bool {
        let (x0, y0, x1, y1) = b;
        if w == 0
            || h == 0
            || x1 <= x0
            || y1 <= y0
            || x1 > w
            || y1 > h
            || words.len() < (w * h) as usize
        {
            return false;
        }
        if self.screen.ensure(&gpu.device, w, h, BGRA).is_err() {
            return false;
        }
        let bx = D3D11_BOX {
            left: x0,
            top: y0,
            front: 0,
            right: x1,
            bottom: y1,
            back: 1,
        };
        let start = y0 as usize * w as usize + x0 as usize;
        unsafe {
            gpu.ctx.UpdateSubresource(
                &self.screen.tex,
                0,
                Some(&bx),
                words.as_ptr().add(start) as *const std::ffi::c_void,
                w * 4,
                0,
            );
        }
        true
    }

    /// Grabs the desktop rectangle `rect` into the widget's screen texture,
    /// masking pixels covered by sibling app windows first.
    pub fn grab(
        &mut self,
        gpu: &Gpu,
        cap: &mut Capturer,
        rect: (i32, i32, i32, i32),
        words: &mut Vec<u32>,
        occluders: &[(i32, i32, i32, i32)],
    ) -> bool {
        let (w, h) = (rect.2.max(0) as u32, rect.3.max(0) as u32);
        if w == 0 || h == 0 || !cap.grab(rect.0, rect.1, w as usize, h as usize, words) {
            return false;
        }
        mask_occluders(words, rect, occluders);
        self.upload_words(gpu, w, h, words)
    }

    /// The published plane when it still matches `rect`.
    pub fn plane_at(&self, rect: (i32, i32, i32, i32)) -> Option<&PlaneGpu> {
        self.plane
            .as_ref()
            .filter(|p| (p.x, p.y, p.w as i32, p.h as i32) == rect)
    }

    pub fn drop_plane(&mut self) {
        self.plane = None;
    }
}

/// Masks pixels of a fresh screen grab (`words`, covering `rect` in virtual
/// screen px) that are covered by sibling app windows (`occluders`). Each
/// masked row is extended from the nearest unmasked pixel beside the
/// occluder, so an animating sibling widget never changes a backdrop plane
/// (and never wakes the target's glass pass). The mask regions lie outside
/// the target's visible glass body — they only touch its capture margin.
pub fn mask_occluders(
    words: &mut [u32],
    rect: (i32, i32, i32, i32),
    occluders: &[(i32, i32, i32, i32)],
) {
    let (rx, ry, rw, rh) = rect;
    if rw <= 0 || rh <= 0 || words.len() < (rw as usize) * (rh as usize) {
        return;
    }
    for &(ox, oy, ow, oh) in occluders {
        if ow <= 0 || oh <= 0 {
            continue;
        }
        let x0 = ox.max(rx);
        let y0 = oy.max(ry);
        let x1 = (ox.saturating_add(ow)).min(rx.saturating_add(rw));
        let y1 = (oy.saturating_add(oh)).min(ry.saturating_add(rh));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        // Nearest column outside the occluder, used to extend each row.
        let fx = if x0 > rx {
            x0 - 1
        } else if x1 < rx + rw {
            x1
        } else {
            rx
        };
        let w = rw as usize;
        for sy in y0..y1 {
            let row = (sy - ry) as usize * w;
            let fill = words[row + (fx - rx) as usize];
            let a = row + (x0 - rx) as usize;
            let b = row + (x1 - rx) as usize;
            words[a..b].fill(fill);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Probe {
    /// Index of the candidate that produced the frame on screen.
    pub pick: Option<usize>,
    pub consistent: bool,
    pub changed: bool,
    /// Raw reduced statistics, per candidate `(opaque error sum, opaque
    /// count, checked, bad)`; the last row holds the change counts and the
    /// pixel count. Kept for the probe tests.
    #[allow(dead_code)]
    pub stats: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapCb {
    plane: [f32; 4],
    screen: [f32; 4],
    self0: [f32; 4],
    self1: [f32; 4],
    self2: [f32; 4],
    misc: [f32; 4],
    extra: [f32; 4],
    ink: [f32; 4],
    ink2: [f32; 4],
    ink3: [f32; 4],
    blit: [f32; 4],
}

impl CapCb {
    const ZERO: CapCb = CapCb {
        plane: [0.0; 4],
        screen: [0.0; 4],
        self0: [0.0; 4],
        self1: [0.0; 4],
        self2: [0.0; 4],
        misc: [0.0; 4],
        extra: [0.0; 4],
        ink: [0.0; 4],
        ink2: [0.0; 4],
        ink3: [0.0; 4],
        blit: [0.0; 4],
    };

    fn self_rect(&mut self, k: usize, r: Option<(i32, i32, i32, i32)>) {
        let v = match r {
            Some((x, y, w, h)) => [x as f32, y as f32, w as f32, h as f32],
            None => [0.0; 4],
        };
        match k {
            0 => self.self0 = v,
            1 => self.self1 = v,
            _ => self.self2 = v,
        }
    }
}

/// The pass machinery of the capture: un-blend, hole filling and the ink
/// samplers. Owned by the UI thread.
pub struct Unblend {
    unblend: ID3D11PixelShader,
    reduce: ID3D11PixelShader,
    reduce_all: ID3D11PixelShader,
    stats_ps: ID3D11PixelShader,
    avg: ID3D11PixelShader,
    avg_all: ID3D11PixelShader,
    fill: ID3D11PixelShader,
    ink_ps: ID3D11PixelShader,
    pub blit: ID3D11PixelShader,
    cb: ID3D11Buffer,
    blank: Rt,
    ink_out: Rt,
    scratch: Vec<f32>,
}

impl Unblend {
    pub fn new(gpu: &Gpu) -> Result<Self, String> {
        let unblend = gpu.compile_ps(SRC, "PSUnblend")?;
        let reduce = gpu.compile_ps(SRC, "PSReduce")?;
        let reduce_all = gpu.compile_ps(SRC, "PSReduceAll")?;
        let stats_ps = gpu.compile_ps(SRC, "PSStats")?;
        let avg = gpu.compile_ps(SRC, "PSAvg")?;
        let avg_all = gpu.compile_ps(SRC, "PSAvgAll")?;
        let fill = gpu.compile_ps(SRC, "PSFill")?;
        let ink_ps = gpu.compile_ps(SRC, "PSInk")?;
        let blit = gpu.compile_ps(SRC, "PSBlit")?;
        let blank = Rt::new(&gpu.device, 1, 1, BGRA, true, true)?;
        gpu.clear(blank.rtv(), [0.0; 4]);
        let ink_out = Rt::new(&gpu.device, 1, 1, RGBA32F, true, false)?;
        let cb = gpu.cb(&CapCb::ZERO)?;
        Ok(Self {
            unblend,
            reduce,
            reduce_all,
            stats_ps,
            avg,
            avg_all,
            fill,
            ink_ps,
            blit,
            cb,
            blank,
            ink_out,
            scratch: Vec::new(),
        })
    }

    /// Un-blends every candidate out of the widget's screen grab, reduces the
    /// statistics and reads them back (one GPU sync).
    pub fn probe(
        &mut self,
        gpu: &mut Gpu,
        t: &mut TargetCapture,
        rect: (i32, i32, i32, i32),
        ring: [Option<&RingFrame>; RING],
    ) -> Result<Probe, String> {
        let (w, h) = (rect.2 as u32, rect.3 as u32);
        if w == 0 || h == 0 {
            return Ok(Probe {
                pick: None,
                consistent: false,
                changed: false,
                stats: [[0.0; 4]; 4],
            });
        }
        t.rect = rect;
        t.ensure(&gpu.device, w, h)?;
        let missing = t.plane_at(rect).is_none();
        let mut cb = CapCb {
            plane: [rect.0 as f32, rect.1 as f32, w as f32, h as f32],
            // The grab texture holds exactly the plane rectangle: its texel
            // (0, 0) is the screen pixel `(rect.0, rect.1)`.
            screen: [rect.0 as f32, rect.1 as f32, w as f32, h as f32],
            misc: [
                if missing { 0.0 } else { 1.0 },
                PLANE_TOL,
                0.0,
                0.0,
            ],
            ..CapCb::ZERO
        };
        let blank = self.blank.srv();
        let last = t.plane_at(rect).map(|p| &p.srv).unwrap_or(blank);
        let mut d = Draw::new(&self.unblend, w, h)
            .rt(t.est[0].rtv())
            .rt(t.est[1].rtv())
            .rt(t.est[2].rtv())
            .rt(t.m[0].rtv())
            .rt(t.m[1].rtv())
            .rt(t.m[2].rtv())
            .rt(t.d.rtv())
            .srv(0, t.screen.srv())
            .srv(4, last);
        for (k, slot) in ring.iter().enumerate() {
            cb.self_rect(k, slot.map(|s| (s.x, s.y, s.w, s.h)));
            d = d.srv(1 + k, slot.map(|s| s.rt.srv()).unwrap_or(blank));
        }
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(&d.with_cb(&self.cb));

        let (sw, sh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
        cb.plane = [0.0, 0.0, w as f32, h as f32];
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.reduce, sw, sh)
                .rt(t.small[0].rtv())
                .rt(t.small[1].rtv())
                .rt(t.small[2].rtv())
                .rt(t.small[3].rtv())
                .srv(1, t.m[0].srv())
                .srv(2, t.m[1].srv())
                .srv(3, t.m[2].srv())
                .srv(4, t.d.srv())
                .with_cb(&self.cb),
        );
        cb.misc = [0.0, 0.0, sw as f32, sh as f32];
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.reduce_all, 1, 1)
                .rt(t.last[0].rtv())
                .rt(t.last[1].rtv())
                .rt(t.last[2].rtv())
                .rt(t.last[3].rtv())
                .srv(1, t.small[0].srv())
                .srv(2, t.small[1].srv())
                .srv(3, t.small[2].srv())
                .srv(4, t.small[3].srv())
                .with_cb(&self.cb),
        );
        gpu.draw(
            &Draw::new(&self.stats_ps, 1, 4)
                .rt(t.stats.rtv())
                .srv(1, t.last[0].srv())
                .srv(2, t.last[1].srv())
                .srv(3, t.last[2].srv())
                .srv(4, t.last[3].srv()),
        );
        gpu.read_f32(&t.stats.tex, 1, 4, &mut self.scratch)?;
        let mut s = [[0f32; 4]; 4];
        for i in 0..4 {
            s[i].copy_from_slice(&self.scratch[i * 4..i * 4 + 4]);
        }
        // Undo the shader's 0.25 error pre-scale (see `unblendOne`).
        for row in s.iter_mut().take(RING) {
            row[0] *= 4.0;
        }
        Ok(decide(&s, ring, missing))
    }

    /// Fills the holes of candidate `k` and makes it the widget's plane.
    pub fn publish(&mut self, gpu: &Gpu, t: &mut TargetCapture, k: usize) -> Result<(), String> {
        let (w, h) = (t.rect.2.max(0) as u32, t.rect.3.max(0) as u32);
        let (sw, sh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
        let mut cb = CapCb {
            plane: [t.rect.0 as f32, t.rect.1 as f32, w as f32, h as f32],
            screen: [t.rect.0 as f32, t.rect.1 as f32, w as f32, h as f32],
            ..CapCb::ZERO
        };
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.avg, sw, sh)
                .rt(t.small[0].rtv())
                .rt(t.small[1].rtv())
                .rt(t.small[2].rtv())
                .rt(t.small[3].rtv())
                .srv(1, t.est[k].srv())
                .with_cb(&self.cb),
        );
        cb.misc = [0.0, 0.0, sw as f32, sh as f32];
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.avg_all, 1, 1)
                .rt(t.avg.rtv())
                .srv(1, t.small[0].srv())
                .with_cb(&self.cb),
        );
        // Seed, three relaxations, and the fourth relaxation writing the
        // 8-bit plane (the CPU loop seeds once and relaxes four times). The
        // two non-chosen estimates double as the ping-pong fill scratch.
        let (fa, fb) = TargetCapture::fill_scratch(k);
        cb.misc = [0.0; 4];
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.fill, w, h)
                .rt(t.est[fa].rtv())
                .srv(1, t.est[k].srv())
                .srv(2, t.avg.srv())
                .with_cb(&self.cb),
        );
        cb.misc[2] = 1.0;
        gpu.set_cb(&self.cb, &cb);
        for i in 0..3 {
            let (src, dst) = if i % 2 == 0 { (fa, fb) } else { (fb, fa) };
            gpu.draw(
                &Draw::new(&self.fill, w, h)
                    .rt(t.est[dst].rtv())
                    .srv(1, t.est[src].srv())
                    .with_cb(&self.cb),
            );
        }
        t.plane_rt.ensure(&gpu.device, w, h, BGRA)?;
        cb.misc[2] = 2.0;
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.fill, w, h)
                .rt(t.plane_rt.rtv())
                .srv(1, t.est[fb].srv())
                .with_cb(&self.cb),
        );
        t.gen = t.gen.wrapping_add(1);
        t.plane = Some(PlaneGpu {
            srv: t.plane_rt.srv().clone(),
            x: t.rect.0,
            y: t.rect.1,
            w: t.rect.2.max(0) as usize,
            h: t.rect.3.max(0) as usize,
            gen: t.gen,
        });
        Ok(())
    }

    /// Adaptive ink of the card / media texts: twin of `card_text_light` and
    /// `glass_text_light`, sampled from the blurred plane on the GPU.
    #[allow(clippy::too_many_arguments)]
    pub fn ink(
        &mut self,
        gpu: &mut Gpu,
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
        let cb = CapCb {
            plane: [plane_xy.0 as f32, plane_xy.1 as f32, 0.0, 0.0],
            extra: [bk, bw as f32, bh as f32, 0.0],
            ink: band1,
            ink2: band2.unwrap_or(band1),
            ink3: [
                tint_a,
                tint_luma,
                if band2.is_some() { 1.0 } else { 0.0 },
                0.0,
            ],
            ..CapCb::ZERO
        };
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.ink_ps, 1, 1)
                .rt(self.ink_out.rtv())
                .srv(1, blur)
                .with_cb(&self.cb),
        );
        gpu.read_f32(&self.ink_out.tex, 1, 1, &mut self.scratch)?;
        Ok([self.scratch[0], self.scratch[1]])
    }

    /// Draws `src` over the whole `dst` (optionally filtered / blended).
    pub fn blit(
        &mut self,
        gpu: &Gpu,
        dst: &Rt,
        src: &ID3D11ShaderResourceView,
        linear: bool,
        blend: bool,
    ) {
        let cb = CapCb {
            blit: [1.0 / dst.w as f32, 1.0 / dst.h as f32, 0.0, 0.0],
            ..CapCb::ZERO
        };
        gpu.set_cb(&self.cb, &cb);
        gpu.draw(
            &Draw::new(&self.blit, dst.w, dst.h)
                .rt(dst.rtv())
                .srv(1, src)
                .filtered(linear)
                .over(blend)
                .with_cb(&self.cb),
        );
    }
}

fn decide(s: &[[f32; 4]; 4], ring: [Option<&RingFrame>; RING], missing: bool) -> Probe {
    // s[0..3] = (opaque error sum, opaque count, checked, bad) per candidate,
    // s[3]    = (change counts, pixel count). Without a published plane every
    // consistent frame counts as a change (the worker's `missing` case).
    let limit = (s[3][3] / 1500.0).clamp(12.0, 400.0);
    let mut pick = None;
    let mut best = f32::MAX;
    for k in 0..RING {
        if ring[k].is_none() {
            continue;
        }
        let m = s[k];
        // `unblend_consistent`: at most 0.5 % of the checked pixels may be
        // impossible for this snapshot.
        let consistent = m[2] <= 0.5 || m[3] * 200.0 <= m[2];
        // Opaque pixels are what a frame is matched by. A frame without any
        // has nothing to match: it only counts when the screen is consistent
        // with it (a stale or unrelated grab would else "match" every frame).
        let score = if m[1] > 0.5 {
            m[0] / m[1]
        } else if consistent {
            0.0
        } else {
            f32::MAX
        };
        if score <= MATCH_TOL && score < best {
            best = score;
            pick = Some(k);
        }
    }
    match pick {
        None => Probe {
            pick: None,
            consistent: false,
            changed: false,
            stats: *s,
        },
        Some(k) => {
            let m = s[k];
            Probe {
                pick: Some(k),
                consistent: m[2] <= 0.5 || m[3] * 200.0 <= m[2],
                changed: missing || s[3][k] >= limit,
                stats: *s,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu_or_skip() -> Option<Gpu> {
        match Gpu::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("skip: {e}");
                None
            }
        }
    }

    /// Uploads `0xAARRGGBB` words as a BGRA texture.
    fn layer(gpu: &Gpu, w: usize, h: usize, px: &[u32]) -> Rt {
        let mut bytes = Vec::with_capacity(w * h * 4);
        for s in px {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let rt = Rt::new(&gpu.device, w as u32, h as u32, BGRA, false, true).expect("layer");
        rt.upload(&gpu.ctx, &bytes, w * 4);
        rt
    }

    /// Un-blends a glass body with an opaque glyph out of a synthetic screen
    /// and checks that the published plane is the original desktop.
    #[test]
    fn unblend_recovers_the_desktop_under_the_widget() {
        let Some(mut gpu) = gpu_or_skip() else { return };
        let (w, h) = (96usize, 64usize);
        // A non-zero plane origin: every coordinate has to survive it.
        let rect = (80i32, 45i32, w as i32, h as i32);
        let mut u = Unblend::new(&gpu).expect("unblend");
        let mut t = TargetCapture::new(&gpu.device);
        // Widget window: 60x40 at (18, 12) relative to the plane; the plane
        // rect covers everything.
        let (wx, wy, ww, wh) = (18i32, 12i32, 60usize, 40usize);
        let bg = |x: usize, y: usize| -> [u32; 3] {
            [
                ((x * 255) / (w - 1)) as u32,
                ((y * 255) / (h - 1)) as u32,
                90 + (x as u32 * 7 % 120),
            ]
        };
        // Premultiplied self layer: alpha 0.8 tinted glass (colour <= alpha,
        // as premultiplied pixels require) + an opaque glyph.
        let mut self_px = vec![0u32; ww * wh];
        for y in 0..wh {
            for x in 0..ww {
                self_px[y * ww + x] = if (26..34).contains(&x) && (16..24).contains(&y) {
                    0xFF10_2030
                } else {
                    0xCC80_90A0
                };
            }
        }
        // Screen = self + bg * (1 - a), 8-bit, as BGRA words.
        let mut screen = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let b = bg(x, y);
                let inside = x as i32 >= wx
                    && (x as i32) < wx + ww as i32
                    && y as i32 >= wy
                    && (y as i32) < wy + wh as i32;
                let s = if inside {
                    self_px[(y - wy as usize) * ww + (x - wx as usize)]
                } else {
                    0
                };
                let a = (s >> 24) as u32;
                let chan = |shift: u32, bv: u32| -> u32 {
                    ((s >> shift) & 0xFF) + (bv * (255 - a) + 127) / 255
                };
                screen[y * w + x] =
                    (chan(16, b[0]) << 16) | (chan(8, b[1]) << 8) | chan(0, b[2]);
            }
        }
        // The screen texture stands in for the grab of the plane rectangle.
        let screen_rt = Rt::new(&gpu.device, w as u32, h as u32, BGRA, false, true).unwrap();
        let mut bytes = Vec::new();
        for s in &screen {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        screen_rt.upload(&gpu.ctx, &bytes, w * 4);
        t.screen = screen_rt;
        let slot = RingFrame {
            rt: layer(&gpu, ww, wh, &self_px),
            x: rect.0 + wx,
            y: rect.1 + wy,
            w: ww as i32,
            h: wh as i32,
        };
        let probe = u
            .probe(&mut gpu, &mut t, rect, [Some(&slot), None, None])
            .expect("probe");
        assert_eq!(probe.pick, Some(0), "the presented frame must match");
        assert!(probe.consistent);
        assert!(probe.changed);
        u.publish(&gpu, &mut t, 0).expect("publish");
        let plane = t.plane_at(rect).expect("plane");
        assert_eq!((plane.w, plane.h), (w, h));
        let mut out = Vec::new();
        gpu.read_words(&t.plane_rt.tex, w as u32, h as u32, BGRA, &mut out)
            .expect("read");
        let mut worst = 0i32;
        let mut sum = 0i64;
        for y in 0..h {
            for x in 0..w {
                let b = bg(x, y);
                let c = out[y * w + x];
                let got = [
                    ((c >> 16) & 0xFF) as i32,
                    ((c >> 8) & 0xFF) as i32,
                    (c & 0xFF) as i32,
                ];
                let hole = x as i32 >= wx + 26
                    && (x as i32) < wx + 34
                    && y as i32 >= wy + 16
                    && (y as i32) < wy + 24;
                if hole {
                    continue;
                }
                for k in 0..3 {
                    let d = (got[k] - b[k] as i32).abs();
                    worst = worst.max(d);
                    sum += d as i64;
                }
            }
        }
        let mean = sum as f64 / (w * h * 3) as f64;
        eprintln!("unblend: worst={worst} mean={mean:.3}");
        assert!(mean < 2.5, "mean error {mean}");
        assert!(worst <= 14, "worst channel error {worst}");
        // A second probe against the just-published plane sees no change.
        let probe2 = u
            .probe(&mut gpu, &mut t, rect, [Some(&slot), None, None])
            .expect("probe 2");
        assert_eq!(probe2.pick, Some(0));
        assert!(probe2.consistent);
        assert!(!probe2.changed, "a still desktop must not republish");
        // The wrong frame (a different body) must not be matched.
        let mut other = self_px.clone();
        for v in other.iter_mut() {
            *v = 0xFF40_5060;
        }
        let wrong = RingFrame {
            rt: layer(&gpu, ww, wh, &other),
            x: rect.0 + wx,
            y: rect.1 + wy,
            w: ww as i32,
            h: wh as i32,
        };
        let probe3 = u
            .probe(&mut gpu, &mut t, rect, [Some(&wrong), None, None])
            .expect("probe 3");
        assert_eq!(
            probe3.pick, None,
            "a frame that is not on screen must not match: {:?}",
            probe3.stats
        );
        // With both candidates offered, the one on screen wins.
        let probe4 = u
            .probe(&mut gpu, &mut t, rect, [Some(&wrong), Some(&slot), None])
            .expect("probe 4");
        assert_eq!(probe4.pick, Some(1));
    }

    /// The real loop on this machine, end to end: a composition window shows
    /// a translucent frame, the desktop grab reads it back through the GPU,
    /// and the un-blend passes must recognise that frame and recover the
    /// desktop that was there before — what the app does for every widget.
    #[test]
    fn desktop_under_a_shown_frame_is_recovered() {
        use super::super::present::{composition_ex_style, Dcomp, Presenter};
        use crate::sys::win::{module_instance, register_class};
        use std::sync::OnceLock;
        use std::time::{Duration, Instant};
        use windows::core::{w, PCWSTR};
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, ShowWindow, SW_SHOWNOACTIVATE,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        let Some(mut gpu) = gpu_or_skip() else {
            return;
        };
        let old_dpi = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // Away from the windows of the presenter tests (the screen is shared).
        let (wx, wy, ww, wh) = (900i32, 640i32, 240usize, 120usize);
        let m = 8i32;
        let rect = (wx - m, wy - m, ww as i32 + 2 * m, wh as i32 + 2 * m);
        let (w, h) = (rect.2 as usize, rect.3 as usize);
        // The desktop before the window exists: what the plane must recover.
        let mut gdi = crate::glass::capture::Capturer::new().expect("screen capturer");
        let mut base = Vec::new();
        assert!(gdi.grab(rect.0, rect.1, w, h, &mut base), "baseline grab");
        // A translucent body (alpha 0.8, like the glass widgets) with a
        // transparent border and an opaque glyph block, as premultiplied
        // `(b, g, r, a)` bytes. `GLYPH` is the block's window rectangle.
        const GLYPH: (usize, usize, usize, usize) = (60, 30, 8, 8);
        let frame = |rgb: [u32; 3], glyph: [u32; 3]| -> Vec<u8> {
            let mut v = Vec::with_capacity(ww * wh * 4);
            for y in 0..wh {
                for x in 0..ww {
                    let on_glyph = (GLYPH.0..GLYPH.0 + GLYPH.2).contains(&x)
                        && (GLYPH.1..GLYPH.1 + GLYPH.3).contains(&y);
                    if on_glyph {
                        v.extend_from_slice(&[glyph[2] as u8, glyph[1] as u8, glyph[0] as u8, 255]);
                    } else if x < 6 || y < 6 || x + 6 >= ww || y + 6 >= wh {
                        v.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let a = 204u32;
                        let pm = |c: u32| ((c * a + 127) / 255) as u8;
                        v.extend_from_slice(&[pm(rgb[2]), pm(rgb[1]), pm(rgb[0]), a as u8]);
                    }
                }
            }
            v
        };
        const CLASS: PCWSTR = w!("RecycleGlassCaptureTest");
        unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        static ONCE: OnceLock<bool> = OnceLock::new();
        assert!(
            *ONCE.get_or_init(|| register_class(CLASS, test_proc)),
            "RegisterClassW failed"
        );
        let hwnd = unsafe {
            CreateWindowExW(
                composition_ex_style(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST),
                CLASS,
                CLASS,
                WS_POPUP,
                wx,
                wy,
                ww as i32,
                wh as i32,
                None,
                None,
                module_instance(),
                None,
            )
        }
        .expect("test window");
        let dcomp = Dcomp::new(&gpu).expect("Dcomp");
        let mut presenter = Presenter::new(&gpu, &dcomp, hwnd, ww as u32, wh as u32)
            .expect("Presenter");
        let slot = |gpu: &Gpu, bytes: &[u8]| RingFrame {
            rt: {
                let rt = Rt::new(&gpu.device, ww as u32, wh as u32, BGRA, false, true)
                    .expect("frame texture");
                rt.upload(&gpu.ctx, bytes, ww * 4);
                rt
            },
            x: wx,
            y: wy,
            w: ww as i32,
            h: wh as i32,
        };
        let a = frame([40, 90, 160], [37, 32, 48]);
        presenter
            .present_bgra(ww as u32, wh as u32, &a)
            .expect("present A");
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        // The newest frame and the one before it, as the app keeps them.
        let mut slots = (
            slot(&gpu, &a),
            slot(&gpu, &a),
        );
        let mut u = Unblend::new(&gpu).expect("unblend");
        let mut t = TargetCapture::new(&gpu.device);
        let mut words = Vec::new();
        let mut seen = false;
        let t0 = Instant::now();
        let mut rounds = 0;
        // Like a widget that animates: a changed frame goes on screen every
        // round, and the grab may still hold the previous one.
        while t0.elapsed() < Duration::from_secs(4) {
            let bytes_a = frame([40, 90, 160], [16 + rounds as u32 * 7 % 200, 32, 48]);
            slots.0.rt.upload(&gpu.ctx, &bytes_a, ww * 4);
            presenter
                .present_bgra(ww as u32, wh as u32, &bytes_a)
                .expect("present A");
            rounds += 1;
            // One composition turn later the grab shows the new frame.
            unsafe {
                let _ = windows::Win32::Graphics::Dwm::DwmFlush();
            }
            if !t.grab(&gpu, &mut gdi, rect, &mut words, &[]) {
                continue;
            }
            let p = u
                .probe(&mut gpu, &mut t, rect, [Some(&slots.0), Some(&slots.1), None])
                .expect("probe");
            if let Some(k) = p.pick.filter(|_| p.consistent) {
                u.publish(&gpu, &mut t, k).expect("publish");
                seen = true;
                break;
            }
            std::mem::swap(&mut slots.0, &mut slots.1);
        }
        if !seen {
            unsafe {
                let _ = DestroyWindow(hwnd);
                SetThreadDpiAwarenessContext(old_dpi);
            }
            panic!("the shown frame was not recognised in the desktop grab ({rounds} rounds)");
        }
        let mut out = Vec::new();
        gpu.read_words(&t.plane_rt.tex, w as u32, h as u32, BGRA, &mut out)
            .expect("read");
        // The body of the window, away from its border and from the opaque
        // block (a hole in the plane, filled by relaxation), against the
        // baseline.
        let (ox, oy) = ((wx - rect.0) as usize, (wy - rect.1) as usize);
        let (mut worst, mut sum, mut n) = (0i32, 0i64, 0u64);
        for y in 10..wh - 10 {
            for x in 10..ww - 10 {
                if (GLYPH.0 - 4..GLYPH.0 + GLYPH.2 + 4).contains(&x)
                    && (GLYPH.1 - 4..GLYPH.1 + GLYPH.3 + 4).contains(&y)
                {
                    continue;
                }
                let i = (oy + y) * w + ox + x;
                for sh in [16u32, 8, 0] {
                    let d =
                        (((out[i] >> sh) & 0xFF) as i32 - ((base[i] >> sh) & 0xFF) as i32).abs();
                    worst = worst.max(d);
                    sum += d as i64;
                    n += 1;
                }
            }
        }
        let mean = sum as f64 / n as f64;
        eprintln!(
            "on-screen unblend: frame recognised after {rounds} round(s), {:.0} ms; \
             desktop error worst={worst} mean={mean:.3}",
            t0.elapsed().as_secs_f64() * 1e3
        );
        // A newly presented frame is picked on the next grab.
        std::mem::swap(&mut slots.0, &mut slots.1);
        let b = frame([200, 60, 60], [16, 32, 200]);
        slots.0.rt.upload(&gpu.ctx, &b, ww * 4);
        presenter
            .present_bgra(ww as u32, wh as u32, &b)
            .expect("present B");
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
        let mut switched = false;
        if t.grab(&gpu, &mut gdi, rect, &mut words, &[]) {
            let p = u
                .probe(&mut gpu, &mut t, rect, [Some(&slots.0), Some(&slots.1), None])
                .expect("probe B");
            switched = p.pick == Some(0) && p.consistent;
        }
        drop(presenter);
        unsafe {
            let _ = DestroyWindow(hwnd);
            SetThreadDpiAwarenessContext(old_dpi);
        }
        assert!(mean < 3.0, "mean desktop error {mean}");
        assert!(worst <= 24, "worst desktop error {worst}");
        assert!(switched, "the new frame was not picked on the next grab");
    }
}
