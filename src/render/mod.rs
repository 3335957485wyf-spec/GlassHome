//! Rendering layer: glass pixel shader, widgets (card, console, dock) and
//! shared immediate-mode drawing helpers.

pub mod card;
pub mod console;
pub mod control_center;
pub mod dock;
pub mod dock_preview;
pub mod gallery;
pub mod glass_fx;
pub mod launcher;
pub mod live_glass;
pub mod menu;
pub mod start_menu;
pub mod status_bar;
pub mod top_panels;
pub mod tray_panel;
pub mod widgets;
pub mod window_switcher;

use crate::config::GlassStyle;
use crate::glass::blur::{blur_rgb, downsample2};
use crate::glass::capture::Plane;

/// Blur sigma in physical pixels for a logical blur radius and glass style.
pub fn blur_sigma(blur_logical: f32, style: GlassStyle, scale: f32) -> f32 {
    // The blur slider is the single source of blur: 0 means perfectly clear
    // glass for every style. The slider value is the visible frosted-glass
    // strength: Crystal keeps a clear lens with a strong Gaussian haze, Mist
    // frosts roughly 1.45× faster per pixel. (The former 0.5× mapping left
    // text outlines clearly readable through every glass surface.)
    let k = match style {
        GlassStyle::Mist => 1.45,
        _ => 1.0,
    };
    (blur_logical * k * scale).max(0.0)
}

/// Cached blurred backdrop for one capture plane.
///
/// Keyed by the capture generation and the blur sigma, so the UI thread can
/// re-run the blur immediately when a slider moves while the capture worker
/// keeps publishing frames. Large radii run on a 2? downsampled copy.
#[derive(Default)]
pub struct BlurCache {
    gen: u64,
    sigma_q: i32,
    src_w: usize,
    src_h: usize,
    w: usize,
    h: usize,
    k: f32,
    small: Vec<u32>,
    /// Second downsample stage (half → quarter), kept bit-identical to the
    /// GPU's chained two 2× downsample passes.
    small2: Vec<u32>,
    blurred: Vec<u32>,
    tmp: Vec<u32>,
}

impl BlurCache {
    /// Returns `(blurred_pixels, (width, height), resolution_ratio)`.
    pub fn get(&mut self, plane: &Plane, sigma: f32) -> (&[u32], (usize, usize), f32) {
        let q = (sigma * 16.0).round() as i32;
        if self.gen != plane.gen
            || self.sigma_q != q
            || self.src_w != plane.w
            || self.src_h != plane.h
            || self.blurred.is_empty()
        {
            // Large sigmas blur a 4× box-averaged quarter-resolution copy:
            // the prefilter removes fine glyph outlines and the Gaussian box
            // passes run 16× faster while looking smoother than a same-cost
            // full-resolution box blur. Small sigmas keep the 2×/1× path.
            let quarter = sigma >= 9.0 && plane.w >= 16 && plane.h >= 16;
            let half = !quarter && sigma >= 3.0 && plane.w >= 8 && plane.h >= 8;
            if quarter {
                // Chain two 2× downsamples exactly like GpuBlur so CPU and GPU
                // pixels stay bit-identical (4× prefilter: glyph outlines gone).
                let (hw, hh) = downsample2(&plane.px, plane.w, plane.h, &mut self.small);
                let (qw, qh) = downsample2(&self.small, hw, hh, &mut self.small2);
                self.blurred.resize(qw * qh, 0);
                self.tmp.resize(qw * qh, 0);
                blur_rgb(
                    &self.small2,
                    &mut self.blurred,
                    &mut self.tmp,
                    qw,
                    qh,
                    sigma * 0.25,
                );
                self.w = qw;
                self.h = qh;
                self.k = 0.25;
            } else if half {
                let (hw, hh) = downsample2(&plane.px, plane.w, plane.h, &mut self.small);
                self.blurred.resize(hw * hh, 0);
                self.tmp.resize(hw * hh, 0);
                blur_rgb(
                    &self.small,
                    &mut self.blurred,
                    &mut self.tmp,
                    hw,
                    hh,
                    sigma * 0.5,
                );
                self.w = hw;
                self.h = hh;
                self.k = 0.5;
            } else {
                self.blurred.resize(plane.w * plane.h, 0);
                self.tmp.resize(plane.w * plane.h, 0);
                blur_rgb(
                    &plane.px,
                    &mut self.blurred,
                    &mut self.tmp,
                    plane.w,
                    plane.h,
                    sigma,
                );
                self.w = plane.w;
                self.h = plane.h;
                self.k = 1.0;
            }
            self.gen = plane.gen;
            self.sigma_q = q;
            self.src_w = plane.w;
            self.src_h = plane.h;
        }
        (&self.blurred, (self.w, self.h), self.k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glass::capture::Plane;

    #[test]
    fn blur_cache_actually_blurs_large_sigma() {
        let (w, h) = (240usize, 120usize);
        // sharp vertical stripes on the left half, flat on the right
        let mut px = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                let v: u32 = if x < w / 2 && (x / 4) % 2 == 0 { 255 } else { 0 };
                px[y * w + x] = (v << 16) | (v << 8) | v;
            }
        }
        let plane = Plane { w, h, x: 0, y: 0, px, gen: 1 };
        let mut cache = BlurCache::default();
        for sigma in [4.0f32, 12.0, 34.0, 68.0] {
            let (b, (bw, bh), _k) = cache.get(&plane, sigma);
            // neighbour contrast in the blurred buffer should collapse
            let mut max_d = 0i32;
            for y in 0..bh.min(40) {
                for x in 1..bw - 1 {
                    let a = ((b[y * bw + x] >> 16) & 0xFF) as i32;
                    let c = ((b[y * bw + x + 1] >> 16) & 0xFF) as i32;
                    max_d = max_d.max((a - c).abs());
                }
            }
            if sigma >= 30.0 {
                assert!(max_d < 12, "blurred image still sharp at sigma {sigma}: max step {max_d}");
            }
        }
    }
}
