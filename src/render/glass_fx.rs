//! The glass pixel shader: turns a captured desktop plane into the frosted,
//! refracting glass body (and its soft shadow). Everything is computed per
//! pixel on the CPU as a pure function of the plane and the current settings,
//! so dragging a slider changes the glass on the very next frame.
//!
//! The refraction (band width, bend depth, lateral slab shift, sharp-edge
//! mix, bevel light and in-band tint thinning) is a direct port of the
//! RecycleGlass 4.16 renderer, so the glass bends the desktop exactly like the
//! classic release did.

use tiny_skia::Pixmap;

use crate::color::Rgba;
use crate::config::GlassStyle;
use crate::glass::blur::sample_bilinear;
use crate::glass::capture::Plane;
use crate::theme::Palette;

/// Glass body rectangle in physical pixels of the window pixmap.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub r: f32,
}

pub struct GlassSpec<'a> {
    /// Screen origin of the window pixmap (physical px).
    pub win_x: i32,
    pub win_y: i32,
    pub shape: Shape,
    pub plane: Option<&'a Plane>,
    /// Blurred twin of `plane`, optionally at reduced resolution.
    pub blurred: Option<&'a [u32]>,
    /// Resolution of `blurred` and its ratio to the raw plane (1.0 or 0.5).
    pub blur_w: usize,
    pub blur_h: usize,
    pub blur_k: f32,
    pub scale: f32,
    pub dark: f32,
    pub pal: &'a Palette,
    pub accent_from: Rgba,
    pub accent_to: Rgba,
    pub style: GlassStyle,
    pub material: f32,
    pub refraction: f32,
    pub time: f32,
    /// Surface alpha of the glass body (0.95 when the card is part of captures
    /// so it can be un-blended back out; 1.0 otherwise).
    pub surface_alpha: f32,
    /// Extra tint/frost (the settings panel sits a little denser).
    pub frost_boost: f32,
    /// Accent glow around the rim (a = strength).
    pub glow: Rgba,
    /// Strength of the soft outer drop shadow (0 = no shadow at all).
    pub shadow: f32,
    /// Extra interior light (hover).
    pub hover: f32,
    /// Blend over existing pixels instead of overwriting them (when the glass
    /// is painted on top of another surface, e.g. console previews).
    pub composite: bool,
    /// True when `blurred` is just an unmodified full-resolution copy of the
    /// raw plane (the blur slider is at zero). The shader then skips the second
    /// bilinear fetch: the un-bent backdrop sample already contains exactly the
    /// same colour, which nearly halves the sampling cost for clear glass.
    pub sharp_backdrop: bool,
}

#[inline(always)]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline(always)]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Soft gaussian-like falloff with compact support: `1` at `u = 0`, `0` at
/// `u >= 2.6`. Division-free (unlike `exp`), which matters in the hot loop.
#[inline(always)]
fn gauss(u: f32) -> f32 {
    let t = (u * (1.0 / 2.6)).min(1.0);
    let k = 1.0 - t * t;
    k * k
}

#[inline]
fn sdf_normal(rx: f32, ry: f32, half_w: f32, half_h: f32, radius: f32) -> (f32, f32) {
    let r = radius.min(half_w).min(half_h).max(0.0);
    let ax = rx.abs();
    let ay = ry.abs();
    let qx = ax - (half_w - r);
    let qy = ay - (half_h - r);
    let (mut nx, mut ny) = if qx > 0.0 && qy > 0.0 {
        let l = (qx * qx + qy * qy).sqrt().max(1e-5);
        (qx / l, qy / l)
    } else if qx > qy {
        (1.0, 0.0)
    } else {
        (0.0, 1.0)
    };
    if rx < 0.0 {
        nx = -nx;
    }
    if ry < 0.0 {
        ny = -ny;
    }
    (nx, ny)
}

/// Static per-pixel hash in `0..1` for grain / dithering.
#[inline]
fn hash01(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8DA6_B343) ^ (y as u32).wrapping_mul(0xD816_3841);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5BD1_E995);
    h ^= h >> 15;
    (h & 0xFFFF) as f32 / 65535.0
}

/// Vertical light profile of the glass body (classic renderer): a soft sheen
/// from the top edge easing out, then a bottom shade.
#[inline]
fn sheen_profile(t: f32, top: f32, bottom: f32, shade: f32) -> f32 {
    let mut a = if t < 0.55 {
        top + (bottom - top) * smoothstep(0.0, 1.0, t / 0.55)
    } else {
        bottom * (1.0 - smoothstep(0.0, 1.0, (t - 0.55) / 0.45))
    };
    if shade > 0.0 && t > 0.72 {
        let u = (t - 0.72) / 0.28;
        a -= shade * u * u;
    }
    a
}

/// Tint colour and opacity of the glass body for a given material, so the UI
/// (adaptive text ink) and the shader agree on what the glass looks like.
pub fn effective_tint(
    pal: &Palette,
    style: GlassStyle,
    material: f32,
    frost_boost: f32,
) -> (f32, [f32; 3]) {
    let mat = material.clamp(0.0, 1.0);
    let tint_k = match style {
        GlassStyle::Crystal => 1.00,
        GlassStyle::Aurora => 0.90,
        GlassStyle::Mist => 1.00,
    };
    let tint_a =
        ((pal.tint.a + pal.tint_gain * mat) * (1.0 + frost_boost) * tint_k).clamp(0.0, 0.95);
    (tint_a, [pal.tint.r, pal.tint.g, pal.tint.b])
}

pub fn paint_glass(pix: &mut Pixmap, spec: &GlassSpec) {
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    if pw == 0 || ph == 0 {
        return;
    }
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

    // ---- style profile -------------------------------------------------------
    // refraction factor, tint factor, accent wash, ambient rim strength.
    //   Crystal: full refraction on all four sides + bright bevel highlights.
    //   Aurora : same refraction as crystal, plus an accent light beam.
    //   Mist   : no refraction at all — pure frosted glass.
    let (refr_k, wash_k, rim_all) = match style {
        GlassStyle::Crystal => (1.00, 0.0, 0.46),
        GlassStyle::Aurora => (1.00, 1.0, 0.46),
        GlassStyle::Mist => (0.00, 2.0, 0.26),
    };
    let refr = spec.refraction.clamp(0.0, 1.0) * refr_k;

    // ---- refraction geometry -------------------------------------------------
    // `depth` is how far a rim pixel samples outward, `band` how far inside
    // the rim the lens reaches. `band = 2 * depth` keeps the mapping strictly
    // monotonic (no folded or duplicated edge content) and the interior is
    // never shifted, so the desktop seen through the glass stays aligned with
    // the desktop around it.
    let depth = (1.5 + 5.0 * s) * refr;
    let band = (depth * 2.0).max(6.0 * s);

    // ---- tint strength: 0 at material 0 (clear glass) → full at 1 ----
    let (tint_a, tint_rgb) = effective_tint(pal, style, mat, spec.frost_boost);
    let a0 = [spec.accent_from.r, spec.accent_from.g, spec.accent_from.b];
    let a1 = [spec.accent_to.r, spec.accent_to.g, spec.accent_to.b];

    // ---- sheen / shade profile constants ----
    let (sheen_top, _sheen_bottom, shade_k) = if dark > 0.5 {
        (44.0 / 255.0, 0.0, 26.0 / 255.0)
    } else {
        (118.0 / 255.0, 6.0 / 255.0, 10.0 / 255.0)
    };
    let mist_scale = if style == GlassStyle::Mist { 0.75 } else { 1.0 };
    let sheen_top = sheen_top * mist_scale;
    let shade_k = shade_k * mist_scale;
    // Mist is a flat sheet of fogged glass: no refraction at all, but a soft
    // diagonal haze that is already visible at material 0 and thickens as the
    // material / blur sliders rise (transparent at 0/0, frosted when raised).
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

    // Shadow / glow geometry. Without a shadow or glow the loop only needs to
    // cover the glass body itself.
    let glow_on = spec.glow.a > 0.001;
    let shadow_k = spec.shadow.clamp(0.0, 1.0);
    let sh_sigma = 8.5 * s;
    let inv_sh = 1.0 / sh_sigma;
    let sh_dy = 6.5 * s;
    let inv_contact = 1.0 / (2.2 * s);
    let inv_glow = 1.0 / (7.0 * s);
    // Only the drop shadow needs a wide box: the accent glow is only applied
    // inside the shadow path, so without a shadow nothing outside the glass
    // body is painted. Keeping the box tight matters for the dock, which
    // paints two capsules every frame.
    let reach = if shadow_k > 0.0 {
        ((sh_sigma * 3.5).max(7.0 * s * 3.5) + sh_dy).ceil() as i32 + 2
    } else {
        2
    };
    let x0 = ((sh.x as i32) - reach).max(0);
    let y0 = ((sh.y as i32) - reach).max(0);
    let x1 = ((sh.x + sh.w).ceil() as i32 + reach).min(pw - 1);
    let y1 = ((sh.y + sh.h).ceil() as i32 + reach).min(ph - 1);

    let sampling: Option<(&Plane, &[u32])> = match (spec.plane, spec.blurred) {
        (Some(p), Some(b))
            if p.w > 0 && p.h > 0 && b.len() == spec.blur_w * spec.blur_h && spec.blur_w > 0 =>
        {
            Some((p, b))
        }
        _ => None,
    };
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

    // Light direction for the rim shading.
    let orbit = (spec.time * 0.32).sin() * 0.16;
    let (lo_x, lo_y) = {
        let (bx, by) = (-0.42f32, -0.86f32);
        let (sin_o, cos_o) = orbit.sin_cos();
        (bx * cos_o - by * sin_o, bx * sin_o + by * cos_o)
    };
    let inv_shade = 1.0 / (7.0 * s);
    let inv_rim = 1.0 / (3.4 * s);
    let sh_col = pal.shadow;
    let hi = [pal.hi.r, pal.hi.g, pal.hi.b];
    let hi_a = pal.hi.a;
    let (bw, bh, bk) = (spec.blur_w, spec.blur_h, spec.blur_k);
    let data = pix.data_mut();

    // Geometry relative to the glass centre for the classic SDF.
    let hw2 = sh.w * 0.5 - 0.5;
    let hh2 = sh.h * 0.5 - 0.5;
    let cr = r.min(hw2).min(hh2).max(0.0);
    // Corner constants of `sdf_rrect(rx, ry, hw, hh, r)`, hoisted out of the
    // per-pixel loop (it is called once for every pixel of the bounding box).
    let sdf_r = r.min(hw).min(hh).max(0.0);
    let sdf_hwr = hw - sdf_r;
    let sdf_hhr = hh - sdf_r;
    let sdf_rrect = |rx: f32, ry: f32| -> f32 {
        let qx = rx.abs() - sdf_hwr;
        let qy = ry.abs() - sdf_hhr;
        let d = if qx > 0.0 && qy > 0.0 {
            (qx * qx + qy * qy).sqrt()
        } else {
            qx.max(qy).max(0.0)
        };
        d + qx.max(qy).min(0.0) - sdf_r
    };
    let sharp_backdrop = spec.sharp_backdrop;
    let has_surface_alpha = spec.surface_alpha < 0.999;
    // Bar-like shapes (the top status bar capsule) are so wide and short that
    // any x-dependent diagonal feature (specular streaks, aurora ribbons)
    // stretches into a single thin diagonal line across the whole bar.
    let wide_bar = sh.w > sh.h * 12.0;
    // Aurora: per-column tables for the flowing ribbons. Each ribbon's centre
    // line meanders along x with time, so its height, colour and ray
    // modulation depend only on the column — no sin() in the pixel loop.
    let mut aur_y0: Vec<f32> = Vec::new();
    let mut aur_y1: Vec<f32> = Vec::new();
    let mut aur_y2: Vec<f32> = Vec::new();
    let mut aur_col: Vec<[f32; 3]> = Vec::new();
    let mut aur_ray: Vec<f32> = Vec::new();
    if style == GlassStyle::Aurora {
        let n = (x1 - x0 + 1).max(0) as usize;
        aur_y0.reserve(n);
        aur_y1.reserve(n);
        aur_y2.reserve(n);
        aur_col.reserve(n);
        aur_ray.reserve(n);
        let t = spec.time;
        for px in x0..=x1 {
            let lx = px as f32 + 0.5 - sh.x;
            let ax = (lx / sh.w.max(1.0)).clamp(0.0, 1.0);
            let (y0, y1, y2) = if wide_bar {
                // Keep ribbons horizontal on bar-like glass so they never
                // become a shallow diagonal streak.
                let y0 = 0.42 + 0.08 * (ax * 5.2 - t * 0.55).sin();
                let y1 = 0.72 + 0.06 * (ax * 4.1 - t * 0.42 + 1.7).sin();
                let y2 = y0 - 0.085 + 0.020 * (ax * 9.0 + t * 0.8).sin();
                (y0, y1, y2)
            } else {
                (
                    0.20 + 0.40 * ax + 0.10 * (ax * 5.2 - t * 0.55).sin(),
                    0.66 + 0.20 * ax + 0.07 * (ax * 4.1 - t * 0.42 + 1.7).sin(),
                    0.20 + 0.40 * ax + 0.10 * (ax * 5.2 - t * 0.55).sin()
                        - 0.085
                        + 0.025 * (ax * 9.0 + t * 0.8).sin(),
                )
            };
            aur_y0.push(y0);
            aur_y1.push(y1);
            aur_y2.push(y2);
            let g = smoothstep(0.05, 0.95, ax);
            aur_col.push([
                a0[0] + (a1[0] - a0[0]) * g,
                a0[1] + (a1[1] - a0[1]) * g,
                a0[2] + (a1[2] - a0[2]) * g,
            ]);
            aur_ray.push(0.86 + 0.14 * (ax * 22.0 - t * 1.05).sin());
        }
    }
    let sheen_k = if style == GlassStyle::Mist {
        (0.30 + 0.70 * mat).min(1.0)
    } else {
        mat
    };
    let aur_lift = 0.50 + 0.10 * spec.hover;

    for py in y0..=y1 {
        let fy = py as f32 + 0.5;
        let ry = fy - cy;
        let ly = fy - sh.y;
        let ay = (ly / sh.h).clamp(0.0, 1.0);
        let sheen = sheen_profile(ay, sheen_top, sheen_top / 3.0, shade_k) * sheen_k;
        let top_row = (1.0 - ay / 0.58).clamp(0.0, 1.0);
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let rx = fx - cx;
            let lx = fx - sh.x;
            let d = sdf_rrect(rx, ry);
            let idx = ((py * pw + px) * 4) as usize;

            // ---- soft shadow + optional accent glow
            let (mut sh_a, mut sh_r, mut sh_g, mut sh_b) = (0.0f32, sh_col.r, sh_col.g, sh_col.b);
            if d > -1.2 && shadow_k > 0.0 {
                let d_sh = sdf_rrect(rx, ry - sh_dy).max(0.0);
                let d_out = d.max(0.0);
                let a1 = sh_col.a * gauss(d_sh * inv_sh) * 0.95;
                let a2 = sh_col.a * 0.40 * gauss(d_out * inv_contact);
                sh_a = (1.0 - (1.0 - a1) * (1.0 - a2)) * shadow_k;
                if glow_on {
                    let ag = spec.glow.a * 0.42 * gauss(d_out * inv_glow);
                    if ag > 0.002 {
                        let inv = 1.0 - sh_a;
                        let na = sh_a + ag * inv;
                        let k = 1.0 / na.max(1e-4);
                        sh_r = (sh_r * sh_a + spec.glow.r * ag * inv) * k;
                        sh_g = (sh_g * sh_a + spec.glow.g * ag * inv) * k;
                        sh_b = (sh_b * sh_a + spec.glow.b * ag * inv) * k;
                        sh_a = na;
                    }
                }
            }

            if d >= 0.5 {
                if spec.composite {
                    if sh_a > 0.002 {
                        let inv = 1.0 - sh_a;
                        data[idx] = (sh_r * sh_a * 255.0 + data[idx] as f32 * inv + 0.5) as u8;
                        data[idx + 1] =
                            (sh_g * sh_a * 255.0 + data[idx + 1] as f32 * inv + 0.5) as u8;
                        data[idx + 2] =
                            (sh_b * sh_a * 255.0 + data[idx + 2] as f32 * inv + 0.5) as u8;
                        data[idx + 3] =
                            (sh_a * 255.0 + data[idx + 3] as f32 * inv + 0.5).min(255.0) as u8;
                    }
                } else if sh_a <= 0.002 {
                    data[idx] = 0;
                    data[idx + 1] = 0;
                    data[idx + 2] = 0;
                    data[idx + 3] = 0;
                } else {
                    data[idx] = (sh_r * sh_a * 255.0 + 0.5) as u8;
                    data[idx + 1] = (sh_g * sh_a * 255.0 + 0.5) as u8;
                    data[idx + 2] = (sh_b * sh_a * 255.0 + 0.5) as u8;
                    data[idx + 3] = (sh_a * 255.0 + 0.5) as u8;
                }
                continue;
            }

            // ---- glass body
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let edge = -d;
            let mut tint_local = tint_a;
            let mut behind: Option<[f32; 3]> = None;

            let mut col = if let Some((p, b)) = sampling {
                let (pwid, phei) = (p.w, p.h);
                // Raw-plane coordinate of the pixel centre (no slab shift: the
                // desktop seen through the glass stays exactly aligned).
                let base_u = fx + (spec.win_x - p.x) as f32 - 0.5;
                let base_v = fy + (spec.win_y - p.y) as f32 - 0.5;
                let to_b = |q: f32| (q + 0.5) * bk - 0.5;
                let mut c;
                let mut bent = 0.0f32;
                if refr > 0.0 {
                    // Distance inside the rim (classic rounded-box SDF, px units).
                    let qx = (lx - hw2).abs() - (hw2 - cr);
                    let qy = (ly - hh2).abs() - (hh2 - cr);
                    let ox = qx.max(0.0);
                    let oy = qy.max(0.0);
                    let dist_in = cr - ((ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0));
                    let k = (1.0 - dist_in / band).min(1.0);
                    if k > 0.0 {
                        let bend = k * k.sqrt();
                        let amount = depth * bend;
                        // Normal pointing out of the glass at this pixel.
                        let sx = if lx < hw2 { -1.0 } else { 1.0 };
                        let sy = if ly < hh2 { -1.0 } else { 1.0 };
                        let mut nx = sx * ox;
                        let mut ny = sy * oy;
                        let nl = (nx * nx + ny * ny).sqrt();
                        if nl > 1e-4 {
                            nx /= nl;
                            ny /= nl;
                        }
                        let su = base_u + nx * amount;
                        let sv = base_v + ny * amount;
                        // Always sample the blurred backdrop here. A previous
                        // "crisp bevel" trick mixed up to 18 % of the raw
                        // (un-blurred) plane in this band, which made icons and
                        // bright lines behind the glass show up as sharp ghosts
                        // around the whole rim even at maximum blur.
                        c = sample_bilinear(b, bw, bh, to_b(su), to_b(sv));
                        bent = bend;
                    } else {
                        c = sample_bilinear(b, bw, bh, to_b(base_u), to_b(base_v));
                    }
                } else {
                    c = sample_bilinear(b, bw, bh, to_b(base_u), to_b(base_v));
                }
                // The desktop that DWM blends behind this pixel, needed to
                // cancel the translucent bleed-through (de-bleed solve at the
                // end of the loop body). With a sharp backdrop the un-bent
                // sample IS the raw-plane colour, so skip the second fetch.
                if has_surface_alpha {
                    if sharp_backdrop && bent == 0.0 {
                        behind = Some(c);
                    } else {
                        behind = Some(sample_bilinear(&p.px, pwid, phei, base_u, base_v));
                    }
                }
                if bent > 0.0 {
                    // Thin lit meniscus + less dye where light crosses less glass.
                    let bevel = 5.0 * bent * refr / 255.0;
                    c = [c[0] + bevel, c[1] + bevel, c[2] + bevel];
                    tint_local = tint_a * (1.0 - 0.55 * bent * refr);
                }
                c
            } else {
                fallback_col
            };

            // ---- tint toward the material colour
            col = mix3(col, tint_rgb, tint_local);

            // ---- diagonal two-stop accent wash (part of the material)
            {
                let ax = (lx / sh.w.max(1.0)).clamp(0.0, 1.0);
                let ay01 = ay;
                let bt = (ax * 0.64 + ay01 * 0.36).clamp(0.0, 1.0);
                let ac = [a0[0] + (a1[0] - a0[0]) * bt, a0[1] + (a1[1] - a0[1]) * bt, a0[2] + (a1[2] - a0[2]) * bt];
                let top = top_row;
                let mut mix = match wash_k {
                    1.0 => {
                        let glow = if wide_bar {
                            (1.0 - ((ay01 - 0.30).abs() / 0.60)).clamp(0.0, 1.0)
                        } else {
                            (1.0 - (ax * 1.28 - ay01 - 0.12).abs()).clamp(0.0, 1.0)
                        };
                        glow * glow * 62.0 / 256.0 + top * top * 18.0 / 256.0
                    }
                    2.0 => (7.0 + top * top * 10.0) / 256.0,
                    _ => (14.0 + top * top * 20.0) / 256.0,
                };
                mix *= mat;
                if mix > 0.0 {
                    col = mix3(col, ac, mix.clamp(0.0, 1.0));
                }
            }

            // ---- aurora: flowing ribbons of accent light ----------------------
            // Three soft bands (a broad main ribbon, a thinner echo below it
            // and a bright filament riding the main ridge) drift slowly across
            // the glass. Their colour runs from accent.from on the left to
            // accent.to on the right, and they are screen-blended on dark
            // glass so they glow instead of muddying the backdrop.
            if style == GlassStyle::Aurora {
                let xi = (px - x0) as usize;
                let c0 = aur_col[xi];
                let band = |dist: f32, w: f32| -> f32 {
                    let u = dist / w;
                    if u < 1.0 {
                        let k = 1.0 - u * u;
                        k * k
                    } else {
                        0.0
                    }
                };
                let f0 = band((ay - aur_y0[xi]).abs(), 0.20);
                let f1 = band((ay - aur_y1[xi]).abs(), 0.105);
                let f2 = band((ay - aur_y2[xi]).abs(), 0.034);
                let lift = aur_lift * aur_ray[xi];
                let k0 = f0 * lift * 1.12;
                let k1 = f1 * lift * 0.70;
                let k2 = f2 * lift * 0.85;
                let c1 = [
                    c0[0] + (1.0 - c0[0]) * 0.24,
                    c0[1] + (1.0 - c0[1]) * 0.24,
                    c0[2] + (1.0 - c0[2]) * 0.24,
                ];
                let c2 = [
                    c0[0] + (1.0 - c0[0]) * 0.64,
                    c0[1] + (1.0 - c0[1]) * 0.64,
                    c0[2] + (1.0 - c0[2]) * 0.64,
                ];
                let old = col;
                let mut nc = [0.0f32; 3];
                for ch in 0..3 {
                    let mut v = old[ch];
                    for (c, k) in [(c0[ch], k0), (c1[ch], k1), (c2[ch], k2)] {
                        let kk = k.clamp(0.0, 1.0);
                        let normal = v + (c - v) * kk;
                        let screen = 1.0 - (1.0 - v) * (1.0 - (c * kk).clamp(0.0, 1.0));
                        v = normal + (screen - normal) * dark;
                    }
                    nc[ch] = v.clamp(0.0, 1.0);
                }
                col = nc;
            }

            // ---- mist haze: a soft fog gradient, no refraction involved
            if mist_haze > 0.0 {
                let ax = (lx / sh.w.max(1.0)).clamp(0.0, 1.0);
                let diag = (ax * 0.35 + ay * 0.65).clamp(0.0, 1.0);
                let hz = mist_haze * (0.35 + 0.65 * diag);
                col = mix3(col, [1.0, 1.0, 1.0], hz);
            }

            // ---- top sheen / bottom shade (classic vertical profile)
            if sheen > 0.0 {
                col = mix3(col, [1.0, 1.0, 1.0], sheen);
            } else if sheen < 0.0 {
                let k = 1.0 + sheen;
                col = [col[0] * k, col[1] * k, col[2] * k];
            }

            // ---- mist grain: a fixed monochrome ±1 dither, never shimmers
            if style == GlassStyle::Mist {
                let g = (hash01(px, py) - 0.5) * (mist_grain / 255.0);
                col = [col[0] + g, col[1] + g, col[2] + g];
            }

            // ---- inner shading: physical edge lighting. One key light from
            // the upper left produces a crisp specular crest on the lit rim;
            // the environment rim is sky-weighted (upward-facing edges mirror
            // the bright scene above, the shadow side sees the desk and fades
            // out); the shadow side only darkens with a faint bevel line; and
            // the bottom rim carries a soft, wider bounce light reflected from
            // the surface below. This replaces the old uniform white outline,
            // which read like a sticker border instead of a glass edge.
            if edge < 7.0 * s {
                let (nx, ny) = sdf_normal(rx, ry, hw, hh, r);
                let ndl = nx * lo_x + ny * lo_y;
                if ndl < 0.0 {
                    let e = (edge * inv_shade).min(1.0);
                    let fall = (1.0 - e) * (1.0 - e);
                    let shade = (-ndl) * fall * (0.20 + 0.16 * dark);
                    col = [
                        col[0] * (1.0 - shade),
                        col[1] * (1.0 - shade),
                        col[2] * (1.0 - shade),
                    ];
                } else {
                    let e = (edge * inv_rim).min(1.0);
                    let fall = (1.0 - e) * (1.0 - e);
                    // Slightly softer than a square: the side rims facing the
                    // light still catch a visible specular crest.
                    let rim = ndl * ndl.sqrt() * fall * (0.72 + 0.28 * spec.hover);
                    col = mix3(col, hi, (rim * hi_a).clamp(0.0, 0.9) * 0.85);
                }
                if rim_all > 0.0 {
                    // Fresnel-like environment reflection weighted by
                    // hemisphere: lit, upward-facing edges reflect the bright
                    // scene above; side and bottom edges fade nearly away.
                    let ew = (edge / (4.6 * s)).clamp(0.0, 1.0);
                    let fw = (1.0 - ew) * (1.0 - ew);
                    let up = (0.5 - 0.5 * ny).clamp(0.0, 1.0);
                    let env = fw * (0.02 + 0.60 * ndl.max(0.0) + 0.14 * up * up);
                    let a = (env * rim_all * (0.75 + 0.5 * spec.hover)).clamp(0.0, 0.7);
                    col = mix3(col, hi, a);
                }
                let lit = ndl.max(0.0);
                // Hairline bevel: bright where it faces the light, barely
                // visible on the shadow side.
                let border = smoothstep(1.6 * s, 0.1 * s, edge)
                    * (0.05 + 0.95 * lit * lit.sqrt());
                col = mix3(
                    col,
                    hi,
                    (border * (0.58 + 0.30 * (1.0 - dark))).clamp(0.0, 0.95),
                );
                // Soft bounce light along the bottom rim: wider and dimmer
                // than the key specular — light reflected off the desk below.
                if rim_all > 0.0 && ry > 0.0 {
                    let eb = (edge / (6.0 * s)).clamp(0.0, 1.0);
                    let fb = (1.0 - eb) * (1.0 - eb);
                    let low = fb * (ry / hh.max(1.0)).clamp(0.0, 1.0);
                    let a = (low * (0.10 + 0.18 * rim_all) * (0.8 + 0.4 * spec.hover))
                        .clamp(0.0, 0.4);
                    col = mix3(col, hi, a);
                }
                // ---- secondary refraction at the corners ---------------------
                // Light entering the glass at the upper-left face crosses its
                // thickness and re-emerges along the lower-right inner edge.
                // The caustic is anisotropic: it runs further along the long
                // side of the glass than along the short side (a wide card
                // carries the glint along its bottom edge, a tall card along
                // its right edge) instead of sitting symmetrically in the
                // corner. A much fainter echo at the top-left keeps the four
                // corners in balance without competing with the key light.
                if rim_all > 0.0 && refr > 0.0 && (nx * ny) != 0.0 {
                    let wide = sh.w >= sh.h;
                    let (ex, ey) = if wide {
                        (0.62f32, 1.62f32)
                    } else {
                        (1.62f32, 0.62f32)
                    };
                    let norm = std::f32::consts::FRAC_1_SQRT_2.powf(ex + ey);
                    let corner_at = |ux: f32, uy: f32| -> f32 {
                        if ux <= 0.0 || uy <= 0.0 {
                            return 0.0;
                        }
                        (ux.powf(ex) * uy.powf(ey) / norm).clamp(0.0, 1.0)
                    };
                    let fringe_tint = [
                        hi[0] * 0.55 + a1[0] * 0.45,
                        hi[1] * 0.55 + a1[1] * 0.45,
                        hi[2] * 0.55 + a1[2] * 0.45,
                    ];
                    // Main bottom-right caustic.
                    let c_br = corner_at(nx, ny);
                    if c_br > 0.02 {
                        let c = c_br * c_br.sqrt() * (0.60 + 0.40 * spec.hover);
                        // Crisp caustic core set a little inside the rim …
                        let core = (-((edge - 4.6 * s) / (1.5 * s)).powi(2)).exp();
                        col = mix3(col, hi, (c * core * 0.36).clamp(0.0, 0.42));
                        // … with a fainter, accent-tinted dispersed fringe
                        // just outside it (chromatic split of the same ray).
                        let fringe = (-((edge - 7.6 * s) / (1.9 * s)).powi(2)).exp();
                        col = mix3(col, fringe_tint, (c * fringe * 0.24).clamp(0.0, 0.30));
                    }
                    // Top-left: only a whisper of the same dispersion.
                    let c_tl = corner_at(-nx, -ny);
                    if c_tl > 0.02 {
                        let c = c_tl * c_tl.sqrt() * (0.15 + 0.05 * spec.hover);
                        let core = (-((edge - 4.2 * s) / (1.4 * s)).powi(2)).exp();
                        col = mix3(col, hi, (c * core * 0.34).clamp(0.0, 0.10));
                        let fringe = (-((edge - 7.0 * s) / (1.8 * s)).powi(2)).exp();
                        col = mix3(col, fringe_tint, (c * fringe * 0.20).clamp(0.0, 0.05));
                    }
                }
            }

            // ---- accent glow wash (hover / drop)
            if glow_on {
                let gk = spec.glow.a * (0.05 + 0.34 * (1.0 - (-d / band).clamp(0.0, 1.0)).powi(2));
                col = mix3(
                    col,
                    [spec.glow.r, spec.glow.g, spec.glow.b],
                    gk.clamp(0.0, 0.6),
                );
            }

            // Dither to kill banding in smooth gradients.
            let dith = (hash01(px.wrapping_add(7), py.wrapping_sub(3)) - 0.5) * (1.0 / 255.0);
            let cr8 = (col[0] + dith).clamp(0.0, 1.0);
            let cg8 = (col[1] + dith).clamp(0.0, 1.0);
            let cb8 = (col[2] + dith).clamp(0.0, 1.0);

            // ---- de-bleed solve -------------------------------------------
            // The layered window is composited by DWM over the live desktop,
            // so wherever the glass body has alpha < 1 the real, sharp desktop
            // bleeds through `1 − a` of every pixel. Left alone that makes a
            // heavily blurred sheet still show crisp text behind it. The
            // backdrop behind this pixel is known (the captured plane), so the
            // premultiplied output is solved to cancel the bleed exactly:
            //     screen = out + (1 − a)·desktop   must equal   target
            //     ⇒ out  = target − (1 − a)·desktop
            // and the per-pixel alpha is raised just enough to keep `out`
            // inside [0, a] (only needed on extreme contrasts; everywhere else
            // the surface keeps its normal translucency and un-blend recovers
            // the desktop as before).
            let surf_a = spec.surface_alpha;
            let mut mr = cr8 * surf_a;
            let mut mg = cg8 * surf_a;
            let mut mb = cb8 * surf_a;
            let mut ma = surf_a;
            if let Some(db) = behind {
                let mut a = surf_a.clamp(0.0, 1.0);
                let dv0 = db[0].clamp(0.0, 1.0);
                a = if dv0 > cr8 {
                    a.max(1.0 - cr8 / dv0)
                } else if dv0 < 1.0 {
                    a.max((cr8 - dv0) / (1.0 - dv0))
                } else {
                    a
                };
                let dv1 = db[1].clamp(0.0, 1.0);
                a = if dv1 > cg8 {
                    a.max(1.0 - cg8 / dv1)
                } else if dv1 < 1.0 {
                    a.max((cg8 - dv1) / (1.0 - dv1))
                } else {
                    a
                };
                let dv2 = db[2].clamp(0.0, 1.0);
                a = if dv2 > cb8 {
                    a.max(1.0 - cb8 / dv2)
                } else if dv2 < 1.0 {
                    a.max((cb8 - dv2) / (1.0 - dv2))
                } else {
                    a
                };
                // A hair of headroom so 8-bit rounding never clips.
                a = (a + 0.002).min(1.0);
                let bleed = 1.0 - a;
                mr = (cr8 - bleed * db[0]).clamp(0.0, a);
                mg = (cg8 - bleed * db[1]).clamp(0.0, a);
                mb = (cb8 - bleed * db[2]).clamp(0.0, a);
                ma = a;
            }

            if d <= -0.5 || cov >= 0.999 {
                if spec.composite {
                    // Blend this glass body over whatever is already in the
                    // pixmap (used when one window holds several glass bodies,
                    // e.g. the dock's app + function capsules).
                    let inv = 1.0 - ma;
                    data[idx] = (mr * 255.0 + data[idx] as f32 * inv + 0.5) as u8;
                    data[idx + 1] = (mg * 255.0 + data[idx + 1] as f32 * inv + 0.5) as u8;
                    data[idx + 2] = (mb * 255.0 + data[idx + 2] as f32 * inv + 0.5) as u8;
                    data[idx + 3] =
                        (ma * 255.0 + data[idx + 3] as f32 * inv + 0.5).min(255.0) as u8;
                } else if ma >= 0.999 {
                    data[idx] = (mr * 255.0 + 0.5) as u8;
                    data[idx + 1] = (mg * 255.0 + 0.5) as u8;
                    data[idx + 2] = (mb * 255.0 + 0.5) as u8;
                    data[idx + 3] = 255;
                } else {
                    data[idx] = (mr * 255.0 + 0.5) as u8;
                    data[idx + 1] = (mg * 255.0 + 0.5) as u8;
                    data[idx + 2] = (mb * 255.0 + 0.5) as u8;
                    data[idx + 3] = (ma * 255.0 + 0.5) as u8;
                }
            } else {
                let ga = cov * ma;
                let bgk = 1.0 - cov;
                let out_a = ga + sh_a * bgk;
                let (mut pr, mut pg, mut pb) = (
                    mr * cov + sh_r * sh_a * bgk,
                    mg * cov + sh_g * sh_a * bgk,
                    mb * cov + sh_b * sh_a * bgk,
                );
                if spec.composite {
                    let inv = 1.0 - out_a;
                    pr += data[idx] as f32 * (inv / 255.0);
                    pg += data[idx + 1] as f32 * (inv / 255.0);
                    pb += data[idx + 2] as f32 * (inv / 255.0);
                }
                data[idx] = (pr * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                data[idx + 1] = (pg * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                data[idx + 2] = (pb * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                data[idx + 3] = (out_a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glass::capture::Plane;
    use crate::theme::Palette;

    fn checker_plane(w: usize, h: usize) -> Plane {
        let mut px = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = if ((x / 6) + (y / 6)) % 2 == 0 {
                    0xD0E0F0u32
                } else {
                    0x203040u32
                };
                px[y * w + x] = c;
            }
        }
        Plane {
            x: 0,
            y: 0,
            w,
            h,
            px,
            gen: 1,
        }
    }

    fn make_spec<'a>(
        plane: &'a Plane,
        blur: &'a [u32],
        pal: &'a Palette,
        style: GlassStyle,
        refraction: f32,
    ) -> GlassSpec<'a> {
        GlassSpec {
            win_x: 0,
            win_y: 0,
            shape: Shape {
                x: 30.0,
                y: 30.0,
                w: 160.0,
                h: 80.0,
                r: 20.0,
            },
            plane: Some(plane),
            blurred: Some(blur),
            blur_w: plane.w,
            blur_h: plane.h,
            blur_k: 1.0,
            scale: 1.0,
            dark: 0.0,
            pal,
            accent_from: Rgba::hex(0x3D7DFF, 1.0),
            accent_to: Rgba::hex(0x53D2FF, 1.0),
            style,
            material: 0.0,
            refraction,
            time: 0.0,
            surface_alpha: 1.0,
            frost_boost: 0.0,
            glow: Rgba::new(0.0, 0.0, 0.0, 0.0),
            shadow: 0.0,
            hover: 0.0,
            composite: false,
            sharp_backdrop: false,
        }
    }

    fn diff(a: tiny_skia::PremultipliedColorU8, b: tiny_skia::PremultipliedColorU8) -> i32 {
        (a.red() as i32 - b.red() as i32).abs()
            + (a.green() as i32 - b.green() as i32).abs()
            + (a.blue() as i32 - b.blue() as i32).abs()
    }

    #[test]
    fn wide_bar_has_no_diagonal_specular_streak() {
        // The top status bar is a very wide, short capsule. With the card-tuned
        // diagonal specular streaks enabled, s2 would stretch across it as a
        // single thin diagonal line; on a uniform backdrop every interior pixel
        // of one row must instead match.
        let (w, h) = (1020usize, 140usize);
        let plane = Plane {
            x: 0,
            y: 0,
            w,
            h,
            px: vec![0x404850; w * h],
            gen: 1,
        };
        let blur = plane.px.clone();
        let pal = Palette::light();
        for style in [GlassStyle::Crystal] {
            let mut spec = make_spec(&plane, &blur, &pal, style, 1.0);
            spec.shape = Shape {
                x: 30.0,
                y: 50.0,
                w: 960.0,
                h: 40.0,
                r: 20.0,
            };
            let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
            paint_glass(&mut pix, &spec);
            for dy in [4u32, 8, 12, 20, 30] {
                let y = 50 + dy;
                let first = pix.pixel(60, y).unwrap();
                for x in 60..950 {
                    let p = pix.pixel(x, y).unwrap();
                    assert!(
                        diff(first, p) <= 3,
                        "{style:?} wide bar row y={y} has a streak at x={x}: {first:?} vs {p:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn mist_has_no_refraction() {
        let (w, h) = (220usize, 140usize);
        let plane = checker_plane(w, h);
        let blur = plane.px.clone();
        let pal = Palette::light();
        let mut a = Pixmap::new(w as u32, h as u32).unwrap();
        let mut b = Pixmap::new(w as u32, h as u32).unwrap();
        paint_glass(&mut a, &make_spec(&plane, &blur, &pal, GlassStyle::Mist, 0.0));
        paint_glass(&mut b, &make_spec(&plane, &blur, &pal, GlassStyle::Mist, 1.0));
        for (x, y) in [(110u32, 31u32), (31, 70), (110, 70), (188, 70), (40, 40)] {
            let (pa, pb) = (a.pixel(x, y).unwrap(), b.pixel(x, y).unwrap());
            assert!(
                diff(pa, pb) <= 2,
                "mist must ignore the refraction slider at ({x},{y}): {pa:?} vs {pb:?}"
            );
        }
        // …while crystal bends the rim there.
        let mut c = Pixmap::new(w as u32, h as u32).unwrap();
        let mut d = Pixmap::new(w as u32, h as u32).unwrap();
        paint_glass(&mut c, &make_spec(&plane, &blur, &pal, GlassStyle::Crystal, 0.0));
        paint_glass(&mut d, &make_spec(&plane, &blur, &pal, GlassStyle::Crystal, 1.0));
        let mut max_d = 0;
        for x in 34..186 {
            for y in 31..44 {
                max_d = max_d.max(diff(c.pixel(x, y).unwrap(), d.pixel(x, y).unwrap()));
            }
        }
        assert!(max_d > 16, "crystal rim should refract (max Δ {max_d})");
    }

    #[test]
    fn aurora_adds_an_accent_beam() {
        let (w, h) = (220usize, 140usize);
        let mut plane = checker_plane(w, h);
        // flat mid-grey backdrop so any colour difference comes from the style
        plane.px.fill(0x808080);
        let blur = plane.px.clone();
        let pal = Palette::light();
        let mut crystal = Pixmap::new(w as u32, h as u32).unwrap();
        let mut aurora = Pixmap::new(w as u32, h as u32).unwrap();
        paint_glass(&mut crystal, &make_spec(&plane, &blur, &pal, GlassStyle::Crystal, 1.0));
        paint_glass(&mut aurora, &make_spec(&plane, &blur, &pal, GlassStyle::Aurora, 1.0));
        // Somewhere along the curtain the accent must show up clearly.
        let mut max_blue = 0i32;
        for x in 34..186 {
            for y in 34..106 {
                let c = crystal.pixel(x, y).unwrap();
                let a = aurora.pixel(x, y).unwrap();
                max_blue = max_blue.max(a.blue() as i32 - c.blue() as i32);
            }
        }
        assert!(max_blue > 12, "aurora should cast an accent-tinted beam (max Δb {max_blue})");
    }

    #[test]
    fn crystal_rim_follows_a_directional_key_light() {
        let (w, h) = (220usize, 140usize);
        let mut plane = checker_plane(w, h);
        plane.px.fill(0x303030);
        let blur = plane.px.clone();
        let pal = Palette::dark();
        let mut crystal = Pixmap::new(w as u32, h as u32).unwrap();
        let mut cspec = make_spec(&plane, &blur, &pal, GlassStyle::Crystal, 1.0);
        cspec.dark = 1.0;
        paint_glass(&mut crystal, &cspec);
        let lum = |x: u32, y: u32| -> i32 {
            let c = crystal.pixel(x, y).unwrap();
            c.red() as i32 + c.green() as i32 + c.blue() as i32
        };
        let centre = lum(110, 70);
        let top = lum(110, 32);
        let bottom = lum(110, 107);
        let left = lum(32, 70);
        let right = lum(187, 70);
        // Key light from the upper left: the top rim gets the brightest crest,
        // the left rim (facing the light) catches a softer one.
        assert!(
            top > centre + 20,
            "top rim should catch the key light: {top} vs {centre}"
        );
        assert!(
            left > centre + 8,
            "left rim faces the light: {left} vs {centre}"
        );
        // The bottom rim catches a soft bounce reflected from the surface
        // below, clearly dimmer than the key highlight …
        assert!(
            bottom > centre + 8,
            "bottom rim should catch a soft bounce: {bottom} vs {centre}"
        );
        assert!(
            top - centre > bottom - centre + 8,
            "key rim must be stronger than the bounce: top {top}, bottom {bottom}, centre {centre}"
        );
        // … and the shadow-side rim is no longer a white outline: only the
        // refracted bevel stays, far below the lit crest.
        assert!(
            right < centre + 12 && top - right > 25,
            "shadow-side rim must not glow like the lit one: top {top}, right {right}, centre {centre}"
        );
    }

    #[test]
    fn bottom_right_corner_shows_secondary_refraction() {
        let (w, h) = (220usize, 140usize);
        let mut plane = checker_plane(w, h);
        plane.px.fill(0x404448);
        let blur = plane.px.clone();
        let pal = Palette::dark();
        let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
        let mut spec = make_spec(&plane, &blur, &pal, GlassStyle::Crystal, 1.0);
        spec.dark = 1.0;
        paint_glass(&mut pix, &spec);
        let lum = |x: u32, y: u32| -> i32 {
            let c = pix.pixel(x, y).unwrap();
            c.red() as i32 + c.green() as i32 + c.blue() as i32
        };
        // Inner caustic band just inside the bottom-right rounded corner vs
        // its mirror point in the bottom-left corner (same distance from the
        // rim, no key light on either): the secondary refraction glint makes
        // the bottom-right corner measurably brighter.
        let br = lum(181, 101);
        let bl = lum(39, 101);
        assert!(
            br > bl + 15,
            "bottom-right corner should carry a secondary refraction glint: br {br} vs bl {bl}"
        );
        // Anisotropy: on this wide (160×80) shape the caustic reaches further
        // along the bottom (long) edge than up the right (short) edge.
        let along_bottom = lum(175, 105);
        let along_right = lum(185, 95);
        assert!(
            along_bottom > along_right + 12,
            "corner refraction should stretch along the long edge: bottom {along_bottom} vs right {along_right}"
        );
    }

    #[test]
    fn refraction_bends_the_rim_outward() {
        // On a fine checker the rim band samples outward into the margin: with
        // refraction on, the rim pixel must differ from the same pixel rendered
        // without refraction, while the body stays opaque.
        let (w, h) = (220usize, 140usize);
        let plane = checker_plane(w, h);
        let blur = plane.px.clone();
        let pal = Palette::light();
        let make = |refraction: f32| GlassSpec {
            win_x: 0,
            win_y: 0,
            shape: Shape {
                x: 30.0,
                y: 30.0,
                w: 160.0,
                h: 80.0,
                r: 20.0,
            },
            plane: Some(&plane),
            blurred: Some(&blur),
            blur_w: w,
            blur_h: h,
            blur_k: 1.0,
            scale: 1.0,
            dark: 0.0,
            pal: &pal,
            accent_from: Rgba::hex(0x3D7DFF, 1.0),
            accent_to: Rgba::hex(0x53D2FF, 1.0),
            style: GlassStyle::Crystal,
            material: 0.44,
            refraction,
            time: 0.0,
            surface_alpha: 1.0,
            frost_boost: 0.0,
            glow: Rgba::new(0.0, 0.0, 0.0, 0.0),
            shadow: 1.0,
            hover: 0.0,
            composite: false,
            sharp_backdrop: false,
        };
        let mut flat = Pixmap::new(w as u32, h as u32).unwrap();
        let mut bent = Pixmap::new(w as u32, h as u32).unwrap();
        paint_glass(&mut flat, &make(0.0));
        paint_glass(&mut bent, &make(0.8));
        assert_eq!(bent.pixel(110, 70).unwrap().alpha(), 255, "body must be opaque");
        let (a, b) = (flat.pixel(110, 32).unwrap(), bent.pixel(110, 32).unwrap());
        let delta = (a.red() as i32 - b.red() as i32).abs()
            + (a.green() as i32 - b.green() as i32).abs()
            + (a.blue() as i32 - b.blue() as i32).abs();
        assert!(delta > 20, "rim band should bend the backdrop: flat={a:?} bent={b:?}");
    }
    #[test]
    fn mist_sampling_uses_the_blurred_backdrop() {
        let (w, h) = (220usize, 140usize);
        // sharp text-like bars behind the glass
        let mut plane = checker_plane(w, h);
        for y in 50..90usize {
            for x in 40..180usize {
                plane.px[y * w + x] = if (x / 3) % 2 == 0 { 0xFFFFFF } else { 0x000000 };
            }
        }
        let mut blur = vec![0u32; w * h];
        let mut tmp = vec![0u32; w * h];
        crate::glass::blur::blur_rgb(&plane.px, &mut blur, &mut tmp, w, h, 14.0);
        let pal = Palette::light();
        // render with the blurred twin on the real translucent surface (α=0.8)
        let mut spec = make_spec(&plane, &blur, &pal, GlassStyle::Mist, 0.0);
        spec.material = 0.85;
        spec.surface_alpha = 0.80;
        let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
        paint_glass(&mut pix, &spec);
        // What the compositor actually puts on screen: the premultiplied
        // output over the live desktop, `out + (1 − a)·desktop`. Without the
        // de-bleed solve the sharp bars leak through 20 % and stay readable.
        let screen = |x: usize, y: usize| -> i32 {
            let c = pix.pixel(x as u32, y as u32).unwrap();
            let a = c.alpha() as f32 / 255.0;
            let d = plane.px[y * w + x];
            let dr = ((d >> 16) & 0xFF) as f32;
            (c.red() as f32 + (1.0 - a) * dr).round() as i32
        };
        let mut max_step = 0i32;
        for y in 60..80usize {
            for x in 60..160usize {
                max_step = max_step.max((screen(x, y) - screen(x + 1, y)).abs());
            }
        }
        assert!(
            max_step < 12,
            "blurred glass must not leak the sharp desktop: on-screen step {max_step}"
        );
        // …while the surface stays translucent (un-blend needs α < 1): over a
        // dark backdrop the alpha only rises to the target's own brightness.
        let mut max_a = 0u32;
        for y in 60..80usize {
            for x in 60..160usize {
                max_a = max_a.max(pix.pixel(x as u32, y as u32).unwrap().alpha() as u32);
            }
        }
        assert!(
            max_a <= 236,
            "glass body must stay translucent for un-blending (max alpha {max_a})"
        );
    }

    #[test]
    fn sharp_backdrop_path_matches_the_general_sampler() {
        let (w, h) = (220usize, 140usize);
        let plane = checker_plane(w, h);
        let blur = plane.px.clone();
        let pal = Palette::light();
        for style in [GlassStyle::Crystal, GlassStyle::Mist] {
            for surface_alpha in [0.80f32, 1.0] {
                let mut a = Pixmap::new(w as u32, h as u32).unwrap();
                let mut b = Pixmap::new(w as u32, h as u32).unwrap();
                let mut sa = make_spec(&plane, &blur, &pal, style, 1.0);
                sa.material = 0.4;
                sa.surface_alpha = surface_alpha;
                sa.sharp_backdrop = false;
                paint_glass(&mut a, &sa);
                let mut sb = sa;
                sb.sharp_backdrop = true;
                paint_glass(&mut b, &sb);
                assert_eq!(a.data(), b.data(), "sharp path diverged for {style:?} α={surface_alpha}");
            }
        }
    }
}
