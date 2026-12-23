//! Immediate-mode painter for the widget faces.
//!
//! All coordinates are logical DIP (the widget cell is 160 × 160 DIP); the
//! painter maps them to physical pixels through `scale` (monitor DPI × the
//! app's size zoom) and draws into a premultiplied RGBA pixmap. The semantics
//! mirror Atrium's Canvas (non-wrapping text optically centred in its rect,
//! wrapping text top-aligned, baseline = centre + 0.381·size / top + 1.044·size,
//! line height 1.326·size, clockwise degree arcs, rectangular clip layers).

#![allow(clippy::too_many_arguments)]

use tiny_skia::{
    BlendMode, FillRule, FilterQuality, LineCap, LineJoin, Paint, Path, PathBuilder, Pattern, Pixmap,
    Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::color::Rgba;
use crate::gfx::canvas::{linear_shader, rrect_path, solid_paint};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::widgets::{Pal, State, TYPE_BODY, TYPE_BODY_LINE, TYPE_CAPTION, TYPE_FOOTNOTE, TYPE_FOOTNOTE_LINE};

pub const FONT_CAP: f32 = 0.748;
pub const FONT_ASCENT: f32 = 1.044;
pub const LINE_HEIGHT: f32 = 1.326;
/// Typography scale of the widget faces: the faces' sizes are tuned for the
/// 160 DIP cell, and this lifts every label a notch so the text reads
/// comfortably while every rect still fits (wrapping, ellipsis and line
/// counts are all derived from the scaled size).
pub const TEXT_SCALE: f32 = 1.68;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Normal,
    SemiBold,
    Bold,
}

impl Weight {
    pub fn font(self) -> FontId {
        match self {
            Weight::Normal => FontId::Regular,
            Weight::SemiBold | Weight::Bold => FontId::Bold,
        }
    }
}

struct Layer {
    pix: Pixmap,
    ox: i32,
    oy: i32,
}

impl Layer {
    fn empty(&self) -> bool {
        self.ox >= 1_000_000
    }
}

/// Multiplies a colour's alpha by `k`.
pub fn alpha(c: Rgba, k: f32) -> Rgba {
    c.with_a((c.a * k).clamp(0.0, 1.0))
}

pub struct Canvas<'a> {
    layers: Vec<Layer>,
    clip: [f32; 4],
    pub scale: f32,
    pub text: &'a mut TextSystem,
    pub now_ms: f64,
    pub frame_wanted: bool,
}

impl<'a> Canvas<'a> {
    /// `pix` is the whole widget's UI layer (physical pixels, transparent).
    pub fn new(pix: Pixmap, text: &'a mut TextSystem, scale: f32) -> Self {
        let (w, h) = (pix.width() as f32, pix.height() as f32);
        Self {
            layers: vec![Layer { pix, ox: 0, oy: 0 }],
            clip: [0.0, 0.0, w, h],
            scale: scale.max(0.01),
            text,
            now_ms: 0.0,
            frame_wanted: false,
        }
    }

    pub fn finish(self) -> Pixmap {
        self.layers.into_iter().next().map(|l| l.pix).expect("base layer")
    }

    /// Asks the host to paint another frame soon (animations).
    pub fn continue_(&mut self) {
        self.frame_wanted = true;
    }

    fn alive(&self) -> bool {
        !self.layers.last().map(|l| l.empty()).unwrap_or(true)
    }

    // --- Clipping ---

    /// Intersects the clip with a logical rectangle (rect edges rounded
    /// outward to whole physical pixels). Must be paired with `unclip`.
    pub fn clip(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let s = self.scale;
        let fx0 = (x0 * s).floor();
        let fy0 = (y0 * s).floor();
        let fx1 = (x1 * s).ceil();
        let fy1 = (y1 * s).ceil();
        let alive = self.alive();
        let c = &mut self.clip;
        let nx0 = fx0.max(c[0]);
        let ny0 = fy0.max(c[1]);
        let nx1 = fx1.min(c[2]);
        let ny1 = fy1.min(c[3]);
        if nx1 <= nx0 || ny1 <= ny0 || !alive {
            self.layers.push(Layer {
                pix: Pixmap::new(1, 1).expect("1x1"),
                ox: 1_000_000,
                oy: 1_000_000,
            });
            return;
        }
        let w = (nx1 - nx0) as u32;
        let h = (ny1 - ny0) as u32;
        let pix = match Pixmap::new(w, h) {
            Some(p) => p,
            None => {
                self.layers.push(Layer {
                    pix: Pixmap::new(1, 1).expect("1x1"),
                    ox: 1_000_000,
                    oy: 1_000_000,
                });
                return;
            }
        };
        *c = [nx0, ny0, nx1, ny1];
        self.layers.push(Layer {
            pix,
            ox: nx0 as i32,
            oy: ny0 as i32,
        });
    }

    pub fn unclip(&mut self) {
        if self.layers.len() <= 1 {
            return;
        }
        let top = self.layers.pop().expect("clip layer");
        let prev = self.layers.last_mut().expect("base layer");
        if top.empty() {
            self.recompute_clip();
            return;
        }
        composite_at(&mut prev.pix, &top.pix, top.ox - prev.ox, top.oy - prev.oy);
        self.recompute_clip();
    }

    fn recompute_clip(&mut self) {
        let l = self.layers.last().unwrap();
        self.clip = [
            l.ox as f32,
            l.oy as f32,
            (l.ox + l.pix.width() as i32) as f32,
            (l.oy + l.pix.height() as i32) as f32,
        ];
    }

    // --- Fills ---

    pub fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: Rgba) {
        if color.a <= 0.003 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let (px, py) = (x0 * s - l.ox as f32, y0 * s - l.oy as f32);
        let (w, h) = ((x1 - x0) * s, (y1 - y0) * s);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let paint = solid_paint(color);
        if radius <= 0.0 {
            if let Some(r) = Rect::from_xywh(px, py, w, h) {
                l.pix.fill_rect(r, &paint, Transform::identity(), None);
            }
        } else if let Some(path) = rrect_path(px, py, w, h, radius * s) {
            l.pix.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    /// A vertical (or horizontal) linear gradient filling a rounded rect.
    pub fn gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, stops: &[(f32, Rgba)], vertical: bool) {
        if !self.alive() || stops.is_empty() {
            return;
        }
        let s = self.scale;
        let Some(l) = self.layers.last_mut() else { return };
        let (px, py) = (x0 * s - l.ox as f32, y0 * s - l.oy as f32);
        let (w, h) = ((x1 - x0) * s, (y1 - y0) * s);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let Some(shader) = linear_shader(
            px,
            py,
            if vertical { px } else { px + w },
            if vertical { py + h } else { py },
            stops,
        ) else {
            return;
        };
        let paint = Paint {
            anti_alias: true,
            shader,
            ..Default::default()
        };
        if radius <= 0.0 {
            if let Some(r) = Rect::from_xywh(px, py, w, h) {
                l.pix.fill_rect(r, &paint, Transform::identity(), None);
            }
        } else if let Some(path) = rrect_path(px, py, w, h, radius * s) {
            l.pix.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn stroke(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: Rgba, width: f32) {
        if color.a <= 0.003 || width <= 0.0 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let hw = width * 0.5;
        let px = (x0 + hw) * s - l.ox as f32;
        let py = (y0 + hw) * s - l.oy as f32;
        let w = (x1 - x0 - width) * s;
        let h = (y1 - y0 - width) * s;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = (radius - hw).max(0.0) * s;
        if let Some(path) = rrect_path(px, py, w, h, r) {
            let stroke = Stroke {
                width: width * s,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            l.pix.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_dashed(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: Rgba, width: f32, dash: f32, gap: f32) {
        if color.a <= 0.003 || width <= 0.0 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let hw = width * 0.5;
        let px = (x0 + hw) * s - l.ox as f32;
        let py = (y0 + hw) * s - l.oy as f32;
        let w = (x1 - x0 - width) * s;
        let h = (y1 - y0 - width) * s;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let Some(path) = rrect_path(px, py, w, h, (radius - hw).max(0.0) * s) else { return };
        let Some(dash) = StrokeDash::new(vec![(dash * s).max(0.5), (gap * s).max(0.5)], 0.0) else { return };
        let stroke = Stroke {
            width: width * s,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Round,
            dash: Some(dash),
            ..Default::default()
        };
        l.pix.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) {
        self.line_cap(x0, y0, x1, y1, color, width, LineCap::Butt);
    }

    /// A line with round caps (a capsule between two points).
    pub fn capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32) {
        self.line_cap(x0, y0, x1, y1, color, width, LineCap::Round);
    }

    fn line_cap(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, width: f32, cap: LineCap) {
        if color.a <= 0.003 || width <= 0.0 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let mut pb = PathBuilder::new();
        pb.move_to(x0 * s - l.ox as f32, y0 * s - l.oy as f32);
        pb.line_to(x1 * s - l.ox as f32, y1 * s - l.oy as f32);
        let Some(path) = pb.finish() else { return };
        let stroke = Stroke {
            width: width * s,
            line_cap: cap,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        l.pix.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
    }

    /// The small chevron an editable reminder row shows.
    pub fn arrow(&mut self, cx: f32, cy: f32, text_px: f32, down: bool, color: Rgba) {
        let h = text_px * FONT_CAP;
        let w = h * 1.5 / (13.0 * FONT_CAP);
        let r = (h - w) / 2.0;
        let side = (h * 0.7 - w) / 2.0;
        let tip = if down { cy + r } else { cy - r };
        let tail = if down { cy - r } else { cy + r };
        let head = if down { tip - side } else { tip + side };
        self.capsule(cx, tail, cx, tip, color, w);
        self.capsule(cx, tip, cx - side, head, color, w);
        self.capsule(cx, tip, cx + side, head, color, w);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba) {
        if color.a <= 0.003 || radius <= 0.0 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let paint = solid_paint(color);
        if let Some(path) = PathBuilder::from_circle(cx * s - l.ox as f32, cy * s - l.oy as f32, radius * s) {
            l.pix.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    /// A disc with a bite taken out (a crescent moon): disc at (cx, cy) with
    /// radius, minus a disc of `cut` radius at (cx + dx, cy + dy).
    pub fn crescent(&mut self, cx: f32, cy: f32, radius: f32, dx: f32, dy: f32, cut: f32, color: Rgba) {
        if color.a <= 0.003 || radius <= 0.0 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let ext = radius.max(cut) + (dx.abs().max(dy.abs()));
        let side = ((ext * 2.0 * s).ceil() as u32).max(2);
        let Some(mut tmp) = Pixmap::new(side, side) else { return };
        let lx = cx * s - l.ox as f32 - (side as f32) / 2.0;
        let ly = cy * s - l.oy as f32 - (side as f32) / 2.0;
        // Coordinates inside the scratch pixmap: widget physical minus its origin.
        // The scratch is laid out so the widget point `(cx*s - ox, cy*s - oy)` is its centre.
        let ccx = side as f32 / 2.0;
        let ccy = side as f32 / 2.0;
        if let Some(disc) = PathBuilder::from_circle(ccx, ccy, radius * s) {
            tmp.fill_path(&disc, &solid_paint(color), FillRule::Winding, Transform::identity(), None);
        }
        let mut clear = Paint {
            anti_alias: true,
            blend_mode: BlendMode::Clear,
            ..Default::default()
        };
        clear.blend_mode = BlendMode::Clear;
        if let Some(bite) = PathBuilder::from_circle(ccx + dx * s, ccy + dy * s, cut * s) {
            tmp.fill_path(&bite, &clear, FillRule::Winding, Transform::identity(), None);
        }
        composite_at(&mut l.pix, &tmp, lx.round() as i32, ly.round() as i32);
    }

    /// A clockwise arc from `a0` to `a1` degrees (0° = +x, 90° = down) drawn
    /// as a round-capped stroke.
    pub fn arc(&mut self, cx: f32, cy: f32, radius: f32, a0: f32, a1: f32, color: Rgba, width: f32) {
        if a1 - a0 < 0.5 || color.a <= 0.003 || !self.alive() {
            return;
        }
        let a1 = a1.min(a0 + 359.9);
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let (bx, by) = (cx * s - l.ox as f32, cy * s - l.oy as f32);
        let r = radius * s;
        let Some(path) = arc_path(bx, by, r, a0, a1) else { return };
        let stroke = Stroke {
            width: width * s,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        l.pix.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
    }

    // --- Images and icons ---

    /// Draws a Lucide icon centred in the logical rect, its box being the
    /// smaller side of the rect.
    pub fn icon(&mut self, icon: UiIcon, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba) {
        if color.a <= 0.003 || !self.alive() {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let size = (x1 - x0).min(y1 - y0);
        if size <= 0.2 {
            return;
        }
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let xf = Transform::from_row(s, 0.0, 0.0, s, -l.ox as f32, -l.oy as f32);
        ui_icons::draw(&mut l.pix, icon, cx, cy, size, color, xf);
    }

    /// Draws an image (premultiplied pixmap) scaled to fill the logical rect.
    pub fn image(&mut self, src: &Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, opacity: f32) {
        if opacity <= 0.003 || !self.alive() || src.width() == 0 || src.height() == 0 {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let (dx, dy) = (x0 * s - l.ox as f32, y0 * s - l.oy as f32);
        let (dw, dh) = ((x1 - x0) * s, (y1 - y0) * s);
        if dw <= 0.0 || dh <= 0.0 {
            return;
        }
        let kx = dw / src.width() as f32;
        let ky = dh / src.height() as f32;
        let map = Transform::from_row(kx, 0.0, 0.0, ky, dx, dy);
        let pat = Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, opacity.clamp(0.0, 1.0), map);
        let paint = Paint {
            shader: pat,
            anti_alias: true,
            ..Default::default()
        };
        if let Some(r) = Rect::from_xywh(dx, dy, dw, dh) {
            l.pix.fill_rect(r, &paint, Transform::identity(), None);
        }
    }

    /// Draws an image cropped to a rounded rectangle inside the logical rect.
    pub fn image_rounded(
        &mut self,
        src: &Pixmap,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
    ) {
        if !self.alive() || src.width() == 0 || src.height() == 0 {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let (dw, dh) = (((x1 - x0) * s).ceil() as u32, ((y1 - y0) * s).ceil() as u32);
        let (dx, dy) = ((x0 * s) as i32 - l.ox, (y0 * s) as i32 - l.oy);
        if dw == 0 || dh == 0 {
            return;
        }
        let Some(mut tmp) = Pixmap::new(dw, dh) else { return };
        // Cover-fit (uniform scale, centre crop) so non-square thumbnails are
        // never stretched or squashed into the rounded square.
        let k = (dw as f32 / src.width() as f32).max(dh as f32 / src.height() as f32);
        let ox = (dw as f32 - src.width() as f32 * k) * 0.5;
        let oy = (dh as f32 - src.height() as f32 * k) * 0.5;
        let map = Transform::from_row(k, 0.0, 0.0, k, ox, oy);
        let pat = Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, map);
        let paint = Paint {
            shader: pat,
            anti_alias: true,
            ..Default::default()
        };
        if let Some(r) = Rect::from_xywh(0.0, 0.0, dw as f32, dh as f32) {
            tmp.fill_rect(r, &paint, Transform::identity(), None);
        }
        let mut mask = Paint {
            anti_alias: true,
            blend_mode: BlendMode::DestinationIn,
            ..Default::default()
        };
        mask.set_color(tiny_skia::Color::WHITE);
        let rad = (radius * s).min(dw.min(dh) as f32 * 0.5);
        if let Some(p) = rrect_path(0.0, 0.0, dw as f32, dh as f32, rad) {
            tmp.fill_path(&p, &mask, FillRule::Winding, Transform::identity(), None);
        }
        composite_at(&mut l.pix, &tmp, dx, dy);
    }

    /// Draws an image cropped to a circle inscribed in the logical rect.
    pub fn image_circle(&mut self, src: &Pixmap, x0: f32, y0: f32, x1: f32, y1: f32) {
        if !self.alive() || src.width() == 0 || src.height() == 0 {
            return;
        }
        let s = self.scale;
        let l = self.layers.last_mut().unwrap();
        let (dw, dh) = (((x1 - x0) * s).ceil() as u32, ((y1 - y0) * s).ceil() as u32);
        let (dx, dy) = ((x0 * s) as i32 - l.ox, (y0 * s) as i32 - l.oy);
        if dw == 0 || dh == 0 {
            return;
        }
        let Some(mut tmp) = Pixmap::new(dw, dh) else { return };
        let k = (dw as f32 / src.width() as f32).max(dh as f32 / src.height() as f32);
        let ox = (dw as f32 - src.width() as f32 * k) * 0.5;
        let oy = (dh as f32 - src.height() as f32 * k) * 0.5;
        let map = Transform::from_row(k, 0.0, 0.0, k, ox, oy);
        let pat = Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, map);
        let paint = Paint {
            shader: pat,
            anti_alias: true,
            ..Default::default()
        };
        if let Some(r) = Rect::from_xywh(0.0, 0.0, dw as f32, dh as f32) {
            tmp.fill_rect(r, &paint, Transform::identity(), None);
        }
        let mut mask = Paint {
            anti_alias: true,
            blend_mode: BlendMode::DestinationIn,
            ..Default::default()
        };
        mask.set_color(tiny_skia::Color::WHITE);
        if let Some(c) = PathBuilder::from_circle(dw as f32 * 0.5, dh as f32 * 0.5, dw.min(dh) as f32 * 0.5) {
            tmp.fill_path(&c, &mask, FillRule::Winding, Transform::identity(), None);
        }
        composite_at(&mut l.pix, &tmp, dx, dy);
    }

    // --- Text ---

    /// Width of a single line of text in logical units.
    pub fn text_width(&mut self, s: &str, size: f32, weight: Weight) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        self.text.width(s, weight.font(), size * TEXT_SCALE * self.scale) / self.scale
    }

    /// The size a wrapped block of text takes in a box `max_width` wide.
    pub fn text_size(&mut self, s: &str, size: f32, max_width: f32, weight: Weight) -> (f32, f32) {
        let px = size * TEXT_SCALE * self.scale;
        let max_w = (max_width * self.scale).max(1.0);
        let lines = self.layout_lines(s, px, weight.font(), max_w);
        let w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
        let h = lines.len() as f32 * LINE_HEIGHT * px;
        (w / self.scale, h / self.scale)
    }

    /// Draws single-line or wrapped text inside the logical rect.
    /// `align`: 0 left, 1 centre, 2 right. Non-wrapping text is one line
    /// vertically centred in the rect (ellipsised when too wide); wrapped
    /// text starts at the top of the rect.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, s: &str, x0: f32, y0: f32, x1: f32, y1: f32, size: f32, color: Rgba, weight: Weight, align: i32, wrap: bool) {
        if s.is_empty() || color.a <= 0.003 || !self.alive() {
            return;
        }
        let size = size * TEXT_SCALE;
        let sc = self.scale;
        let px = size * sc;
        let font = weight.font();
        let box_w = ((x1 - x0) * sc).max(1.0);
        if !wrap {
            let full_w = self.text.width(s, font, px);
            let (line, w) = if full_w > box_w {
                let ell = self.text.width("…", font, px);
                let chars: Vec<char> = s.chars().collect();
                let mut acc = 0.0f32;
                let mut n = 0usize;
                for &ch in &chars {
                    let cw = self.text.width(ch.encode_utf8(&mut [0u8; 4]), font, px);
                    if acc + cw + ell > box_w {
                        break;
                    }
                    acc += cw;
                    n += 1;
                }
                let mut t: String = chars[..n].iter().collect();
                t.push('…');
                (t, (acc + ell) / sc)
            } else {
                (s.to_string(), full_w / sc)
            };
            // Centre the actual glyph ink (digits/Latin/CJK) rather than a
            // generic CJK ascent ratio; fixes values sitting low in circles.
            let cy_phys = (y0 + y1) * 0.5 * sc;
            let baseline = self.text.baseline_center_for(font, px, &line, cy_phys) / sc;
            let lx = match align {
                1 => x0 + ((x1 - x0) - w) * 0.5,
                2 => x1 - w,
                _ => x0,
            };
            let layer = self.layers.last_mut().unwrap();
            let ox = lx * sc - layer.ox as f32;
            let oy = baseline * sc - layer.oy as f32;
            self.text.draw_fade(&mut layer.pix, &line, ox, oy, font, px, color, 1.0);
            return;
        }
        let lines = self.layout_lines(s, px, font, box_w);
        let line_h = LINE_HEIGHT * size;
        let max_lines = (((y1 - y0) / line_h).floor() as usize).max(1);
        let chars: Vec<char> = s.chars().collect();
        for (i, line) in lines.iter().take(max_lines).enumerate() {
            let text: String = chars[line.start..line.end].iter().collect();
            let w = line.width / sc;
            let baseline = y0 + FONT_ASCENT * size + i as f32 * line_h;
            let lx = match align {
                1 => x0 + ((x1 - x0) - w) * 0.5,
                2 => x1 - w,
                _ => x0,
            };
            let layer = self.layers.last_mut().unwrap();
            let ox = lx * sc - layer.ox as f32;
            let oy = baseline * sc - layer.oy as f32;
            self.text.draw_fade(&mut layer.pix, &text, ox, oy, font, px, color, 1.0);
        }
    }

    fn layout_lines(&mut self, s: &str, px: f32, font: FontId, max_w: f32) -> Vec<LineInfo> {
        let chars: Vec<char> = s.chars().collect();
        let n = chars.len();
        let mut lines: Vec<LineInfo> = Vec::new();
        let mut ps = 0usize;
        loop {
            // Paragraph [ps, pe), ending at a newline or at the end of the string.
            let mut pe = ps;
            while pe < n && chars[pe] != '\n' {
                pe += 1;
            }
            if ps == pe {
                lines.push(LineInfo { start: ps, end: ps, width: 0.0 });
            } else {
                let mut ls = ps;
                while ls < pe {
                    let start_ls = ls;
                    let mut w = 0.0f32;
                    let mut j = ls;
                    let mut last_break: Option<usize> = None;
                    while j < pe {
                        let mut buf = [0u8; 4];
                        let cw = self.text.width(chars[j].encode_utf8(&mut buf), font, px);
                        if j > ls && w + cw > max_w {
                            break;
                        }
                        w += cw;
                        j += 1;
                        if j < pe && (chars[j - 1] == ' ' || is_cjk(chars[j - 1])) {
                            last_break = Some(j);
                        }
                    }
                    let mut le = j;
                    if j < pe {
                        if let Some(b) = last_break {
                            if b > ls && b < j {
                                le = b;
                            }
                        }
                    }
                    let mut lw = 0.0f32;
                    for &ch in &chars[ls..le] {
                        let mut buf = [0u8; 4];
                        lw += self.text.width(ch.encode_utf8(&mut buf), font, px);
                    }
                    lines.push(LineInfo { start: ls, end: le, width: lw });
                    ls = le;
                    while ls < pe && chars[ls] == ' ' {
                        ls += 1;
                    }
                    if ls == start_ls && ls < pe {
                        // Hard-broken token: always make progress.
                        let mut buf = [0u8; 4];
                        let cw = self.text.width(chars[ls].encode_utf8(&mut buf), font, px);
                        ls += 1;
                        if let Some(last) = lines.last_mut() {
                            last.end = ls;
                            last.width += cw;
                        }
                    }
                }
            }
            if pe >= n {
                break;
            }
            ps = pe + 1;
        }
        if lines.is_empty() {
            lines.push(LineInfo { start: 0, end: 0, width: 0.0 });
        }
        lines
    }

    /// The caret rect (logical [x0, y0, x1, y1]) at character index `pos`
    /// of wrapped text in the logical rect.
    #[allow(clippy::too_many_arguments)]
    pub fn caret(&mut self, s: &str, x0: f32, y0: f32, x1: f32, _y1: f32, size: f32, weight: Weight, pos: usize) -> [f32; 4] {
        let size = size * TEXT_SCALE;
        let sc = self.scale;
        let px = size * sc;
        let font = weight.font();
        let box_w = ((x1 - x0) * sc).max(1.0);
        let lines = self.layout_lines(s, px, font, box_w);
        let chars: Vec<char> = s.chars().collect();
        let line_h = LINE_HEIGHT * size;
        let mut idx = lines.len() - 1;
        for (i, l) in lines.iter().enumerate() {
            if pos <= l.end || l.end == l.start {
                idx = i;
                break;
            }
        }
        let l = &lines[idx];
        let upto = pos.clamp(l.start, l.end);
        let mut w = 0.0f32;
        for &ch in &chars[l.start..upto] {
            let mut buf = [0u8; 4];
            w += self.text.width(ch.encode_utf8(&mut buf), font, px);
        }
        let wl = w / sc;
        let baseline = y0 + FONT_ASCENT * size + idx as f32 * line_h;
        let cx = x0 + wl;
        [cx, baseline - 0.95 * size, cx + 1.0, baseline + 0.25 * size]
    }

    /// The character index nearest to the logical point in wrapped text.
    #[allow(clippy::too_many_arguments)]
    pub fn text_position(&mut self, s: &str, x0: f32, y0: f32, x1: f32, size: f32, weight: Weight, px_x: f32, px_y: f32) -> usize {
        let size = size * TEXT_SCALE;
        let sc = self.scale;
        let px = size * sc;
        let font = weight.font();
        let box_w = ((x1 - x0) * sc).max(1.0);
        let lines = self.layout_lines(s, px, font, box_w);
        let chars: Vec<char> = s.chars().collect();
        let line_h = LINE_HEIGHT * size;
        let li = (((px_y - y0) / line_h).floor() as isize).clamp(0, lines.len() as isize - 1) as usize;
        let l = &lines[li];
        let mut w = x0;
        let mut best = l.start;
        let mut best_d = (px_x - x0).abs();
        for (k, &ch) in chars[l.start..l.end].iter().enumerate() {
            let mut buf = [0u8; 4];
            w += self.text.width(ch.encode_utf8(&mut buf), font, px) / sc;
            let d = (px_x - w).abs();
            if d < best_d {
                best_d = d;
                best = l.start + k + 1;
            }
        }
        best
    }

    /// The rects covering characters `from..to` of wrapped text, one per line.
    #[allow(clippy::too_many_arguments)]
    pub fn text_range(&mut self, s: &str, x0: f32, y0: f32, x1: f32, size: f32, weight: Weight, from: usize, to: usize) -> Vec<[f32; 4]> {
        let size = size * TEXT_SCALE;
        let sc = self.scale;
        let px = size * sc;
        let font = weight.font();
        let box_w = ((x1 - x0) * sc).max(1.0);
        let lines = self.layout_lines(s, px, font, box_w);
        let chars: Vec<char> = s.chars().collect();
        let line_h = LINE_HEIGHT * size;
        let (from, to) = if from <= to { (from, to) } else { (to, from) };
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let a = from.max(l.start);
            let b = to.min(l.end);
            if a > b || (a == b && !(l.start == l.end && from <= l.start && l.start <= to)) {
                continue;
            }
            let mut wa = 0.0f32;
            let mut wb = 0.0f32;
            for (k, &ch) in chars[l.start..l.end].iter().enumerate() {
                let mut buf = [0u8; 4];
                let cw = self.text.width(ch.encode_utf8(&mut buf), font, px) / sc;
                let ci = l.start + k;
                if ci < a {
                    wa += cw;
                }
                if ci < b {
                    wb += cw;
                }
            }
            let baseline = y0 + FONT_ASCENT * size + i as f32 * line_h;
            out.push([x0 + wa, baseline - 0.95 * size, x0 + wb.max(wa + 0.1), baseline + 0.25 * size]);
        }
        out
    }

    // --- Controls (Atrium's kit, drawn with the palette's ink) ---

    /// A proportional ring: track circle plus a clockwise fill arc from the
    /// top, stroke = radius × 0.24.
    pub fn ring(&mut self, pal: &Pal, cx: f32, cy: f32, radius: f32, fraction: f32, fill: Rgba) {
        let w = radius * 0.24;
        self.arc(cx, cy, radius, -90.0, 270.0, pal.track, w);
        let clamped = fraction.clamp(0.0, 1.0);
        if clamped > 0.001 {
            self.arc(cx, cy, radius, -90.0, -90.0 + 360.0 * clamped, fill, w);
        }
    }

    /// A 20 × 20 check box with its top left at `(x, y)`.
    pub fn checkbox(&mut self, pal: &Pal, x: f32, y: f32, checked: bool, hover: f32) {
        let r = 10.0;
        if checked {
            self.fill(x, y, x + 20.0, y + 20.0, r, pal.accent);
            self.icon(UiIcon::Check, x, y, x + 20.0, y + 20.0, Rgba::new(1.0, 1.0, 1.0, 0.98));
        } else {
            self.fill(x, y, x + 20.0, y + 20.0, r, pal.face);
            if hover > 0.004 {
                self.fill(x, y, x + 20.0, y + 20.0, r, pal.sub.with_a(0.10 * hover));
            }
            self.stroke(x, y, x + 20.0, y + 20.0, r, pal.faint, 1.0);
        }
    }

    /// A scroll bar's thumb along a container's right edge.
    #[allow(clippy::too_many_arguments)]
    pub fn scrollbar(&mut self, pal: &Pal, right: f32, thumb_top: f32, thumb_height: f32, shown: f32, dragging: bool, hover: f32) {
        if shown <= 0.005 {
            return;
        }
        let w = 4.0 + (6.0 - 4.0) * hover.max(if dragging { 1.0 } else { 0.0 });
        let x = right - 4.0;
        let a = if dragging { 0.56 } else { 0.40 } * shown;
        self.fill(x - w, thumb_top, x, thumb_top + thumb_height, w / 2.0, pal.sub.with_a(a));
    }

    /// A centred empty state: optional icon, title and note.
    pub fn empty_state(&mut self, pal: &Pal, x0: f32, y0: f32, x1: f32, y1: f32, icon: Option<UiIcon>, title: &str, note: &str) {
        let w = x1 - x0;
        let pad = 24.0f32.min(((w - 80.0) / 2.0).max(0.0));
        let left = x0 + pad;
        let right = x1 - pad;
        let text_w = (right - left).max(1.0);
        let icon_h = if icon.is_some() { 32.0 } else { 0.0 };
        let title_h = if title.is_empty() {
            0.0
        } else if self.text_width(title, TYPE_BODY, Weight::SemiBold) > text_w {
            TYPE_BODY_LINE * 2.0
        } else {
            TYPE_BODY_LINE
        };
        let note_h = if note.is_empty() {
            0.0
        } else if self.text_width(note, TYPE_FOOTNOTE, Weight::Normal) > text_w {
            TYPE_FOOTNOTE_LINE * 2.0
        } else {
            TYPE_FOOTNOTE_LINE
        };
        let mut total = 0.0f32;
        let add = |h: f32, gap: f32, total: &mut f32| {
            if h <= 0.0 {
                return;
            }
            if *total > 0.0 {
                *total += gap;
            }
            *total += h;
        };
        add(icon_h, 0.0, &mut total);
        add(title_h, 8.0, &mut total);
        add(note_h, 8.0, &mut total);
        let mut y = (y0 + y1 - total) * 0.5;
        if let Some(ic) = icon {
            self.icon(ic, left, y, right, y + icon_h, pal.faint);
            y += icon_h + 8.0;
        }
        if !title.is_empty() {
            self.text(title, left, y, right, y + title_h, TYPE_BODY, pal.sub, Weight::SemiBold, 1, title_h > TYPE_BODY_LINE);
            y += title_h + if note_h > 0.0 { 8.0 } else { 12.0 };
        }
        if !note.is_empty() {
            self.text(note, left, y, right, y + note_h, TYPE_FOOTNOTE, pal.faint, Weight::Normal, 1, true);
        }
    }

    /// A dashed (4/3) add tile with a centred plus icon.
    #[allow(clippy::too_many_arguments)]
    pub fn add_tile(&mut self, pal: &Pal, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, hover: f32, press: f32) {
        if hover > 0.005 || press > 0.005 {
            self.fill(x0, y0, x1, y1, radius, pal.sub.with_a(0.10 * hover + 0.14 * press));
        }
        self.stroke_dashed(x0, y0, x1, y1, radius, pal.track, 1.0, 4.0, 3.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        self.icon(UiIcon::Plus, cx - 12.0, cy - 12.0, cx + 12.0, cy + 12.0, pal.sub);
    }

    /// A placeholder for a missing icon: soft face with an optional glyph or initial.
    pub fn icon_placeholder(&mut self, pal: &Pal, x0: f32, y0: f32, x1: f32, y1: f32, icon: Option<UiIcon>, name: &str) {
        let side = (x1 - x0).min(y1 - y0);
        self.fill(x0, y0, x1, y1, side * 0.22, pal.face);
        if let Some(ic) = icon {
            self.icon(ic, x0, y0, x1, y1, pal.faint);
        } else if let Some(first) = name.chars().next() {
            let s = first.to_string();
            let fs = TYPE_CAPTION.max(side * 0.45);
            self.text(&s, x0, y0, x1, y1, fs, pal.faint, Weight::SemiBold, 1, false);
        }
    }

    /// Where a dragged element would land: an accent wash and ring.
    pub fn drop_target(&mut self, pal: &Pal, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, shown: f32) {
        if shown <= 0.001 {
            return;
        }
        self.fill(x0, y0, x1, y1, radius, pal.accent.with_a(0.24 * shown));
        self.stroke(x0, y0, x1, y1, radius, pal.accent.with_a(shown), 1.5);
    }

    /// The battery glyph used beside the computer's own status.
    pub fn battery(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, percent: i32, charging: bool, color: Rgba) {
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let bw = w * 0.88;
        let body = [x0, y0, x0 + bw, y1];
        self.stroke(body[0], body[1], body[2], body[3], h * 0.28, color, 1.2);
        let nub_w = w * 0.07;
        self.fill(body[2] + w * 0.03, y0 + h * 0.32, x1, y1 - h * 0.32, nub_w * 0.5, color);
        let p = (percent.clamp(0, 100) as f32 / 100.0).clamp(0.08, 1.0);
        let inset = h * 0.16;
        self.fill(body[0] + inset, body[1] + inset, body[0] + inset + (bw - inset * 2.0) * p, body[3] - inset, h * 0.12, color);
        if charging {
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            let g = h * 0.34;
            self.icon(UiIcon::Zap, cx - g, cy - g, cx + g, cy + g, color);
        }
    }

    /// A tooltip capsule's size for `text` wrapped at `max_width`.
    pub fn tooltip_size(&mut self, text: &str, max_width: f32) -> (f32, f32) {
        let (w, h) = self.text_size(text, TYPE_FOOTNOTE, max_width - 16.0, Weight::Normal);
        ((w + 16.0).min(max_width), (h + 8.0).max(24.0))
    }

    /// A tooltip capsule drawn in the logical rect.
    pub fn tooltip(&mut self, pal: &Pal, x0: f32, y0: f32, x1: f32, y1: f32, text: &str) {
        let r = ((y1 - y0) * 0.5).min(12.0);
        self.fill(x0, y0, x1, y1, r, if pal.light { Rgba::new(1.0, 1.0, 1.0, 0.97) } else { Rgba::new(0.11, 0.12, 0.14, 0.97) });
        self.text(text, x0 + 8.0, y0, x1 - 8.0, y1, TYPE_FOOTNOTE, pal.text, Weight::Normal, 1, true);
    }

}

impl State {
    pub fn new(hover: f32, press: f32) -> Self {
        Self { hover, press }
    }
}

struct LineInfo {
    start: usize,
    end: usize,
    width: f32,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x2FA1F)
}

/// Composites a premultiplied RGBA pixmap over `dst` at (dx, dy).
fn composite_at(dst: &mut Pixmap, src: &Pixmap, dx: i32, dy: i32) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let d = dst.data_mut();
    let s = src.data();
    for y in 0..sh {
        let ty = dy + y;
        if ty < 0 || ty >= dh {
            continue;
        }
        for x in 0..sw {
            let tx = dx + x;
            if tx < 0 || tx >= dw {
                continue;
            }
            let si = ((y * sw + x) * 4) as usize;
            let a = s[si + 3];
            if a == 0 {
                continue;
            }
            let di = ((ty * dw + tx) * 4) as usize;
            if a == 255 {
                d[di..di + 4].copy_from_slice(&s[si..si + 4]);
            } else {
                let inv = 255 - a as u32;
                for k in 0..4 {
                    d[di + k] = (s[si + k] as u32 + (d[di + k] as u32 * inv + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

/// A stroked arc path (clockwise degrees, 0° = +x, 90° = down) built from
/// cubic Bézier segments of at most 90°.
fn arc_path(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let span = (a1 - a0).to_radians();
    let segs = ((span.abs() / (std::f32::consts::FRAC_PI_2)).ceil() as usize).max(1);
    let step = span / segs as f32;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let mut a = a0.to_radians();
    pb.move_to(cx + r * a.cos(), cy + r * a.sin());
    for _ in 0..segs {
        let b = a + step;
        let (ca, sa) = (a.cos(), a.sin());
        let (cb, sb) = (b.cos(), b.sin());
        let p1 = (cx + r * (ca - k * sa), cy + r * (sa + k * ca));
        let p2 = (cx + r * (cb + k * sb), cy + r * (sb - k * cb));
        let p3 = (cx + r * cb, cy + r * sb);
        pb.cubic_to(p1.0, p1.1, p2.0, p2.1, p3.0, p3.1);
        a = b;
    }
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrect_and_arc_paths_build() {
        assert!(rrect_path(0.0, 0.0, 10.0, 10.0, 4.0).is_some());
        let p = arc_path(50.0, 50.0, 20.0, -90.0, 180.0).unwrap();
        let b = p.bounds();
        assert!(b.left() >= 29.0 && b.right() <= 71.0 && b.top() >= 29.0 && b.bottom() <= 71.0, "{b:?}");
    }

    #[test]
    fn wraps_chinese_and_latin() {
        let mut ts = TextSystem::new();
        let pix = Pixmap::new(300, 300).unwrap();
        let mut c = Canvas::new(pix, &mut ts, 2.0);
        let (w, h) = c.text_size("菜单栏试一下透明样式，晚上把截图发给林一。", 13.0, 110.0, Weight::Normal);
        assert!((30.0..=110.5).contains(&w), "w={w}");
        let lh = LINE_HEIGHT * 13.0 * TEXT_SCALE;
        assert!((2.0 * lh - 0.5..=4.0 * lh + 0.5).contains(&h), "h={h}");
        let (w2, h2) = c.text_size("The quick brown fox jumps over the lazy dog", 13.0, 120.0, Weight::Normal);
        assert!(w2 <= 120.5 && h2 >= 2.0 * lh - 0.5, "w2={w2} h2={h2}");
    }

    #[test]
    fn draws_and_clips() {
        let mut ts = TextSystem::new();
        let pix = Pixmap::new(200, 200).unwrap();
        let mut c = Canvas::new(pix, &mut ts, 1.0);
        c.fill(0.0, 0.0, 100.0, 100.0, 0.0, Rgba::new(1.0, 0.0, 0.0, 1.0));
        c.clip(10.0, 10.0, 50.0, 50.0);
        c.fill(0.0, 0.0, 100.0, 100.0, 0.0, Rgba::new(0.0, 1.0, 0.0, 1.0));
        c.text("Hello", 0.0, 0.0, 60.0, 20.0, 12.0, Rgba::new(1.0, 1.0, 1.0, 1.0), Weight::Normal, 0, false);
        c.icon(UiIcon::Check, 0.0, 0.0, 20.0, 20.0, Rgba::new(1.0, 1.0, 1.0, 1.0));
        c.unclip();
        c.circle(150.0, 150.0, 20.0, Rgba::new(0.0, 0.0, 1.0, 1.0));
        let out = c.finish();
        let px = |x: u32, y: u32| {
            let i = ((y * 200 + x) * 4) as usize;
            (out.data()[i], out.data()[i + 1], out.data()[i + 2], out.data()[i + 3])
        };
        assert_eq!(px(5, 5).0, 255); // red outside the clip
        assert!(px(30, 30).1 >= 250 && px(30, 30).0 <= 5, "green inside the clip: {:?}", px(30, 30));
        assert_eq!(px(150, 150).2, 255);
        assert_eq!(px(120, 10).3, 0);
    }
}
