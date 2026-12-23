//! Procedural line icons drawn with tiny-skia (no bitmap assets).
//! Every icon is authored on a 24×24 grid so stroke weights stay consistent.

use tiny_skia::{Path, PathBuilder, Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{fill_path, solid_paint, stroke_path};

fn grid(cx: f32, cy: f32, size: f32) -> Transform {
    let k = size / 24.0;
    Transform::from_row(k, 0.0, 0.0, k, cx - 12.0 * k, cy - 12.0 * k)
}

fn polyline(points: &[(f32, f32)]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let (first, rest) = points.split_first()?;
    pb.move_to(first.0, first.1);
    for (x, y) in rest {
        pb.line_to(*x, *y);
    }
    pb.finish()
}

pub fn check(pix: &mut Pixmap, cx: f32, cy: f32, size: f32, color: Rgba) {
    let paint = solid_paint(color);
    let xf = grid(cx, cy, size);
    if let Some(p) = polyline(&[(5.2, 12.6), (9.8, 17.2), (18.8, 7.2)]) {
        stroke_path(pix, &p, 2.5, &paint, xf);
    }
}

/// "Drop here" arrow shown over the icon while files hover the card.
pub fn arrow_down(pix: &mut Pixmap, cx: f32, cy: f32, size: f32, color: Rgba) {
    let paint = solid_paint(color);
    let xf = grid(cx, cy, size);
    if let Some(p) = polyline(&[(12.0, 5.0), (12.0, 16.6)]) {
        stroke_path(pix, &p, 2.5, &paint, xf);
    }
    if let Some(p) = polyline(&[(6.4, 11.6), (12.0, 17.6), (17.6, 11.6)]) {
        stroke_path(pix, &p, 2.5, &paint, xf);
    }
    if let Some(p) = polyline(&[(6.2, 20.6), (17.8, 20.6)]) {
        stroke_path(pix, &p, 2.1, &paint, xf);
    }
}

pub fn alert(pix: &mut Pixmap, cx: f32, cy: f32, size: f32, color: Rgba) {
    let paint = solid_paint(color);
    let xf = grid(cx, cy, size);
    if let Some(p) = polyline(&[(12.0, 5.4), (12.0, 13.6)]) {
        stroke_path(pix, &p, 2.5, &paint, xf);
    }
    if let Some(dot) = PathBuilder::from_circle(12.0, 18.2, 1.55) {
        fill_path(pix, &dot, &paint, xf);
    }
}
