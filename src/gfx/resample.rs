//! High-quality premultiplied resampling for icons.
//!
//! tiny-skia's bicubic pattern sampling only reads a 4×4 neighbourhood, so
//! scaling a 256 px application icon straight down to 40 px aliases and looks
//! blurry. [`IconImage`] keeps a box-filtered mip chain instead and draws from
//! the level closest to (but not smaller than) the destination size.

use tiny_skia::{FilterQuality, IntSize, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

/// Area-average (box filter) downsample of a premultiplied RGBA pixmap.
/// Upscaling falls back to bilinear.
pub fn resample_premul(src: &Pixmap, dw: u32, dh: u32) -> Option<Pixmap> {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (dwz, dhz) = (dw as usize, dh as usize);
    if dwz == 0 || dhz == 0 || sw == 0 || sh == 0 {
        return None;
    }
    if sw == dwz && sh == dhz {
        return Some(src.clone());
    }
    if dwz <= sw && dhz <= sh {
        let s = src.data();
        let mut out = vec![0u8; dwz * dhz * 4];
        let fx = sw as f32 / dwz as f32;
        let fy = sh as f32 / dhz as f32;
        for y in 0..dhz {
            let y0 = (y as f32 * fy).floor() as usize;
            let y1 = (((y + 1) as f32 * fy).ceil() as usize).clamp(y0 + 1, sh);
            for x in 0..dwz {
                let x0 = (x as f32 * fx).floor() as usize;
                let x1 = (((x + 1) as f32 * fx).ceil() as usize).clamp(x0 + 1, sw);
                let mut acc = [0u32; 4];
                for yy in y0..y1 {
                    let row = yy * sw;
                    for xx in x0..x1 {
                        let i = (row + xx) * 4;
                        acc[0] += s[i] as u32;
                        acc[1] += s[i + 1] as u32;
                        acc[2] += s[i + 2] as u32;
                        acc[3] += s[i + 3] as u32;
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                let o = (y * dwz + x) * 4;
                for k in 0..4 {
                    out[o + k] = ((acc[k] + n / 2) / n) as u8;
                }
            }
        }
        return Pixmap::from_vec(out, IntSize::from_wh(dw, dh)?);
    }
    // Upscale (or mixed aspect): bilinear through tiny-skia.
    let mut out = Pixmap::new(dw, dh)?;
    let kx = dw as f32 / sw as f32;
    let ky = dh as f32 / sh as f32;
    let pat = Pattern::new(
        src.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bilinear,
        1.0,
        Transform::from_row(kx, 0.0, 0.0, ky, 0.0, 0.0),
    );
    let paint = Paint {
        shader: pat,
        anti_alias: true,
        ..Default::default()
    };
    if let Some(r) = Rect::from_xywh(0.0, 0.0, dw as f32, dh as f32) {
        out.fill_rect(r, &paint, Transform::identity(), None);
    }
    Some(out)
}

/// An icon with a pre-filtered mip chain (largest level first).
#[derive(Clone)]
pub struct IconImage {
    levels: Vec<Pixmap>,
}

impl IconImage {
    /// Builds the mip chain by halving until the smaller edge reaches 16 px.
    pub fn new(base: Pixmap) -> Self {
        let mut levels = Vec::new();
        let mut cur = base;
        loop {
            let (w, h) = (cur.width(), cur.height());
            if w <= 16 || h <= 16 {
                levels.push(cur);
                break;
            }
            let next = resample_premul(&cur, (w / 2).max(1), (h / 2).max(1));
            levels.push(cur);
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        Self { levels }
    }

    /// Like [`IconImage::new`] but first halves `base` until both edges are
    /// at most `cap` px, so no mip level larger than `cap` is kept. The app
    /// library draws 44 pt tiles; capping its 110 icons at 128 px keeps them
    /// crisp while cutting the atlas to a quarter of the full 256 px chain.
    pub fn new_capped(base: Pixmap, cap: u32) -> Self {
        let mut b = base;
        while b.width() > cap && b.height() > cap {
            match resample_premul(&b, (b.width() / 2).max(1), (b.height() / 2).max(1)) {
                Some(n) => b = n,
                None => break,
            }
        }
        Self::new(b)
    }

    /// Smallest level that still covers the destination (so drawing only ever
    /// gently downscales, or upscales the 16 px level for tiny sizes).
    pub fn best_for(&self, size: f32) -> Option<&Pixmap> {
        self.levels
            .iter()
            .rev()
            .find(|p| p.width() as f32 >= size * 0.98)
            .or_else(|| self.levels.first())
    }

    /// Draws the icon centred at `(cx, cy)` with edge length `size` physical px.
    pub fn draw(
        &self,
        dst: &mut Pixmap,
        cx: f32,
        cy: f32,
        size: f32,
        opacity: f32,
        extra: Transform,
    ) {
        if opacity <= 0.002 || size <= 0.5 {
            return;
        }
        let Some(src) = self.best_for(size) else {
            return;
        };
        let half = size * 0.5;
        let k = size / src.width() as f32;
        let map = Transform::from_row(k, 0.0, 0.0, k, cx - half, cy - half);
        let total = crate::render::widgets::xf_mul(extra, map);
        let pat = Pattern::new(
            src.as_ref(),
            SpreadMode::Pad,
            FilterQuality::Bilinear,
            opacity.clamp(0.0, 1.0),
            total,
        );
        let paint = Paint {
            shader: pat,
            anti_alias: true,
            ..Default::default()
        };
        // Paint exactly the destination rect: a `Pad` pattern would smear the
        // icon's edge texels across the rest of the surface.
        if let Some(r) = Rect::from_xywh(cx - half, cy - half, size, size) {
            dst.fill_rect(r, &paint, extra, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_chain_halves_and_preserves_alpha() {
        let mut base = Pixmap::new(256, 256).unwrap();
        for y in 0..256 {
            for x in 0..256 {
                let i = ((y * 256 + x) * 4) as usize;
                base.data_mut()[i] = 255;
                base.data_mut()[i + 3] = if (x + y) % 2 == 0 { 255 } else { 0 };
            }
        }
        let icon = IconImage::new(base);
        let sizes: Vec<u32> = icon.levels.iter().map(|p| p.width()).collect();
        assert_eq!(sizes, vec![256, 128, 64, 32, 16]);
        // A 50/50 checker must average to ~50% alpha at every filtered level.
        for lvl in &icon.levels[1..] {
            let mid = lvl.pixel(lvl.width() / 2, lvl.height() / 2).unwrap();
            assert!((mid.alpha() as i32 - 128).abs() <= 2, "alpha {}", mid.alpha());
        }
        assert_eq!(icon.best_for(40.0).unwrap().width(), 64);
        assert_eq!(icon.best_for(120.0).unwrap().width(), 128);
        assert_eq!(icon.best_for(300.0).unwrap().width(), 256);
    }

    #[test]
    fn box_downsample_keeps_solid_colour() {
        let mut base = Pixmap::new(64, 64).unwrap();
        for c in base.data_mut().as_chunks_mut::<4>().0 {
            *c = [40, 80, 120, 200];
        }
        let small = resample_premul(&base, 16, 16).unwrap();
        let p = small.pixel(8, 8).unwrap();
        assert_eq!((p.red(), p.green(), p.blue(), p.alpha()), (40, 80, 120, 200));
    }
}
