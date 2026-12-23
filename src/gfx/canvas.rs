//! Drawing helpers on top of tiny-skia: paths, gradients, analytic soft
//! shadows, and a couple of pixel-level utilities.

use tiny_skia::{
    FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder, Pixmap,
    Point, Rect, Shader, SpreadMode, Stroke, Transform,
};

use crate::color::Rgba;

/// Signed distance to a rounded rectangle centred on the origin.
/// Negative inside, positive outside.
#[inline]
pub fn sdf_rrect(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let r = radius.min(half_w).min(half_h).max(0.0);
    let qx = px.abs() - (half_w - r);
    let qy = py.abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Rounded-rectangle path with circular corners (cubic approximation).
pub fn rrect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, w.min(h) * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.01 {
        pb.push_rect(Rect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    let k = r * 0.552_284_8;
    let (l, t, rt, b) = (x, y, x + w, y + h);
    pb.move_to(l + r, t);
    pb.line_to(rt - r, t);
    pb.cubic_to(rt - r + k, t, rt, t + r - k, rt, t + r);
    pb.line_to(rt, b - r);
    pb.cubic_to(rt, b - r + k, rt - r + k, b, rt - r, b);
    pb.line_to(l + r, b);
    pb.cubic_to(l + r - k, b, l, b - r + k, l, b - r);
    pb.line_to(l, t + r);
    pb.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
    pb.close();
    pb.finish()
}

pub fn solid_paint(color: Rgba) -> Paint<'static> {
    let mut p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    p.set_color(color.to_skia());
    p
}

pub fn linear_shader(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stops: &[(f32, Rgba)],
) -> Option<Shader<'static>> {
    let g: Vec<GradientStop> = stops
        .iter()
        .map(|(p, c)| GradientStop::new(*p, c.to_skia()))
        .collect();
    LinearGradient::new(
        Point::from_xy(x0, y0),
        Point::from_xy(x1, y1),
        g,
        SpreadMode::Pad,
        Transform::identity(),
    )
}

pub fn gradient_paint(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stops: &[(f32, Rgba)],
) -> Option<Paint<'static>> {
    Some(Paint {
        anti_alias: true,
        shader: linear_shader(x0, y0, x1, y1, stops)?,
        ..Default::default()
    })
}

pub fn fill_path(pix: &mut Pixmap, path: &Path, paint: &Paint, transform: Transform) {
    pix.fill_path(path, paint, FillRule::Winding, transform, None);
}

#[allow(clippy::too_many_arguments)]
pub fn fill_rrect(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    paint: &Paint,
    transform: Transform,
) {
    if let Some(path) = rrect_path(x, y, w, h, radius) {
        pix.fill_path(&path, paint, FillRule::Winding, transform, None);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn stroke_path(pix: &mut Pixmap, path: &Path, width: f32, paint: &Paint, transform: Transform) {
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pix.stroke_path(path, paint, &stroke, transform, None);
}

#[allow(clippy::too_many_arguments)]
pub fn stroke_rrect(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    width: f32,
    paint: &Paint,
    transform: Transform,
) {
    if let Some(path) = rrect_path(x, y, w, h, radius) {
        stroke_path(pix, &path, width, paint, transform);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn fill_circle(
    pix: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    paint: &Paint,
    transform: Transform,
) {
    if r > 0.0 {
        if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
            pix.fill_path(&path, paint, FillRule::Winding, transform, None);
        }
    }
}

/// Analytic gaussian shadow of a rounded rectangle, blended source-over.
/// `spread` grows the shape before blurring, `sigma` is the blur radius in px.
#[allow(clippy::too_many_arguments)]
pub fn soft_shadow(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    sigma: f32,
    spread: f32,
    color: Rgba,
) {
    if color.a <= 0.0 || sigma <= 0.0 {
        return;
    }
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let half_w = w * 0.5 + spread;
    let half_h = h * 0.5 + spread;
    let rad = (radius + spread).max(0.0);
    let reach = (sigma * 3.0).ceil() as i32 + 1;
    let x0 = (cx - half_w).floor() as i32 - reach;
    let x1 = (cx + half_w).ceil() as i32 + reach;
    let y0 = (cy - half_h).floor() as i32 - reach;
    let y1 = (cy + half_h).ceil() as i32 + reach;
    let x0 = x0.max(0);
    let y0 = y0.max(0);
    let x1 = x1.min(pw - 1);
    let y1 = y1.min(ph - 1);
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    let data = pix.data_mut();
    for py in y0..=y1 {
        let fy = py as f32 + 0.5 - cy;
        for px in x0..=x1 {
            let fx = px as f32 + 0.5 - cx;
            let d = sdf_rrect(fx, fy, half_w, half_h, rad);
            let cov = if d <= 0.0 {
                1.0
            } else {
                (-(d * d) * inv2s2).exp()
            };
            let a = color.a * cov;
            if a < 0.003 {
                continue;
            }
            let i = ((py * pw + px) * 4) as usize;
            let inv = 1.0 - a;
            data[i] = (color.r * a * 255.0 + data[i] as f32 * inv).min(255.0) as u8;
            data[i + 1] = (color.g * a * 255.0 + data[i + 1] as f32 * inv).min(255.0) as u8;
            data[i + 2] = (color.b * a * 255.0 + data[i + 2] as f32 * inv).min(255.0) as u8;
            data[i + 3] = (a * 255.0 + data[i + 3] as f32 * inv).min(255.0) as u8;
        }
    }
}

/// Strokes a circle centred at `(cx, cy)` with radius `r`.
pub fn stroke_circle(
    pix: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    color: Rgba,
    xf: Transform,
) {
    if r <= 0.0 || width <= 0.0 || color.a <= 0.0 {
        return;
    }
    if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
        stroke_path(pix, &p, width, &solid_paint(color), xf);
    }
}

/// Soft elliptical contact shadow centred on `(cx, cy)`: alpha falls off
/// smoothly from the centre to the ellipse edge, so it reads as a grounded,
/// horizontally symmetric shadow (unlike an offset blurred silhouette).
pub fn fill_ellipse_soft(pix: &mut Pixmap, cx: f32, cy: f32, rx: f32, ry: f32, color: Rgba) {
    if color.a <= 0.0 || rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    let x0 = ((cx - rx).floor() as i32).max(0);
    let x1 = ((cx + rx).ceil() as i32).min(pw - 1);
    let y0 = ((cy - ry).floor() as i32).max(0);
    let y1 = ((cy + ry).ceil() as i32).min(ph - 1);
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    let data = pix.data_mut();
    for py in y0..=y1 {
        let dy = (py as f32 + 0.5 - cy) * inv_ry;
        for px in x0..=x1 {
            let dx = (px as f32 + 0.5 - cx) * inv_rx;
            let d2 = dx * dx + dy * dy;
            if d2 >= 1.0 {
                continue;
            }
            let fall = 1.0 - d2;
            let a = color.a * fall * fall;
            if a < 0.002 {
                continue;
            }
            let i = ((py * pw + px) * 4) as usize;
            let inv = 1.0 - a;
            data[i] = (color.r * a * 255.0 + data[i] as f32 * inv).min(255.0) as u8;
            data[i + 1] = (color.g * a * 255.0 + data[i + 1] as f32 * inv).min(255.0) as u8;
            data[i + 2] = (color.b * a * 255.0 + data[i + 2] as f32 * inv).min(255.0) as u8;
            data[i + 3] = (a * 255.0 + data[i + 3] as f32 * inv).min(255.0) as u8;
        }
    }
}

/// Composites a premultiplied RGBA overlay onto a premultiplied background
/// (both same size): `dst = src + dst · (1 − src.a)`.
pub fn composite_over(dst: &mut Pixmap, src: &Pixmap) {
    let n = (dst.width() as usize) * (dst.height() as usize);
    debug_assert_eq!(n, (src.width() as usize) * (src.height() as usize));
    let d = dst.data_mut();
    let s = src.data();
    for i in 0..n {
        let j = i * 4;
        let sa = s[j + 3];
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            d[j] = s[j];
            d[j + 1] = s[j + 1];
            d[j + 2] = s[j + 2];
            d[j + 3] = 255;
            continue;
        }
        let inv = 1.0 - sa as f32 * (1.0 / 255.0);
        d[j] = (s[j] as f32 + d[j] as f32 * inv + 0.5) as u8;
        d[j + 1] = (s[j + 1] as f32 + d[j + 1] as f32 * inv + 0.5) as u8;
        d[j + 2] = (s[j + 2] as f32 + d[j + 2] as f32 * inv + 0.5) as u8;
        d[j + 3] = (sa as f32 + d[j + 3] as f32 * inv + 0.5).min(255.0) as u8;
    }
}

/// Copies a tiny-skia pixmap into a premultiplied BGRA buffer (as expected by
/// `UpdateLayeredWindow` on little-endian Windows).
pub fn pixmap_to_bgra(pix: &Pixmap, out: &mut Vec<u8>) {
    let src = pix.data();
    out.resize(src.len(), 0);
    let (dst, _) = out.as_chunks_mut::<4>();
    let (s, _) = src.as_chunks::<4>();
    for (d, c) in dst.iter_mut().zip(s) {
        *d = [c[2], c[1], c[0], c[3]];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdf_signs() {
        assert!(sdf_rrect(0.0, 0.0, 10.0, 6.0, 3.0) < 0.0);
        assert!(sdf_rrect(9.0, 0.0, 10.0, 6.0, 3.0) < 0.0);
        assert!((sdf_rrect(10.0, 0.0, 10.0, 6.0, 3.0)).abs() < 1e-4);
        assert!(sdf_rrect(11.0, 0.0, 10.0, 6.0, 3.0) > 0.0);
        // corner is rounded: point (9.9, 5.9) lies outside the corner arc
        assert!(sdf_rrect(9.9, 5.9, 10.0, 6.0, 3.0) > 0.0);
    }

    #[test]
    fn rrect_path_builds() {
        let p = rrect_path(0.0, 0.0, 100.0, 50.0, 12.0);
        assert!(p.is_some());
        assert!(rrect_path(0.0, 0.0, 0.0, 50.0, 12.0).is_none());
    }

    #[test]
    fn shadow_paints_around_shape() {
        let mut pix = Pixmap::new(64, 64).unwrap();
        soft_shadow(
            &mut pix,
            20.0,
            20.0,
            24.0,
            24.0,
            6.0,
            4.0,
            0.0,
            Rgba::new(0.0, 0.0, 0.0, 0.6),
        );
        assert!(pix.pixel(32, 32).unwrap().alpha() > 100);
        assert!(pix.pixel(0, 0).unwrap().alpha() == 0);
        assert!(pix.pixel(46, 32).unwrap().alpha() > 0);
    }
}
