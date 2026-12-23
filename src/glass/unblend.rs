//! Un-compositing the widget out of a screen grab.
//!
//! When the card is visible in captures, a grab contains the card itself:
//! `screen = desktop·(1−a) + surface·a`. We know `surface` exactly (it is the
//! premultiplied layer we just presented), so the desktop can be solved back.
//! The glass body is translucent (a ≈ 0.95), so it stays recoverable; solid UI
//! pixels (a ≈ 1) are holes and get filled by diffusing colour from the
//! surrounding recovered pixels. The result is fed to the glass blur anyway,
//! which hides any remaining trace.

use std::sync::Arc;

use crate::glass::capture::Plane;

/// One of our layered windows as presented (premultiplied `0xAARRGGBB`).
#[derive(Clone)]
pub struct SelfLayer {
    /// Capture target this widget belongs to (`TARGET_CARD` / `TARGET_DOCK`).
    /// Only the widget being captured is subtracted from its own plane; other
    /// windows are part of the desktop scene behind the glass.
    pub target: usize,
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub px: Arc<Vec<u32>>,
}

/// Alpha at or above which a pixel is an unrecoverable hole.
const ALPHA_HOLE: f32 = 0.985;

/// Reusable working memory for [`remove_self`].
#[derive(Default)]
pub struct UnblendScratch {
    eff: Vec<[f32; 4]>,
    holes: Vec<u32>,
    hidx: Vec<i32>,
    acc: Vec<[f32; 4]>,
}

pub fn remove_self(
    plane: &mut Plane,
    layers: &[SelfLayer],
    target: usize,
    sc: &mut UnblendScratch,
) {
    let (pw, ph) = (plane.w, plane.h);
    if pw == 0 || ph == 0 {
        return;
    }
    let overlapping: Vec<&SelfLayer> = layers
        .iter()
        .filter(|l| {
            l.target == target
                && l.px.len() == l.w * l.h
                && l.x < plane.x + pw as i32
                && l.x + l.w as i32 > plane.x
                && l.y < plane.y + ph as i32
                && l.y + l.h as i32 > plane.y
        })
        .collect();
    if overlapping.is_empty() {
        return;
    }

    // Only the bounding box of the widgets has to be touched: the rest of the
    // plane is desktop that was never blended with anything.
    let (mut bx0, mut by0, mut bx1, mut by1) = (pw, ph, 0usize, 0usize);
    for l in &overlapping {
        let x0 = l.x.max(plane.x) - plane.x;
        let y0 = l.y.max(plane.y) - plane.y;
        let x1 = (l.x + l.w as i32).min(plane.x + pw as i32) - plane.x;
        let y1 = (l.y + l.h as i32).min(plane.y + ph as i32) - plane.y;
        bx0 = bx0.min(x0 as usize);
        by0 = by0.min(y0 as usize);
        bx1 = bx1.max(x1 as usize);
        by1 = by1.max(y1 as usize);
    }
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    let prof = std::env::var_os("RG_PROFILE").is_some();
    let t0 = std::time::Instant::now();
    let mut t_seed = 0.0f64;
    let n = bw * bh;
    sc.eff.resize(n, [0.0; 4]);
    let eff = &mut sc.eff[..n];
    for yy in 0..bh {
        let row = (by0 + yy) * pw + bx0;
        for xx in 0..bw {
            let c = plane.px[row + xx];
            eff[yy * bw + xx] = [
                ((c >> 16) & 0xFF) as f32 * (1.0 / 255.0),
                ((c >> 8) & 0xFF) as f32 * (1.0 / 255.0),
                (c & 0xFF) as f32 * (1.0 / 255.0),
                1.0,
            ];
        }
    }

    for layer in &overlapping {
        let lx0 = layer.x.max(plane.x) - plane.x - bx0 as i32;
        let ly0 = layer.y.max(plane.y) - plane.y - by0 as i32;
        let lx1 = (layer.x + layer.w as i32).min(plane.x + pw as i32) - plane.x - bx0 as i32;
        let ly1 = (layer.y + layer.h as i32).min(plane.y + ph as i32) - plane.y - by0 as i32;
        for sy in ly0..ly1 {
            let row = sy as usize * bw;
            let lrow = (sy + by0 as i32 + plane.y - layer.y) as usize * layer.w;
            for sx in lx0..lx1 {
                let sp = layer.px[lrow + (sx + bx0 as i32 + plane.x - layer.x) as usize];
                let a = ((sp >> 24) & 0xFF) as f32 * (1.0 / 255.0);
                if a < 0.02 {
                    continue;
                }
                let e = &mut eff[row + sx as usize];
                if a >= ALPHA_HOLE {
                    e[3] = 0.0;
                    continue;
                }
                if e[3] <= 0.0 {
                    continue;
                }
                let inv = 1.0 / (1.0 - a);
                e[0] = ((e[0] - ((sp >> 16) & 0xFF) as f32 * (1.0 / 255.0)) * inv).clamp(0.0, 1.0);
                e[1] = ((e[1] - ((sp >> 8) & 0xFF) as f32 * (1.0 / 255.0)) * inv).clamp(0.0, 1.0);
                e[2] = ((e[2] - (sp & 0xFF) as f32 * (1.0 / 255.0)) * inv).clamp(0.0, 1.0);
                e[3] *= 1.0 - a;
            }
        }
    }

    // Average colour of the recovered pixels seeds the holes.
    let mut avg = [0.0f32; 3];
    let mut wsum = 0.0f32;
    sc.holes.clear();
    for (i, e) in eff.iter().enumerate() {
        if e[3] > 0.02 {
            avg[0] += e[0] * e[3];
            avg[1] += e[1] * e[3];
            avg[2] += e[2] * e[3];
            wsum += e[3];
        } else if e[3] <= 0.0 {
            sc.holes.push(i as u32);
        }
    }
    if !sc.holes.is_empty() {
        if wsum > 0.0 {
            avg = [avg[0] / wsum, avg[1] / wsum, avg[2] / wsum];
        }
        // Fast seed: every hole blends the nearest recovered pixels along its
        // row and column (inverse-distance weights). Four linear sweeps fill
        // all holes at once — O(bbox) instead of scanning outwards per hole,
        // which keeps the capture pump cheap during live motion.
        let w_i = bw as i32;
        let h_i = bh as i32;
        sc.hidx.clear();
        sc.hidx.resize(bw * bh, -1i32);
        for (k, &hi) in sc.holes.iter().enumerate() {
            sc.hidx[hi as usize] = k as i32;
        }
        sc.acc.clear();
        sc.acc.resize(sc.holes.len(), [0.0f32; 4]);
        let mut add = |k: usize, dist: f32, c: [f32; 4]| {
            let w = 1.0 / dist;
            let a = &mut sc.acc[k];
            a[0] += c[0] * w;
            a[1] += c[1] * w;
            a[2] += c[2] * w;
            a[3] += w;
        };
        // rows: left → right, then right → left
        for y in 0..h_i {
            let row = y as usize * bw;
            let mut last: Option<(i32, [f32; 4])> = None;
            for x in 0..w_i {
                let i = row + x as usize;
                let e = eff[i];
                if e[3] > 0.02 {
                    last = Some((x, e));
                } else if let Some((lx, c)) = last {
                    let k = sc.hidx[i];
                    if k >= 0 {
                        add(k as usize, (x - lx) as f32, c);
                    }
                }
            }
            let mut last: Option<(i32, [f32; 4])> = None;
            for x in (0..w_i).rev() {
                let i = row + x as usize;
                let e = eff[i];
                if e[3] > 0.02 {
                    last = Some((x, e));
                } else if let Some((rx, c)) = last {
                    let k = sc.hidx[i];
                    if k >= 0 {
                        add(k as usize, (rx - x) as f32, c);
                    }
                }
            }
        }
        // columns: top → bottom, then bottom → top
        for x in 0..w_i {
            let mut last: Option<(i32, [f32; 4])> = None;
            for y in 0..h_i {
                let i = y as usize * bw + x as usize;
                let e = eff[i];
                if e[3] > 0.02 {
                    last = Some((y, e));
                } else if let Some((uy, c)) = last {
                    let k = sc.hidx[i];
                    if k >= 0 {
                        add(k as usize, (y - uy) as f32, c);
                    }
                }
            }
            let mut last: Option<(i32, [f32; 4])> = None;
            for y in (0..h_i).rev() {
                let i = y as usize * bw + x as usize;
                let e = eff[i];
                if e[3] > 0.02 {
                    last = Some((y, e));
                } else if let Some((dy, c)) = last {
                    let k = sc.hidx[i];
                    if k >= 0 {
                        add(k as usize, (dy - y) as f32, c);
                    }
                }
            }
        }
        for (k, &hi) in sc.holes.iter().enumerate() {
            let a = sc.acc[k];
            let col = if a[3] > 0.0 {
                [a[0] / a[3], a[1] / a[3], a[2] / a[3]]
            } else {
                avg
            };
            eff[hi as usize] = [col[0], col[1], col[2], 0.0];
        }
        t_seed = t0.elapsed().as_secs_f64() * 1e3;
        // A few relaxation passes smooth the seams between rows and columns.
        for _ in 0..4 {
            for &hi in &sc.holes {
                let i = hi as usize;
                let x = (i % bw) as i32;
                let y = (i / bw) as i32;
                let mut sum = [0.0f32; 3];
                let mut cnt = 0.0f32;
                for (dx, dy, wt) in [
                    (-1, 0, 1.0f32),
                    (1, 0, 1.0),
                    (0, -1, 1.0),
                    (0, 1, 1.0),
                    (-1, -1, 0.5),
                    (1, -1, 0.5),
                    (-1, 1, 0.5),
                    (1, 1, 0.5),
                ] {
                    let nx = (x + dx).clamp(0, w_i - 1) as usize;
                    let ny = (y + dy).clamp(0, h_i - 1) as usize;
                    let c = eff[ny * bw + nx];
                    sum[0] += c[0] * wt;
                    sum[1] += c[1] * wt;
                    sum[2] += c[2] * wt;
                    cnt += wt;
                }
                let inv = 1.0 / cnt;
                let cur = &mut eff[i];
                cur[0] = sum[0] * inv;
                cur[1] = sum[1] * inv;
                cur[2] = sum[2] * inv;
            }
        }
    }

    if prof {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed).is_multiple_of(40) {
            crate::log_info!(
                "unblend: bbox={}x{} holes={} total={:.2}ms seed={:.2}ms",
                bw,
                bh,
                sc.holes.len(),
                t0.elapsed().as_secs_f64() * 1e3,
                t_seed
            );
        }
    }
    for yy in 0..bh {
        let row = (by0 + yy) * pw + bx0;
        for xx in 0..bw {
            let e = eff[yy * bw + xx];
            let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            plane.px[row + xx] = (c(e[0]) << 16) | (c(e[1]) << 8) | c(e[2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_desktop_under_translucent_glass() {
        let (w, h) = (48usize, 40usize);
        let mut bg = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                bg[y * w + x] = (c(x as f32 / (w - 1) as f32) << 16)
                    | (c(y as f32 / (h - 1) as f32) << 8)
                    | 128;
            }
        }
        // self layer: 50% white glass with an opaque black "glyph" block
        let mut layer = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (a, r, g, b) = if (20..28).contains(&x) && (16..24).contains(&y) {
                    (1.0f32, 0.0f32, 0.0, 0.0)
                } else {
                    (0.5f32, 1.0, 1.0, 1.0)
                };
                layer[y * w + x] = ((a * 255.0) as u32) << 24
                    | (((r * a * 255.0) as u32) << 16)
                    | (((g * a * 255.0) as u32) << 8)
                    | (b * a * 255.0) as u32;
            }
        }
        let mut plane = Plane {
            w,
            h,
            x: 100,
            y: 100,
            px: vec![0; w * h],
            gen: 0,
        };
        for i in 0..w * h {
            let c = bg[i];
            let (cr, cg, cb) = (
                ((c >> 16) & 0xFF) as f32,
                ((c >> 8) & 0xFF) as f32,
                (c & 0xFF) as f32,
            );
            let l = layer[i];
            let a = ((l >> 24) & 0xFF) as f32 / 255.0;
            let (fr, fg, fb) = (
                ((l >> 16) & 0xFF) as f32,
                ((l >> 8) & 0xFF) as f32,
                (l & 0xFF) as f32,
            );
            let r = (fr + cr * (1.0 - a)).min(255.0) as u32;
            let g = (fg + cg * (1.0 - a)).min(255.0) as u32;
            let b = (fb + cb * (1.0 - a)).min(255.0) as u32;
            plane.px[i] = (r << 16) | (g << 8) | b;
        }
        let layers = vec![SelfLayer {
            target: 0,
            x: 100,
            y: 100,
            w,
            h,
            px: Arc::new(layer),
        }];
        let mut scratch = UnblendScratch::default();
        remove_self(&mut plane, &layers, 0, &mut scratch);
        let get = |x: usize, y: usize| {
            let c = plane.px[y * w + x];
            (
                ((c >> 16) & 0xFF) as i32,
                ((c >> 8) & 0xFF) as i32,
                (c & 0xFF) as i32,
            )
        };
        // translucent area recovered closely
        let (r, g, _) = get(5, 5);
        assert!((r - (5.0 / 47.0 * 255.0) as i32).abs() <= 4, "r={r}");
        assert!((g - (5.0 / 39.0 * 255.0) as i32).abs() <= 4, "g={g}");
        // opaque hole is inpainted from its surroundings (not black)
        let (r, g, _) = get(24, 20);
        assert!(r > 70 && r < 200, "hole r={r}");
        assert!(g > 70 && g < 200, "hole g={g}");
    }
}
