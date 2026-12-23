//! Curvature-following connection light for desktop widget snapping.
//!
//! Paints a soft luminous seam along the sides of a widget that touch (or are
//! about to touch) a neighbour: a white-hot core on the glass edge fading into
//! the theme accent. The light is measured along the rounded-rect outline, so
//! it wraps around the corner arcs instead of stopping at straight edges.

use tiny_skia::Pixmap;

use crate::color::Rgba;

/// How far the light reaches along the neighbouring side after wrapping
/// around the corner arc, in logical DIP.
pub const WRAP: f32 = 24.0;

/// Adds the connection light into `pix` (premultiplied RGBA; the caller clears
/// the pixmap first). `w`, `h` and `radius` are logical DIP; `pix` is the
/// physical window pixmap of `w × h` DIP.
///
/// `sides` = `[left, top, right, bottom]` connection weights (`0..=1`);
/// `rim` adds a faint uniform rim light around the whole outline and
/// `strength` scales everything (`0..=1`).
#[allow(clippy::too_many_arguments)]
pub fn paint_connection_glow(
    pix: &mut Pixmap,
    w: f32,
    h: f32,
    radius: f32,
    sides: [f32; 4],
    rim: f32,
    strength: f32,
    accent: Rgba,
    accent2: Rgba,
) {
    if strength <= 0.004 || w <= 2.0 || h <= 2.0 {
        return;
    }
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    if pw == 0 || ph == 0 {
        return;
    }
    let sx = pw as f32 / w;
    let sy = ph as f32 / h;
    let hw = w * 0.5;
    let hh = h * 0.5;
    // The luminous ridge sits just inside the glass edge.
    let inset = 1.4_f32;
    let r = (radius - inset).clamp(1.0, (hw - inset).min(hh - inset).max(1.0));
    let bx = hw - inset;
    let by = hh - inset;
    // The light crosses the corner arc and reaches WRAP DIP onto the next side.
    let wrap = r * std::f32::consts::FRAC_PI_2 + WRAP;
    let white = Rgba::new(1.0, 1.0, 1.0, 1.0);
    let data = pix.data_mut();
    let far = 1.0e6_f32;
    // Eased falloff of a side's light along the outline, from the side's
    // straight part around the corner arc onto the adjacent side.
    let decay = |a: f32| -> f32 {
        if a <= 0.0 {
            1.0
        } else if a >= wrap {
            0.0
        } else {
            let t = a / wrap;
            0.5 + 0.5 * (std::f32::consts::PI * t).cos()
        }
    };
    let mut any = false;
    for s in sides {
        if s > 0.002 {
            any = true;
        }
    }
    if !any && rim <= 0.002 {
        return;
    }
    for py in 0..ph {
        let y = (py as f32 + 0.5) / sy - hh;
        let ay = y.abs();
        for px in 0..pw {
            let x = (px as f32 + 0.5) / sx - hw;
            let ax = x.abs();
            // The signed distance below rejects everything outside the glow's
            // support. (An axis-aligned inset reject used to cut a square hole
            // into small circular previews because its corners lie close to
            // the arc where the halo is still strong.)
            let qx = ax - (bx - r);
            let qy = ay - (by - r);
            // Signed distance to the ridge outline (negative inside).
            let d = if qx > 0.0 && qy > 0.0 {
                (qx * qx + qy * qy).sqrt() - r
            } else {
                qx.max(qy) - r
            };
            if d > 1.2 || d < -18.0 {
                continue;
            }
            // Kernel: wide soft halo + narrow white-hot core on the ridge.
            let (kernel, core) = if d >= 0.0 {
                let t = d / 2.0;
                let k = 0.9 * (-t * t).exp();
                (k, k * 0.85)
            } else {
                let t = d / 7.0;
                let c = d / 1.35;
                (0.9 * (-t * t).exp(), (-c * c).exp())
            };
            if kernel < 0.004 && core < 0.004 {
                continue;
            }
            // Distance along the outline from each side's straight segment.
            let mut dist = [far; 4]; // left, top, right, bottom
            let (left, right, top, bottom) = (0usize, 2usize, 1usize, 3usize);
            if qx > 0.0 && qy > 0.0 {
                // Corner arc: arc length from the vertical side and from the
                // horizontal side.
                let phi = qy.atan2(qx);
                let dv = phi * r;
                let dh = (std::f32::consts::FRAC_PI_2 - phi) * r;
                let (vs, hs) = if x < 0.0 {
                    if y < 0.0 {
                        (left, top)
                    } else {
                        (left, bottom)
                    }
                } else if y < 0.0 {
                    (right, top)
                } else {
                    (right, bottom)
                };
                dist[vs] = dv;
                dist[hs] = dh;
            } else if qx >= qy {
                let vs = if x < 0.0 { left } else { right };
                dist[vs] = 0.0;
                let a = (by - r - ay).max(0.0) + r * std::f32::consts::FRAC_PI_2;
                if ay < by {
                    if y < 0.0 {
                        dist[top] = a;
                    } else {
                        dist[bottom] = a;
                    }
                }
            } else {
                let hs = if y < 0.0 { top } else { bottom };
                dist[hs] = 0.0;
                let a = (bx - r - ax).max(0.0) + r * std::f32::consts::FRAC_PI_2;
                if ax < bx {
                    if x < 0.0 {
                        dist[left] = a;
                    } else {
                        dist[right] = a;
                    }
                }
            }
            let mut weight = rim;
            for s in 0..4 {
                if sides[s] > 0.002 && dist[s] < wrap {
                    weight += sides[s] * decay(dist[s]);
                }
            }
            weight = weight.min(1.25);
            if weight <= 0.002 {
                continue;
            }
            let light = weight * strength;
            let alpha = (light * (kernel * 0.60 + core * 0.86)).clamp(0.0, 1.0);
            if alpha <= 0.004 {
                continue;
            }
            let core_mix = (core / (kernel + core + 0.001)).clamp(0.0, 1.0) * 0.88;
            let mut col = accent.lerp(white, core_mix);
            col = col.lerp(accent2, (1.0 - core_mix) * 0.30);
            let i = ((py * pw + px) * 4) as usize;
            data[i] = (data[i] as f32 + col.r * alpha * 255.0).min(255.0) as u8;
            data[i + 1] = (data[i + 1] as f32 + col.g * alpha * 255.0).min(255.0) as u8;
            data[i + 2] = (data[i + 2] as f32 + col.b * alpha * 255.0).min(255.0) as u8;
            data[i + 3] = (data[i + 3] as f32 + alpha * 255.0).min(255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glow_lights_the_connected_side_and_wraps_the_corner() {
        let (w, h, sc) = (160.0_f32, 160.0_f32, 2.0_f32);
        let (pw, ph) = ((w * sc) as u32, (h * sc) as u32);
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_connection_glow(
            &mut pix,
            w,
            h,
            24.0,
            [0.0, 1.0, 0.0, 0.0],
            0.0,
            1.0,
            Rgba::hex(0x0A84FF, 1.0),
            Rgba::hex(0x64D2FF, 1.0),
        );
        let a = |x: u32, y: u32| pix.pixel(x, y).unwrap().alpha();
        // top edge centre: bright ridge
        let top = a(pw / 2, 4);
        assert!(top > 120, "top ridge should be lit, got {top}");
        // opposite (bottom) edge centre: dark
        assert!(a(pw / 2, ph - 4) < 10, "bottom must stay dark");
        // wrapped around the top-left corner arc (a little down the left side)
        let wrap_left = a(4, (24.0 * sc) as u32);
        assert!(wrap_left > 20, "light should wrap the corner, got {wrap_left}");
        // far down the left side: dark again
        assert!(a(4, ph / 2) < 12, "left middle must be dark");
        // centre of the widget: dark
        assert!(a(pw / 2, ph / 2) < 4);
    }

    #[test]
    fn circular_preview_has_no_square_hole() {
        // Same logical geometry as the dock landing-zone hint: 92 DIP circle
        // with a 46 DIP radius. The old axis-aligned inset reject skipped a
        // central square whose corners still sit inside the lit halo.
        let (w, h) = (92.0_f32, 92.0_f32);
        let mut pix = Pixmap::new(92, 92).unwrap();
        paint_connection_glow(
            &mut pix,
            w,
            h,
            46.0,
            [1.0; 4],
            0.0,
            0.62,
            Rgba::hex(0x3D7DFF, 1.0),
            Rgba::hex(0x53D2FF, 1.0),
        );
        // Offset (28, 28) DIP from the centre: inside the old rejected square
        // corner and close to the circular ridge, so it must be lit.
        let a = |x: u32, y: u32| pix.pixel(x, y).unwrap().alpha();
        let c = 46u32;
        let corner = a(c + 28, c + 28);
        assert!(corner > 10, "diagonal halo was cut by a square hole: {corner}");
        // The other diagonal corners of the old rejected square must be lit
        // too (the halo is symmetric).
        assert!(a(c - 29, c + 28) > 10);
        assert!(a(c + 28, c - 29) > 10);
        assert!(a(c - 29, c - 29) > 10);
    }
}
