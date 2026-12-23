//! Fast separable box blur (three passes ≈ gaussian) over packed `0x00RRGGBB`
//! pixels. Sliding-window sums make the cost independent of the radius, which
//! is what lets the blur slider update the live backdrop on every mouse move.
//!
//! For frosted glass the blurred plane is computed at half resolution (see
//! [`downsample2`]): blurring a 2× box-averaged image gives virtually the same
//! result at a quarter of the cost.

#[inline]
pub fn pack(r: u32, g: u32, b: u32) -> u32 {
    (r << 16) | (g << 8) | b
}

/// Box radii whose three-pass composition approximates a gaussian of `sigma`.
pub fn boxes_for_gauss(sigma: f32) -> [i32; 3] {
    if sigma < 0.35 {
        return [0, 0, 0];
    }
    const N: f32 = 3.0;
    let w_ideal = (12.0 * sigma * sigma / N + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - N * (wl * wl) as f32 - 4.0 * N * wl as f32 - 3.0 * N)
        / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round() as i32;
    let mut out = [0i32; 3];
    for (i, slot) in out.iter_mut().enumerate() {
        let w = if (i as i32) < m { wl } else { wu };
        *slot = (w - 1) / 2;
    }
    out
}

fn box_blur_h(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let win = (2 * r + 1) as i64;
    let inv = (((1i64 << 16) + win / 2) / win) as i32;
    let last = w as i32 - 1;
    let r_i = r as i32;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut dst[y * w..(y + 1) * w];
        let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
        for k in -r_i..=r_i {
            let c = row[k.clamp(0, last) as usize];
            sr += ((c >> 16) & 0xFF) as i32;
            sg += ((c >> 8) & 0xFF) as i32;
            sb += (c & 0xFF) as i32;
        }
        for x in 0..w {
            out[x] = pack(
                (((sr * inv + 32768) >> 16) as u32).min(255),
                (((sg * inv + 32768) >> 16) as u32).min(255),
                (((sb * inv + 32768) >> 16) as u32).min(255),
            );
            let co = row[(x as i32 - r_i).clamp(0, last) as usize];
            let ci = row[(x as i32 + r_i + 1).clamp(0, last) as usize];
            sr += ((ci >> 16) & 0xFF) as i32 - ((co >> 16) & 0xFF) as i32;
            sg += ((ci >> 8) & 0xFF) as i32 - ((co >> 8) & 0xFF) as i32;
            sb += (ci & 0xFF) as i32 - (co & 0xFF) as i32;
        }
    }
}

fn box_blur_v(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let win = (2 * r + 1) as i64;
    let inv = (((1i64 << 16) + win / 2) / win) as i32;
    let last = h as i32 - 1;
    let r_i = r as i32;
    for x in 0..w {
        let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
        for k in -r_i..=r_i {
            let c = src[k.clamp(0, last) as usize * w + x];
            sr += ((c >> 16) & 0xFF) as i32;
            sg += ((c >> 8) & 0xFF) as i32;
            sb += (c & 0xFF) as i32;
        }
        for y in 0..h {
            dst[y * w + x] = pack(
                (((sr * inv + 32768) >> 16) as u32).min(255),
                (((sg * inv + 32768) >> 16) as u32).min(255),
                (((sb * inv + 32768) >> 16) as u32).min(255),
            );
            let co = src[(y as i32 - r_i).clamp(0, last) as usize * w + x];
            let ci = src[(y as i32 + r_i + 1).clamp(0, last) as usize * w + x];
            sr += ((ci >> 16) & 0xFF) as i32 - ((co >> 16) & 0xFF) as i32;
            sg += ((ci >> 8) & 0xFF) as i32 - ((co >> 8) & 0xFF) as i32;
            sb += (ci & 0xFF) as i32 - (co & 0xFF) as i32;
        }
    }
}

/// Blurs `src` into `dst` using `tmp` as scratch. All buffers are `w*h`.
pub fn blur_rgb(src: &[u32], dst: &mut [u32], tmp: &mut [u32], w: usize, h: usize, sigma: f32) {
    debug_assert_eq!(src.len(), w * h);
    debug_assert_eq!(dst.len(), w * h);
    debug_assert_eq!(tmp.len(), w * h);
    let radii = boxes_for_gauss(sigma);
    if radii == [0, 0, 0] || w == 0 || h == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let mut first = true;
    for r in radii {
        let r = (r as usize).min(w.max(h).saturating_sub(1));
        let source: &[u32] = if first { src } else { &*dst };
        box_blur_h(source, tmp, w, h, r);
        box_blur_v(tmp, dst, w, h, r);
        first = false;
    }
}

/// 2×2 box downsample. Returns `(half_w, half_h)`.
pub fn downsample2(src: &[u32], w: usize, h: usize, dst: &mut Vec<u32>) -> (usize, usize) {
    let hw = w.div_ceil(2);
    let hh = h.div_ceil(2);
    dst.clear();
    dst.reserve(hw * hh);
    for y in 0..hh {
        let r0 = &src[2 * y * w..(2 * y + 1) * w];
        let has_r1 = 2 * y + 1 < h;
        let r1 = if has_r1 {
            &src[(2 * y + 1) * w..(2 * y + 2) * w]
        } else {
            r0
        };
        for x in 0..hw {
            let x0 = 2 * x;
            let x1 = (x0 + 1).min(w - 1);
            let (a, b, c, d) = (r0[x0], r0[x1], r1[x0], r1[x1]);
            let (rr, gg, bb) = if has_r1 {
                (
                    (((a >> 16) & 0xFF)
                        + ((b >> 16) & 0xFF)
                        + ((c >> 16) & 0xFF)
                        + ((d >> 16) & 0xFF)
                        + 2)
                        >> 2,
                    (((a >> 8) & 0xFF)
                        + ((b >> 8) & 0xFF)
                        + ((c >> 8) & 0xFF)
                        + ((d >> 8) & 0xFF)
                        + 2)
                        >> 2,
                    ((a & 0xFF) + (b & 0xFF) + (c & 0xFF) + (d & 0xFF) + 2) >> 2,
                )
            } else {
                (
                    (((a >> 16) & 0xFF) + ((b >> 16) & 0xFF) + 1) >> 1,
                    (((a >> 8) & 0xFF) + ((b >> 8) & 0xFF) + 1) >> 1,
                    ((a & 0xFF) + (b & 0xFF) + 1) >> 1,
                )
            };
            dst.push(pack(rr, gg, bb));
        }
    }
    (hw, hh)
}

/// Bilinear sample at pixel-centre coordinates (`x` in `0..w`, `y` in `0..h`).
/// The caller guarantees `px.len() == w * h` and `w, h >= 1`.
#[inline]
pub fn sample_bilinear(px: &[u32], w: usize, h: usize, fx: f32, fy: f32) -> [f32; 3] {
    let fx = fx.clamp(0.0, (w - 1) as f32);
    let fy = fy.clamp(0.0, (h - 1) as f32);
    let x0 = fx as usize;
    let y0 = fy as usize;
    let x1 = if x0 + 1 < w { x0 + 1 } else { x0 };
    let y1 = if y0 + 1 < h { y0 + 1 } else { y0 };
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    // SAFETY: clamped coordinates keep every index inside `0..w*h`.
    let (c00, c10, c01, c11) = unsafe {
        let base = px.as_ptr();
        let r0 = base.add(y0 * w);
        let r1 = base.add(y1 * w);
        (*r0.add(x0), *r0.add(x1), *r1.add(x0), *r1.add(x1))
    };
    let w11 = tx * ty;
    let w10 = tx - w11;
    let w01 = ty - w11;
    let w00 = 1.0 - tx - ty + w11;
    const K: f32 = 1.0 / 255.0;
    let ch = |shift: u32| -> f32 {
        ((c00 >> shift) & 0xFF) as f32 * w00
            + ((c10 >> shift) & 0xFF) as f32 * w10
            + ((c01 >> shift) & 0xFF) as f32 * w01
            + ((c11 >> shift) & 0xFF) as f32 * w11
    };
    [ch(16) * K, ch(8) * K, ch(0) * K]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    #[test]
    fn box_radii_are_sane() {
        assert_eq!(boxes_for_gauss(0.0), [0, 0, 0]);
        for sigma in [0.5f32, 1.0, 2.5, 8.0, 20.0, 40.0] {
            let r = boxes_for_gauss(sigma);
            assert!(r[0] >= 0 && r[2] >= r[0], "{sigma}: {r:?}");
            assert!(r[1] <= r[2]);
        }
    }

    #[test]
    fn constant_image_stays_constant() {
        let (w, h) = (24usize, 16usize);
        let px = pack(120, 200, 40);
        let src = vec![px; w * h];
        let mut dst = vec![0u32; w * h];
        let mut tmp = vec![0u32; w * h];
        blur_rgb(&src, &mut dst, &mut tmp, w, h, 6.0);
        assert!(dst.iter().all(|&c| c == px), "constant image changed");
    }

    #[test]
    fn impulse_spreads_and_keeps_energy() {
        let (w, h) = (32usize, 32usize);
        let mut src = vec![0u32; w * h];
        src[16 * w + 16] = pack(255, 255, 255);
        let mut dst = vec![0u32; w * h];
        let mut tmp = vec![0u32; w * h];
        blur_rgb(&src, &mut dst, &mut tmp, w, h, 3.0);
        let center = (dst[16 * w + 16] >> 16) & 0xFF;
        assert!((3..40).contains(&center), "impulse peak {center}");
        let total: u32 = dst.iter().map(|c| (c >> 16) & 0xFF).sum();
        assert!((total as i32 - 255).abs() < 45, "energy {total}");
        assert_eq!(dst[16 * w + 13], dst[16 * w + 19]);
    }

    #[test]
    fn smooths_noise() {
        let (w, h) = (40usize, 40usize);
        let mut seed = 0x1234_5678u32;
        let src: Vec<u32> = (0..w * h)
            .map(|_| {
                let v = rng(&mut seed) & 0xFF;
                pack(v, v, v)
            })
            .collect();
        let mut dst = vec![0u32; w * h];
        let mut tmp = vec![0u32; w * h];
        blur_rgb(&src, &mut dst, &mut tmp, w, h, 4.0);
        let var = |d: &[u32]| -> f64 {
            let mean = d.iter().map(|c| ((c >> 16) & 0xFF) as f64).sum::<f64>() / d.len() as f64;
            d.iter()
                .map(|c| (((c >> 16) & 0xFF) as f64 - mean).powi(2))
                .sum::<f64>()
                / d.len() as f64
        };
        assert!(var(&dst) < var(&src) * 0.25);
    }

    #[test]
    fn downsample_averages_2x2_blocks() {
        let (w, h) = (4usize, 4usize);
        let mut src = vec![pack(0, 0, 0); w * h];
        for y in 0..2 {
            for x in 0..2 {
                src[y * w + x] = pack(200, 100, 40);
            }
        }
        let mut dst = Vec::new();
        let (hw, hh) = downsample2(&src, w, h, &mut dst);
        assert_eq!((hw, hh), (2, 2));
        assert_eq!(dst[0], pack(200, 100, 40));
        assert_eq!(dst[1], pack(0, 0, 0));
    }

    #[test]
    fn bilinear_hits_pixel_centres() {
        let px = vec![pack(255, 0, 0), pack(0, 255, 0)];
        let c = sample_bilinear(&px, 2, 1, 0.0, 0.0);
        assert!((c[0] - 1.0).abs() < 1e-3, "{c:?}");
        let m = sample_bilinear(&px, 2, 1, 0.5, 0.0);
        assert!(
            (m[0] - 0.5).abs() < 1e-3 && (m[1] - 0.5).abs() < 1e-3,
            "{m:?}"
        );
    }
}
