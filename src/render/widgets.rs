//! Shared immediate-mode drawing helpers (used by both the card and panel).

use tiny_skia::{Pixmap, Point, Transform};

use crate::color::Rgba;
use crate::gfx::text::{FontId, TextSystem};

/// Maps a logical point through `t`.
pub fn mp(t: Transform, x: f32, y: f32) -> Point {
    let mut p = Point::from_xy(x, y);
    t.map_point(&mut p);
    p
}

/// Matrix product `a·b` (apply `b` first, then `a`).
pub fn xf_mul(a: Transform, b: Transform) -> Transform {
    Transform::from_row(
        a.sx * b.sx + a.kx * b.ky,
        a.ky * b.sx + a.sy * b.ky,
        a.sx * b.kx + a.kx * b.sy,
        a.ky * b.kx + a.sy * b.sy,
        a.sx * b.tx + a.kx * b.ty + a.tx,
        a.ky * b.tx + a.sy * b.ty + a.ty,
    )
}

/// Uniform scale by `k` about `(cx, cy)`.
pub fn xf_scale_about(k: f32, cx: f32, cy: f32) -> Transform {
    Transform::from_row(k, 0.0, 0.0, k, cx - cx * k, cy - cy * k)
}

/// Rotation by `deg` (clockwise, y-down) about the physical point `(cx, cy)`.
pub fn xf_rotate_about(deg: f32, cx: f32, cy: f32) -> Transform {
    let (sn, cs) = deg.to_radians().sin_cos();
    Transform::from_row(
        cs,
        sn,
        -sn,
        cs,
        cx - (cs * cx - sn * cy),
        cy - (sn * cx + cs * cy),
    )
}

/// Translation in logical space.
pub fn xf_translate(dx: f32, dy: f32) -> Transform {
    Transform::from_row(1.0, 0.0, 0.0, 1.0, dx, dy)
}

/// Text + coordinate helper bound to a logical→physical transform.
pub struct Ui<'a> {
    pub xf: Transform,
    pub text: &'a mut TextSystem,
}

impl<'a> Ui<'a> {
    pub fn new(xf: Transform, text: &'a mut TextSystem) -> Self {
        Self { xf, text }
    }

    pub fn scale(&self) -> f32 {
        self.xf.sx.max(0.01)
    }

    pub fn map(&self, x: f32, y: f32) -> (f32, f32) {
        let p = mp(self.xf, x, y);
        (p.x, p.y)
    }

    /// Width of `s` in logical units.
    pub fn width(&mut self, s: &str, font: FontId, px: f32) -> f32 {
        self.text.width(s, font, px * self.scale()) / self.scale()
    }

    /// Baseline (logical) that optically centres `font`/`px` around `center_y`.
    pub fn base_center(&mut self, font: FontId, px: f32, center_y: f32) -> f32 {
        self.text
            .baseline_center(font, px * self.scale(), center_y * self.scale())
            / self.scale()
    }

    /// Draws text at a logical baseline; returns the logical pen x afterwards.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        pix: &mut Pixmap,
        s: &str,
        lx: f32,
        baseline: f32,
        font: FontId,
        px: f32,
        color: Rgba,
        fade: f32,
    ) -> f32 {
        if fade <= 0.002 || s.is_empty() {
            return lx + self.width(s, font, px);
        }
        let (x, y) = self.map(lx, baseline);
        let end = self
            .text
            .draw_fade(pix, s, x, y, font, px * self.scale(), color, fade);
        (end - self.xf.tx) / self.scale()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_centered(
        &mut self,
        pix: &mut Pixmap,
        s: &str,
        center_x: f32,
        baseline: f32,
        font: FontId,
        px: f32,
        color: Rgba,
        fade: f32,
    ) -> f32 {
        let w = self.width(s, font, px);
        self.draw(pix, s, center_x - w * 0.5, baseline, font, px, color, fade);
        w
    }

}
