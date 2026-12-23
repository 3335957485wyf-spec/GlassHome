//! CPU text rendering on top of `ab_glyph`: outlines are rasterised on demand
//! and cached per (font, character, size), so startup only keeps the font
//! bytes in memory instead of every glyph outline.
//!
//! The UI uses one preferred family: Xiaomi MiSans (installed as
//! `MiSans-Regular.otf` in the Windows Fonts folder); since only Regular is
//! installed, bold is synthesised from the outline coverage. Microsoft YaHei
//! UI is the single fallback family (with a real bold face), with Segoe UI as
//! the last resort for systems without CJK UI fonts.

use std::collections::HashMap;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use tiny_skia::Pixmap;

use crate::color::Rgba;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FontId {
    Regular,
    Bold,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    /// 0 = regular, 1 = real bold face, 2 = regular face with synthetic bold.
    font: u8,
    ch: char,
    px4: u16,
}

struct Glyph {
    /// Left and top offset of the bitmap relative to (pen, baseline), in px.
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    advance: f32,
    bitmap: Vec<u8>,
}

pub struct TextSystem {
    fonts: Vec<FontVec>,
    bold_available: bool,
    /// Regular face only: bold is synthesised by thickening the coverage.
    synth_bold: bool,
    cache: HashMap<GlyphKey, Glyph>,
}

impl TextSystem {
    pub fn new() -> Self {
        // Prefer Xiaomi MiSans; fall back to Microsoft YaHei UI (one family,
        // real bold face), then Segoe UI if no CJK UI font exists.
        let misans = load_first(&[
            (r"C:/Windows/Fonts/MiSans-Regular.otf", 0),
            (r"C:/Windows/Fonts/MiSans-Regular.ttf", 0),
        ]);
        let (regular, bold, synth_bold) = if let Some(f) = misans {
            (Some(f), None, true)
        } else {
            let regular = load_first(&[
                (r"C:/Windows/Fonts/msyh.ttc", 1),
                (r"C:/Windows/Fonts/msyh.ttc", 0),
                (r"C:/Windows/Fonts/segoeui.ttf", 0),
            ]);
            let bold = load_first(&[
                (r"C:/Windows/Fonts/msyhbd.ttc", 1),
                (r"C:/Windows/Fonts/msyhbd.ttc", 0),
                (r"C:/Windows/Fonts/segoeuib.ttf", 0),
            ]);
            (regular, bold, false)
        };
        let mut fonts = Vec::new();
        if let Some(f) = regular {
            fonts.push(f);
        }
        let bold_available = bold.is_some();
        if let Some(f) = bold {
            fonts.push(f);
        }
        Self {
            fonts,
            bold_available,
            synth_bold,
            cache: HashMap::with_capacity(256),
        }
    }

    fn glyph(&mut self, id: FontId, ch: char, px: f32) -> Option<&Glyph> {
        let (fi, slot) = match id {
            FontId::Regular => (0u8, 0usize),
            FontId::Bold if self.bold_available => (1, 1),
            FontId::Bold => (0, 0),
        };
        let thicken = id == FontId::Bold && self.synth_bold;
        let font = self.fonts.get(slot)?;
        // Rasterise glyphs at whole-pixel sizes with integer baselines and pen
        // positions: this keeps strokes crisp at the enlarged widget text
        // scale (and gives one cache entry per size instead of quarter-pixel
        // variants).
        let px_i = px.round().clamp(1.0, 4096.0);
        let px4 = (px_i * 4.0) as u16;
        let key = GlyphKey {
            font: if thicken { 2 } else { fi },
            ch,
            px4,
        };
        Some(
            self.cache
                .entry(key)
                .or_insert_with(|| rasterize(font, ch, px_i, thicken)),
        )
    }

    /// Baseline that optically centres text of size `px` around `center_y`,
    /// measured from the ink box of a full-width CJK glyph (`回`) in the
    /// selected face instead of a guessed ascent ratio.
    pub fn baseline_center(&mut self, id: FontId, px: f32, center_y: f32) -> f32 {
        if let Some(g) = self.glyph(id, '回', px) {
            if g.h > 0 {
                return center_y - (g.top as f32 + g.h as f32 * 0.5);
            }
        }
        center_y + px * 0.36
    }

    /// Baseline that optically centres the actual glyphs of `text` (digits,
    /// Latin, CJK, punctuation) around `center_y`, measured from each glyph's
    /// ink bounds. This keeps values like "97%" truly centred inside circles
    /// instead of relying on a generic CJK ascent ratio.
    pub fn baseline_center_for(
        &mut self,
        id: FontId,
        px: f32,
        text: &str,
        center_y: f32,
    ) -> f32 {
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for ch in text.chars() {
            if ch.is_whitespace() {
                continue;
            }
            if let Some(g) = self.glyph(id, ch, px) {
                if g.h > 0 {
                    top = top.min(g.top as f32);
                    bottom = bottom.max((g.top + g.h as i32) as f32);
                }
            }
        }
        if top.is_finite() && bottom.is_finite() && bottom > top {
            center_y - (top + bottom) * 0.5
        } else {
            self.baseline_center(id, px, center_y)
        }
    }

    /// Horizontal advance of `text` in pixels.
    pub fn width(&mut self, text: &str, id: FontId, px: f32) -> f32 {
        let mut w = 0.0;
        for ch in text.chars() {
            if let Some(g) = self.glyph(id, ch, px) {
                w += g.advance;
            }
        }
        w
    }

    /// Draws at a baseline (`y` grows downward) and returns the pen position
    /// after the text. `fade` blends the glyphs toward transparent.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_fade(
        &mut self,
        pix: &mut Pixmap,
        text: &str,
        x: f32,
        baseline: f32,
        id: FontId,
        px: f32,
        color: Rgba,
        fade: f32,
    ) -> f32 {
        let mut pen = x;
        let ca = (color.a * fade).clamp(0.0, 1.0);
        if ca <= 0.0 {
            return pen + self.width(text, id, px);
        }
        let (sr, sg, sb) = (color.r * 255.0, color.g * 255.0, color.b * 255.0);
        let base_i = baseline.round() as i32;
        for ch in text.chars() {
            let Some(g) = self.glyph(id, ch, px) else {
                break;
            };
            if g.w > 0 && g.h > 0 {
                let gx = pen.round() as i32 + g.left;
                blit_glyph(pix, g, gx, base_i + g.top, sr, sg, sb, ca);
            }
            pen += g.advance;
        }
        pen
    }
}

fn load_first(candidates: &[(&str, u32)]) -> Option<FontVec> {
    for (path, index) in candidates {
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        if let Ok(font) = FontVec::try_from_vec_and_index(data, *index) {
            return Some(font);
        }
    }
    None
}

fn rasterize(font: &FontVec, ch: char, px: f32, thicken: bool) -> Glyph {
    let scale = PxScale::from(px);
    let glyph_id = font.glyph_id(ch);
    let advance = font.as_scaled(scale).h_advance(glyph_id);
    let glyph = glyph_id.with_scale_and_position(px, ab_glyph::point(0.0, 0.0));
    let Some(outlined) = font.outline_glyph(glyph) else {
        return Glyph {
            left: 0,
            top: 0,
            w: 0,
            h: 0,
            advance,
            bitmap: Vec::new(),
        };
    };
    let bounds = outlined.px_bounds();
    let left = bounds.min.x.floor() as i32;
    let top = bounds.min.y.floor() as i32;
    let w = (bounds.max.x.ceil() as i32 - left).max(0) as usize;
    let h = (bounds.max.y.ceil() as i32 - top).max(0) as usize;
    let mut acc = vec![0.0f32; w * h];
    if w > 0 && h > 0 {
        outlined.draw(|x, y, cov| {
            let (x, y) = (x as usize, y as usize);
            if x < w && y < h {
                acc[y * w + x] += cov;
            }
            if thicken {
                // Synthetic bold: spread the coverage ~0.6 px to the right and
                // a touch downward so strokes thicken evenly.
                if x + 1 < w {
                    acc[y * w + x + 1] += cov * 0.62;
                }
                if y + 1 < h {
                    acc[(y + 1) * w + x] += cov * 0.22;
                }
                if x + 1 < w && y + 1 < h {
                    acc[(y + 1) * w + x + 1] += cov * 0.16;
                }
            }
        });
    }
    let bitmap = acc
        .iter()
        .map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        .collect();
    Glyph {
        left,
        top,
        w,
        h,
        advance,
        bitmap,
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_glyph(pix: &mut Pixmap, g: &Glyph, gx: i32, top: i32, cr: f32, cg: f32, cb: f32, ca: f32) {
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    let data = pix.data_mut();
    for row in 0..g.h {
        let y = top + row as i32;
        if y < 0 || y >= ph {
            continue;
        }
        let row_base = row * g.w;
        for col in 0..g.w {
            let cov = g.bitmap[row_base + col];
            if cov == 0 {
                continue;
            }
            let x = gx + col as i32;
            if x < 0 || x >= pw {
                continue;
            }
            let sa = cov as f32 * (1.0 / 255.0) * ca;
            let inv = 1.0 - sa;
            let i = ((y * pw + x) * 4) as usize;
            data[i] = (cr * sa + data[i] as f32 * inv).min(255.0) as u8;
            data[i + 1] = (cg * sa + data[i + 1] as f32 * inv).min(255.0) as u8;
            data[i + 2] = (cb * sa + data[i + 2] as f32 * inv).min(255.0) as u8;
            data[i + 3] = (sa * 255.0 + data[i + 3] as f32 * inv).min(255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_draws_text() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let w = ts.width("回收站 968", FontId::Bold, 24.0);
        assert!(w > 60.0 && w < 200.0, "unexpected width {w}");
        let mut pix = Pixmap::new(240, 80).unwrap();
        let end = ts.draw_fade(
            &mut pix,
            "回收站 968",
            10.0,
            48.0,
            FontId::Bold,
            24.0,
            Rgba::WHITE,
            1.0,
        );
        assert!(end > 60.0);
        let painted = pix
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count();
        assert!(painted > 200, "text did not draw ({painted} px)");
    }

    #[test]
    fn fade_scales_coverage() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let mut a = Pixmap::new(120, 60).unwrap();
        let mut b = Pixmap::new(120, 60).unwrap();
        ts.draw_fade(
            &mut a,
            "回收站",
            6.0,
            40.0,
            FontId::Regular,
            22.0,
            Rgba::WHITE,
            1.0,
        );
        ts.draw_fade(
            &mut b,
            "回收站",
            6.0,
            40.0,
            FontId::Regular,
            22.0,
            Rgba::WHITE,
            0.25,
        );
        let sum = |p: &Pixmap| {
            p.data()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| c[3] as u64)
                .sum::<u64>()
        };
        let (sa, sb) = (sum(&a), sum(&b));
        assert!(sa > 0);
        assert!(sb * 3 < sa, "fade did not reduce coverage: {sa} vs {sb}");
    }

    #[test]
    fn font_loading_stays_light() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = crate::sys::mem_mb().1;
        let mut ts = TextSystem::new();
        let after = crate::sys::mem_mb().1;
        if ts.width("回", FontId::Regular, 16.0) > 0.0 {
            let delta = after - before;
            assert!(delta < 120.0, "fonts ballooned memory by {delta:.1} MB");
        }
    }
}
