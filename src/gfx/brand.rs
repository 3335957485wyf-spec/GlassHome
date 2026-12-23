//! The Glass Home app icon: the white rounded tile with the blue gradient
//! "Glass" wordmark, embedded at every Windows icon size (16–256 px).
//!
//! `render_px(px)` returns the exact embedded raster for standard sizes and a
//! crisp scaled copy otherwise, so the tray, taskbar, window and widget chip
//! all show the icon pixel-for-pixel as designed.

use tiny_skia::{FilterQuality, IntSize, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

use crate::color::Rgba;

/// Embedded PNGs, smallest first. `(edge_px, bytes)`.
const EMBEDDED: &[(u32, &[u8])] = &[
    (16, include_bytes!("../../assets/icons/icon_16.png")),
    (20, include_bytes!("../../assets/icons/icon_20.png")),
    (24, include_bytes!("../../assets/icons/icon_24.png")),
    (32, include_bytes!("../../assets/icons/icon_32.png")),
    (40, include_bytes!("../../assets/icons/icon_40.png")),
    (48, include_bytes!("../../assets/icons/icon_48.png")),
    (64, include_bytes!("../../assets/icons/icon_64.png")),
    (96, include_bytes!("../../assets/icons/icon_96.png")),
    (128, include_bytes!("../../assets/icons/icon_128.png")),
    (256, include_bytes!("../../assets/icons/icon_256.png")),
];

/// Taskbar / window icon rasters. The Glass Home identity is the same mark
/// everywhere (tray, dock, chip, taskbar and exe), so this set mirrors
/// `EMBEDDED` and is kept as a separate directory for the executable icon.
const TASKBAR_EMBEDDED: &[(u32, &[u8])] = &[
    (16, include_bytes!("../../assets/taskbar/icon_16.png")),
    (20, include_bytes!("../../assets/taskbar/icon_20.png")),
    (24, include_bytes!("../../assets/taskbar/icon_24.png")),
    (32, include_bytes!("../../assets/taskbar/icon_32.png")),
    (40, include_bytes!("../../assets/taskbar/icon_40.png")),
    (48, include_bytes!("../../assets/taskbar/icon_48.png")),
    (64, include_bytes!("../../assets/taskbar/icon_64.png")),
    (96, include_bytes!("../../assets/taskbar/icon_96.png")),
    (128, include_bytes!("../../assets/taskbar/icon_128.png")),
    (256, include_bytes!("../../assets/taskbar/icon_256.png")),
];

/// Classic recycle-bin mark (blue-violet squircle with the white striped bin),
/// used only for the recycle-bin widget chip; the rest of the app carries the
/// Glass Home logo.
const CLASSIC_EMBEDDED: &[(u32, &[u8])] = &[
    (16, include_bytes!("../../assets/classic/icon_16.png")),
    (20, include_bytes!("../../assets/classic/icon_20.png")),
    (24, include_bytes!("../../assets/classic/icon_24.png")),
    (32, include_bytes!("../../assets/classic/icon_32.png")),
    (40, include_bytes!("../../assets/classic/icon_40.png")),
    (48, include_bytes!("../../assets/classic/icon_48.png")),
    (64, include_bytes!("../../assets/classic/icon_64.png")),
    (96, include_bytes!("../../assets/classic/icon_96.png")),
    (128, include_bytes!("../../assets/classic/icon_128.png")),
    (256, include_bytes!("../../assets/classic/icon_256.png")),
];

pub struct BrandMark {
    rasters: Vec<(u32, Pixmap)>,
    /// Whether `tinted()` may recolour this mark with the accent gradient.
    tintable: bool,
}

impl BrandMark {
    /// The Glass Home identity mark (settings, dock, tray, taskbar, launcher).
    pub fn build() -> Self {
        Self::from_embedded(EMBEDDED, false)
    }

    /// The classic recycle-bin mark (card chip only). Accent-tintable.
    pub fn classic() -> Self {
        Self::from_embedded(CLASSIC_EMBEDDED, true)
    }

    /// The glassy taskbar / window icon mark (used for the console window's
    /// taskbar button and the executable icon). `None` if the assets are
    /// missing, in which case callers fall back to the in-app brand mark.
    pub fn taskbar() -> Option<Self> {
        let m = Self::from_embedded(TASKBAR_EMBEDDED, false);
        if m.rasters.is_empty() {
            None
        } else {
            Some(m)
        }
    }

    fn from_embedded(list: &[(u32, &[u8])], tintable: bool) -> Self {
        let mut rasters: Vec<(u32, Pixmap)> = list
            .iter()
            .filter_map(|(px, bytes)| decode_png(bytes).map(|p| (*px, p)))
            .collect();
        rasters.sort_by_key(|(px, _)| *px);
        Self { rasters, tintable }
    }

    /// Wraps an already prepared raster (used for accent-tinted variants).
    /// The master is expanded into a full box-filtered mip chain so drawing it
    /// at chip / tray / dock sizes never aliases or turns blurry.
    pub fn from_pixmap(pix: Pixmap) -> Self {
        let mut rasters: Vec<(u32, Pixmap)> = Vec::new();
        let mut cur = pix;
        loop {
            let w = cur.width();
            if w == 0 || rasters.iter().any(|(s, _)| *s == w) {
                break;
            }
            rasters.push((w, cur.clone()));
            if w <= 16 {
                break;
            }
            match crate::gfx::resample::resample_premul(&cur, (w / 2).max(1), (w / 2).max(1)) {
                Some(next) => cur = next,
                None => break,
            }
        }
        rasters.sort_by_key(|(px, _)| *px);
        Self { rasters, tintable: false }
    }

    /// Accent-tinted copy of the 256 px master. Only the classic recycle-bin
    /// mark is tintable (its blue chip follows the accent gradient while the
    /// white glyph stays untouched); the Glass Home logo keeps its own blue
    /// wordmark colours regardless of the accent setting.
    pub fn tinted(&self, from: Rgba, to: Rgba) -> Option<Pixmap> {
        let (_, src) = self.rasters.last()?;
        if !self.tintable {
            return Some(src.clone());
        }
        let (w, h) = (src.width(), src.height());
        let mut out = src.clone();
        let src_data = src.data();
        let data = out.data_mut();
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let (r, g, b, a) = (
                    src_data[i] as i32,
                    src_data[i + 1] as i32,
                    src_data[i + 2] as i32,
                    src_data[i + 3] as i32,
                );
                let hi = r.max(g).max(b);
                let lo = r.min(g).min(b);
                if a > 0 && hi - lo > 14 && b >= r {
                    let u = (x as f32 * 0.42 + y as f32 * 0.58) / (w.max(h) - 1) as f32;
                    let shade = 0.86 + 0.10 * hi as f32 / 255.0;
                    let rr = (from.r + (to.r - from.r) * u) * shade;
                    let gg = (from.g + (to.g - from.g) * u) * shade;
                    let bb = (from.b + (to.b - from.b) * u) * shade;
                    let k = a as f32 / 255.0;
                    data[i] = (rr * k * 255.0).clamp(0.0, 255.0) as u8;
                    data[i + 1] = (gg * k * 255.0).clamp(0.0, 255.0) as u8;
                    data[i + 2] = (bb * k * 255.0).clamp(0.0, 255.0) as u8;
                }
            }
        }
        Some(out)
    }

    /// Draws the mark filling `(x, y, size, size)` physical pixels, with an
    /// optional extra transform applied after placement.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        dst: &mut Pixmap,
        x: f32,
        y: f32,
        size: f32,
        opacity: f32,
        extra: Transform,
    ) {
        if opacity <= 0.002 || size <= 0.5 {
            return;
        }
        // Prefer the smallest raster that still covers the target; the mip
        // chain keeps the ratio close to 1:1, and bilinear keeps edges crisp.
        let src = self
            .rasters
            .iter()
            .find(|(px, _)| (*px as f32) >= size * 0.98)
            .or_else(|| self.rasters.last())
            .map(|(_, p)| p);
        let Some(src) = src else { return };
        let k = size / src.width() as f32;
        let map = Transform::from_row(k, 0.0, 0.0, k, x, y);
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
        // Paint exactly the mark's destination rect: a `Pad` pattern would
        // otherwise smear the mark's edge texels over the whole surface.
        if let Some(r) = Rect::from_xywh(x, y, size, size) {
            dst.fill_rect(r, &paint, extra, None);
        }
    }

    /// Raster copy of the mark at `px`×`px` (for HICON creation). Exact size
    /// when embedded, otherwise a high-quality resample of the 256 px master.
    pub fn render_px(&self, px: u32) -> Option<Pixmap> {
        if let Some((_, p)) = self.rasters.iter().find(|(s, _)| *s == px) {
            return Some(p.clone());
        }
        let mut out = Pixmap::new(px, px)?;
        self.draw(&mut out, 0.0, 0.0, px as f32, 1.0, Transform::identity());
        Some(out)
    }
}

/// Decodes an RGBA8 PNG into a premultiplied tiny-skia pixmap.
pub(crate) fn decode_png(bytes: &[u8]) -> Option<Pixmap> {
    let mut decoder = png::Decoder::new(bytes);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (w, h) = (info.width as usize, info.height as usize);
    let mut data = vec![0u8; w * h * 4];
    for (dst, src) in data.as_chunks_mut::<4>().0.iter_mut().zip(buf.as_chunks::<4>().0) {
        let a = src[3] as u32;
        if a == 255 {
            dst.copy_from_slice(src);
        } else {
            dst[0] = ((src[0] as u32 * a + 127) / 255) as u8;
            dst[1] = ((src[1] as u32 * a + 127) / 255) as u8;
            dst[2] = ((src[2] as u32 * a + 127) / 255) as u8;
            dst[3] = a as u8;
        }
    }
    Pixmap::from_vec(data, IntSize::from_wh(w as u32, h as u32)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_sizes_decode() {
        let mark = BrandMark::build();
        assert_eq!(mark.rasters.len(), EMBEDDED.len());
        for (px, _) in EMBEDDED {
            let p = mark.render_px(*px).expect("raster");
            assert_eq!((p.width(), p.height()), (*px, *px));
            let opaque = p
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|c| c[3] > 200)
                .count();
            assert!(opaque > (*px * *px / 8) as usize, "icon {px} looks empty");
            let corner = p.pixel(0, 0).unwrap().alpha();
            assert!(corner < 160, "icon {px} corner should stay (mostly) clear, got {corner}");
            if *px == 256 {
                assert_eq!(corner, 0, "the 256 px master has a fully clear corner");
            }
        }
    }

    #[test]
    fn brand_mark_keeps_its_identity_colours() {
        let mark = BrandMark::build();
        let tinted = mark
            .tinted(Rgba::hex(0x5DB42D, 1.0), Rgba::hex(0xA9E15C, 1.0))
            .expect("brand raster");
        let base = mark.render_px(256).unwrap();
        // The blue "Glass" wordmark and the white tile keep their own colours
        // regardless of the accent setting.
        let mut blue_pixels = 0usize;
        for (a, b) in base
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(tinted.data().as_chunks::<4>().0.iter())
        {
            assert_eq!(a, b, "brand mark must not be accent-tinted");
            if a[3] > 200 && a[2] as i32 > a[0] as i32 + 40 {
                blue_pixels += 1;
            }
        }
        assert!(blue_pixels > 500, "wordmark should carry blue pixels");
    }

    #[test]
    fn non_standard_size_is_scaled() {
        let mark = BrandMark::build();
        let p = mark.render_px(36).expect("scaled raster");
        assert_eq!((p.width(), p.height()), (36, 36));
        assert!(p.pixel(18, 20).unwrap().alpha() > 200);
    }
}
