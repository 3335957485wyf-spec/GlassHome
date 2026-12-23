//! Dock application hover preview panel.
//!
//! Pure painting module for the flat popup shown while hovering a dock app.
//! Both variants share the same surface language as `render::menu` — solid
//! dark / light fill, 1 px translucent hairline border, rounded corners, no
//! blur and no shadow:
//!
//! * **Normal mode** — a header with the app icon, its name and the window
//!   count, followed by up to four window rows (rounded thumbnail frame +
//!   bold title, with a muted "Minimized" status line only on minimized rows
//!   of a mixed list). Width [`PREVIEW_W`] (288 logical).
//! * **Compact mode** — when every window of the app is minimized, a small
//!   card with the app icon, its name and the window count, and no rows at
//!   all (204 x 58 logical).
//!
//! Geometry is authored in logical pixels and mapped to physical pixels
//! through `scale`. [`layout`] is the single source of truth for the panel
//! size and the row hit rectangles: [`paint_dock_preview`] draws exactly those
//! rectangles and returns them, and [`hit_row`] tests them.

use std::sync::Arc;

use tiny_skia::{
    BlendMode, FillRule, FilterQuality, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform,
};

use crate::color::Rgba;
use crate::gfx::canvas::{fill_rrect, gradient_paint, rrect_path, solid_paint, stroke_rrect};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::theme::Theme;

/// Logical width of the normal preview panel.
pub const PREVIEW_W: f32 = 288.0;
/// Logical width of the compact all-minimized card.
const COMPACT_W: f32 = 204.0;
/// Logical height of the compact all-minimized card.
const COMPACT_H: f32 = 58.0;
/// Outer corner radius (logical).
const RADIUS: f32 = 12.0;
/// Inner padding between the panel edge and the header / rows (logical).
const PAD: f32 = 10.0;
/// Header strip height (logical).
const HEADER_H: f32 = 30.0;
/// Height of one window row (logical).
const ROW_H: f32 = 84.0;
/// Height of the "no open windows" placeholder line (logical).
const EMPTY_H: f32 = 44.0;
/// At most this many window rows are drawn; the header still reports the true
/// window count.
const MAX_ROWS: usize = 4;

/// Header app icon edge (logical).
const APP_ICON: f32 = 18.0;
/// Compact card app icon edge, corner radius and gap to the text column.
const COMPACT_ICON: f32 = 28.0;
const COMPACT_ICON_R: f32 = 7.0;
const COMPACT_GAP: f32 = 10.0;
/// Compact card text sizes and vertical centres from the card top (logical).
const COMPACT_NAME_PX: f32 = 12.5;
const COMPACT_COUNT_PX: f32 = 11.0;
const COMPACT_NAME_CY: f32 = 21.5;
const COMPACT_COUNT_CY: f32 = 39.0;
/// Thumbnail frame size (logical).
const THUMB_W: f32 = 120.0;
const THUMB_H: f32 = 68.0;
const THUMB_R: f32 = 6.0;
/// Row hover highlight corner radius (logical).
const ROW_R: f32 = 8.0;
/// Inset of the thumbnail / header icon from the row / panel left edge.
const ROW_INSET: f32 = 8.0;
/// Gap between the thumbnail frame and the caption column.
const COL_GAP: f32 = 10.0;
/// Right padding inside a row before the caption column ends.
const TEXT_RIGHT_PAD: f32 = 10.0;
/// Vertical centres (relative to the row top) of the two title lines and the
/// minimized-status line of a minimized row in a mixed list.
const TITLE_CY: [f32; 2] = [28.0, 45.0];
const STATUS_CY: f32 = 63.0;
const TITLE_PX: f32 = 12.5;
const STATUS_PX: f32 = 11.0;

/// One window of the hovered dock app.
pub struct PreviewWindowItem {
    pub title: String,
    /// Kept for API compatibility; the simplified preview no longer paints the
    /// long exe/subtitle path (minimized rows show a short status label).
    #[allow(dead_code)]
    pub subtitle: String,
    pub thumbnail: Option<Arc<Pixmap>>,
    /// Whether this window is currently minimized.
    pub minimized: bool,
}

/// Everything the preview panel needs for one frame.
pub struct DockPreviewData {
    pub app_name: String,
    pub app_icon: Option<Arc<Pixmap>>,
    pub windows: Vec<PreviewWindowItem>,
    pub english: bool,
}

/// True when the compact card replaces the header + window list: at least one
/// window, and every window is minimized.
fn is_compact(data: &DockPreviewData) -> bool {
    !data.windows.is_empty() && data.windows.iter().all(|w| w.minimized)
}

/// Logical panel geometry: `(width, height, row hit rects)`.
///
/// Rows are `[x0, y0, x1, y1]` in logical panel coordinates. Only the first
/// [`MAX_ROWS`] windows produce a row; an all-minimized list renders the
/// compact card and produces no rows; an empty window list still reserves one
/// placeholder line but produces no rows.
pub fn layout(data: &DockPreviewData) -> (f32, f32, Vec<[f32; 4]>) {
    if is_compact(data) {
        return (COMPACT_W, COMPACT_H, Vec::new());
    }
    let shown = data.windows.len().min(MAX_ROWS);
    let body_h = if data.windows.is_empty() {
        EMPTY_H
    } else {
        shown as f32 * ROW_H
    };
    let h = PAD * 2.0 + HEADER_H + body_h;
    let x0 = PAD;
    let x1 = PREVIEW_W - PAD;
    let top = PAD + HEADER_H;
    let mut rows = Vec::with_capacity(shown);
    for i in 0..shown {
        let y0 = top + i as f32 * ROW_H;
        rows.push([x0, y0, x1, y0 + ROW_H]);
    }
    (PREVIEW_W, h, rows)
}

/// Index of the row containing logical point `(lx, ly)`, if any.
///
/// Bounds are inclusive (`x0 <= lx <= x1`, `y0 <= ly <= y1`), matching the
/// preview hit-testing in the app; a point on the shared edge between two
/// rows therefore resolves to the earlier row.
pub fn hit_row(rows: &[[f32; 4]], lx: f32, ly: f32) -> Option<usize> {
    rows.iter()
        .position(|r| (r[0]..=r[2]).contains(&lx) && (r[1]..=r[3]).contains(&ly))
}

/// Surface and ink colours for one frame, shared by both panel modes.
struct Palette {
    bg: Rgba,
    border: Rgba,
    ink: Rgba,
    ink2: Rgba,
    count: Rgba,
    hover_bg: Rgba,
    icon_tile: Rgba,
    icon_ph: Rgba,
    thumb_top: Rgba,
    thumb_bot: Rgba,
    thumb_icon: Rgba,
    frame_line: Rgba,
}

impl Palette {
    fn from_theme(theme: &Theme) -> Self {
        if theme.is_dark() {
            Self {
                bg: Rgba::hex(0x26262B, 1.0),
                border: Rgba::new(1.0, 1.0, 1.0, 0.10),
                ink: Rgba::hex(0xF2F3F5, 1.0),
                ink2: Rgba::new(1.0, 1.0, 1.0, 0.58),
                count: Rgba::new(1.0, 1.0, 1.0, 0.46),
                hover_bg: Rgba::new(1.0, 1.0, 1.0, 0.085),
                icon_tile: Rgba::new(1.0, 1.0, 1.0, 0.09),
                icon_ph: Rgba::new(1.0, 1.0, 1.0, 0.62),
                thumb_top: Rgba::hex(0x34353C, 1.0),
                thumb_bot: Rgba::hex(0x2B2C32, 1.0),
                thumb_icon: Rgba::new(1.0, 1.0, 1.0, 0.28),
                frame_line: Rgba::new(1.0, 1.0, 1.0, 0.09),
            }
        } else {
            Self {
                bg: Rgba::hex(0xFBFBFD, 1.0),
                border: Rgba::new(0.0, 0.0, 0.0, 0.10),
                ink: Rgba::hex(0x1B1D22, 1.0),
                ink2: Rgba::hex(0x5F6672, 1.0),
                count: Rgba::hex(0x6A707C, 1.0),
                hover_bg: Rgba::hex(0x1B1D22, 0.065),
                icon_tile: Rgba::hex(0x1B1D22, 0.06),
                icon_ph: Rgba::hex(0x4A505C, 0.85),
                thumb_top: Rgba::hex(0xF3F4F7, 1.0),
                thumb_bot: Rgba::hex(0xE9EBF0, 1.0),
                thumb_icon: Rgba::hex(0x1B1D22, 0.28),
                frame_line: Rgba::new(0.0, 0.0, 0.0, 0.09),
            }
        }
    }
}

/// Paints the preview panel into `pix` and returns the row hit rectangles
/// (identical to [`layout`]).
///
/// `pix` is cleared to transparent first and should be sized to the logical
/// panel size times `scale`; drawing happens at the pixmap origin. `hover` is
/// the index of the highlighted row (in row-rect order).
pub fn paint_dock_preview(
    pix: &mut Pixmap,
    data: &DockPreviewData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<usize>,
) -> Vec<[f32; 4]> {
    let (w, h, rows) = layout(data);
    if pix.width() == 0 || pix.height() == 0 || !scale.is_finite() || scale <= 0.0 {
        return rows;
    }
    pix.data_mut().fill(0);

    let xf = Transform::from_row(scale, 0.0, 0.0, scale, 0.0, 0.0);
    let pal = Palette::from_theme(theme);

    // ---- panel surface -------------------------------------------------------
    fill_rrect(pix, 0.0, 0.0, w, h, RADIUS, &solid_paint(pal.bg), xf);
    stroke_rrect(
        pix,
        0.5,
        0.5,
        w - 1.0,
        h - 1.0,
        RADIUS - 0.5,
        1.0,
        &solid_paint(pal.border),
        xf,
    );

    // ---- compact all-minimized card -----------------------------------------
    if is_compact(data) {
        paint_compact_card(pix, data, text, scale, xf, &pal);
        return rows;
    }

    // ---- header --------------------------------------------------------------
    let header_cy = PAD + HEADER_H * 0.5;
    let icon_x = PAD + ROW_INSET;
    let icon_y = header_cy - APP_ICON * 0.5;
    match data.app_icon.as_deref() {
        Some(icon) if icon.width() > 0 && icon.height() > 0 => {
            // Application icons are shown whole (contain) and clipped to a
            // rounded square.
            draw_image_rounded(
                pix,
                icon,
                icon_x,
                icon_y,
                APP_ICON,
                APP_ICON,
                4.0,
                Fit::Contain,
                scale,
            );
        }
        _ => {
            fill_rrect(
                pix,
                icon_x,
                icon_y,
                APP_ICON,
                APP_ICON,
                4.0,
                &solid_paint(pal.icon_tile),
                xf,
            );
            ui_icons::draw(
                pix,
                UiIcon::AppWindow,
                icon_x + APP_ICON * 0.5,
                icon_y + APP_ICON * 0.5,
                12.0,
                pal.icon_ph,
                xf,
            );
        }
    }

    // Window count: small, right-aligned in the header.
    let count = count_label(data.windows.len(), data.english);
    let count_px = 11.0 * scale;
    let count_w = text.width(&count, FontId::Regular, count_px);
    let count_right = (w - PAD - ROW_INSET) * scale;
    let count_base = text.baseline_center(FontId::Regular, count_px, header_cy * scale);
    text.draw_fade(
        pix,
        &count,
        count_right - count_w,
        count_base,
        FontId::Regular,
        count_px,
        pal.count,
        1.0,
    );

    // App name: bold, ellipsised so it can never reach the count label.
    let name_x = icon_x + APP_ICON + 8.0;
    let name_max = count_right - COL_GAP * scale - name_x * scale;
    if name_max > 0.0 {
        let name_px = 13.0 * scale;
        let name = ellipsize(text, &data.app_name, FontId::Bold, name_px, name_max);
        let name_base = text.baseline_center(FontId::Bold, name_px, header_cy * scale);
        text.draw_fade(
            pix,
            &name,
            name_x * scale,
            name_base,
            FontId::Bold,
            name_px,
            pal.ink,
            1.0,
        );
    }

    // ---- empty state ---------------------------------------------------------
    if data.windows.is_empty() {
        let label = if data.english {
            "No open windows"
        } else {
            "没有打开的窗口"
        };
        let px = 12.0 * scale;
        let tw = text.width(label, FontId::Regular, px);
        let base = text.baseline_center(
            FontId::Regular,
            px,
            (PAD + HEADER_H + EMPTY_H * 0.5) * scale,
        );
        text.draw_fade(
            pix,
            label,
            w * 0.5 * scale - tw * 0.5,
            base,
            FontId::Regular,
            px,
            pal.ink2,
            1.0,
        );
        return rows;
    }

    // ---- window rows ---------------------------------------------------------
    let col_x = PAD + ROW_INSET + THUMB_W + COL_GAP;
    let text_max_w = ((w - PAD - TEXT_RIGHT_PAD - col_x) * scale).max(1.0);
    let thumb_stops = [(0.0, pal.thumb_top), (1.0, pal.thumb_bot)];
    let title_px = TITLE_PX * scale;
    let status_px = STATUS_PX * scale;
    let status_label = if data.english {
        "Minimized"
    } else {
        "已最小化"
    };

    for (i, (item, &row)) in data
        .windows
        .iter()
        .take(MAX_ROWS)
        .zip(rows.iter())
        .enumerate()
    {
        let (rx0, ry0, rx1, ry1) = (row[0], row[1], row[2], row[3]);

        if hover == Some(i) {
            fill_rrect(
                pix,
                rx0,
                ry0,
                rx1 - rx0,
                ry1 - ry0,
                ROW_R,
                &solid_paint(pal.hover_bg),
                xf,
            );
        }

        // Thumbnail frame: soft gradient placeholder behind the image so
        // transparent screenshots still read as a framed tile.
        let tx = rx0 + ROW_INSET;
        let ty = ry0 + (ROW_H - THUMB_H) * 0.5;
        if let Some(paint) = gradient_paint(tx, ty, tx + THUMB_W, ty + THUMB_H, &thumb_stops) {
            fill_rrect(pix, tx, ty, THUMB_W, THUMB_H, THUMB_R, &paint, xf);
        } else {
            fill_rrect(
                pix,
                tx,
                ty,
                THUMB_W,
                THUMB_H,
                THUMB_R,
                &solid_paint(pal.thumb_top),
                xf,
            );
        }
        match item.thumbnail.as_deref() {
            Some(thumb) if thumb.width() > 0 && thumb.height() > 0 => {
                // Centre-cropped cover fit inside the rounded frame.
                draw_image_rounded(
                    pix,
                    thumb,
                    tx,
                    ty,
                    THUMB_W,
                    THUMB_H,
                    THUMB_R,
                    Fit::Cover,
                    scale,
                );
            }
            _ => {
                ui_icons::draw(
                    pix,
                    UiIcon::AppWindow,
                    tx + THUMB_W * 0.5,
                    ty + THUMB_H * 0.5,
                    24.0,
                    pal.thumb_icon,
                    xf,
                );
            }
        }
        stroke_rrect(
            pix,
            tx + 0.5,
            ty + 0.5,
            THUMB_W - 1.0,
            THUMB_H - 1.0,
            THUMB_R - 0.5,
            1.0,
            &solid_paint(pal.frame_line),
            xf,
        );

        // Caption column: up to two bold title lines, ellipsised to the column
        // width. Open windows keep only the title (vertically centred); a
        // minimized row in a mixed list also gets a small muted status label.
        let lines: Vec<String> =
            wrap_title_lines(text, &item.title, FontId::Bold, title_px, text_max_w)
                .into_iter()
                .take(2)
                .collect();
        let title_cys: [f32; 2] = if item.minimized {
            TITLE_CY
        } else if lines.len() <= 1 {
            [ROW_H * 0.5, ROW_H * 0.5]
        } else {
            [ROW_H * 0.5 - 8.5, ROW_H * 0.5 + 8.5]
        };
        for (li, line) in lines.iter().enumerate() {
            let base =
                text.baseline_center(FontId::Bold, title_px, (ry0 + title_cys[li]) * scale);
            text.draw_fade(
                pix,
                line,
                col_x * scale,
                base,
                FontId::Bold,
                title_px,
                pal.ink,
                1.0,
            );
        }
        if item.minimized {
            let label = ellipsize(text, status_label, FontId::Regular, status_px, text_max_w);
            if !label.is_empty() {
                let base = text.baseline_center(
                    FontId::Regular,
                    status_px,
                    (ry0 + STATUS_CY) * scale,
                );
                text.draw_fade(
                    pix,
                    &label,
                    col_x * scale,
                    base,
                    FontId::Regular,
                    status_px,
                    pal.ink2,
                    1.0,
                );
            }
        }
    }

    rows
}

/// Paints the content of the compact all-minimized card: a rounded 28 x 28 app
/// icon on the left, the bold ellipsised app name and the muted window count
/// stacked on the right. The card surface itself is already painted.
fn paint_compact_card(
    pix: &mut Pixmap,
    data: &DockPreviewData,
    text: &mut TextSystem,
    scale: f32,
    xf: Transform,
    pal: &Palette,
) {
    let icon_x = PAD;
    let icon_y = (COMPACT_H - COMPACT_ICON) * 0.5;
    match data.app_icon.as_deref() {
        Some(icon) if icon.width() > 0 && icon.height() > 0 => {
            draw_image_rounded(
                pix,
                icon,
                icon_x,
                icon_y,
                COMPACT_ICON,
                COMPACT_ICON,
                COMPACT_ICON_R,
                Fit::Contain,
                scale,
            );
        }
        _ => {
            fill_rrect(
                pix,
                icon_x,
                icon_y,
                COMPACT_ICON,
                COMPACT_ICON,
                COMPACT_ICON_R,
                &solid_paint(pal.icon_tile),
                xf,
            );
            ui_icons::draw(
                pix,
                UiIcon::AppWindow,
                icon_x + COMPACT_ICON * 0.5,
                icon_y + COMPACT_ICON * 0.5,
                18.0,
                pal.icon_ph,
                xf,
            );
        }
    }

    let text_x = icon_x + COMPACT_ICON + COMPACT_GAP;
    let text_max = ((COMPACT_W - PAD - text_x) * scale).max(1.0);

    let name_px = COMPACT_NAME_PX * scale;
    let name = ellipsize(text, &data.app_name, FontId::Bold, name_px, text_max);
    if !name.is_empty() {
        let name_base =
            text.baseline_center(FontId::Bold, name_px, COMPACT_NAME_CY * scale);
        text.draw_fade(
            pix,
            &name,
            text_x * scale,
            name_base,
            FontId::Bold,
            name_px,
            pal.ink,
            1.0,
        );
    }

    let count_px = COMPACT_COUNT_PX * scale;
    let count_raw = count_label(data.windows.len(), data.english);
    let count = ellipsize(text, &count_raw, FontId::Regular, count_px, text_max);
    if !count.is_empty() {
        let count_base =
            text.baseline_center(FontId::Regular, count_px, COMPACT_COUNT_CY * scale);
        text.draw_fade(
            pix,
            &count,
            text_x * scale,
            count_base,
            FontId::Regular,
            count_px,
            pal.count,
            1.0,
        );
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

/// Truncates `s` to a single line that fits `max_w` physical pixels, adding an
/// ellipsis when needed. Newlines end the line.
fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    let raw = s.split(['\n', '\r']).next().unwrap_or("");
    if raw.is_empty() {
        return String::new();
    }
    if text.width(raw, font, px) <= max_w {
        return raw.to_string();
    }
    let ell = text.width("…", font, px);
    let mut out = String::new();
    let mut w = 0.0f32;
    for ch in raw.chars() {
        let mut buf = [0u8; 4];
        let cw = text.width(ch.encode_utf8(&mut buf), font, px);
        if w + cw + ell > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Lays out `s` as at most two lines fitting `max_w` physical pixels each.
///
/// The first line breaks at a newline, after CJK characters or at spaces /
/// hyphens when possible; the second line takes the remainder and is
/// ellipsised if more text follows. Every returned line fits `max_w` (unless a
/// single glyph is wider than the whole column, in which case the line is
/// just `…`).
fn wrap_title_lines(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    if len == 0 || max_w <= 0.0 {
        return Vec::new();
    }
    let char_w = |text: &mut TextSystem, c: char| -> f32 {
        let mut buf = [0u8; 4];
        text.width(c.encode_utf8(&mut buf), font, px)
    };

    // ---- line 1 --------------------------------------------------------------
    let mut i = 0usize;
    while i < len && (chars[i] == '\n' || chars[i] == '\r') {
        i += 1;
    }
    if i >= len {
        return Vec::new();
    }
    let mut line1 = String::new();
    let mut w = 0.0f32;
    let mut last_break: Option<usize> = None; // char index where the line may end
    while i < len {
        let ch = chars[i];
        if ch == '\n' || ch == '\r' {
            break;
        }
        let cw = char_w(text, ch);
        if !line1.is_empty() && w + cw > max_w {
            break;
        }
        line1.push(ch);
        w += cw;
        i += 1;
        if ((ch == ' ' || ch == '-') && i < len && chars[i] != ' ') || is_cjk(ch) {
            last_break = Some(i);
        }
    }
    if i >= len {
        while line1.ends_with(' ') {
            line1.pop();
        }
        return vec![line1];
    }
    let explicit_newline = chars[i] == '\n' || chars[i] == '\r';
    if !explicit_newline {
        if let Some(b) = last_break {
            if b > 0 && b < i {
                // Move the trailing word fragment to the second line.
                i = b;
                line1 = chars[..i].iter().collect();
            }
        }
    }
    while line1.ends_with(' ') {
        line1.pop();
    }
    let mut out = vec![line1];

    // Skip the newline / separator / leading spaces before line 2.
    while i < len && (chars[i] == '\n' || chars[i] == '\r' || chars[i] == ' ') {
        i += 1;
    }
    if i >= len {
        return out;
    }

    // ---- line 2 (ellipsised when the remainder does not fit) -----------------
    let ell = char_w(text, '…');
    let mut line2 = String::new();
    let mut w2 = 0.0f32;
    let mut j = i;
    while j < len {
        let ch = chars[j];
        if ch == '\n' || ch == '\r' {
            break;
        }
        let cw = char_w(text, ch);
        let reserve = if line2.is_empty() { 0.0 } else { ell };
        if w2 + cw + reserve > max_w {
            break;
        }
        line2.push(ch);
        w2 += cw;
        j += 1;
    }
    let mut more = false;
    for &c in &chars[j..] {
        if c != '\n' && c != '\r' && c != ' ' {
            more = true;
            break;
        }
    }
    if more {
        while line2.ends_with(' ') {
            line2.pop();
        }
        line2.push('…');
    }
    if line2.is_empty() {
        line2.push('…');
    }
    out.push(line2);
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x2FA1F)
}

/// How a bitmap is fitted into a rounded frame.
#[derive(Clone, Copy)]
enum Fit {
    /// Fill the frame, centre-cropping the overflow.
    Cover,
    /// Show the whole bitmap centred, preserving aspect ratio.
    Contain,
}

/// Draws `src` into the logical rect `(x, y, w, h)` clipped to a rounded
/// rectangle, preserving aspect ratio. Implemented on a scratch pixmap with
/// a `Pattern` shader and a `DestinationIn` rounded-rect mask, then composited
/// over `dst` with source-over blending.
#[allow(clippy::too_many_arguments)]
fn draw_image_rounded(
    dst: &mut Pixmap,
    src: &Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    fit: Fit,
    scale: f32,
) {
    if src.width() == 0 || src.height() == 0 || w <= 0.0 || h <= 0.0 || scale <= 0.0 {
        return;
    }
    let pw = (w * scale).round().max(1.0) as u32;
    let ph = (h * scale).round().max(1.0) as u32;
    let ox = (x * scale).round() as i32;
    let oy = (y * scale).round() as i32;
    let Some(mut tmp) = Pixmap::new(pw, ph) else {
        return;
    };
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let (dw, dh) = (pw as f32, ph as f32);
    let k = match fit {
        Fit::Cover => (dw / sw).max(dh / sh),
        Fit::Contain => (dw / sw).min(dh / sh),
    };
    let px = (dw - sw * k) * 0.5;
    let py = (dh - sh * k) * 0.5;
    let map = Transform::from_row(k, 0.0, 0.0, k, px, py);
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
    if let Some(r) = Rect::from_xywh(0.0, 0.0, dw, dh) {
        tmp.fill_rect(r, &paint, Transform::identity(), None);
    }
    let mut mask = Paint {
        anti_alias: true,
        blend_mode: BlendMode::DestinationIn,
        ..Default::default()
    };
    mask.set_color(tiny_skia::Color::WHITE);
    let rad = (radius * scale).min(dw.min(dh) * 0.5);
    if let Some(path) = rrect_path(0.0, 0.0, dw, dh, rad) {
        tmp.fill_path(&path, &mask, FillRule::Winding, Transform::identity(), None);
    }
    composite_at(dst, &tmp, ox, oy);
}

/// Composites a premultiplied RGBA pixmap over `dst` at `(dx, dy)`.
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
                    d[di + k] = (s[si + k] as u32 + (d[di + k] as u32 * inv + 127) / 255)
                        .min(255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::config::{Settings, ThemeMode};
    use crate::theme::ThemeAnim;

    fn theme_of(dark: bool) -> Theme {
        let s = Settings {
            theme: if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            ..Settings::default()
        };
        ThemeAnim::new(&s, false).theme.clone()
    }

    fn sample(n: usize) -> DockPreviewData {
        DockPreviewData {
            app_name: "Glass Notes".to_string(),
            app_icon: None,
            windows: (0..n)
                .map(|i| PreviewWindowItem {
                    title: format!("Window {i}"),
                    subtitle: format!("Document {i}"),
                    thumbnail: None,
                    minimized: false,
                })
                .collect(),
            english: false,
        }
    }

    fn minimized_sample(n: usize) -> DockPreviewData {
        let mut data = sample(n);
        for w in &mut data.windows {
            w.minimized = true;
        }
        data
    }

    /// Premultiplied RGBA bytes of pixel `(x, y)`.
    fn px(pix: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * pix.width() as usize + x as usize) * 4;
        let d = pix.data();
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    /// Sum of RGB bytes inside logical rect `r` (scale 1).
    fn sum_rgb(pix: &Pixmap, r: [f32; 4]) -> u64 {
        let pw = pix.width() as usize;
        let ph = pix.height() as usize;
        let x0 = (r[0].floor().max(0.0) as usize).min(pw);
        let y0 = (r[1].floor().max(0.0) as usize).min(ph);
        let x1 = (r[2].ceil().max(0.0) as usize).min(pw);
        let y1 = (r[3].ceil().max(0.0) as usize).min(ph);
        let data = pix.data();
        let mut sum = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * pw + x) * 4;
                sum += data[i] as u64 + data[i + 1] as u64 + data[i + 2] as u64;
            }
        }
        sum
    }

    /// Number of opaque pixels whose RGB differs noticeably from `bg`.
    fn ink_pixels(pix: &Pixmap, bg: [u8; 3]) -> usize {
        let mut n = 0usize;
        for p in pix.data().as_chunks::<4>().0 {
            if p[3] > 128 {
                let d = p[0].abs_diff(bg[0]) as u32
                    + p[1].abs_diff(bg[1]) as u32
                    + p[2].abs_diff(bg[2]) as u32;
                if d > 30 {
                    n += 1;
                }
            }
        }
        n
    }

    fn assert_corners_clear(pix: &Pixmap, label: &str) {
        let (w, h) = (pix.width(), pix.height());
        for (x, y) in [(0u32, 0u32), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(
                px(pix, x, y)[3],
                0,
                "{label}: corner ({x},{y}) must stay clear"
            );
        }
    }

    fn mixed(open_subtitle: &str) -> DockPreviewData {
        DockPreviewData {
            app_name: "Notes".to_string(),
            app_icon: None,
            windows: vec![
                PreviewWindowItem {
                    title: "Draft".to_string(),
                    subtitle: "notepad.exe".to_string(),
                    thumbnail: None,
                    minimized: true,
                },
                PreviewWindowItem {
                    title: "Open".to_string(),
                    subtitle: open_subtitle.to_string(),
                    thumbnail: None,
                    minimized: false,
                },
            ],
            english: true,
        }
    }

    #[test]
    fn layout_rows_and_hit_testing() {
        // Normal-mode geometry stays narrow and compact. Assert on runtime
        // values derived from `layout` so the bounds are actually exercised.
        let (w1, h1, rows1) = layout(&sample(1));
        assert_eq!(rows1.len(), 1);
        assert_eq!(w1, PREVIEW_W);
        assert!(w1 <= 290.0, "normal preview width {w1} must stay narrow");
        let row_h = h1 - PAD * 2.0 - HEADER_H;
        assert_eq!(row_h, ROW_H);
        assert!(row_h <= 92.0, "row height {row_h} must stay compact");
        assert!(THUMB_W < w1, "thumbnail must fit the panel width");
        assert!(THUMB_H < row_h, "thumbnail must fit the row height");

        let (w, h, rows) = layout(&sample(0));
        assert_eq!(w, PREVIEW_W);
        assert!(rows.is_empty());
        assert_eq!(h, PAD * 2.0 + HEADER_H + EMPTY_H);

        for n in 1..=6usize {
            let (w, h, rows) = layout(&sample(n));
            assert_eq!(w, PREVIEW_W);
            assert_eq!(rows.len(), n.min(MAX_ROWS));
            assert_eq!(h, PAD * 2.0 + HEADER_H + rows.len() as f32 * ROW_H);
            let mut prev_bottom = PAD + HEADER_H - 0.001;
            for r in &rows {
                assert!(r[0] >= 0.0 && r[2] <= w && r[1] >= prev_bottom && r[3] <= h);
                assert!(r[2] > r[0] && r[3] > r[1]);
                prev_bottom = r[3];
            }
            for (i, r) in rows.iter().enumerate() {
                let cx = (r[0] + r[2]) * 0.5;
                let cy = (r[1] + r[3]) * 0.5;
                assert_eq!(hit_row(&rows, cx, cy), Some(i));
            }
            assert_eq!(hit_row(&rows, 40.0, PAD + 4.0), None, "header is not a row");
            assert_eq!(hit_row(&rows, 2.0, rows[0][1] + 4.0), None, "left of rows");
            assert_eq!(hit_row(&rows, w + 4.0, rows[0][1] + 4.0), None, "right of rows");
            assert_eq!(hit_row(&rows, 40.0, h + 4.0), None, "below the panel");
        }

        // More than four windows: the panel stops growing and only the visible
        // rows are hit-testable.
        let (_, h4, r4) = layout(&sample(4));
        let (_, h9, r9) = layout(&sample(9));
        assert_eq!(h4, h9);
        assert_eq!(r4, r9);
        assert_eq!(r9.len(), 4);

        // Bounds are inclusive, so a shared boundary resolves to the earlier
        // row; just inside the next row hits that row.
        assert_eq!(hit_row(&r4, 40.0, r4[1][1]), Some(0));
        assert_eq!(hit_row(&r4, 40.0, r4[1][1] + 0.01), Some(1));
        assert_eq!(hit_row(&r4, r4[0][2], r4[0][1]), Some(0));
    }

    #[test]
    fn all_minimized_uses_compact_card() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let theme = theme_of(dark);
            let bg = if dark {
                [0x26u8, 0x26, 0x2B]
            } else {
                [0xFBu8, 0xFB, 0xFD]
            };
            for n in 1..=5usize {
                let data = minimized_sample(n);
                let (w, h, rows) = layout(&data);
                assert!(w < 220.0, "compact width {w} must stay narrow");
                assert_eq!(w, COMPACT_W);
                assert_eq!(h, COMPACT_H);
                assert!(h <= 60.0, "compact height {h} must stay small");
                assert!(rows.is_empty(), "compact card has no rows");
                assert_eq!(hit_row(&rows, w * 0.5, h * 0.5), None);

                let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
                let out = paint_dock_preview(&mut pix, &data, &theme, &mut ts, 1.0, Some(0));
                assert!(out.is_empty());
                assert_corners_clear(&pix, "compact");
                // Interior opaque and carrying icon + text content.
                assert_eq!(px(&pix, w as u32 / 2, h as u32 / 2)[3], 255);
                assert!(
                    ink_pixels(&pix, bg) > 80,
                    "compact card should paint its icon and text (dark={dark}, n={n})"
                );
                // The card surface follows the dark / light palette.
                let body = px(&pix, w as u32 / 2, 4);
                for k in 0..3 {
                    assert!(
                        body[k].abs_diff(bg[k]) <= 2,
                        "body {body:?} should match theme bg {bg:?}"
                    );
                }

                // Scaling keeps the corners clear as well.
                let s = 1.5f32;
                let mut big =
                    Pixmap::new((w * s).ceil() as u32, (h * s).ceil() as u32).unwrap();
                let out = paint_dock_preview(&mut big, &data, &theme, &mut ts, s, None);
                assert!(out.is_empty());
                assert_corners_clear(&big, "compact scaled");
                assert_eq!(px(&big, big.width() / 2, big.height() / 2)[3], 255);
            }
        }
    }

    #[test]
    fn compact_card_accepts_icon_and_long_name() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let mut icon = Pixmap::new(64, 64).unwrap();
        for p in icon.data_mut().as_chunks_mut::<4>().0.iter_mut() {
            *p = [220, 60, 60, 255];
        }
        let mut data = minimized_sample(2);
        data.app_name = "An extremely long application name ".repeat(8);
        data.app_icon = Some(Arc::new(icon));
        data.english = true;

        let (w, h, rows) = layout(&data);
        assert_eq!((w, h), (COMPACT_W, COMPACT_H));
        assert!(rows.is_empty());

        // The name is ellipsised to the compact text column.
        let name_max = COMPACT_W - PAD - (PAD + COMPACT_ICON + COMPACT_GAP);
        let name = ellipsize(&mut ts, &data.app_name, FontId::Bold, COMPACT_NAME_PX, name_max);
        assert!(name.ends_with('…'), "long name should be ellipsised: {name}");
        assert!(name.chars().count() < data.app_name.chars().count());
        assert!(ts.width(&name, FontId::Bold, COMPACT_NAME_PX) <= name_max + 0.5);

        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let theme = theme_of(true);
            let mut pix =
                Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &data, &theme, &mut ts, scale, Some(0));
            assert!(out.is_empty());
            assert_corners_clear(&pix, "compact icon");
        }

        // The 28 x 28 icon is painted at the left of the card.
        let theme = theme_of(true);
        let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
        paint_dock_preview(&mut pix, &data, &theme, &mut ts, 1.0, None);
        let c = px(&pix, (PAD + COMPACT_ICON * 0.5) as u32, (h * 0.5) as u32);
        assert!(
            c[0] > 180 && c[1] < 100 && c[3] == 255,
            "compact icon should paint red at the card left: {c:?}"
        );
    }

    #[test]
    fn mixed_minimized_and_open_rows() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let data = mixed("notepad.exe");
        let (w, h, rows) = layout(&data);
        assert_eq!(w, PREVIEW_W);
        assert!(w <= 290.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(h, PAD * 2.0 + HEADER_H + 2.0 * ROW_H);
        assert_eq!(hit_row(&rows, 40.0, rows[0][1] + 30.0), Some(0));
        assert_eq!(hit_row(&rows, 40.0, rows[1][1] + 30.0), Some(1));

        for dark in [true, false] {
            let theme = theme_of(dark);
            let mut plain = Pixmap::new(w as u32, h as u32).unwrap();
            let out = paint_dock_preview(&mut plain, &data, &theme, &mut ts, 1.0, None);
            assert_eq!(out, rows);
            assert_corners_clear(&plain, "mixed");

            // Hover highlights only the hovered row.
            let mut hov = Pixmap::new(w as u32, h as u32).unwrap();
            paint_dock_preview(&mut hov, &data, &theme, &mut ts, 1.0, Some(1));
            if dark {
                assert!(sum_rgb(&hov, rows[1]) > sum_rgb(&plain, rows[1]));
            } else {
                assert!(sum_rgb(&hov, rows[1]) < sum_rgb(&plain, rows[1]));
            }
            assert_eq!(sum_rgb(&hov, rows[0]), sum_rgb(&plain, rows[0]));

            // The open row must not paint its exe / subtitle line: changing the
            // subtitle leaves every pixel untouched.
            let alt = mixed(r"C:\Windows\System32\notepad.exe -- a very long path");
            let mut alt_pix = Pixmap::new(w as u32, h as u32).unwrap();
            paint_dock_preview(&mut alt_pix, &alt, &theme, &mut ts, 1.0, None);
            assert_eq!(
                plain.data(),
                alt_pix.data(),
                "open rows must not draw the subtitle (dark={dark})"
            );

            // The minimized row does show the muted status label: the same
            // window marked open paints differently.
            let mut open_first = mixed("notepad.exe");
            open_first.windows[0].minimized = false;
            let mut open_pix = Pixmap::new(w as u32, h as u32).unwrap();
            paint_dock_preview(&mut open_pix, &open_first, &theme, &mut ts, 1.0, None);
            assert_ne!(
                sum_rgb(&plain, rows[0]),
                sum_rgb(&open_pix, rows[0]),
                "minimized row should paint its status label (dark={dark})"
            );
        }
    }

    #[test]
    fn single_open_window_is_narrow_and_compact() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let mut thumb = Pixmap::new(160, 90).unwrap();
        for p in thumb.data_mut().as_chunks_mut::<4>().0.iter_mut() {
            *p = [40, 180, 90, 255];
        }
        let data = DockPreviewData {
            app_name: "Photos".to_string(),
            app_icon: Some(Arc::new(thumb.clone())),
            windows: vec![PreviewWindowItem {
                title: "Holiday.png".to_string(),
                subtitle: "Pictures".to_string(),
                thumbnail: Some(Arc::new(thumb)),
                minimized: false,
            }],
            english: true,
        };
        let (w, h, rows) = layout(&data);
        assert_eq!(w, PREVIEW_W);
        assert!(w <= 290.0);
        assert_eq!(rows.len(), 1);
        assert_eq!(h, PAD * 2.0 + HEADER_H + ROW_H);

        for dark in [true, false] {
            let theme = theme_of(dark);
            let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &data, &theme, &mut ts, 1.0, Some(0));
            assert_eq!(out, rows);
            assert_corners_clear(&pix, "single open");
            assert_eq!(px(&pix, (w * 0.5) as u32, 20)[3], 255);

            let tx = PAD + ROW_INSET;
            let ty = rows[0][1] + (ROW_H - THUMB_H) * 0.5;
            let c = px(&pix, (tx + THUMB_W * 0.5) as u32, (ty + THUMB_H * 0.5) as u32);
            assert!(c[1] > 160 && c[3] == 255, "thumbnail should paint: {c:?}");

            // Scaled rendering matches layout and keeps the corners clear.
            let s = 1.5f32;
            let mut big = Pixmap::new((w * s).ceil() as u32, (h * s).ceil() as u32).unwrap();
            let out = paint_dock_preview(&mut big, &data, &theme, &mut ts, s, Some(0));
            assert_eq!(out, rows);
            assert_corners_clear(&big, "single open scaled");
        }
    }

    #[test]
    fn oversized_text_never_panics_or_overflows() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let theme = theme_of(true);
        let long_title = format!("{} tail", "超长窗口标题 with a long English tail ".repeat(16));
        let data = DockPreviewData {
            app_name: "An extremely long application name ".repeat(8),
            app_icon: None,
            windows: vec![PreviewWindowItem {
                title: long_title.clone(),
                subtitle: "副标题 subtitle ".repeat(40),
                thumbnail: None,
                minimized: false,
            }],
            english: true,
        };
        let (w, h, rows) = layout(&data);
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let mut pix =
                Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &data, &theme, &mut ts, scale, None);
            assert_eq!(out, rows);
            assert_eq!(px(&pix, 0, 0)[3], 0);
        }
        let max_w = w - PAD - TEXT_RIGHT_PAD - (PAD + ROW_INSET + THUMB_W + COL_GAP);
        assert_eq!(max_w, 120.0);
        let lines = wrap_title_lines(&mut ts, &long_title, FontId::Bold, TITLE_PX, max_w);
        assert!(!lines.is_empty() && lines.len() <= 2, "{} lines", lines.len());
        for line in &lines {
            assert!(
                ts.width(line, FontId::Bold, TITLE_PX) <= max_w + 0.5,
                "title line wider than the column: {line}"
            );
        }
        let app = ellipsize(&mut ts, &data.app_name, FontId::Bold, 13.0, 120.0);
        assert!(ts.width(&app, FontId::Bold, 13.0) <= 120.5, "app name overflows: {app}");

        // A minimized window in a mixed list keeps the same bounds with the
        // extra status label (a single minimized window would be compact).
        let mixed_data = mixed(&long_title);
        let (mw, mh, mrows) = layout(&mixed_data);
        assert_eq!(mrows.len(), 2);
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let mut pix =
                Pixmap::new((mw * scale).ceil() as u32, (mh * scale).ceil() as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &mixed_data, &theme, &mut ts, scale, Some(0));
            assert_eq!(out, mrows);
            assert_eq!(px(&pix, 0, 0)[3], 0);
        }
    }

    #[test]
    fn paints_interior_with_clear_corners() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let theme = theme_of(dark);

            // Empty state: header + one placeholder line, no rows.
            let empty = sample(0);
            let (w, h, rows) = layout(&empty);
            let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &empty, &theme, &mut ts, 1.0, None);
            assert!(rows.is_empty() && out.is_empty());
            assert!(px(&pix, 12, (PAD + HEADER_H + EMPTY_H * 0.5) as u32)[3] > 200);
            assert_corners_clear(&pix, "empty");

            // Two windows: a red|blue 2:1 thumbnail is centre-cropped (cover)
            // into the 120x68 frame; the second row uses the placeholder.
            let mut thumb = Pixmap::new(200, 100).unwrap();
            for (i, p) in thumb.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *p = if i % 200 < 100 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
            }
            let data = DockPreviewData {
                app_name: "Photos".to_string(),
                app_icon: Some(Arc::new(thumb.clone())),
                windows: vec![
                    PreviewWindowItem {
                        title: "Holiday.png".to_string(),
                        subtitle: "Pictures".to_string(),
                        thumbnail: Some(Arc::new(thumb)),
                        minimized: false,
                    },
                    PreviewWindowItem {
                        title: "Notes".to_string(),
                        subtitle: String::new(),
                        thumbnail: None,
                        minimized: false,
                    },
                ],
                english: true,
            };
            let (w, h, rows) = layout(&data);
            let mut pix = Pixmap::new(w as u32, h as u32).unwrap();
            let out = paint_dock_preview(&mut pix, &data, &theme, &mut ts, 1.0, None);
            assert_eq!(out, rows);
            assert_eq!(rows.len(), 2);
            assert_corners_clear(&pix, "two windows");
            // Panel body is opaque inside the rounded corners.
            assert_eq!(px(&pix, 160, 20)[3], 255);

            // Thumbnail: red left half and blue right half both show, and the
            // frame is filled right up to its top edge (cover, no letterbox).
            let tx = PAD + ROW_INSET;
            let ty = rows[0][1] + (ROW_H - THUMB_H) * 0.5;
            let left = px(&pix, (tx + 22.0) as u32, (ty + 3.0) as u32);
            let right = px(&pix, (tx + 92.0) as u32, (ty + THUMB_H * 0.5) as u32);
            assert!(left[0] > 180 && left[2] < 80, "left half should be red: {left:?}");
            assert!(right[2] > 180 && right[0] < 80, "right half should be blue: {right:?}");

            // Second row: placeholder frame is opaque too.
            let second = px(
                &pix,
                (tx + THUMB_W * 0.5) as u32,
                (rows[1][1] + ROW_H * 0.5) as u32,
            );
            assert_eq!(second[3], 255);

            // Scaled rendering also keeps the panel corners transparent.
            let s = 1.5f32;
            let mut big = Pixmap::new((w * s) as u32, (h * s) as u32).unwrap();
            let out = paint_dock_preview(&mut big, &data, &theme, &mut ts, s, Some(0));
            assert_eq!(out, rows);
            let (bw, bh) = (big.width(), big.height());
            assert_eq!(px(&big, 0, 0)[3], 0);
            assert_eq!(px(&big, bw - 1, 0)[3], 0);
            assert_eq!(px(&big, 0, bh - 1)[3], 0);
            assert_eq!(px(&big, bw - 1, bh - 1)[3], 0);
            assert_eq!(px(&big, bw / 2, bh / 3)[3], 255);
        }
    }

    #[test]
    fn hover_highlights_only_the_hovered_row() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let data = sample(3);
        let (w, h, rows) = layout(&data);

        let dark = theme_of(true);
        let mut plain = Pixmap::new(w as u32, h as u32).unwrap();
        let mut hov = Pixmap::new(w as u32, h as u32).unwrap();
        paint_dock_preview(&mut plain, &data, &dark, &mut ts, 1.0, None);
        let out = paint_dock_preview(&mut hov, &data, &dark, &mut ts, 1.0, Some(1));
        assert_eq!(out, rows);
        for (i, r) in rows.iter().enumerate() {
            let a = sum_rgb(&plain, *r);
            let b = sum_rgb(&hov, *r);
            if i == 1 {
                assert!(b > a + 1000, "hovered row should brighten: {a} -> {b}");
            } else {
                assert_eq!(a, b, "row {i} must not change");
            }
        }

        // Light theme: the hover wash darkens the row instead.
        let light = theme_of(false);
        let mut plain_l = Pixmap::new(w as u32, h as u32).unwrap();
        let mut hov_l = Pixmap::new(w as u32, h as u32).unwrap();
        paint_dock_preview(&mut plain_l, &data, &light, &mut ts, 1.0, None);
        paint_dock_preview(&mut hov_l, &data, &light, &mut ts, 1.0, Some(0));
        assert!(sum_rgb(&hov_l, rows[0]) < sum_rgb(&plain_l, rows[0]));
        assert_eq!(sum_rgb(&hov_l, rows[1]), sum_rgb(&plain_l, rows[1]));

        // Hover lookup agrees with the painted rows.
        assert_eq!(hit_row(&rows, 40.0, rows[0][1] + 30.0), Some(0));
        assert_eq!(hit_row(&rows, 40.0, rows[1][1] + 30.0), Some(1));

        // Out-of-range hover indices are ignored without panicking.
        let mut oob = Pixmap::new(w as u32, h as u32).unwrap();
        let out = paint_dock_preview(&mut oob, &data, &dark, &mut ts, 1.0, Some(99));
        assert_eq!(out, rows);
        assert_eq!(oob.data(), plain.data());

        // A hover index on the compact card is harmless too (no rows).
        let compact = minimized_sample(2);
        let (cw, ch, crows) = layout(&compact);
        assert!(crows.is_empty());
        let mut cpix = Pixmap::new(cw as u32, ch as u32).unwrap();
        let out = paint_dock_preview(&mut cpix, &compact, &dark, &mut ts, 1.0, Some(0));
        assert!(out.is_empty());
        assert_eq!(hit_row(&crows, cw * 0.5, ch * 0.5), None);
    }
}
