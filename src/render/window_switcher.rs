//! Custom global-hotkey window switcher overlay (`Alt+\``).
//!
//! Pure layout, hit-testing and painting in logical pixels; the host owns the
//! layered window, keyboard navigation and focus hand-off. The visual language
//! matches the rest of the app's glass surfaces: a rounded translucent card
//! with accent washes, hairline border and inner rim highlight, neutral inner
//! cells and an accent-tinted highlight with a soft glow for the selection.
//!
//! One internal [`plan`] drives [`layout`] and [`paint_window_switcher`], so the
//! cells that are painted are exactly the rectangles [`hit_item`] tests.

#![allow(clippy::too_many_arguments)]

use std::sync::Arc;

use tiny_skia::{FillRule, FilterQuality, Paint, Pattern, Pixmap, SpreadMode, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, rrect_path, soft_shadow, solid_paint, stroke_rrect,
};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::render::widgets::mp;
use crate::theme::Theme;

/// Capacity of the overlay: at most 12 window cells are laid out and painted.
const ITEM_CAP: usize = 12;

// Geometry (logical pixels).
const PAD: f32 = 18.0;
const GAP: f32 = 10.0;
const HEADER_H: f32 = 44.0;
const FOOTER_H: f32 = 26.0;
const ITEM_W: f32 = 190.0;
const ITEM_H: f32 = 72.0;
/// A single window gets a wider cell so the lone card is 280 px wide.
const SINGLE_ITEM_W: f32 = 244.0;
/// Grid columns are only dropped when cells would get narrower than this.
const MIN_CELL_W: f32 = 120.0;
const EMPTY_W: f32 = 300.0;
const EMPTY_H: f32 = 120.0;
const CARD_RADIUS: f32 = 22.0;
const CELL_RADIUS: f32 = 14.0;
const ICON_SIZE: f32 = 32.0;

/// One switchable top-level window.
#[derive(Clone)]
pub struct SwitcherItem {
    pub title: String,
    pub app_name: String,
    pub icon: Option<Arc<Pixmap>>,
    pub foreground: bool,
    pub minimized: bool,
}

/// Everything the overlay needs to draw one frame.
#[derive(Clone)]
pub struct SwitcherData {
    pub items: Vec<SwitcherItem>,
    /// Highlighted item; clamped to the last visible cell when out of range.
    pub selected: usize,
    pub english: bool,
}

/// Logical geometry shared by painting and hit-testing.
///
/// `visible` is always `[0, 0, w, h]` (the host centres the layered window);
/// `items` holds the rectangles of the first `count` cells (`<= 12`), unused
/// entries are zero. With no items `count == 0` and `visible` is the compact
/// empty-state card.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct SwitcherLayout {
    pub visible: [f32; 4],
    pub items: [[f32; 4]; 12],
    pub count: usize,
}

fn finite_max(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// Resolved grid and band sizes. Horizontal geometry is fixed first (columns
/// are reduced before cells are shrunk); if the rows are still taller than the
/// available height every vertical band is scaled proportionally so all cells
/// stay inside `visible`.
#[derive(Clone, Copy, Debug, Default)]
struct Geo {
    w: f32,
    h: f32,
    empty: bool,
    pad: f32,
    header_h: f32,
    footer_h: f32,
    cell_w: f32,
    cell_h: f32,
    gap_x: f32,
    gap_y: f32,
    cols: usize,
    count: usize,
}

fn plan(n_items: usize, max_width: f32, max_height: f32) -> Geo {
    let mw = finite_max(max_width);
    let mh = finite_max(max_height);
    if mw <= 0.0 || mh <= 0.0 {
        return Geo::default();
    }
    let total = n_items.min(ITEM_CAP);
    if total == 0 {
        return Geo {
            w: EMPTY_W.min(mw),
            h: EMPTY_H.min(mh),
            empty: true,
            ..Geo::default()
        };
    }

    let pad = PAD.min(mw * 0.12);
    let gap_x = GAP.min(mw * 0.06);
    let pref_cols = match total {
        1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        _ => 4,
    };

    // Drop columns only when the cell width would fall below MIN_CELL_W.
    let mut cols = pref_cols;
    loop {
        let budget = ((mw - pad * 2.0 - (cols as f32 - 1.0) * gap_x) / cols as f32).max(0.0);
        if cols == 1 || budget >= MIN_CELL_W {
            break;
        }
        cols -= 1;
    }
    let budget = ((mw - pad * 2.0 - (cols as f32 - 1.0) * gap_x) / cols as f32).max(0.0);
    let pref_cell_w = if total == 1 { SINGLE_ITEM_W } else { ITEM_W };
    let cell_w = pref_cell_w.min(budget).max(0.0);
    let w = (pad * 2.0 + cols as f32 * cell_w + (cols as f32 - 1.0) * gap_x)
        .min(mw)
        .max(0.0);

    let rows = total.div_ceil(cols);
    let mut header_h = HEADER_H;
    let mut footer_h = FOOTER_H;
    let mut cell_h = ITEM_H;
    let mut gap_y = GAP;
    let natural_h = header_h + rows as f32 * cell_h + (rows as f32 - 1.0) * gap_y + footer_h;
    if natural_h > mh + 0.001 && natural_h > 0.0 {
        let k = (mh / natural_h).clamp(0.0, 1.0);
        header_h *= k;
        footer_h *= k;
        cell_h *= k;
        gap_y *= k;
    }
    let h = (header_h + rows as f32 * cell_h + (rows as f32 - 1.0) * gap_y + footer_h)
        .min(mh)
        .max(0.0);

    Geo {
        w,
        h,
        empty: false,
        pad,
        header_h,
        footer_h,
        cell_w,
        cell_h,
        gap_x,
        gap_y,
        cols,
        count: total,
    }
}

/// Logical geometry of the switcher for `data` inside `max_width` ×
/// `max_height`. Non-finite / negative bounds are treated as zero; the result
/// never contains NaN or infinities and every item rect lies inside `visible`.
pub fn layout(
    data: &SwitcherData,
    _text: &mut TextSystem,
    max_width: f32,
    max_height: f32,
) -> SwitcherLayout {
    let geo = plan(data.items.len(), max_width, max_height);
    let mut out = SwitcherLayout {
        visible: [0.0, 0.0, geo.w, geo.h],
        items: [[0.0; 4]; ITEM_CAP],
        count: 0,
    };
    if geo.empty || geo.count == 0 || geo.cols == 0 {
        return out;
    }
    let mut visible_count = 0usize;
    for (i, slot) in out.items.iter_mut().enumerate().take(geo.count) {
        let row = i / geo.cols;
        let col = i % geo.cols;
        let rect = [
            geo.pad + col as f32 * (geo.cell_w + geo.gap_x),
            geo.header_h + row as f32 * (geo.cell_h + geo.gap_y),
            geo.cell_w,
            geo.cell_h,
        ];
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            break;
        }
        *slot = rect;
        visible_count = i + 1;
    }
    out.count = visible_count;
    out
}

/// Index of the visible item cell under logical point `(lx, ly)`, if any.
/// Gaps, the header/footer bands and points outside the card return `None`.
pub fn hit_item(layout: &SwitcherLayout, lx: f32, ly: f32) -> Option<usize> {
    if !lx.is_finite() || !ly.is_finite() {
        return None;
    }
    let n = layout.count.min(ITEM_CAP);
    for (i, r) in layout.items.iter().take(n).enumerate() {
        if r.iter().all(|v| v.is_finite())
            && r[2] > 0.0
            && r[3] > 0.0
            && lx >= r[0]
            && lx < r[0] + r[2]
            && ly >= r[1]
            && ly < r[1] + r[3]
        {
            return Some(i);
        }
    }
    None
}

/// Paints the switcher into `pix` (physical size = logical size × `scale`),
/// clearing stale pixels to transparent first. The card fills the layout's
/// `visible` rect at the origin; everything (glow, gloss, border) stays inside
/// the rounded card silhouette so corners remain fully transparent.
pub fn paint_window_switcher(
    pix: &mut Pixmap,
    data: &SwitcherData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
) {
    if pix.width() == 0 || pix.height() == 0 {
        return;
    }
    pix.data_mut().fill(0);
    let s = if scale.is_finite() && scale > 0.01 {
        scale
    } else {
        1.0
    };
    let lw = pix.width() as f32 / s;
    let lh = pix.height() as f32 / s;
    let lay = layout(data, text, lw, lh);
    let (w, h) = (lay.visible[2], lay.visible[3]);
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let geo = plan(data.items.len(), lw, lh);
    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
    let english = data.english;

    paint_card(pix, w, h, theme, xf);

    if lay.count == 0 || geo.empty {
        paint_empty(pix, w, h, theme, text, s, xf, english);
        return;
    }

    let item_count = lay.count.min(data.items.len()).min(ITEM_CAP);
    let selected = data.selected.min(item_count.saturating_sub(1));

    paint_header(pix, &geo, item_count, theme, text, s, xf, english);
    for (i, &r) in lay.items.iter().take(item_count).enumerate() {
        paint_item(
            pix,
            r,
            &data.items[i],
            i == selected,
            theme,
            text,
            s,
            xf,
            english,
        );
    }
    paint_footer(pix, &geo, h, theme, text, s, xf, english);
}

// ---------------------------------------------------------------------------
// Card chrome
// ---------------------------------------------------------------------------

/// Rounded translucent glass card: tinted gradient, two accent washes, soft
/// inner edge shade, gloss, hairline border and inner rim highlight.
fn paint_card(pix: &mut Pixmap, w: f32, h: f32, theme: &Theme, xf: Transform) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let dark = theme.is_dark();
    let r = CARD_RADIUS.min(w * 0.5).min(h * 0.5).max(0.0);

    let base = if dark {
        [
            (0.0, Rgba::hex(0x2B3652, 0.92)),
            (0.50, Rgba::hex(0x182032, 0.93)),
            (1.0, Rgba::hex(0x0B101B, 0.95)),
        ]
    } else {
        [
            (0.0, Rgba::new(1.0, 1.0, 1.0, 0.91)),
            (0.50, Rgba::hex(0xF4F7FC, 0.88)),
            (1.0, Rgba::hex(0xDEE5F2, 0.89)),
        ]
    };
    if let Some(p) = gradient_paint(0.0, 0.0, 0.0, h, &base) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Accent wash from the top-left.
    let wash = if dark { 0.20 } else { 0.10 };
    if let Some(p) = gradient_paint(
        0.0,
        0.0,
        w * 0.78,
        h * 0.60,
        &[
            (0.0, theme.accent.from.with_a(wash)),
            (0.55, theme.accent.from.with_a(wash * 0.35)),
            (1.0, theme.accent.to.with_a(0.0)),
        ],
    ) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Counter glow from the bottom-right.
    let wash2 = if dark { 0.13 } else { 0.065 };
    if let Some(p) = gradient_paint(
        w,
        h,
        w * 0.45,
        h * 0.45,
        &[
            (0.0, theme.accent.to.with_a(wash2)),
            (1.0, theme.accent.to.with_a(0.0)),
        ],
    ) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Soft inner edge shade: gives the card a lifted, grounded edge without
    // spilling outside the rounded silhouette.
    if w > 6.0 && h > 6.0 {
        let sw = 8.0_f32.min(w * 0.2).min(h * 0.2);
        let inset = sw * 0.5;
        let col = if dark {
            Rgba::new(0.0, 0.0, 0.0, 0.18)
        } else {
            Rgba::new(0.0, 0.0, 0.0, 0.055)
        };
        stroke_rrect(
            pix,
            inset,
            inset,
            (w - sw).max(0.0),
            (h - sw).max(0.0),
            (r - inset).max(0.0),
            sw,
            &solid_paint(col),
            xf,
        );
    }

    // Gloss and volume shade, inset by the 1 px border.
    let (iw, ih) = (w - 2.0, h - 2.0);
    if iw > 0.0 && ih > 0.0 && h > 8.0 {
        let ir = (r - 1.0).max(0.0);
        if let Some(p) = gradient_paint(
            0.0,
            1.0,
            0.0,
            h * 0.50,
            &[
                (
                    0.0,
                    Rgba::new(1.0, 1.0, 1.0, if dark { 0.16 } else { 0.55 }),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, iw, ih, ir, &p, xf);
        }
        if let Some(p) = gradient_paint(
            0.0,
            h * 0.55,
            0.0,
            h - 1.0,
            &[
                (0.0, Rgba::new(0.0, 0.0, 0.0, 0.0)),
                (
                    1.0,
                    Rgba::new(0.0, 0.0, 0.0, if dark { 0.24 } else { 0.07 }),
                ),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, iw, ih, ir, &p, xf);
        }
    }

    // Hairline border, 1 logical px.
    let border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.18)
    } else {
        Rgba::hex(0x0B1220, 0.12)
    };
    stroke_rrect(
        pix,
        0.5,
        0.5,
        (w - 1.0).max(0.0),
        (h - 1.0).max(0.0),
        (r - 0.5).max(0.0),
        1.0,
        &solid_paint(border),
        xf,
    );

    // Inner rim highlight along the top edge.
    if w > 4.0 && h > 4.0 {
        let rim = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.30)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.90)
        };
        if let Some(p) = gradient_paint(
            0.0,
            1.5,
            0.0,
            (h * 0.36).max(8.0),
            &[(0.0, rim), (1.0, rim.with_a(0.0))],
        ) {
            stroke_rrect(
                pix,
                1.5,
                1.5,
                (w - 3.0).max(0.0),
                (h - 3.0).max(0.0),
                (r - 1.5).max(0.0),
                1.0,
                &p,
                xf,
            );
        }
    }
}

fn count_label(n: usize, english: bool) -> String {
    if english {
        if n == 1 {
            "1 window".to_string()
        } else {
            format!("{n} windows")
        }
    } else {
        format!("{n} 个窗口")
    }
}

fn paint_header(
    pix: &mut Pixmap,
    geo: &Geo,
    count: usize,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    xf: Transform,
    english: bool,
) {
    if geo.header_h < 12.0 || geo.w <= 1.0 {
        return;
    }
    let cy = geo.header_h * 0.5;
    let pal = &theme.pal;

    // Small accent bar left of the title.
    let bar_w = 3.5_f32.min(geo.w * 0.05);
    let bar_h = 15.0_f32.min((geo.header_h - 8.0).max(0.0));
    let bar_x = geo.pad.min((geo.w - bar_w).max(0.0)).max(0.0);
    if bar_h > 1.0 && bar_w > 0.5 {
        if let Some(p) = gradient_paint(
            bar_x,
            cy - bar_h * 0.5,
            bar_x,
            cy + bar_h * 0.5,
            &[(0.0, theme.accent.from), (1.0, theme.accent.to)],
        ) {
            fill_rrect(
                pix,
                bar_x,
                cy - bar_h * 0.5,
                bar_w,
                bar_h,
                bar_w * 0.5,
                &p,
                xf,
            );
        }
    }
    let title_x = bar_x + bar_w + 8.0;

    // Count badge on the right, with a small accent dot.
    let badge = count_label(count, english);
    let badge_px = 10.5;
    let badge_w = measure(text, &badge, FontId::Regular, badge_px, scale);
    let dot_gap = 9.5;
    let show_badge = geo.w >= 220.0 && count > 0;
    let badge_reserve = if show_badge {
        badge_w + dot_gap + 8.0
    } else {
        0.0
    };
    if show_badge {
        let right = geo.w - geo.pad;
        draw_text_right(
            pix,
            text,
            &badge,
            right,
            cy,
            FontId::Regular,
            badge_px,
            pal.ink2.with_a(0.86),
            badge_w + 1.0,
            scale,
        );
        fill_circle(
            pix,
            right - badge_w - 7.1,
            cy,
            2.2,
            &solid_paint(theme.accent.solid.with_a(0.85)),
            xf,
        );
    }

    let title = if english {
        "Switch windows"
    } else {
        "切换窗口"
    };
    let title_max = (geo.w - geo.pad - badge_reserve - title_x).max(0.0);
    draw_text(
        pix,
        text,
        title,
        title_x,
        cy,
        FontId::Bold,
        14.0,
        pal.ink.with_a(0.98),
        title_max,
        scale,
    );
}

fn paint_footer(
    pix: &mut Pixmap,
    geo: &Geo,
    h: f32,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    xf: Transform,
    english: bool,
) {
    if geo.footer_h < 6.0 || geo.w <= 2.0 {
        return;
    }
    let w = geo.w;
    let pal = &theme.pal;
    let div_y = h - geo.footer_h;
    if div_y > 1.0 {
        let divider = pal.divider.with_a(pal.divider.a * 0.6);
        fill_rrect(
            pix,
            geo.pad,
            div_y - 0.5,
            (w - geo.pad * 2.0).max(0.0),
            1.0,
            0.5,
            &solid_paint(divider),
            xf,
        );
    }
    if geo.footer_h < 9.0 {
        return;
    }
    let hint = if english {
        "Arrows to select · Enter to switch · Esc to cancel"
    } else {
        "方向键选择 · Enter 切换 · Esc 取消"
    };
    let cy = h - geo.footer_h * 0.5;
    let max_w = (w - geo.pad * 2.0 - 8.0).max(0.0);
    draw_text_center(
        pix,
        text,
        hint,
        w * 0.5,
        cy,
        FontId::Regular,
        10.0,
        pal.ink2.with_a(0.70),
        max_w,
        scale,
    );
}

/// Compact empty-state card: accent tile with the Lucide app-window icon and
/// a single centred line ("没有可切换的窗口" / "No open windows").
fn paint_empty(
    pix: &mut Pixmap,
    w: f32,
    h: f32,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    xf: Transform,
    english: bool,
) {
    let pal = &theme.pal;
    let msg = if english {
        "No open windows"
    } else {
        "没有可切换的窗口"
    };
    if w < 40.0 || h < 30.0 {
        if w > 8.0 && h > 8.0 {
            draw_text_center(
                pix,
                text,
                msg,
                w * 0.5,
                h * 0.5,
                FontId::Regular,
                10.0,
                pal.ink2.with_a(0.9),
                (w - 6.0).max(0.0),
                scale,
            );
        }
        return;
    }
    let icon = 38.0_f32.min(w * 0.2).min(h * 0.36);
    let cx = w * 0.5;
    let cy = (h * 0.5 - 15.0).max(icon * 0.5 + 6.0);
    let x = cx - icon * 0.5;
    let y = cy - icon * 0.5;
    paint_fallback_tile(pix, x, y, icon, theme, xf);
    ui_icons::draw(
        pix,
        UiIcon::AppWindow,
        cx,
        cy,
        icon * 0.56,
        Rgba::new(1.0, 1.0, 1.0, 0.97),
        xf,
    );
    let ty = (cy + icon * 0.5 + 20.0).min(h - 16.0).max(8.0);
    draw_text_center(
        pix,
        text,
        msg,
        cx,
        ty,
        FontId::Bold,
        12.5,
        pal.ink.with_a(0.94),
        (w - 24.0).max(0.0),
        scale,
    );
}

/// Accent gradient tile with a soft top gloss; the shared fallback look for
/// windows without an icon (and the empty-state glyph).
fn paint_fallback_tile(pix: &mut Pixmap, x: f32, y: f32, size: f32, theme: &Theme, xf: Transform) {
    if size <= 0.5 {
        return;
    }
    let rad = size * 0.27;
    if let Some(p) = gradient_paint(
        x,
        y,
        x + size,
        y + size * 0.9,
        &[(0.0, theme.accent.from), (1.0, theme.accent.to)],
    ) {
        fill_rrect(pix, x, y, size, size, rad, &p, xf);
    }
    if let Some(p) = gradient_paint(
        0.0,
        y,
        0.0,
        y + size * 0.55,
        &[
            (0.0, Rgba::new(1.0, 1.0, 1.0, 0.28)),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_rrect(pix, x, y, size, size, rad, &p, xf);
    }
}

// ---------------------------------------------------------------------------
// Item cells
// ---------------------------------------------------------------------------

fn paint_item(
    pix: &mut Pixmap,
    r: [f32; 4],
    item: &SwitcherItem,
    selected: bool,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    xf: Transform,
    english: bool,
) {
    let (x, y, w, h) = (r[0], r[1], r[2], r[3]);
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let rad = CELL_RADIUS.min(w * 0.25).min(h * 0.5).max(0.0);

    if selected {
        // Soft accent glow behind the selected cell, then an accent-tinted
        // translucent fill, a gentle inner glow and a crisp 1.5 px rim.
        let sigma = 5.5_f32.min(w * 0.08).min(h * 0.2).max(0.0);
        if sigma > 0.2 {
            soft_shadow(
                pix,
                x * scale,
                y * scale,
                w * scale,
                h * scale,
                rad * scale,
                sigma * scale,
                0.0,
                theme.accent.glow.with_a(if dark { 0.34 } else { 0.20 }),
            );
        }
        let top = theme.accent.from.with_a(if dark { 0.30 } else { 0.18 });
        let bottom = theme.accent.to.with_a(if dark { 0.16 } else { 0.10 });
        if let Some(p) = gradient_paint(0.0, y, 0.0, y + h, &[(0.0, top), (1.0, bottom)]) {
            fill_rrect(pix, x, y, w, h, rad, &p, xf);
        }
        // Neutral lift keeps text readable on saturated accents.
        fill_rrect(
            pix,
            x,
            y,
            w,
            h,
            rad,
            &solid_paint(Rgba::new(
                1.0,
                1.0,
                1.0,
                if dark { 0.045 } else { 0.22 },
            )),
            xf,
        );
        if w > 6.0 && h > 6.0 {
            let inset = 2.0_f32.min(w * 0.1).min(h * 0.1);
            let gw = (3.0_f32).min(w * 0.15).min(h * 0.15);
            if let Some(p) = gradient_paint(
                0.0,
                y,
                0.0,
                y + h,
                &[
                    (
                        0.0,
                        theme.accent.glow.with_a(if dark { 0.34 } else { 0.22 }),
                    ),
                    (0.55, theme.accent.glow.with_a(0.0)),
                ],
            ) {
                stroke_rrect(
                    pix,
                    x + inset,
                    y + inset,
                    (w - inset * 2.0).max(0.0),
                    (h - inset * 2.0).max(0.0),
                    (rad - inset).max(0.0),
                    gw,
                    &p,
                    xf,
                );
            }
        }
        let rim_col = if dark {
            theme.accent.solid.with_a(0.86)
        } else {
            theme.accent.solid.with_a(0.72)
        };
        stroke_rrect(
            pix,
            x + 0.75,
            y + 0.75,
            (w - 1.5).max(0.0),
            (h - 1.5).max(0.0),
            (rad - 0.75).max(0.0),
            1.5,
            &solid_paint(rim_col),
            xf,
        );
    } else {
        fill_rrect(
            pix,
            x,
            y,
            w,
            h,
            rad,
            &solid_paint(if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.05)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.42)
            }),
            xf,
        );
        if let Some(p) = gradient_paint(
            0.0,
            y,
            0.0,
            y + h * 0.55,
            &[
                (
                    0.0,
                    Rgba::new(1.0, 1.0, 1.0, if dark { 0.045 } else { 0.22 }),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, x, y, w, h, rad, &p, xf);
        }
        let line = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.07)
        } else {
            Rgba::hex(0x0B1220, 0.07)
        };
        stroke_rrect(
            pix,
            x + 0.5,
            y + 0.5,
            (w - 1.0).max(0.0),
            (h - 1.0).max(0.0),
            (rad - 0.5).max(0.0),
            1.0,
            &solid_paint(line),
            xf,
        );
    }

    // Small accent dot marks the currently foreground window.
    if item.foreground && w >= 60.0 && h >= 24.0 {
        let dot = if dark {
            theme.accent.glow.with_a(0.95)
        } else {
            theme.accent.solid.with_a(0.85)
        };
        fill_circle(pix, x + w - 12.0, y + 12.0, 2.6, &solid_paint(dot), xf);
    }

    if w < 56.0 || h < 24.0 {
        return;
    }
    let pad = 11.0_f32.min(w * 0.12);
    let icon_size = ICON_SIZE.min(h - 14.0).max(0.0).min(w * 0.34);
    let cy = y + h * 0.5;
    let ix = x + pad;
    let iy = cy - icon_size * 0.5;
    paint_item_icon(pix, item.icon.as_deref(), ix, iy, icon_size, theme, xf);

    let tx = ix + icon_size + 9.0_f32.min(w * 0.06);
    let right_reserve = pad + if item.foreground { 10.0 } else { 0.0 };
    let max_w = (x + w - right_reserve - tx).max(0.0);
    if max_w < 8.0 {
        return;
    }

    let title_raw = item.title.trim();
    let title = if title_raw.is_empty() {
        if english {
            "Untitled window"
        } else {
            "未命名窗口"
        }
    } else {
        title_raw
    };
    let title_col = if selected {
        pal.ink.with_a(0.99)
    } else {
        pal.ink.with_a(0.92)
    };
    draw_text(
        pix,
        text,
        title,
        tx,
        y + h * 0.36,
        FontId::Bold,
        12.0,
        title_col,
        max_w,
        scale,
    );

    let mut sub = item.app_name.trim().to_string();
    if item.minimized {
        if !sub.is_empty() {
            sub.push_str(" · ");
        }
        sub.push_str(if english { "Minimized" } else { "已最小化" });
    }
    if !sub.is_empty() {
        let sub_col = if selected {
            pal.ink2.with_a(0.92)
        } else {
            pal.ink2.with_a(0.78)
        };
        draw_text(
            pix,
            text,
            &sub,
            tx,
            y + h * 0.66,
            FontId::Regular,
            10.0,
            sub_col,
            max_w,
            scale,
        );
    }
}

/// Draws the window icon cover-cropped into a rounded square, or the accent
/// fallback tile with the Lucide app-window glyph when no icon is available.
fn paint_item_icon(
    pix: &mut Pixmap,
    icon: Option<&Pixmap>,
    x: f32,
    y: f32,
    size: f32,
    theme: &Theme,
    xf: Transform,
) {
    if size < 2.0 {
        return;
    }
    if let Some(src) = icon {
        if src.width() > 0 && src.height() > 0 {
            draw_cover_rounded(pix, src, x, y, size, size, size * 0.27, xf);
            return;
        }
    }
    paint_fallback_tile(pix, x, y, size, theme, xf);
    ui_icons::draw(
        pix,
        UiIcon::AppWindow,
        x + size * 0.5,
        y + size * 0.5,
        size * 0.58,
        Rgba::new(1.0, 1.0, 1.0, 0.96),
        xf,
    );
}

/// Draws `src` cover-scaled (no distortion) and centre-cropped into the
/// logical rounded rect `(x, y, w, h)`.
fn draw_cover_rounded(
    pix: &mut Pixmap,
    src: &Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    xf: Transform,
) {
    let s = xf.sx.abs();
    let sw = src.width() as f32;
    let sh = src.height() as f32;
    if s <= 0.0 || sw <= 0.0 || sh <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let p0 = mp(xf, x, y);
    let bw = w * s;
    let bh = h * s;
    let k = (bw / sw).max(bh / sh);
    let ox = p0.x + (bw - sw * k) * 0.5;
    let oy = p0.y + (bh - sh * k) * 0.5;
    let map = Transform::from_row(k, 0.0, 0.0, k, ox, oy);
    let pat = Pattern::new(
        src.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bilinear,
        1.0,
        map,
    );
    let paint = Paint {
        shader: pat,
        anti_alias: true,
        ..Default::default()
    };
    if let Some(path) = rrect_path(p0.x, p0.y, bw, bh, radius * s) {
        pix.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

// ---------------------------------------------------------------------------
// Text helpers (logical pixels; fonts rasterised at `px * scale`)
// ---------------------------------------------------------------------------

fn measure(text: &mut TextSystem, s: &str, font: FontId, px: f32, scale: f32) -> f32 {
    if s.is_empty() || px <= 0.0 || scale <= 0.0 {
        0.0
    } else {
        text.width(s, font, px * scale) / scale
    }
}

/// Truncates `s` with an ellipsis so it fits logical `max_w`; returns an empty
/// string when not even the ellipsis fits.
fn ellipsize(
    text: &mut TextSystem,
    s: &str,
    font: FontId,
    px: f32,
    max_w: f32,
    scale: f32,
) -> String {
    if s.is_empty() || max_w <= 0.0 || px <= 0.0 || scale <= 0.0 {
        return String::new();
    }
    if measure(text, s, font, px, scale) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        n -= 1;
        let mut cand: String = chars[..n].iter().collect();
        cand.push('…');
        if measure(text, &cand, font, px, scale) <= max_w {
            return cand;
        }
    }
    String::new()
}

/// Draws `s` left-aligned at logical `x`, vertically centred on `center_y`,
/// ellipsized to `max_w`. Returns the logical width drawn.
fn draw_text(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    x: f32,
    center_y: f32,
    font: FontId,
    px: f32,
    color: Rgba,
    max_w: f32,
    scale: f32,
) -> f32 {
    let t = ellipsize(text, s, font, px, max_w, scale);
    if t.is_empty() {
        return 0.0;
    }
    let w = measure(text, &t, font, px, scale);
    let base = text.baseline_center(font, px * scale, center_y * scale);
    text.draw_fade(pix, &t, x * scale, base, font, px * scale, color, 1.0);
    w
}

/// Right-aligned variant: the text's right edge sits at logical `right_x`.
fn draw_text_right(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    right_x: f32,
    center_y: f32,
    font: FontId,
    px: f32,
    color: Rgba,
    max_w: f32,
    scale: f32,
) -> f32 {
    let t = ellipsize(text, s, font, px, max_w, scale);
    if t.is_empty() {
        return 0.0;
    }
    let w = measure(text, &t, font, px, scale);
    let base = text.baseline_center(font, px * scale, center_y * scale);
    text.draw_fade(
        pix,
        &t,
        (right_x - w) * scale,
        base,
        font,
        px * scale,
        color,
        1.0,
    );
    w
}

/// Centred variant around logical `center_x`.
fn draw_text_center(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    center_x: f32,
    center_y: f32,
    font: FontId,
    px: f32,
    color: Rgba,
    max_w: f32,
    scale: f32,
) -> f32 {
    let t = ellipsize(text, s, font, px, max_w, scale);
    if t.is_empty() {
        return 0.0;
    }
    let w = measure(text, &t, font, px, scale);
    let base = text.baseline_center(font, px * scale, center_y * scale);
    text.draw_fade(
        pix,
        &t,
        (center_x - w * 0.5) * scale,
        base,
        font,
        px * scale,
        color,
        1.0,
    );
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::theme::ThemeAnim;

    const EPS: f32 = 0.01;

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn theme(dark: bool) -> Theme {
        let s = Settings::default();
        ThemeAnim::new(&s, dark).theme.clone()
    }

    fn item(title: &str, app: &str) -> SwitcherItem {
        SwitcherItem {
            title: title.to_string(),
            app_name: app.to_string(),
            icon: None,
            foreground: false,
            minimized: false,
        }
    }

    fn data(n: usize, selected: usize, english: bool) -> SwitcherData {
        let items = (0..n)
            .map(|i| {
                let mut it = item(
                    &format!("窗口标题 {i} Window {i}"),
                    &format!("App {}", i % 4),
                );
                it.foreground = i == 0;
                it.minimized = i % 3 == 1;
                it
            })
            .collect();
        SwitcherData {
            items,
            selected,
            english,
        }
    }

    fn render(data: &SwitcherData, th: &Theme, max_w: f32, max_h: f32, scale: f32, ts: &mut TextSystem) -> Pixmap {
        let l = layout(data, ts, max_w, max_h);
        let pw = (l.visible[2] * scale).round().max(1.0) as u32;
        let ph = (l.visible[3] * scale).round().max(1.0) as u32;
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_window_switcher(&mut pix, data, th, ts, scale);
        pix
    }

    fn px(pix: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * pix.width() + x) * 4) as usize;
        let d = pix.data();
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    fn lit_count(pix: &Pixmap) -> usize {
        pix.data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count()
    }

    fn pixel_diff(a: &Pixmap, b: &Pixmap) -> u64 {
        assert_eq!(a.width(), b.width(), "pixel_diff needs equal widths");
        assert_eq!(a.height(), b.height(), "pixel_diff needs equal heights");
        a.data()
            .iter()
            .zip(b.data().iter())
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum()
    }

    fn cols_of(l: &SwitcherLayout) -> usize {
        if l.count == 0 {
            return 0;
        }
        let y0 = l.items[0][1];
        l.items
            .iter()
            .take(l.count)
            .filter(|r| (r[1] - y0).abs() < EPS)
            .count()
    }

    fn rows_of(l: &SwitcherLayout) -> usize {
        if l.count == 0 {
            return 0;
        }
        let mut ys: Vec<f32> = Vec::new();
        for r in l.items.iter().take(l.count) {
            if !ys.iter().any(|y| (y - r[1]).abs() < EPS) {
                ys.push(r[1]);
            }
        }
        ys.len()
    }

    fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
        let ax1 = a[0] + a[2];
        let bx1 = b[0] + b[2];
        a[0] < bx1 - 0.001
            && b[0] < ax1 - 0.001
            && a[1] < b[1] + b[3] - 0.001
            && b[1] < a[1] + a[3] - 0.001
    }

    fn assert_layout_sane(l: &SwitcherLayout, max_w: f32, max_h: f32, label: &str) {
        let v = l.visible;
        assert!(v.iter().all(|x| x.is_finite()), "{label}: non-finite visible {v:?}");
        assert_eq!((v[0], v[1]), (0.0, 0.0), "{label}: visible must start at origin");
        assert!(v[2] >= 0.0 && v[2] <= max_w + EPS, "{label}: width {} > {max_w}", v[2]);
        assert!(v[3] >= 0.0 && v[3] <= max_h + EPS, "{label}: height {} > {max_h}", v[3]);
        assert!(l.count <= 12, "{label}: count {} > 12", l.count);
        for i in 0..12 {
            let r = l.items[i];
            assert!(r.iter().all(|x| x.is_finite()), "{label}: non-finite item {i} {r:?}");
            if i < l.count {
                assert!(r[2] > 0.0 && r[3] > 0.0, "{label}: item {i} has no area: {r:?}");
                assert!(r[0] >= -EPS && r[1] >= -EPS, "{label}: item {i} negative origin {r:?}");
                assert!(r[0] + r[2] <= v[2] + EPS, "{label}: item {i} overflows width {r:?} in {v:?}");
                assert!(r[1] + r[3] <= v[3] + EPS, "{label}: item {i} overflows height {r:?} in {v:?}");
            } else {
                assert_eq!(r, [0.0; 4], "{label}: unused item {i} not zero");
            }
        }
        for i in 0..l.count {
            for j in (i + 1)..l.count {
                assert!(
                    !overlaps(l.items[i], l.items[j]),
                    "{label}: items {i} {:?} and {j} {:?} overlap",
                    l.items[i],
                    l.items[j]
                );
            }
        }
    }

    #[test]
    fn layout_for_all_counts_fits_900x700_and_every_rect_is_inside() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let mut d = data(1, 0, false);
        let mut expected_w = [0.0f32; 13];
        for n in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] {
            d.items = data(n, 0, false).items;
            let l = layout(&d, &mut ts, 900.0, 700.0);
            assert_layout_sane(&l, 900.0, 700.0, &format!("n={n}"));
            assert_eq!(l.count, n.min(12));
            assert_eq!(l.visible[0], 0.0);
            assert_eq!(l.visible[1], 0.0);
            assert!(l.visible[2] <= 900.0 && l.visible[3] <= 700.0);
            expected_w[n] = l.visible[2];
            if n > 0 {
                // header band (44) above the first row and footer band (26)
                // below the last row
                let first = l.items[0];
                assert!(first[1] >= HEADER_H - EPS, "n={n}: first row inside header {first:?}");
                let max_bottom = l
                    .items
                    .iter()
                    .take(l.count)
                    .map(|r| r[1] + r[3])
                    .fold(0.0f32, f32::max);
                assert!(
                    max_bottom <= l.visible[3] - FOOTER_H + EPS,
                    "n={n}: rows overlap footer band"
                );
            }
        }
        // Compact empty card and the responsive grid widths.
        assert_eq!(expected_w[0], 300.0);
        assert_eq!(expected_w[1], 280.0);
        assert_eq!(expected_w[2], 426.0);
        assert_eq!(expected_w[4], 426.0);
        assert_eq!(expected_w[5], 626.0);
        assert_eq!(expected_w[9], 626.0);
        assert_eq!(expected_w[10], 826.0);
        assert_eq!(expected_w[12], 826.0);

        let empty = layout(&SwitcherData { items: Vec::new(), selected: 0, english: true }, &mut ts, 900.0, 700.0);
        assert_eq!(empty.count, 0);
        assert_eq!(empty.visible, [0.0, 0.0, 300.0, 120.0]);
        assert_eq!(empty.items, [[0.0; 4]; 12]);
    }

    #[test]
    fn grid_columns_change_with_count_and_cells_keep_their_size() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let expected: [(usize, usize, usize); 10] = [
            (1, 1, 1),
            (2, 2, 1),
            (3, 2, 2),
            (4, 2, 2),
            (5, 3, 2),
            (6, 3, 2),
            (7, 3, 3),
            (9, 3, 3),
            (10, 4, 3),
            (12, 4, 3),
        ];
        for (n, cols, rows) in expected {
            let d = data(n, 0, false);
            let l = layout(&d, &mut ts, 900.0, 700.0);
            assert_eq!(cols_of(&l), cols, "n={n}: columns");
            assert_eq!(rows_of(&l), rows, "n={n}: rows");
            assert_eq!(l.count, n);
            let cw = l.items[0][2];
            let ch = l.items[0][3];
            if n == 1 {
                assert!((cw - 244.0).abs() < EPS);
            } else {
                assert!((cw - ITEM_W).abs() < EPS, "n={n}: cell width {cw}");
            }
            assert!((ch - ITEM_H).abs() < EPS, "n={n}: cell height {ch}");
            // Row-major order with the configured gap.
            for (i, &r) in l.items.iter().take(n).enumerate() {
                let (row, col) = (i / cols, i % cols);
                let ex = PAD + col as f32 * (cw + GAP);
                let ey = HEADER_H + row as f32 * (ch + GAP);
                assert!((r[0] - ex).abs() < EPS && (r[1] - ey).abs() < EPS, "n={n} item {i}: {r:?}");
            }
            // Gap between neighbouring cells.
            if cols > 1 {
                let a = l.items[0];
                let b = l.items[1];
                assert!(((b[0] - (a[0] + a[2])) - GAP).abs() < EPS);
            }
        }
        // Only the first 12 cells are laid out for larger lists.
        let big = data(20, 0, false);
        let l = layout(&big, &mut ts, 900.0, 700.0);
        assert_eq!(l.count, 12);
        assert_layout_sane(&l, 900.0, 700.0, "n=20");
    }

    #[test]
    fn layout_clamps_to_narrow_and_short_bounds_by_shrinking_cells() {
        let _guard = lock();
        let mut ts = TextSystem::new();

        // Narrow width: columns collapse / cells shrink, width stays within max.
        let d9 = data(9, 0, false);
        let l = layout(&d9, &mut ts, 500.0, 700.0);
        assert_layout_sane(&l, 500.0, 700.0, "9@500");
        assert_eq!(cols_of(&l), 3);
        assert!(l.items[0][2] < ITEM_W && l.items[0][2] > MIN_CELL_W - EPS);
        assert!(l.visible[2] <= 500.0 + EPS);

        let l = layout(&d9, &mut ts, 400.0, 700.0);
        assert_layout_sane(&l, 400.0, 700.0, "9@400");
        assert_eq!(cols_of(&l), 2);
        assert!(l.visible[2] <= 400.0 + EPS);
        assert_eq!(l.visible[2], 400.0);

        let d12 = data(12, 0, false);
        let l = layout(&d12, &mut ts, 300.0, 700.0);
        assert_layout_sane(&l, 300.0, 700.0, "12@300");
        assert_eq!(cols_of(&l), 2);
        assert!(l.visible[2] <= 300.0 + EPS);

        // Short height: rows shrink so the card fits and footer stays inside.
        let l = layout(&d12, &mut ts, 900.0, 200.0);
        assert_layout_sane(&l, 900.0, 200.0, "12@h200");
        assert!(l.visible[3] <= 200.0 + EPS);
        assert!(l.items[0][3] < ITEM_H);
        assert_eq!(l.count, 12);

        // Empty card clamps too.
        let empty = SwitcherData { items: Vec::new(), selected: 0, english: false };
        let l = layout(&empty, &mut ts, 900.0, 700.0);
        assert_eq!(l.visible, [0.0, 0.0, 300.0, 120.0]);
        let l = layout(&empty, &mut ts, 180.0, 90.0);
        assert_layout_sane(&l, 180.0, 90.0, "empty clamped");
        assert_eq!(l.visible, [0.0, 0.0, 180.0, 90.0]);
        assert_eq!(l.count, 0);

        // Sweep across awkward bounds: everything stays finite and bounded.
        for (mw, mh) in [
            (0.0f32, 0.0f32),
            (0.0, 700.0),
            (900.0, 0.0),
            (-50.0, 300.0),
            (f32::NAN, 300.0),
            (300.0, f32::INFINITY),
            (1.0, 1.0),
            (8.0, 8.0),
            (40.0, 30.0),
            (120.0, 60.0),
            (260.0, 700.0),
            (900.0, 140.0),
            (2000.0, 2000.0),
        ] {
            let (sw, sh) = (finite_max(mw), finite_max(mh));
            for d in [&d9, &d12, &empty] {
                let l = layout(d, &mut ts, mw, mh);
                assert_layout_sane(&l, sw, sh, &format!("sweep {mw}x{mh}"));
                if sw <= 0.0 || sh <= 0.0 {
                    assert_eq!(l.count, 0);
                    assert_eq!(l.visible, [0.0, 0.0, 0.0, 0.0]);
                }
                if l.count > 0 {
                    let r = l.items[0];
                    assert_eq!(hit_item(&l, r[0] + r[2] * 0.5, r[1] + r[3] * 0.5), Some(0));
                }
            }
        }
    }

    #[test]
    fn hit_item_agrees_with_rects_and_misses_gaps_and_outside() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        for n in [1usize, 2, 5, 9, 12] {
            let d = data(n, 0, false);
            let l = layout(&d, &mut ts, 900.0, 700.0);
            let v = l.visible;
            for i in 0..l.count {
                let r = l.items[i];
                let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
                assert_eq!(hit_item(&l, cx, cy), Some(i), "n={n} centre {i}");
                assert_eq!(hit_item(&l, r[0] + 0.25, cy), Some(i), "n={n} left edge {i}");
                assert_eq!(hit_item(&l, r[0] + r[2] - 0.25, cy), Some(i), "n={n} right edge {i}");
                assert_eq!(hit_item(&l, cx, r[1] + 0.25), Some(i), "n={n} top edge {i}");
                assert_eq!(hit_item(&l, cx, r[1] + r[3] - 0.25), Some(i), "n={n} bottom edge {i}");
                // Just outside each edge is never this item.
                assert_ne!(hit_item(&l, r[0] - 0.5, cy), Some(i), "n={n} leaks left {i}");
                assert_ne!(hit_item(&l, r[0] + r[2] + 0.5, cy), Some(i), "n={n} leaks right {i}");
                assert_ne!(hit_item(&l, cx, r[1] - 0.5), Some(i), "n={n} leaks up {i}");
                assert_ne!(hit_item(&l, cx, r[1] + r[3] + 0.5), Some(i), "n={n} leaks down {i}");
            }
            // Gaps between cells never hit anything.
            for i in 0..l.count {
                for j in (i + 1)..l.count {
                    let (a, b) = (l.items[i], l.items[j]);
                    let same_row = (a[1] - b[1]).abs() < EPS;
                    let same_col = (a[0] - b[0]).abs() < EPS;
                    if same_row && (b[0] - (a[0] + a[2])).abs() < 30.0 {
                        let gx = (a[0] + a[2] + b[0]) * 0.5;
                        let gy = a[1] + a[3] * 0.5;
                        assert_eq!(hit_item(&l, gx, gy), None, "n={n} column gap {i}/{j}");
                    }
                    if same_col && (b[1] - (a[1] + a[3])).abs() < 30.0 {
                        let gx = a[0] + a[2] * 0.5;
                        let gy = (a[1] + a[3] + b[1]) * 0.5;
                        assert_eq!(hit_item(&l, gx, gy), None, "n={n} row gap {i}/{j}");
                    }
                }
            }
            // Header, footer and outside never hit.
            assert_eq!(hit_item(&l, v[2] * 0.5, 10.0), None, "n={n} header");
            assert_eq!(hit_item(&l, v[2] * 0.5, v[3] - 6.0), None, "n={n} footer");
            assert_eq!(hit_item(&l, -5.0, v[3] * 0.5), None);
            assert_eq!(hit_item(&l, v[2] + 5.0, v[3] * 0.5), None);
            assert_eq!(hit_item(&l, v[2] * 0.5, -5.0), None);
            assert_eq!(hit_item(&l, v[2] * 0.5, v[3] + 5.0), None);
            assert_eq!(hit_item(&l, f32::NAN, v[3] * 0.5), None);
            assert_eq!(hit_item(&l, v[2] * 0.5, f32::NAN), None);
        }
        // Empty layout has no hits (even at its centre).
        let empty = SwitcherData { items: Vec::new(), selected: 0, english: true };
        let l = layout(&empty, &mut ts, 900.0, 700.0);
        assert_eq!(hit_item(&l, 150.0, 60.0), None);
        assert_eq!(hit_item(&SwitcherLayout::default(), 0.0, 0.0), None);
    }

    #[test]
    fn out_of_range_selection_clamps_to_last_item_without_panic() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let mut d = data(4, 3, false);
        for dark in [true, false] {
            let th = theme(dark);
            d.selected = 3;
            let base = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);
            for sel in [3usize, 4, 12, 999, usize::MAX] {
                d.selected = sel;
                let clamped = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);
                assert_eq!(base.width(), clamped.width());
                assert_eq!(base.height(), clamped.height());
                assert_eq!(
                    pixel_diff(&base, &clamped),
                    0,
                    "selected={sel} should clamp to the last item (dark={dark})"
                );
            }
            // The clamped selection is actually drawn: selecting the last item
            // differs from selecting the first one.
            d.selected = 0;
            let first = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);
            assert!(pixel_diff(&base, &first) > 300);
        }
        // Selecting anything with no items paints the empty card and never panics.
        let th = theme(true);
        for sel in [0usize, 5, usize::MAX] {
            let empty = SwitcherData { items: Vec::new(), selected: sel, english: sel % 2 == 0 };
            let pix = render(&empty, &th, 900.0, 700.0, 1.0, &mut ts);
            assert!(lit_count(&pix) > 1000);
        }
    }

    #[test]
    fn paints_glass_card_in_dark_and_light_at_scales_with_transparent_corners() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let d = data(5, 1, false);
        for dark in [true, false] {
            let th = theme(dark);
            for scale in [1.0f32, 1.5] {
                let l = layout(&d, &mut ts, 900.0, 700.0);
                let pix = render(&d, &th, 900.0, 700.0, scale, &mut ts);
                assert_eq!(pix.width(), (l.visible[2] * scale).round() as u32);
                assert_eq!(pix.height(), (l.visible[3] * scale).round() as u32);
                let lit = lit_count(&pix);
                assert!(lit > 5000, "too few lit pixels {lit} (dark={dark}, scale={scale})");
                let (w, h) = (pix.width(), pix.height());
                for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                    assert_eq!(
                        px(&pix, x, y)[3],
                        0,
                        "corner ({x},{y}) should be transparent (dark={dark}, scale={scale})"
                    );
                }
                // Card centre is nearly opaque glass.
                let a = px(&pix, w / 2, h / 2)[3];
                assert!(a > 180, "centre alpha {a} (dark={dark}, scale={scale})");
                // Every item cell contains painted pixels in its interior.
                for (i, &r) in l.items.iter().take(l.count).enumerate() {
                    let cx = ((r[0] + r[2] * 0.5) * scale) as u32;
                    let cy = ((r[1] + r[3] * 0.5) * scale) as u32;
                    let c = px(&pix, cx.min(w - 1), cy.min(h - 1));
                    assert!(c[3] > 200, "cell {i} interior not painted: {c:?}");
                }
            }
        }
    }

    #[test]
    fn selection_highlights_only_the_selected_cell() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            for scale in [1.0f32, 1.5] {
                let mut d = data(5, 0, true);
                let a = render(&d, &th, 900.0, 700.0, scale, &mut ts);
                let l = layout(&d, &mut ts, 900.0, 700.0);
                d.selected = 1;
                let b = render(&d, &th, 900.0, 700.0, scale, &mut ts);
                let diff = pixel_diff(&a, &b);
                assert!(diff > 500, "selection change not visible: {diff} (dark={dark}, scale={scale})");
                // Changed pixels stay near the two affected cells (their glow
                // margin is bounded).
                let tol = 26.0 * scale;
                for y in 0..a.height() {
                    for x in 0..a.width() {
                        if px(&a, x, y) == px(&b, x, y) {
                            continue;
                        }
                        let near = |r: [f32; 4]| {
                            let fx = x as f32;
                            let fy = y as f32;
                            fx >= r[0] * scale - tol
                                && fx <= (r[0] + r[2]) * scale + tol
                                && fy >= r[1] * scale - tol
                                && fy <= (r[1] + r[3]) * scale + tol
                        };
                        assert!(
                            near(l.items[0]) || near(l.items[1]),
                            "selection changed pixel ({x},{y}) far from cells 0/1 (dark={dark}, scale={scale})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn icons_draw_cover_cropped_and_fallback_tile_is_used_without_icon() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let mut d = data(1, 0, true);

        // Fallback (icon = None) paints the accent tile.
        let fallback = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);

        // Real icon: 40x20, left half red / right half blue; cover-cropped into
        // the 32x32 rounded tile without distortion.
        let mut icon = Pixmap::new(40, 20).unwrap();
        for y in 0..20 {
            for x in 0..40 {
                let i = ((y * 40 + x) * 4) as usize;
                let c = if x < 20 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
                icon.data_mut()[i..i + 4].copy_from_slice(&c);
            }
        }
        d.items[0].icon = Some(Arc::new(icon));
        let with_icon = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);
        assert!(pixel_diff(&fallback, &with_icon) > 500, "icon should replace the fallback tile");

        let l = layout(&d, &mut ts, 900.0, 700.0);
        let r = l.items[0];
        let pad = 11.0;
        let ix = r[0] + pad;
        let iy = r[1] + r[3] * 0.5 - ICON_SIZE * 0.5;
        let left = px(&with_icon, (ix + 8.0) as u32, (iy + 16.0) as u32);
        let right = px(&with_icon, (ix + 24.0) as u32, (iy + 16.0) as u32);
        assert!(left[0] > 150 && left[0] > left[2] + 60, "left quarter should sample red: {left:?}");
        assert!(right[2] > 150 && right[2] > right[0] + 60, "right quarter should sample blue: {right:?}");
        // A cover crop keeps the tile square: top and bottom bands of the
        // 20px-tall source must not be squashed in (centre row stays covered).
        let mid = px(&with_icon, (ix + 16.0) as u32, (iy + 16.0) as u32);
        assert_eq!(mid[3], 255);

        // A zero-sized pixmap falls back cleanly instead of panicking.
        let empty_icon = Arc::new(Pixmap::new(1, 1).unwrap());
        d.items[0].icon = Some(empty_icon);
        let _ = render(&d, &th, 900.0, 700.0, 1.0, &mut ts);

        // English and Chinese with/without icons at 1.5 scale all paint.
        for english in [true, false] {
            for scale in [1.0f32, 1.5] {
                let mut dd = data(3, 2, english);
                dd.items[0].icon = Some(Arc::new(Pixmap::new(24, 24).unwrap()));
                let pix = render(&dd, &theme(false), 900.0, 700.0, scale, &mut ts);
                assert!(lit_count(&pix) > 5000);
            }
        }
    }

    #[test]
    fn minimized_subtitle_and_very_long_titles_are_handled() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(false);

        // The minimized suffix is visible when the subtitle fits.
        for english in [false, true] {
            let mut m = data(1, 0, english);
            m.items[0].title = "收件箱 Inbox".into();
            m.items[0].app_name = "Outlook".into();
            m.items[0].minimized = false;
            let plain = render(&m, &th, 900.0, 700.0, 1.0, &mut ts);
            m.items[0].minimized = true;
            let minimized = render(&m, &th, 900.0, 700.0, 1.0, &mut ts);
            assert!(
                pixel_diff(&plain, &minimized) > 30,
                "minimized subtitle should change pixels (english={english})"
            );
            // Minimized also changes the English label rendering.
            m.english = !english;
            let other_lang = render(&m, &th, 900.0, 700.0, 1.0, &mut ts);
            assert!(pixel_diff(&minimized, &other_lang) > 30);
        }

        let long = "一个非常非常非常长的窗口标题 — Extremely Long Window Title ".repeat(8);
        let mut a = data(2, 0, false);
        a.items[0].title = long.clone();
        a.items[0].app_name = "Microsoft Edge Browser with a very long name".repeat(3);
        a.items[0].minimized = true;
        let base = render(&a, &th, 900.0, 700.0, 1.0, &mut ts);
        let l = layout(&a, &mut ts, 900.0, 700.0);
        assert_layout_sane(&l, 900.0, 700.0, "long titles");
        let cell0 = l.items[0];

        // Very long text never spills outside its cell: a short variant only
        // changes pixels inside the first cell (plus AA margin).
        let mut a_short = a.clone();
        a_short.items[0].title = "Hi".into();
        a_short.items[0].app_name = "App".into();
        let short = render(&a_short, &th, 900.0, 700.0, 1.0, &mut ts);
        assert!(pixel_diff(&base, &short) > 50, "long text should paint differently");
        for y in 0..base.height() {
            for x in 0..base.width() {
                if px(&base, x, y) == px(&short, x, y) {
                    continue;
                }
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                assert!(
                    fx >= cell0[0] - 2.0
                        && fx <= cell0[0] + cell0[2] + 2.0
                        && fy >= cell0[1] - 2.0
                        && fy <= cell0[1] + cell0[3] + 2.0,
                    "long text leaked outside its cell at ({x},{y})"
                );
            }
        }

        // English variant, both scales.
        let mut en = a.clone();
        en.english = true;
        for scale in [1.0f32, 1.5] {
            let pix = render(&en, &th, 900.0, 700.0, scale, &mut ts);
            assert!(lit_count(&pix) > 5000);
        }

        // Pure ellipsizer contract (Chinese + Latin + emoji, several widths).
        for max_w in [24.0f32, 60.0, 100.0, 140.0] {
            for scale in [1.0f32, 1.5] {
                let cut = ellipsize(&mut ts, &long, FontId::Bold, 12.0, max_w, scale);
                assert!(!cut.is_empty());
                assert!(cut.ends_with('…'), "expected ellipsis for max_w={max_w}: {cut:?}");
                let w = measure(&mut ts, &cut, FontId::Bold, 12.0, scale);
                assert!(w <= max_w + 0.01, "ellipsized width {w} > {max_w}");
            }
        }
        assert_eq!(ellipsize(&mut ts, "short", FontId::Bold, 12.0, 200.0, 1.0), "short");
        assert!(ellipsize(&mut ts, &long, FontId::Bold, 12.0, 0.0, 1.0).is_empty());
        let emoji = "😀🎉窗口标题😀🎉".repeat(6);
        let cut = ellipsize(&mut ts, &emoji, FontId::Bold, 12.0, 80.0, 1.0);
        assert!(cut.ends_with('…'));

        // Empty title and empty app name still paint with fallbacks.
        let mut blank = data(1, 0, true);
        blank.items[0].title = "   ".into();
        blank.items[0].app_name = String::new();
        blank.items[0].minimized = true;
        let pix = render(&blank, &th, 900.0, 700.0, 1.0, &mut ts);
        assert!(lit_count(&pix) > 1000);
    }

    #[test]
    fn empty_data_paints_compact_card_in_both_languages() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        for english in [false, true] {
            let d = SwitcherData { items: Vec::new(), selected: 3, english };
            let l = layout(&d, &mut ts, 900.0, 700.0);
            assert_eq!(l.count, 0);
            assert_eq!(l.visible, [0.0, 0.0, 300.0, 120.0]);
            for dark in [true, false] {
                let th = theme(dark);
                for scale in [1.0f32, 1.5] {
                    let pix = render(&d, &th, 900.0, 700.0, scale, &mut ts);
                    let (w, h) = (pix.width(), pix.height());
                    assert_eq!(w, (300.0 * scale).round() as u32);
                    assert_eq!(h, (120.0 * scale).round() as u32);
                    assert!(lit_count(&pix) > 5000, "empty card painted too little");
                    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                        assert_eq!(px(&pix, x, y)[3], 0, "empty corner ({x},{y}) not transparent");
                    }
                    assert!(px(&pix, w / 2, h / 2)[3] > 180);
                }
            }
        }
        let zh = render(&SwitcherData { items: Vec::new(), selected: 0, english: false }, &theme(true), 900.0, 700.0, 1.0, &mut ts);
        let en = render(&SwitcherData { items: Vec::new(), selected: 0, english: true }, &theme(true), 900.0, 700.0, 1.0, &mut ts);
        assert!(pixel_diff(&zh, &en) > 100, "empty message should differ by language");
    }

    #[test]
    fn tiny_bounds_and_degenerate_inputs_never_panic() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let d = data(12, 5, false);
        for (mw, mh) in [
            (0.0f32, 0.0f32),
            (1.0, 1.0),
            (4.0, 4.0),
            (12.0, 12.0),
            (30.0, 20.0),
            (60.0, 40.0),
            (120.0, 80.0),
            (200.0, 120.0),
            (400.0, 180.0),
            (-10.0, 50.0),
            (50.0, -10.0),
            (f32::NAN, f32::NAN),
            (f32::INFINITY, 300.0),
            (300.0, f32::INFINITY),
        ] {
            let sw = finite_max(mw);
            let sh = finite_max(mh);
            for data in [&d, &SwitcherData { items: Vec::new(), selected: 0, english: true }] {
                let l = layout(data, &mut ts, mw, mh);
                assert_layout_sane(&l, sw, sh, &format!("tiny {mw}x{mh}"));
                let _ = hit_item(&l, sw * 0.5, sh * 0.5);
                let _ = hit_item(&l, f32::NAN, 0.0);
                let _ = hit_item(&l, 0.0, f32::INFINITY);
                for (scale, pw, ph) in [
                    (1.0f32, (sw * 1.0).round().max(1.0) as u32, (sh * 1.0).round().max(1.0) as u32),
                    (1.5f32, (sw * 1.5).round().max(1.0) as u32, (sh * 1.5).round().max(1.0) as u32),
                ] {
                    let mut pix = Pixmap::new(pw.min(2048), ph.min(2048)).unwrap();
                    paint_window_switcher(&mut pix, data, &th, &mut ts, scale);
                }
            }
        }
        // Degenerate scales fall back to 1.0 instead of panicking.
        let data = data(3, 0, false);
        let l = layout(&data, &mut ts, 900.0, 700.0);
        let (pw, ph) = (l.visible[2] as u32, l.visible[3] as u32);
        for scale in [0.0f32, -2.0, f32::NAN, 0.005] {
            let mut pix = Pixmap::new(pw, ph).unwrap();
            paint_window_switcher(&mut pix, &data, &th, &mut ts, scale);
            assert!(lit_count(&pix) > 5000, "fallback scale {scale} should paint at 1.0");
        }
    }

    #[test]
    fn paint_clears_stale_pixels_when_content_shrinks() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let big = data(12, 3, false);
        let small = SwitcherData { items: Vec::new(), selected: 0, english: true };

        // Size the overlay for 12 items once, then repaint empty data into the
        // same pixmap (the host may reuse the layered-window surface).
        let l_big = layout(&big, &mut ts, 900.0, 700.0);
        let l_small = layout(&small, &mut ts, 900.0, 700.0);
        let (pw, ph) = (l_big.visible[2] as u32, l_big.visible[3] as u32);
        let mut reused = Pixmap::new(pw, ph).unwrap();
        paint_window_switcher(&mut reused, &big, &th, &mut ts, 1.0);
        assert!(lit_count(&reused) > 5000);
        paint_window_switcher(&mut reused, &small, &th, &mut ts, 1.0);

        // Everything right of / below the compact empty card is transparent.
        let ex = l_small.visible[2] as u32;
        let ey = l_small.visible[3] as u32;
        for y in 0..ph {
            for x in 0..pw {
                if x >= ex || y >= ey {
                    assert_eq!(px(&reused, x, y)[3], 0, "stale pixel at ({x},{y})");
                }
            }
        }
        // And the painted area equals a fresh render of the empty card.
        let mut fresh_small = Pixmap::new(pw, ph).unwrap();
        paint_window_switcher(&mut fresh_small, &small, &th, &mut ts, 1.0);
        assert_eq!(pixel_diff(&reused, &fresh_small), 0);

        // Repainting a populated overlay over an empty one clears the old card
        // and matches a fresh full render pixel for pixel.
        let mut reused2 = Pixmap::new(pw, ph).unwrap();
        paint_window_switcher(&mut reused2, &small, &th, &mut ts, 1.0);
        paint_window_switcher(&mut reused2, &big, &th, &mut ts, 1.0);
        let mut fresh_big = Pixmap::new(pw, ph).unwrap();
        paint_window_switcher(&mut fresh_big, &big, &th, &mut ts, 1.0);
        assert_eq!(pixel_diff(&reused2, &fresh_big), 0);
        assert!(lit_count(&reused2) > lit_count(&fresh_small) + 1000);
    }

    #[test]
    fn layout_accepts_non_finite_bounds_and_stays_centred_ready() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let d = data(5, 2, false);
        for (mw, mh) in [(900.0f32, 700.0f32), (500.0, 300.0), (2000.0, 1200.0)] {
            let l = layout(&d, &mut ts, mw, mh);
            assert_layout_sane(&l, mw, mh, "bounds");
            // visible is origin-anchored so the host can centre it itself.
            assert_eq!(l.visible[0], 0.0);
            assert_eq!(l.visible[1], 0.0);
            // Paint uses the same geometry regardless of max bounds (as long
            // as the resulting pixmap is the visible size).
            let mut pix = Pixmap::new(l.visible[2] as u32, l.visible[3] as u32).unwrap();
            paint_window_switcher(&mut pix, &d, &theme(false), &mut ts, 1.0);
            let repainted_layout = layout(&d, &mut ts, l.visible[2], l.visible[3]);
            assert_eq!(repainted_layout.visible, l.visible);
            assert_eq!(repainted_layout.count, l.count);
            for i in 0..l.count {
                for k in 0..4 {
                    assert!(
                        (repainted_layout.items[i][k] - l.items[i][k]).abs() < EPS,
                        "paint geometry drifted for item {i}"
                    );
                }
            }
        }
    }

}
