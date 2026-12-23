//! GPU twin of the CPU glass renderer: the per-pixel shader of
//! `render::glass_fx::paint_glass` and the integer box blur behind
//! `render::BlurCache::get`, as D3D11 pixel shaders.
//!
//! * [`GpuGlass`] holds the compiled shaders, their constant buffers and the
//!   shared scratch (the aurora per-column table): one per process.
//! * [`GpuGlass::paint`] draws the glass body of a `GlassSpec` into a window
//!   render target: the twin of `paint_glass(pix, spec)` for the current
//!   content of that target.
//! * [`GpuBlur`] is the per-widget twin of `BlurCache`: the same integer
//!   three-pass box blur (bit-exact), optionally at half resolution.
//!
//! Texture slots of `Draw::srv`: `PSGlass` reads t0 = a copy of the current
//! target content (composite mode only), t1 = raw plane, t2 = blurred plane,
//! t3 = aurora table; `PSDown` / `PSBoxH` / `PSBoxV` read t1 = source.
//! Every constant the CPU code hoists out of its pixel loop is hoisted into
//! the constant buffer in exactly the same way (see `paint`).
//!
//! Two details make the shader bit-exact with the CPU instead of merely
//! close: all float arithmetic is `precise` (no fused multiply-add, no
//! dot-product contraction, like the Rust code), and `div` / `sqrt` — which
//! the GPU rounds differently from IEEE in a fraction of the cases — go
//! through the `fdiv` / `fsqrt` helpers of glass.hlsl.

use std::cell::RefCell;

use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11PixelShader, ID3D11ShaderResourceView,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use crate::config::GlassStyle;
use crate::glass::blur::boxes_for_gauss;
use crate::render::glass_fx::{effective_tint, GlassSpec};

use super::core::{Draw, Gpu, Rt, BGRA, RGBA32F};

const SRC: &str = include_str!("glass.hlsl");

/// Constant buffer of `PSGlass` (`cbuffer GlassCb` in glass.hlsl): one row
/// per `float4` of the shader, in the same order.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GlassCb {
    shape: [f32; 4],
    mid: [f32; 4],
    rrect: [f32; 4],
    sdf: [f32; 4],
    refr: [f32; 4],
    tint: [f32; 4],
    acc0: [f32; 4],
    acc1: [f32; 4],
    shadow: [f32; 4],
    hi: [f32; 4],
    glow: [f32; 4],
    fringe: [f32; 4],
    light: [f32; 4],
    prof: [f32; 4],
    mist: [f32; 4],
    shk: [f32; 4],
    rim: [f32; 4],
    edge: [f32; 4],
    cau: [f32; 4],
    cau2: [f32; 4],
    caustic: [f32; 4],
    misc: [f32; 4],
    fall: [f32; 4],
    plane: [f32; 4],
    blur: [f32; 4],
    flags: [f32; 4],
    flags2: [f32; 4],
}

/// Constant buffer of the blur passes: width, height, radius and the
/// fixed-point inverse of the window length (`box_blur_h/_v`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BlurCb {
    pass: [f32; 4],
}

fn flag(b: bool) -> f32 {
    if b {
        1.0
    } else {
        0.0
    }
}

/// Creates the texture when missing, or resizes it (`Rt::ensure`).
fn ensure_rt(
    slot: &mut Option<Rt>,
    dev: &ID3D11Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    rt: bool,
) -> Result<(), String> {
    match slot {
        Some(t) => t.ensure(dev, w, h, format),
        None => {
            *slot = Some(Rt::new(dev, w, h, format, rt, true)?);
            Ok(())
        }
    }
}

/// The inclusive pixel box `paint_glass` loops over: nothing outside is ever
/// touched. Returns `(x0, y0, x1, y1)`; `x1 < x0` or `y1 < y0` means the loop
/// body never runs.
fn painted_box(spec: &GlassSpec, pw: i32, ph: i32) -> (i32, i32, i32, i32) {
    let s = spec.scale;
    let sh = spec.shape;
    let shadow_k = spec.shadow.clamp(0.0, 1.0);
    let sh_sigma = 8.5 * s;
    let sh_dy = 6.5 * s;
    let reach = if shadow_k > 0.0 {
        ((sh_sigma * 3.5).max(7.0 * s * 3.5) + sh_dy).ceil() as i32 + 2
    } else {
        2
    };
    let x0 = ((sh.x as i32) - reach).max(0);
    let y0 = ((sh.y as i32) - reach).max(0);
    let x1 = ((sh.x + sh.w).ceil() as i32 + reach).min(pw - 1);
    let y1 = ((sh.y + sh.h).ceil() as i32 + reach).min(ph - 1);
    (x0, y0, x1, y1)
}

pub struct GpuGlass {
    ps_glass: ID3D11PixelShader,
    ps_down: ID3D11PixelShader,
    ps_box_h: ID3D11PixelShader,
    ps_box_v: ID3D11PixelShader,
    cb: ID3D11Buffer,
    blur_cb: ID3D11Buffer,
    /// Shared scratch: the aurora per-column table of the last aurora paint
    /// (`RGBA32F`, 2 rows: ribbons, colours).
    aurora: RefCell<Option<Rt>>,
    /// Shared scratch: a copy of the target content the shader blends over
    /// in composite mode (`BGRA`, size of the last composite target).
    backdrop: RefCell<Option<Rt>>,
}

impl GpuGlass {
    pub fn new(gpu: &Gpu) -> Result<Self, String> {
        let ps_glass = gpu.compile_ps(SRC, "PSGlass")?;
        let ps_down = gpu.compile_ps(SRC, "PSDown")?;
        let ps_box_h = gpu.compile_ps(SRC, "PSBoxH")?;
        let ps_box_v = gpu.compile_ps(SRC, "PSBoxV")?;
        let cb = gpu.cb(&GlassCb::default())?;
        let blur_cb = gpu.cb(&BlurCb::default())?;
        Ok(Self {
            ps_glass,
            ps_down,
            ps_box_h,
            ps_box_v,
            cb,
            blur_cb,
            aurora: RefCell::new(None),
            backdrop: RefCell::new(None),
        })
    }

    /// Draws the glass body described by `spec` into `dst` (render target,
    /// format BGRA, size = the window pixmap size) — the exact twin of
    /// `paint_glass(pix, spec)` where `pix` is the CURRENT content of `dst`.
    ///
    /// `plane` / `blurred` are the GPU twins of `spec.plane` / `spec.blurred`
    /// (shader-resource view + pixel size); pass `None` in the `GlassSpec`
    /// fields themselves and use these arguments instead. `None` for both =
    /// "no captured backdrop" (same fallback fill as the CPU code when
    /// `spec.plane` is `None`). `spec.blur_w`, `spec.blur_h`, `spec.blur_k`
    /// stay authoritative.
    ///
    /// Pixels outside the painted bounding box of `paint_glass` leave `dst`
    /// untouched (the draw is clipped to that box). Inside the box:
    /// `composite == false` overwrites with the computed premultiplied
    /// colour (alpha included); `composite == true` blends it premultiplied
    /// source-over onto `dst` exactly like the CPU (including its un-blended
    /// rim alpha). The blend is done by the shader over a copy of the target
    /// (one `CopyResource` into shared scratch), not by the blend state.
    ///
    /// Plane origin: the CPU shader samples the plane at
    /// `pixel + (win_x - plane.x)`. The GPU plane carries no origin, so it is
    /// taken from `spec.plane` when that is `Some` (`x`, `y` only — its pixels
    /// are never read), and the plane's top-left pixel is at screen `(0, 0)`
    /// when `spec.plane` is `None`.
    pub fn paint(
        &self,
        gpu: &Gpu,
        dst: &Rt,
        spec: &GlassSpec<'_>,
        plane: Option<(&windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView, usize, usize)>,
        blurred: Option<&windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>,
    ) -> Result<(), String> {
        let pw = dst.w as i32;
        let ph = dst.h as i32;
        if pw == 0 || ph == 0 {
            return Ok(());
        }

        // ---- the preamble of `paint_glass`, hoisted exactly like the CPU ----
        let s = spec.scale;
        let sh = spec.shape;
        let cx = sh.x + sh.w * 0.5;
        let cy = sh.y + sh.h * 0.5;
        let hw = sh.w * 0.5;
        let hh = sh.h * 0.5;
        let r = sh.r.min(hw).min(hh).max(0.0);
        let dark = spec.dark.clamp(0.0, 1.0);
        let pal = spec.pal;
        let mat = spec.material.clamp(0.0, 1.0);
        let style = spec.style;

        // style profile: refraction factor, wash, ambient rim strength
        let (refr_k, wash_k, rim_all) = match style {
            GlassStyle::Crystal => (1.00, 0.0, 0.46),
            GlassStyle::Aurora => (1.00, 1.0, 0.46),
            GlassStyle::Mist => (0.00, 2.0, 0.26),
        };
        let refr = spec.refraction.clamp(0.0, 1.0) * refr_k;

        // refraction geometry
        let depth = (1.5 + 5.0 * s) * refr;
        let band = (depth * 2.0).max(6.0 * s);

        // tint strength
        let (tint_a, tint_rgb) = effective_tint(pal, style, mat, spec.frost_boost);
        let a0 = [spec.accent_from.r, spec.accent_from.g, spec.accent_from.b];
        let a1 = [spec.accent_to.r, spec.accent_to.g, spec.accent_to.b];

        // sheen / shade profile constants
        let (sheen_top, _sheen_bottom, shade_k) = if dark > 0.5 {
            (44.0 / 255.0, 0.0, 26.0 / 255.0)
        } else {
            (118.0 / 255.0, 6.0 / 255.0, 10.0 / 255.0)
        };
        let mist_scale = if style == GlassStyle::Mist { 0.75 } else { 1.0 };
        let sheen_top = sheen_top * mist_scale;
        let shade_k = shade_k * mist_scale;
        let mist_haze = if style == GlassStyle::Mist {
            0.045 + 0.11 * mat
        } else {
            0.0
        };
        let mist_grain = if style == GlassStyle::Mist {
            0.6 + 0.8 * mat
        } else {
            0.0
        };

        // shadow / glow geometry
        let glow_on = spec.glow.a > 0.001;
        let shadow_k = spec.shadow.clamp(0.0, 1.0);
        let sh_sigma = 8.5 * s;
        let inv_sh = 1.0 / sh_sigma;
        let sh_dy = 6.5 * s;
        let inv_contact = 1.0 / (2.2 * s);
        let inv_glow = 1.0 / (7.0 * s);
        let (x0, y0, x1, y1) = painted_box(spec, pw, ph);
        if x1 < x0 || y1 < y0 {
            return Ok(());
        }

        // The GPU twins stand in for `spec.plane` / `spec.blurred`: both must
        // be there, the plane non-empty (the blurred view is trusted to hold
        // `spec.blur_w * spec.blur_h` pixels).
        let size = match plane.as_ref() {
            Some((_, w, h)) if *w > 0 && *h > 0 => Some((*w, *h)),
            _ => None,
        };
        let sampling = size.is_some() && blurred.is_some() && spec.blur_w > 0 && spec.blur_h > 0;
        let fallback_col = if dark > 0.5 {
            [
                tint_rgb[0] * 0.5 + 0.10,
                tint_rgb[1] * 0.5 + 0.11,
                tint_rgb[2] * 0.5 + 0.14,
            ]
        } else {
            [
                tint_rgb[0] * 0.80 + 0.10,
                tint_rgb[1] * 0.82 + 0.10,
                tint_rgb[2] * 0.86 + 0.08,
            ]
        };

        // light direction for the rim shading
        let orbit = (spec.time * 0.32).sin() * 0.16;
        let (lo_x, lo_y) = {
            let (bx, by) = (-0.42f32, -0.86f32);
            let (sin_o, cos_o) = orbit.sin_cos();
            (bx * cos_o - by * sin_o, bx * sin_o + by * cos_o)
        };
        let inv_shade = 1.0 / (7.0 * s);
        let inv_rim = 1.0 / (3.4 * s);
        let sh_col = pal.shadow;
        let hi = pal.hi;
        let (bw, bh, bk) = (spec.blur_w, spec.blur_h, spec.blur_k);

        // geometry relative to the glass centre for the classic SDF
        let hw2 = sh.w * 0.5 - 0.5;
        let hh2 = sh.h * 0.5 - 0.5;
        let cr = r.min(hw2).min(hh2).max(0.0);
        // corner constants of `sdf_rrect`
        let sdf_r = r.min(hw).min(hh).max(0.0);
        let sdf_hwr = hw - sdf_r;
        let sdf_hhr = hh - sdf_r;
        let sharp_backdrop = spec.sharp_backdrop;
        let has_surface_alpha = spec.surface_alpha < 0.999;
        let sheen_k = if style == GlassStyle::Mist {
            (0.30 + 0.70 * mat).min(1.0)
        } else {
            mat
        };
        let aur_lift = 0.50 + 0.10 * spec.hover;
        // Bar-like shapes use horizontal Aurora ribbons instead of diagonals.
        let wide_bar = sh.w > sh.h * 12.0;
        // The two diagonal specular beams were removed from the glass shader.
        let spec_k = 0.0;
        let wide = sh.w >= sh.h;
        let (ex, ey) = if wide {
            (0.62f32, 1.62f32)
        } else {
            (1.62f32, 0.62f32)
        };
        let norm = std::f32::consts::FRAC_1_SQRT_2.powf(ex + ey);
        let fringe_tint = [
            hi.r * 0.55 + a1[0] * 0.45,
            hi.g * 0.55 + a1[1] * 0.45,
            hi.b * 0.55 + a1[2] * 0.45,
        ];
        // plane size and the window-to-plane offset of `paint_glass`
        let (p_w, p_h, off_x, off_y) = match (size, spec.plane) {
            (Some((w, h)), Some(p)) => (
                w as f32,
                h as f32,
                (spec.win_x - p.x) as f32,
                (spec.win_y - p.y) as f32,
            ),
            (Some((w, h)), None) => (w as f32, h as f32, spec.win_x as f32, spec.win_y as f32),
            _ => (0.0, 0.0, 0.0, 0.0),
        };

        // Aurora: per-column tables for the flowing ribbons (2 rows: the
        // ribbon positions + ray modulation, then the column colour).
        if style == GlassStyle::Aurora {
            let n = (x1 - x0 + 1) as usize;
            let t = spec.time;
            // Two rows of RGBA32F: ribbon positions + ray modulation, then the
            // column colour. Built in one pass over the columns and uploaded
            // only when the glass layer is actually repainted.
            let mut rows = vec![0u8; n * 32];
            let row1_off = n * 16;
            for (i, px) in (x0..=x1).enumerate() {
                let lx = px as f32 + 0.5 - sh.x;
                let ax = (lx / sh.w.max(1.0)).clamp(0.0, 1.0);
                let (y0, y1, y2) = if wide_bar {
                    let y0 = 0.42 + 0.08 * (ax * 5.2 - t * 0.55).sin();
                    let y1 = 0.72 + 0.06 * (ax * 4.1 - t * 0.42 + 1.7).sin();
                    let y2 = y0 - 0.085 + 0.020 * (ax * 9.0 + t * 0.8).sin();
                    (y0, y1, y2)
                } else {
                    let y0 = 0.20 + 0.40 * ax + 0.10 * (ax * 5.2 - t * 0.55).sin();
                    let y1 = 0.66 + 0.20 * ax + 0.07 * (ax * 4.1 - t * 0.42 + 1.7).sin();
                    let y2 = y0 - 0.085 + 0.025 * (ax * 9.0 + t * 0.8).sin();
                    (y0, y1, y2)
                };
                let ray = 0.86 + 0.14 * (ax * 22.0 - t * 1.05).sin();
                let base = i * 16;
                for (k, f) in [y0, y1, y2, ray].iter().enumerate() {
                    let o = base + k * 4;
                    rows[o..o + 4].copy_from_slice(&f.to_le_bytes());
                }
                // `smoothstep(0.05, 0.95, ax)`
                let st = ((ax - 0.05) / (0.95 - 0.05)).clamp(0.0, 1.0);
                let g = st * st * (3.0 - 2.0 * st);
                for (k, f) in [
                    a0[0] + (a1[0] - a0[0]) * g,
                    a0[1] + (a1[1] - a0[1]) * g,
                    a0[2] + (a1[2] - a0[2]) * g,
                    0.0f32,
                ]
                .iter()
                .enumerate()
                {
                    let o = row1_off + base + k * 4;
                    rows[o..o + 4].copy_from_slice(&f.to_le_bytes());
                }
            }
            let mut aur = self.aurora.borrow_mut();
            ensure_rt(&mut aur, &gpu.device, n as u32, 2, RGBA32F, false)?;
            if let Some(tex) = aur.as_ref() {
                tex.upload(&gpu.ctx, &rows, n * 16);
            }
        }

        let cb = GlassCb {
            shape: [sh.x, sh.y, sh.w, sh.h],
            mid: [cx, cy, hw, hh],
            rrect: [hw2, hh2, cr, r],
            sdf: [sdf_hwr, sdf_hhr, sdf_r, band],
            refr: [refr, depth, sh.w.max(1.0), 0.0],
            tint: [tint_a, tint_rgb[0], tint_rgb[1], tint_rgb[2]],
            acc0: [a0[0], a0[1], a0[2], 0.0],
            acc1: [a1[0], a1[1], a1[2], 0.0],
            shadow: [sh_col.r, sh_col.g, sh_col.b, sh_col.a],
            hi: [hi.r, hi.g, hi.b, hi.a],
            glow: [spec.glow.r, spec.glow.g, spec.glow.b, spec.glow.a],
            fringe: [fringe_tint[0], fringe_tint[1], fringe_tint[2], 0.0],
            light: [lo_x, lo_y, dark, mat],
            prof: [sheen_top, shade_k, sheen_k, spec_k],
            mist: [mist_haze, mist_grain, wash_k, rim_all],
            shk: [shadow_k, sh_dy, inv_sh, inv_contact],
            rim: [inv_glow, inv_shade, inv_rim, aur_lift],
            edge: [7.0 * s, 4.6 * s, 6.0 * s, 1.6 * s],
            cau: [1.5 * s, 7.6 * s, 1.9 * s, 0.1 * s],
            cau2: [4.2 * s, 1.4 * s, 7.0 * s, 1.8 * s],
            caustic: [ex, ey, norm, 0.0],
            misc: [spec.hover, spec.surface_alpha, s, bk],
            fall: [fallback_col[0], fallback_col[1], fallback_col[2], flag(sampling)],
            plane: [p_w, p_h, off_x, off_y],
            blur: [bw as f32, bh as f32, x0 as f32, hh.max(1.0)],
            flags: [
                flag(spec.composite),
                flag(sharp_backdrop),
                flag(has_surface_alpha),
                flag(glow_on),
            ],
            flags2: [
                flag(style == GlassStyle::Aurora),
                flag(style == GlassStyle::Mist),
                flag(refr > 0.0),
                flag(wide_bar),
            ],
        };
        gpu.set_cb(&self.cb, &cb);
        let mut d = Draw::new(
            &self.ps_glass,
            (x1 - x0 + 1) as u32,
            (y1 - y0 + 1) as u32,
        )
        .at(x0 as f32, y0 as f32)
        .rt(dst.rtv())
        .with_cb(&self.cb);
        // Composite: the shader blends over the current content of `dst`,
        // which cannot be read while it is rendered into — copy it first.
        if spec.composite {
            let mut sc = self.backdrop.borrow_mut();
            ensure_rt(&mut sc, &gpu.device, dst.w, dst.h, BGRA, false)?;
            if let Some(t) = sc.as_ref() {
                gpu.copy(&t.tex, &dst.tex);
                d = d.srv(0, t.srv());
            }
        }
        if sampling {
            if let Some((srv, _, _)) = plane.as_ref() {
                d = d.srv(1, srv);
            }
            if let Some(srv) = blurred {
                d = d.srv(2, srv);
            }
        }
        if style == GlassStyle::Aurora {
            if let Some(t) = self.aurora.borrow().as_ref() {
                d = d.srv(3, t.srv());
            }
        }
        gpu.draw(&d);
        Ok(())
    }

    /// `downsample2` of the plane (t1) into `dst` (size = the ceil halves).
    fn downsample(
        &self,
        gpu: &Gpu,
        src: &ID3D11ShaderResourceView,
        w: usize,
        h: usize,
        dst: &Rt,
    ) -> Result<(), String> {
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        gpu.set_cb(
            &self.blur_cb,
            &BlurCb {
                pass: [w as f32, h as f32, 0.0, 0.0],
            },
        );
        gpu.draw(
            &Draw::new(&self.ps_down, hw as u32, hh as u32)
                .rt(dst.rtv())
                .srv(1, src)
                .with_cb(&self.blur_cb),
        );
        Ok(())
    }

    /// One box pass (horizontal with `ps_box_h`, vertical with `ps_box_v`)
    /// of radius `r`, from the view on t1 into `dst`.
    #[allow(clippy::too_many_arguments)]
    fn box_pass(
        &self,
        gpu: &Gpu,
        ps: &ID3D11PixelShader,
        src: &ID3D11ShaderResourceView,
        dst: &Rt,
        w: usize,
        h: usize,
        r: usize,
    ) {
        let win = (2 * r + 1) as i64;
        let inv = (((1i64 << 16) + win / 2) / win) as i32;
        gpu.set_cb(
            &self.blur_cb,
            &BlurCb {
                pass: [w as f32, h as f32, r as f32, inv as f32],
            },
        );
        gpu.draw(
            &Draw::new(ps, w as u32, h as u32)
                .rt(dst.rtv())
                .srv(1, src)
                .with_cb(&self.blur_cb),
        );
    }

    /// Twin of `blur_rgb`: three (h, v) box passes from `src` through `tmp`
    /// into `dst`. Returns `false` when there is nothing to blur (the CPU then
    /// copies the source unchanged).
    #[allow(clippy::too_many_arguments)]
    fn blur_rgb(
        &self,
        gpu: &Gpu,
        src: &ID3D11ShaderResourceView,
        tmp: &mut Rt,
        dst: &mut Rt,
        w: usize,
        h: usize,
        sigma: f32,
    ) -> Result<bool, String> {
        let radii = boxes_for_gauss(sigma);
        if radii == [0, 0, 0] || w == 0 || h == 0 {
            return Ok(false);
        }
        let mut first = true;
        for r in radii {
            let r = (r as usize).min(w.max(h).saturating_sub(1));
            let source: ID3D11ShaderResourceView = if first {
                src.clone()
            } else {
                dst.srv().clone()
            };
            self.box_pass(gpu, &self.ps_box_h, &source, tmp, w, h, r);
            self.box_pass(gpu, &self.ps_box_v, tmp.srv(), dst, w, h, r);
            first = false;
        }
        Ok(true)
    }
}

/// GPU twin of `render::BlurCache` — one per widget (owns the blurred texture).
#[derive(Default)]
pub struct GpuBlur {
    gen: u64,
    sigma_q: i32,
    src_w: usize,
    src_h: usize,
    w: usize,
    h: usize,
    k: f32,
    /// The last result is the untouched plane itself (no box radius at all).
    sharp: bool,
    out: Option<Rt>,
    tmp: Option<Rt>,
}

impl GpuBlur {
    pub fn new(dev: &ID3D11Device) -> Self {
        // 1x1 placeholders; `get` (re)creates them at the needed size.
        let probe = || Rt::new(dev, 1, 1, BGRA, true, true).ok();
        Self {
            out: probe(),
            tmp: probe(),
            ..Default::default()
        }
    }

    /// Twin of `BlurCache::get(plane, sigma)`: re-blurs only when `gen`, the
    /// size or the quantised sigma changed. Returns `(srv of the blurred
    /// plane, (width, height), k)` where `k` is the resolution ratio (1.0 or
    /// 0.5). The returned view stays valid until the next call on this
    /// `GpuBlur`.
    #[allow(clippy::too_many_arguments)]
    pub fn get(
        &mut self,
        gpu: &Gpu,
        glass: &mut GpuGlass,
        plane: &ID3D11ShaderResourceView,
        plane_w: usize,
        plane_h: usize,
        gen: u64,
        sigma: f32,
    ) -> Result<(ID3D11ShaderResourceView, (usize, usize), f32), String> {
        let q = (sigma * 16.0).round() as i32;
        if self.gen != gen
            || self.sigma_q != q
            || self.src_w != plane_w
            || self.src_h != plane_h
            || (self.out.is_none() && !self.sharp)
        {
            let half = sigma >= 3.0 && plane_w >= 8 && plane_h >= 8;
            let (w, h, sig, k) = if half {
                (plane_w.div_ceil(2), plane_h.div_ceil(2), sigma * 0.5, 0.5)
            } else {
                (plane_w, plane_h, sigma, 1.0)
            };
            ensure_rt(&mut self.out, &gpu.device, w as u32, h as u32, BGRA, true)?;
            ensure_rt(&mut self.tmp, &gpu.device, w as u32, h as u32, BGRA, true)?;
            let mut source = plane.clone();
            if half {
                let out = self.out.as_ref().expect("downsample target");
                glass.downsample(gpu, plane, plane_w, plane_h, out)?;
                source = out.srv().clone();
            }
            let (tmp, out) = (
                self.tmp.as_mut().expect("blur scratch"),
                self.out.as_mut().expect("blur output"),
            );
            let blurred = glass.blur_rgb(gpu, &source, tmp, out, w, h, sig)?;
            self.sharp = !blurred && !half;
            self.w = w;
            self.h = h;
            self.k = k;
            self.gen = gen;
            self.sigma_q = q;
            self.src_w = plane_w;
            self.src_h = plane_h;
        }
        let srv = if self.sharp {
            // Nothing to blur: the "blurred" plane is the plane itself
            // (`dst.copy_from_slice(src)`).
            plane.clone()
        } else {
            self.out
                .as_ref()
                .expect("blurred texture")
                .srv()
                .clone()
        };
        Ok((srv, (self.w, self.h), self.k))
    }
}

// ---------------------------------------------------------------------------
// Validation against the CPU reference
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Pixmap;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

    use crate::config::Accent;
    use crate::glass::capture::Plane;
    use crate::render::glass_fx::{paint_glass, Shape};
    use crate::render::{blur_sigma, BlurCache};
    use crate::theme::{accent_colors, Palette};

    fn gpu_or_skip() -> Option<Gpu> {
        match Gpu::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("skip: {e}");
                None
            }
        }
    }

    fn rng(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    /// `0xAARRGGBB` words as the bytes of a little-endian BGRA texture.
    fn words_to_bytes(words: &[u32]) -> Vec<u8> {
        let mut v = Vec::with_capacity(words.len() * 4);
        for w in words {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v
    }

    /// Uploads `0x00RRGGBB` plane pixels as a straight-colour BGRA texture
    /// (alpha 255), shader-resource only.
    fn plane_tex(gpu: &Gpu, w: usize, h: usize, px: &[u32]) -> Rt {
        let words: Vec<u32> = px.iter().map(|c| 0x0000_00FF000000 | (c & 0x00FF_FFFF)).collect();
        let rt = Rt::new(&gpu.device, w as u32, h as u32, BGRA, false, true).expect("plane");
        rt.upload(&gpu.ctx, &words_to_bytes(&words), w * 4);
        rt
    }

    fn srv_tex(srv: &ID3D11ShaderResourceView) -> ID3D11Texture2D {
        let res = unsafe { srv.GetResource() }.expect("srv resource");
        res.cast::<ID3D11Texture2D>().expect("texture")
    }

    /// Reads an 8-bit texture back as `0x00RRGGBB`.
    fn read_plane(gpu: &mut Gpu, tex: &ID3D11Texture2D, w: usize, h: usize) -> Vec<u32> {
        let mut words = Vec::new();
        gpu.read_words(tex, w as u32, h as u32, BGRA, &mut words)
            .expect("read");
        words.iter().map(|c| c & 0x00FF_FFFF).collect()
    }

    #[test]
    fn gpu_blur_matches_cpu() {
        let Some(mut gpu) = gpu_or_skip() else { return };
        let mut glass = GpuGlass::new(&gpu).expect("shaders");
        eprintln!("blur   w    h  sigma  size      k    exact      maxΔ");
        let mut worst_exact = f64::MAX;
        let mut worst_max = 0i32;
        let mut n = 0;
        for (w, h) in [(64usize, 48usize), (133, 77)] {
            let mut seed = 0x1234_5678u32 ^ (w as u32).wrapping_mul(0x9E37_79B9) ^ (h as u32).wrapping_mul(0x85EB_CA6B);
            let px: Vec<u32> = (0..w * h)
                .map(|_| {
                    let v = rng(&mut seed);
                    ((v & 0xFF) << 16) | ((v >> 8 & 0xFF) << 8) | (v >> 16 & 0xFF)
                })
                .collect();
            let tex = plane_tex(&gpu, w, h, &px);
            for sigma in [0.0f32, 1.2, 3.0, 9.0, 30.0] {
                let plane = Plane {
                    w,
                    h,
                    x: 0,
                    y: 0,
                    px: px.clone(),
                    gen: 7,
                };
                let mut cache = BlurCache::default();
                let (cpu, csz, ck) = cache.get(&plane, sigma);
                let mut blur = GpuBlur::default();
                let (srv, gsz, gk) = blur
                    .get(&gpu, &mut glass, tex.srv(), w, h, 7, sigma)
                    .expect("gpu blur");
                assert_eq!(csz, gsz, "blurred size");
                assert_eq!(ck, gk, "resolution ratio");
                // A second call with the same inputs must reuse the texture.
                let (srv2, gsz2, gk2) = blur
                    .get(&gpu, &mut glass, tex.srv(), w, h, 7, sigma)
                    .expect("gpu blur (cached)");
                assert_eq!((gsz2, gk2), (gsz, gk));
                let got = read_plane(&mut gpu, &srv_tex(&srv), gsz.0, gsz.1);
                let cached = read_plane(&mut gpu, &srv_tex(&srv2), gsz.0, gsz.1);
                assert_eq!(got, cached, "the cached view must hold the same pixels");
                let (mut exact, mut max_d) = (0usize, 0i32);
                for (g, c) in got.iter().zip(cpu.iter()) {
                    if g == c {
                        exact += 1;
                        continue;
                    }
                    for shift in [16, 8, 0] {
                        max_d = max_d.max((((g >> shift) & 0xFF) as i32 - ((c >> shift) & 0xFF) as i32).abs());
                    }
                }
                let pct = exact as f64 * 100.0 / cpu.len() as f64;
                eprintln!("      {w:>3}  {h:>3}  {sigma:>4.1}  {:>3}x{:<3}  {k:>3.1}  {pct:8.4}%  {max_d:>4}", gsz.0, gsz.1, k = gk);
                worst_exact = worst_exact.min(pct);
                worst_max = worst_max.max(max_d);
                n += 1;
            }
        }
        eprintln!("blur: {n} cases, worst exact {worst_exact:.4} %, worst channel delta {worst_max}");
        assert!(worst_exact >= 99.9, "blur must be identical for 99.9 % of pixels (got {worst_exact:.4} %)");
        assert!(worst_max <= 1, "blur channels must never differ by more than 1 (got {worst_max})");
    }

    /// A colourful plane: smooth gradients, a sharp-edged block, fine vertical
    /// and horizontal stripes, saturated blobs, sparse noise.
    fn pattern_plane(w: usize, h: usize, x: i32, y: i32) -> Plane {
        let mut px = vec![0u32; w * h];
        let mut seed = 0xC0FF_EE01u32;
        let blobs: [(i32, i32, i32, u32); 6] = [
            ((w / 4) as i32, (h / 5) as i32, 9, 0x0000_00FF0000),
            ((w * 3 / 4) as i32, (h / 4) as i32, 12, 0x0000_00FF00),
            ((w / 2) as i32, (h * 4 / 5) as i32, 10, 0x0000_00FF),
            ((w * 5 / 6) as i32, (h * 3 / 4) as i32, 8, 0x00FF_FFFF),
            ((w / 6) as i32, (h * 3 / 4) as i32, 7, 0x0000_0000),
            ((w * 2 / 3) as i32, (h / 2) as i32, 11, 0xFF_00FF),
        ];
        for yy in 0..h {
            for xx in 0..w {
                let r = ((xx * 255) / (w - 1)) as u32;
                let g = ((yy * 255) / (h - 1)) as u32;
                let b = ((xx * xx + 3 * yy * yy) % 256) as u32;
                let mut c = (r << 16) | (g << 8) | b;
                if xx >= w * 2 / 5 && xx < w * 3 / 5 && yy >= h / 3 && yy < h * 2 / 3 {
                    c = 0x10_E0_50;
                }
                if xx >= w / 8 && xx < w / 4 && yy >= h / 6 && yy < h / 2 {
                    c = if xx % 2 == 0 { 0xFF_30_30 } else { 0x30_40_FF };
                }
                if yy >= h * 7 / 10 && yy < h * 3 / 4 && xx >= w / 2 {
                    c = if yy % 2 == 0 { 0x00FF_FFF0 } else { 0x0010_1020 };
                }
                for (bx, by, rad, col) in blobs {
                    let (dx, dy) = (xx as i32 - bx, yy as i32 - by);
                    if dx * dx + dy * dy <= rad * rad {
                        c = col;
                    }
                }
                if rng(&mut seed).is_multiple_of(23) {
                    c = rng(&mut seed) & 0x00FF_FFFF;
                }
                px[yy * w + xx] = c;
            }
        }
        Plane {
            w,
            h,
            x,
            y,
            px,
            gen: 3,
        }
    }

    /// Initial content of the window pixmap (premultiplied RGBA bytes): a
    /// gradient with varying alpha for the composite cases, opaque noise
    /// otherwise.
    fn prefill(composite: bool, w: usize, h: usize) -> Vec<u8> {
        let mut seed = 0xDEAD_BEEFu32;
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                if composite {
                    let a = (30 + (x * 7 + y * 13) % 200) as u8;
                    let r = a.min((x * 255 / (w - 1)) as u8);
                    let g = a.min((y * 255 / (h - 1)) as u8);
                    let b = a.min(((x * 3 + y * 5) % 256) as u8);
                    v.extend_from_slice(&[r, g, b, a]);
                } else {
                    v.extend_from_slice(&[
                        rng(&mut seed) as u8,
                        rng(&mut seed) as u8,
                        rng(&mut seed) as u8,
                        255,
                    ]);
                }
            }
        }
        v
    }

    #[derive(Clone, Copy, Debug)]
    struct Stats {
        /// mean absolute difference over the 4 premultiplied channels (levels)
        mean: f64,
        /// fraction of pixels where any channel differs by more than 2
        frac: f64,
        /// largest channel difference
        max_d: i32,
        /// number of channel values that differ at all
        n_diff: usize,
    }

    /// GPU words (`0xAARRGGBB`, premultiplied) against CPU pixmap bytes
    /// (premultiplied RGBA).
    fn compare(words: &[u32], cpu: &[u8]) -> Stats {
        let n = words.len();
        let (mut sum, mut bad, mut max_d, mut n_diff) = (0u64, 0usize, 0i32, 0usize);
        for (i, wd) in words.iter().enumerate() {
            let g = [
                ((wd >> 16) & 0xFF) as i32,
                ((wd >> 8) & 0xFF) as i32,
                (wd & 0xFF) as i32,
                (wd >> 24) as i32,
            ];
            let mut pm = 0;
            for k in 0..4 {
                let d = (g[k] - cpu[i * 4 + k] as i32).abs();
                sum += d as u64;
                pm = pm.max(d);
                if d > 0 {
                    n_diff += 1;
                }
            }
            max_d = max_d.max(pm);
            if pm > 2 {
                bad += 1;
            }
        }
        Stats {
            mean: sum as f64 / (n.max(1) * 4) as f64,
            frac: bad as f64 / n.max(1) as f64,
            max_d,
            n_diff,
        }
    }

    struct Cfg {
        name: String,
        style: GlassStyle,
        refraction: f32,
        blur: f32,
        composite: bool,
        scale: f32,
        dark: f32,
        material: f32,
        surface_alpha: f32,
        shadow: f32,
        hover: f32,
        glow_a: f32,
        shape: Shape,
        win: (i32, i32),
        plane_org: (i32, i32),
        plane_size: (usize, usize),
        /// pass `spec.plane` (origin only) to the GPU paint as well
        plane_origin_in_spec: bool,
        no_plane: bool,
        time: f32,
        frost_boost: f32,
        accent: Accent,
    }

    fn base(name: &str) -> Cfg {
        Cfg {
            name: name.to_string(),
            style: GlassStyle::Crystal,
            refraction: 0.6,
            blur: 6.0,
            composite: false,
            scale: 1.0,
            dark: 0.0,
            material: 0.44,
            surface_alpha: 0.80,
            shadow: 0.0,
            hover: 0.0,
            glow_a: 0.0,
            shape: Shape {
                x: 23.5,
                y: 19.25,
                w: 150.0,
                h: 100.0,
                r: 18.0,
            },
            win: (0, 0),
            plane_org: (0, 0),
            plane_size: (200, 150),
            plane_origin_in_spec: false,
            no_plane: false,
            time: 1.7,
            frost_boost: 0.04,
            accent: Accent::Blue,
        }
    }

    fn with(mut c: Cfg, f: impl FnOnce(&mut Cfg)) -> Cfg {
        f(&mut c);
        c
    }

    #[allow(clippy::too_many_arguments)]
    fn spec_of<'a>(
        cfg: &Cfg,
        pal: &'a Palette,
        accent: &crate::theme::AccentColors,
        surface_alpha: f32,
        sharp: bool,
        plane: Option<&'a Plane>,
        blurred: Option<&'a [u32]>,
        bw: usize,
        bh: usize,
        bk: f32,
    ) -> GlassSpec<'a> {
        GlassSpec {
            win_x: cfg.win.0,
            win_y: cfg.win.1,
            shape: cfg.shape,
            plane,
            blurred,
            blur_w: bw,
            blur_h: bh,
            blur_k: bk,
            scale: cfg.scale,
            dark: cfg.dark,
            pal,
            accent_from: accent.from,
            accent_to: accent.to,
            style: cfg.style,
            material: cfg.material,
            refraction: cfg.refraction,
            time: cfg.time,
            surface_alpha,
            frost_boost: cfg.frost_boost,
            glow: accent.solid.with_a(cfg.glow_a),
            shadow: cfg.shadow,
            hover: cfg.hover,
            composite: cfg.composite,
            sharp_backdrop: sharp,
        }
    }

    struct Run {
        stats: Stats,
        gpu: Vec<u32>,
        pre: Vec<u32>,
        box_: (i32, i32, i32, i32),
    }

    /// Renders one configuration on the CPU (`paint_glass`) and on the GPU
    /// (`GpuGlass::paint`) from identical inputs and compares them.
    fn run(gpu: &mut Gpu, glass: &mut GpuGlass, cfg: &Cfg) -> Run {
        let (w, h) = (200usize, 150usize);
        let plane = pattern_plane(cfg.plane_size.0, cfg.plane_size.1, cfg.plane_org.0, cfg.plane_org.1);
        let sigma = blur_sigma(cfg.blur, cfg.style, cfg.scale);
        let sharp = boxes_for_gauss(sigma) == [0, 0, 0];
        let pal = Palette::mix(&Palette::light(), &Palette::dark(), cfg.dark);
        let accent = accent_colors(cfg.accent, cfg.dark > 0.5);
        let pre = prefill(cfg.composite, w, h);
        // `0xAARRGGBB` words of the prefill (what the GPU target must hold).
        let pre_words: Vec<u32> = pre
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                ((c[3] as u32) << 24)
                    | ((c[0] as u32) << 16)
                    | ((c[1] as u32) << 8)
                    | c[2] as u32
            })
            .collect();
        let surface_alpha = if cfg.no_plane { 1.0 } else { cfg.surface_alpha };

        // ---- CPU reference
        let mut cache = BlurCache::default();
        let (cpu_plane, cpu_blurred, bw, bh, bk) = if cfg.no_plane {
            (None, None, 0, 0, 1.0)
        } else {
            let (b, (bw, bh), bk) = cache.get(&plane, sigma);
            (Some(&plane), Some(b), bw, bh, bk)
        };
        let cpu_spec = spec_of(cfg, &pal, &accent, surface_alpha, sharp, cpu_plane, cpu_blurred, bw, bh, bk);
        let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
        pix.data_mut().copy_from_slice(&pre);
        paint_glass(&mut pix, &cpu_spec);
        let cpu = pix.data().to_vec();

        // ---- GPU
        let mut tex: Option<Rt> = None;
        let mut plane_srv: Option<ID3D11ShaderResourceView> = None;
        let mut gblur = None;
        if !cfg.no_plane {
            let t = plane_tex(gpu, plane.w, plane.h, &plane.px);
            let (srv, gsz, gk) = GpuBlur::default()
                .get(gpu, glass, t.srv(), plane.w, plane.h, plane.gen, sigma)
                .expect("gpu blur");
            assert_eq!(gsz, (bw, bh), "blurred size");
            assert_eq!(gk, bk, "resolution ratio");
            // Keep the plane texture alive through the paint (views only
            // borrow it here; the texture itself lives in `tex`).
            plane_srv = Some(t.srv().clone());
            gblur = Some(srv);
            tex = Some(t);
        }
        let gplane = plane_srv
            .as_ref()
            .map(|s| (s, plane.w, plane.h));
        let rt = Rt::new(&gpu.device, w as u32, h as u32, BGRA, true, true).expect("target");
        rt.upload(&gpu.ctx, &words_to_bytes(&pre_words), w * 4);
        let gpu_spec = spec_of(
            cfg,
            &pal,
            &accent,
            surface_alpha,
            sharp,
            if cfg.plane_origin_in_spec { Some(&plane) } else { None },
            None,
            bw,
            bh,
            bk,
        );
        glass
            .paint(gpu, &rt, &gpu_spec, gplane, gblur.as_ref())
            .expect("gpu paint");
        let mut words = Vec::new();
        gpu.read_words(&rt.tex, w as u32, h as u32, BGRA, &mut words)
            .expect("read");
        let stats = compare(&words, &cpu);
        let box_ = painted_box(&gpu_spec, w as i32, h as i32);
        drop(tex);
        Run {
            stats,
            gpu: words,
            pre: pre_words,
            box_,
        }
    }

    #[test]
    fn gpu_glass_matches_cpu() {
        let Some(mut gpu) = gpu_or_skip() else { return };
        let mut glass = GpuGlass::new(&gpu).expect("shaders");

        // The matrix: every style x refraction x blur x composite.
        let mut cfgs = Vec::new();
        for style in GlassStyle::ALL {
            for refraction in [0.0f32, 0.6, 1.0] {
                for blur in [0.0f32, 6.0] {
                    for composite in [false, true] {
                        let dark = match style {
                            GlassStyle::Crystal => 0.0,
                            GlassStyle::Aurora => 1.0,
                            GlassStyle::Mist => 0.5,
                        };
                        let name = format!(
                            "{style:?} r{refraction} b{blur} {}",
                            if composite { "comp" } else { "over" }
                        );
                        cfgs.push(with(base(&name), |c| {
                            c.style = style;
                            c.refraction = refraction;
                            c.blur = blur;
                            c.composite = composite;
                            c.dark = dark;
                        }));
                    }
                }
            }
        }
        // Extra configurations.
        let extra: Vec<Cfg> = vec![
            // outer box: drop shadow + accent glow + hover
            with(base("Crystal r1 b6 shadow+glow+hover"), |c| {
                c.refraction = 1.0;
                c.shadow = 1.0;
                c.glow_a = 0.3;
                c.hover = 0.5;
            }),
            with(base("Aurora r0.6 b6 comp shadow+glow"), |c| {
                c.style = GlassStyle::Aurora;
                c.dark = 1.0;
                c.composite = true;
                c.shadow = 0.7;
                c.glow_a = 0.45;
                c.hover = 0.8;
                c.accent = Accent::Violet;
            }),
            // fallback fill: opaque surface, no plane
            with(base("Crystal no plane (fallback)"), |c| {
                c.no_plane = true;
                c.refraction = 1.0;
            }),
            with(base("Aurora no plane (fallback)"), |c| {
                c.style = GlassStyle::Aurora;
                c.dark = 1.0;
                c.no_plane = true;
                c.accent = Accent::Mint;
            }),
            with(base("Mist no plane (fallback) comp"), |c| {
                c.style = GlassStyle::Mist;
                c.no_plane = true;
                c.composite = true;
            }),
            // non-zero window origin (plane anchored at screen 0,0)
            with(base("Crystal r1 b6 win(37,19)"), |c| {
                c.refraction = 1.0;
                c.win = (37, 19);
                c.plane_size = (260, 200);
            }),
            with(base("Aurora r0.6 b6 win(37,19) comp"), |c| {
                c.style = GlassStyle::Aurora;
                c.dark = 1.0;
                c.win = (37, 19);
                c.plane_size = (260, 200);
                c.composite = true;
            }),
            // plane origin carried in spec.plane (capture margin like the app)
            with(base("Mist b6 plane org(-24,-16)"), |c| {
                c.style = GlassStyle::Mist;
                c.dark = 0.5;
                c.plane_org = (-24, -16);
                c.plane_size = (248, 182);
                c.plane_origin_in_spec = true;
            }),
            with(base("Crystal r1 b0 plane org(-24,-16)"), |c| {
                c.refraction = 1.0;
                c.blur = 0.0;
                c.plane_org = (-24, -16);
                c.plane_size = (248, 182);
                c.plane_origin_in_spec = true;
            }),
            // shape touching / exceeding the target border
            with(base("Aurora r1 b6 border-to-border"), |c| {
                c.style = GlassStyle::Aurora;
                c.dark = 1.0;
                c.refraction = 1.0;
                c.shape = Shape {
                    x: 0.0,
                    y: 0.0,
                    w: 200.0,
                    h: 150.0,
                    r: 0.0,
                };
            }),
            with(base("Crystal r1 b6 beyond border + shadow"), |c| {
                c.refraction = 1.0;
                c.shadow = 1.0;
                c.shape = Shape {
                    x: -12.5,
                    y: -7.25,
                    w: 225.0,
                    h: 170.0,
                    r: 14.0,
                };
            }),
            with(base("Mist b6 comp beyond border"), |c| {
                c.style = GlassStyle::Mist;
                c.composite = true;
                c.shape = Shape {
                    x: 150.0,
                    y: 90.0,
                    w: 120.0,
                    h: 120.0,
                    r: 30.0,
                };
            }),
            // tiny shape (narrow aurora table)
            with(base("Aurora r1 b6 tiny"), |c| {
                c.style = GlassStyle::Aurora;
                c.dark = 1.0;
                c.refraction = 1.0;
                c.shape = Shape {
                    x: 100.0,
                    y: 75.0,
                    w: 3.0,
                    h: 3.0,
                    r: 1.5,
                };
            }),
            // scale / material / time variations
            with(base("Crystal r1 b6 scale1.5"), |c| {
                c.refraction = 1.0;
                c.scale = 1.5;
                c.accent = Accent::Peach;
            }),
            with(base("Mist r0.6 b0 scale2.25 mat0"), |c| {
                c.style = GlassStyle::Mist;
                c.dark = 1.0;
                c.scale = 2.25;
                c.blur = 0.0;
                c.material = 0.0;
                c.time = 123.456;
            }),
            with(base("Crystal r0 b0 mat0"), |c| {
                c.refraction = 0.0;
                c.blur = 0.0;
                c.material = 0.0;
            }),
            with(base("Crystal r1 b6 mat1 surf1"), |c| {
                c.refraction = 1.0;
                c.material = 1.0;
                c.surface_alpha = 1.0;
                c.hover = 1.0;
                c.glow_a = 0.2;
            }),
            // full-resolution blurred plane (sigma below 3)
            with(base("Crystal r1 b4 (full-res blur)"), |c| {
                c.refraction = 1.0;
                c.blur = 4.0;
            }),
            with(base("Mist b2 (full-res blur) comp"), |c| {
                c.style = GlassStyle::Mist;
                c.dark = 0.5;
                c.blur = 2.0;
                c.composite = true;
            }),
        ];
        cfgs.extend(extra);

        eprintln!("config                                     mean     >2       max   n≠");
        let (mut worst_mean, mut worst_frac, mut worst_max) = (0f64, 0f64, 0i32);
        let (mut worst_mean_cfg, mut worst_frac_cfg, mut worst_max_cfg) = (String::new(), String::new(), String::new());
        let mut failed = Vec::new();
        for cfg in &cfgs {
            let run = run(&mut gpu, &mut glass, cfg);
            let s = run.stats;
            let ok = s.mean <= 0.35 && s.frac <= 0.005 && s.max_d <= 12;
            eprintln!(
                "{:<40}  {:>7.4}  {:>6.3} %  {:>4}  {:>4}  {}",
                cfg.name,
                s.mean,
                s.frac * 100.0,
                s.max_d,
                s.n_diff,
                if ok { "" } else { "FAIL" }
            );
            if s.mean > worst_mean {
                worst_mean = s.mean;
                worst_mean_cfg = cfg.name.clone();
            }
            if s.frac > worst_frac {
                worst_frac = s.frac;
                worst_frac_cfg = cfg.name.clone();
            }
            if s.max_d > worst_max {
                worst_max = s.max_d;
                worst_max_cfg = cfg.name.clone();
            }
            if !ok {
                failed.push(cfg.name.clone());
            }
        }
        eprintln!(
            "glass: {} configs; worst mean {:.4} ({}), worst >2 fraction {:.4} % ({}), worst max {} ({})",
            cfgs.len(),
            worst_mean,
            worst_mean_cfg,
            worst_frac * 100.0,
            worst_frac_cfg,
            worst_max,
            worst_max_cfg
        );
        assert!(failed.is_empty(), "configs outside the criteria: {failed:?}");
    }

    /// The GPU primitives the glass shader relies on: plain `div` and `sqrt`
    /// are not IEEE-exact on the GPU, while the `fdiv` / `fsqrt` helpers of
    /// glass.hlsl (fused multiply-add residual) reproduce the CPU bit for bit.
    #[test]
    fn gpu_float_primitives_match_cpu() {
        let Some(mut gpu) = gpu_or_skip() else { return };
        const SHADER: &str = concat!(
            include_str!("glass.hlsl"),
            r#"
cbuffer TestCb : register(b0) { float4 gA[64]; float4 gB[64]; };
float4 PSFloatTest(float4 pos : SV_Position) : SV_Target0 {
    int i = (int) pos.x;
    int f = (int) pos.y;
    float4 a = gA[i];
    float4 b = gB[i];
    precise float4 r;
    if (f == 0) { r = a / b; }
    else if (f == 1) { r = float4(fdiv(a.x, b.x), fdiv(a.y, b.y), fdiv(a.z, b.z), fdiv(a.w, b.w)); }
    else if (f == 2) { r = sqrt(a); }
    else { r = float4(fsqrt(a.x), fsqrt(a.y), fsqrt(a.z), fsqrt(a.w)); }
    return r;
}
"#
        );
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct TestCb {
            a: [[f32; 4]; 64],
            b: [[f32; 4]; 64],
        }
        let mut seed = 0xABCD_1234u32;
        let mut cb = TestCb {
            a: [[0.0; 4]; 64],
            b: [[0.0; 4]; 64],
        };
        for i in 0..64 {
            for k in 0..4 {
                cb.a[i][k] = rng(&mut seed) as f32 / 4294967296.0;
                cb.b[i][k] = 0.001 + rng(&mut seed) as f32 / 4294967296.0;
            }
        }
        let ps = gpu.compile_ps(SHADER, "PSFloatTest").expect("float test shader");
        let buf = gpu.cb(&cb).expect("cb");
        let rt = Rt::new(&gpu.device, 64, 4, RGBA32F, true, true).expect("rt");
        gpu.draw(&Draw::new(&ps, 64, 4).rt(rt.rtv()).with_cb(&buf));
        let mut got = Vec::new();
        gpu.read_f32(&rt.tex, 64, 4, &mut got).expect("read");
        let (mut plain, mut exact) = ([0usize; 2], [0usize; 2]);
        for i in 0..64 {
            for k in 0..4 {
                let (a, b) = (cb.a[i][k], cb.b[i][k]);
                let cpu = [a / b, a.sqrt()];
                // rows: 0 plain div, 1 fdiv, 2 plain sqrt, 3 fsqrt
                for f in 0..2 {
                    if got[(2 * f * 64 + i) * 4 + k].to_bits() != cpu[f].to_bits() {
                        plain[f] += 1;
                    }
                    if got[((2 * f + 1) * 64 + i) * 4 + k].to_bits() != cpu[f].to_bits() {
                        exact[f] += 1;
                    }
                }
            }
        }
        eprintln!(
            "float primitives over 256 values: div plain {} off / fdiv {}, sqrt plain {} off / fsqrt {}",
            plain[0], exact[0], plain[1], exact[1]
        );
        assert_eq!(
            exact,
            [0, 0],
            "fdiv / fsqrt must round exactly like the CPU"
        );
    }

    #[test]
    fn outside_box_is_untouched() {
        let Some(mut gpu) = gpu_or_skip() else { return };
        let mut glass = GpuGlass::new(&gpu).expect("shaders");
        for (composite, shadow) in [(false, 0.0), (true, 0.0), (true, 1.0), (false, 1.0)] {
            let mut c = base("box");
            c.style = GlassStyle::Aurora;
            c.dark = 1.0;
            c.composite = composite;
            c.shadow = shadow;
            c.glow_a = 0.3;
            c.hover = 0.5;
            c.refraction = 1.0;
            let run = run(&mut gpu, &mut glass, &c);
            let (x0, y0, x1, y1) = run.box_;
            let mut bad = 0;
            for y in 0..150usize {
                for x in 0..200usize {
                    if (x as i32) < x0 || (x as i32) > x1 || (y as i32) < y0 || (y as i32) > y1 {
                        let i = y * 200 + x;
                        if run.gpu[i] != run.pre[i] {
                            bad += 1;
                        }
                    }
                }
            }
            eprintln!(
                "outside box: composite={composite} shadow={shadow} box=({x0},{y0})-({x1},{y1}) changed={bad}"
            );
            assert_eq!(bad, 0, "composite={composite} shadow={shadow}: pixels outside the painted box changed");
        }
    }
}
