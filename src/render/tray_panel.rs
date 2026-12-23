//! Top-bar hidden-tray panel: a small glass card listing background apps that
//! Windows normally keeps inside the taskbar's overflow flyout.
//!
//! The panel is drawn over the same glass body the Control Center uses (the
//! host captures and blurs the desktop behind it and runs `paint_glass`); this
//! module only computes the grid geometry and paints the icons, hover tile
//! and caption on top.

use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

use crate::gfx::canvas::{fill_rrect, solid_paint};
use crate::gfx::text::{FontId, TextSystem};
use crate::sys::tray_icons::TrayAppEntry;
use crate::theme::Theme;

pub const PAD: f32 = 12.0;
pub const COLS: usize = 5;
pub const CELL: f32 = 52.0;
pub const GAP: f32 = 6.0;
pub const ICON: f32 = 28.0;
pub const CAPTION_H: f32 = 28.0;
pub const RADIUS: f32 = 22.0;

#[derive(Clone, Debug, Default)]
pub struct TrayLayout {
    /// Logical panel size.
    pub w: f32,
    pub h: f32,
    /// Logical tile rects `[x, y, w, h]`, one per entry.
    pub cells: Vec<[f32; 4]>,
}

pub fn layout(count: usize) -> TrayLayout {
    if count == 0 {
        return TrayLayout {
            w: 224.0,
            h: PAD + 56.0 + CAPTION_H,
            cells: Vec::new(),
        };
    }
    let cols = count.min(COLS);
    let rows = count.div_ceil(COLS);
    let w = PAD * 2.0 + cols as f32 * CELL + (cols.saturating_sub(1)) as f32 * GAP;
    let h = PAD + rows as f32 * CELL + (rows.saturating_sub(1)) as f32 * GAP + CAPTION_H;
    let mut cells = Vec::with_capacity(count);
    for i in 0..count {
        let col = i % COLS;
        let row = i / COLS;
        cells.push([
            PAD + col as f32 * (CELL + GAP),
            PAD + row as f32 * (CELL + GAP),
            CELL,
            CELL,
        ]);
    }
    TrayLayout { w, h, cells }
}

pub fn hit_test(layout: &TrayLayout, lx: f32, ly: f32) -> Option<usize> {
    layout.cells.iter().position(|c| {
        lx >= c[0] && ly >= c[1] && lx < c[0] + c[2] && ly < c[1] + c[3]
    })
}

fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    if max_w <= 0.0 || s.is_empty() {
        return String::new();
    }
    if text.width(s, font, px) <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        let mut cand = out.clone();
        cand.push(ch);
        cand.push('…');
        if text.width(&cand, font, px) > max_w {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        String::new()
    } else {
        out.push('…');
        out
    }
}

fn draw_icon(
    pix: &mut Pixmap,
    icon: &Pixmap,
    cx: f32,
    cy: f32,
    px: u32,
) {
    let Some(sprite) = crate::gfx::resample::resample_premul(icon, px, px) else {
        return;
    };
    let x = (cx - px as f32 * 0.5).round();
    let y = (cy - px as f32 * 0.5).round();
    let map = Transform::from_row(1.0, 0.0, 0.0, 1.0, x, y);
    let pat = Pattern::new(
        sprite.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        1.0,
        map,
    );
    let paint = Paint {
        shader: pat,
        anti_alias: false,
        ..Default::default()
    };
    if let Some(r) = Rect::from_xywh(x, y, px as f32, px as f32) {
        pix.fill_rect(r, &paint, Transform::identity(), None);
    }
}

/// Paints entries, hover highlight and the caption on top of the glass body.
#[allow(clippy::too_many_arguments)]
pub fn paint_tray_panel_content(
    pix: &mut Pixmap,
    entries: &[TrayAppEntry],
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<usize>,
    english: bool,
) {
    let s = if scale.is_finite() && scale > 0.01 {
        scale
    } else {
        1.0
    };
    let layout = layout(entries.len());
    if entries.is_empty() {
        let msg = if english {
            "No hidden tray icons"
        } else {
            "没有隐藏的托盘图标"
        };
        let px = 12.5 * s;
        let w = text.width(msg, FontId::Regular, px);
        let base = text.baseline_center(FontId::Regular, px, (layout.h * 0.5) * s);
        text.draw_fade(
            pix,
            msg,
            (layout.w * s - w) * 0.5,
            base,
            FontId::Regular,
            px,
            theme.pal.ink2,
            1.0,
        );
        return;
    }
    for (i, cell) in layout.cells.iter().enumerate() {
        let Some(entry) = entries.get(i) else { break };
        let cx = (cell[0] + cell[2] * 0.5) * s;
        let cy = (cell[1] + cell[3] * 0.5) * s;
        if hover == Some(i) {
            fill_rrect(
                pix,
                (cell[0] + 3.0) * s,
                (cell[1] + 3.0) * s,
                (cell[2] - 6.0) * s,
                (cell[3] - 6.0) * s,
                14.0 * s,
                &solid_paint(theme.pal.ink.with_a(0.14)),
                Transform::identity(),
            );
        }
        let px = (ICON * s).round().clamp(8.0, 256.0) as u32;
        if let Some(icon) = entry.icon.as_ref() {
            draw_icon(pix, icon, cx, cy, px);
        } else {
            let letter: String = entry
                .name
                .chars()
                .find(|c| !c.is_whitespace())
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_else(|| "?".to_string());
            let fpx = 14.0 * s;
            let w = text.width(&letter, FontId::Bold, fpx);
            let base = text.baseline_center(FontId::Bold, fpx, cy);
            text.draw_fade(
                pix,
                &letter,
                cx - w * 0.5,
                base,
                FontId::Bold,
                fpx,
                theme.pal.ink,
                1.0,
            );
        }
    }
    // Caption: hovered app name, or a subtle panel title when nothing is hovered.
    let caption = match hover.and_then(|i| entries.get(i)) {
        Some(e) => e.name.clone(),
        None => {
            if english {
                format!("Hidden tray icons · {}", entries.len())
            } else {
                format!("隐藏的托盘图标 · {}", entries.len())
            }
        }
    };
    let font = if hover.is_some() {
        FontId::Bold
    } else {
        FontId::Regular
    };
    let px = 12.0 * s;
    let max_w = (layout.w - PAD * 2.0) * s;
    let shown = ellipsize(text, &caption, font, px, max_w);
    let tw = text.width(&shown, font, px);
    let cy = (layout.h - CAPTION_H * 0.5) * s;
    let base = text.baseline_center(font, px, cy);
    let color = if hover.is_some() {
        theme.pal.ink
    } else {
        theme.pal.ink2
    };
    text.draw_fade(
        pix,
        &shown,
        (layout.w * s - tw) * 0.5,
        base,
        font,
        px,
        color,
        1.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_cells_stay_inside_panel() {
        for n in [0usize, 1, 4, 5, 6, 12] {
            let l = layout(n);
            assert_eq!(l.cells.len(), n);
            for c in &l.cells {
                assert!(c[0] >= 0.0 && c[1] >= 0.0);
                assert!(c[0] + c[2] <= l.w + 0.01);
                assert!(c[1] + c[3] <= l.h + 0.01);
            }
        }
    }

    #[test]
    fn hit_test_matches_cells() {
        let l = layout(7);
        for (i, c) in l.cells.iter().enumerate() {
            assert_eq!(hit_test(&l, c[0] + c[2] * 0.5, c[1] + c[3] * 0.5), Some(i));
        }
        assert_eq!(hit_test(&l, 1.0, 1.0), None);
    }
}
