//! Dedicated desktop-widget "gallery" page for the control-center console.
//!
//! This module is self-contained: it draws only the content area of the
//! console window (right of the sidebar and below the top bar) onto the
//! console's transparent UI layer, so the caller keeps painting the sidebar,
//! caption buttons and window chrome. Like the other console pages it never
//! fills the page background — cards, text and live widget thumbnails are
//! composited over whatever the caller already drew into `pix`.
//!
//! Layout is described by one pure [`layout`] function shared by the painter
//! and [`hit_test`], so every clickable rectangle is exactly what was painted.
//!
//! Widget thumbnails and the two large previews are rendered live: a temporary
//! premultiplied RGBA pixmap is sized to the target rectangle (in physical
//! pixels), painted with [`Canvas`] + [`faces::paint_widget`] (or
//! [`dock_face::paint_docked`] for the dock bubble), and alpha-composited onto
//! the console layer with a small premultiplied-over blit helper.

#![allow(clippy::too_many_arguments)]

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, sdf_rrect, soft_shadow, solid_paint, stroke_circle,
    stroke_rrect,
};
use crate::gfx::text::{FontId, TextSystem};
use crate::render::console::{CONSOLE_H, CONSOLE_W};
use crate::render::widgets::Ui;
use crate::widgets::canvas::Canvas;
use crate::widgets::{
    dock_face, faces, Pal, WidgetContent, WidgetHit, WidgetKind, WidgetSize, WidgetWorld,
};

/// Logical rectangle `[x0, y0, x1, y1]` in window DIP coordinates.
pub type R4 = [f32; 4];

/// Number of widget kinds shown in the gallery (`WidgetKind::ALL.len()`).
pub const KINDS: usize = 14;

// ---------------------------------------------------------------------------
// Geometry (logical DIP, matching console.rs's content area)
// ---------------------------------------------------------------------------

/// Console content area: `MX0..MX1` horizontally, below the page header.
const X0: f32 = 224.0;
const X1: f32 = CONSOLE_W - 24.0;
const Y0: f32 = 100.0;
#[cfg(test)]
const Y1: f32 = 728.0;

/// Left: 2-column x 7-row widget grid.
const GRID_X1: f32 = 554.0;
const TILE_GAP: f32 = 8.0;
const TILE_W: f32 = (GRID_X1 - X0 - TILE_GAP) * 0.5;
const TILE_H: f32 = 76.0;
const TILE_RADIUS: f32 = 12.0;

/// Widget thumbnail inside each tile.
const THUMB: f32 = 54.0;
const THUMB_PAD: f32 = 11.0;
const THUMB_RADIUS: f32 = 11.0;

/// Right: selected-widget detail panel.
const PANEL_X: f32 = 574.0;
const PANEL_W: f32 = X1 - PANEL_X;
const CARD_RADIUS: f32 = 14.0;
const Y_TITLE: f32 = 110.0;
const Y_DESC: f32 = 132.0;
const Y_LABEL1: f32 = 160.0;
const Y_LABEL2: f32 = 382.0;
const Y_NOTE: f32 = 664.0;

const PREVIEW: R4 = [PANEL_X, 172.0, X1, 356.0];
const DOCK_PREVIEW: R4 = [PANEL_X, 394.0, X1, 526.0];
const ADD_BTN: R4 = [PANEL_X, 546.0, X1, 588.0];
const PIN_BTN: R4 = [PANEL_X, 600.0, X1, 642.0];

/// Dock icon size used to compute the dock-attached bubble size, and a zoom
/// factor so the small bubble reads clearly in the preview card.
const DOCK_ICON: f32 = 44.0;
const DOCK_ZOOM: f32 = 1.22;

fn contains(r: R4, x: f32, y: f32) -> bool {
    x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3]
}

fn inset_r(r: R4, d: f32) -> R4 {
    [r[0] + d, r[1] + d, r[2] - d, r[3] - d]
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GalleryHit {
    None,
    Select(usize),
    Add,
    Pin,
}

#[derive(Clone, Copy, Debug)]
pub struct GalleryLayout {
    /// Hit rectangle of each widget tile, indexed like `WidgetKind::ALL`.
    pub items: [R4; KINDS],
    pub add_btn: R4,
    pub pin_btn: R4,
    /// Desktop-style preview card of the selected widget.
    pub preview: R4,
    /// Dock-attached bubble preview (on a mock dock strip).
    pub dock_preview: R4,
}

pub fn layout() -> GalleryLayout {
    let items: [R4; KINDS] = std::array::from_fn(|i| {
        let col = i % 2;
        let row = i / 2;
        let x0 = X0 + col as f32 * (TILE_W + TILE_GAP);
        let y0 = Y0 + row as f32 * (TILE_H + TILE_GAP);
        [x0, y0, x0 + TILE_W, y0 + TILE_H]
    });
    GalleryLayout {
        items,
        add_btn: ADD_BTN,
        pin_btn: PIN_BTN,
        preview: PREVIEW,
        dock_preview: DOCK_PREVIEW,
    }
}

pub fn hit_test(g: &GalleryLayout, lx: f32, ly: f32) -> GalleryHit {
    for (i, r) in g.items.iter().enumerate() {
        if contains(*r, lx, ly) {
            return GalleryHit::Select(i);
        }
    }
    if contains(g.add_btn, lx, ly) {
        return GalleryHit::Add;
    }
    if contains(g.pin_btn, lx, ly) {
        return GalleryHit::Pin;
    }
    GalleryHit::None
}

/// Colours supplied by the console (derived from its `Ink` palette).
#[derive(Clone, Copy, Debug)]
pub struct GalleryPal {
    pub pri: Rgba,
    pub sec: Rgba,
    pub ter: Rgba,
    pub card: Rgba,
    pub card2: Rgba,
    pub border: Rgba,
    pub hover: Rgba,
    pub accent: Rgba,
    pub accent_on: Rgba,
    pub dark: bool,
}

pub struct GalleryView<'a> {
    /// Selected kind index into `WidgetKind::ALL` (0..14).
    pub sel: usize,
    /// Whether each kind currently exists on the desktop.
    pub on_desktop: [bool; KINDS],
    /// Whether each kind is currently pinned to the dock.
    pub pinned: [bool; KINDS],
    pub hover: GalleryHit,
    pub pressed: GalleryHit,
    pub world: &'a WidgetWorld,
    /// Sample content per kind (index = `WidgetKind::ALL` index).
    pub contents: &'a [WidgetContent; KINDS],
    pub english: bool,
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

/// Paints the gallery content area onto the console's UI layer.
///
/// `pix` is the full console pixmap (`window_size(scale)` physical pixels);
/// `scale` is the window DPI/zoom factor, as in `console::paint_ui`.
pub fn paint(
    pix: &mut Pixmap,
    v: &GalleryView,
    pal: &GalleryPal,
    text: &mut TextSystem,
    scale: f32,
) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    let s = scale.max(0.01);
    let ox = (ww - CONSOLE_W * s) * 0.5;
    let oy = (wh - CONSOLE_H * s) * 0.5;
    let xf = Transform::from_row(s, 0.0, 0.0, s, ox, oy);
    let l = layout();
    let face_pal = Pal::glass(pal.dark);
    let sel = v.sel.min(KINDS - 1);

    for (i, r) in l.items.iter().enumerate() {
        paint_tile(pix, text, xf, *r, i, sel, v, pal, &face_pal, s, ox, oy);
    }
    paint_detail(pix, text, xf, &l, sel, v, pal, &face_pal, s, ox, oy);
}

fn paint_tile(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    r: R4,
    i: usize,
    sel: usize,
    v: &GalleryView,
    pal: &GalleryPal,
    face_pal: &Pal,
    s: f32,
    ox: f32,
    oy: f32,
) {
    let kind = WidgetKind::ALL[i];
    let selected = i == sel;
    let hovered = v.hover == GalleryHit::Select(i);
    let pressed = v.pressed == GalleryHit::Select(i);

    // Card surface: translucent card, hover/pressed wash, accent tint when selected.
    fill_r(pix, r, TILE_RADIUS, pal.card, xf);
    if hovered || pressed {
        fill_r(pix, r, TILE_RADIUS, pal.hover, xf);
        if pressed {
            fill_r(pix, r, TILE_RADIUS, pal.hover, xf);
        }
    }
    if selected {
        fill_r(pix, r, TILE_RADIUS, pal.accent.with_a(0.11), xf);
    }
    let border = if selected {
        pal.accent.with_a(0.90)
    } else if hovered {
        pal.border
            .lerp(pal.accent.with_a(pal.border.a.max(0.40)), 0.55)
    } else {
        pal.border
    };
    let bw = if selected { 1.6 } else { 1.0 };
    stroke_r(
        pix,
        inset_r(r, 0.5 * bw),
        TILE_RADIUS - 0.5 * bw,
        bw,
        border,
        xf,
    );

    // Glass thumbnail background + hairline rim.
    let th: R4 = [
        r[0] + THUMB_PAD,
        r[1] + THUMB_PAD,
        r[0] + THUMB_PAD + THUMB,
        r[1] + THUMB_PAD + THUMB,
    ];
    fill_r(pix, th, THUMB_RADIUS, pal.card2, xf);
    if let Some(p) = gradient_paint(
        th[0],
        th[1],
        th[0],
        th[3],
        &[
            (
                0.0,
                Rgba::new(1.0, 1.0, 1.0, if pal.dark { 0.08 } else { 0.0 }),
            ),
            (
                1.0,
                Rgba::new(0.0, 0.0, 0.0, if pal.dark { 0.12 } else { 0.05 }),
            ),
        ],
    ) {
        fill_rrect(
            pix,
            th[0],
            th[1],
            THUMB,
            THUMB,
            THUMB_RADIUS,
            &p,
            xf,
        );
    }
    let th_edge = if selected {
        pal.accent.with_a(0.40)
    } else {
        pal.border
    };
    stroke_r(
        pix,
        inset_r(th, 0.5),
        THUMB_RADIUS - 0.5,
        1.0,
        th_edge,
        xf,
    );

    // Live widget face inside the thumbnail (Small where supported so the
    // square reads well; wide-only kinds use their default Medium size).
    let th_size = if kind.supports(WidgetSize::Small) {
        WidgetSize::Small
    } else {
        kind.default_size()
    };
    let fr = fit_rect(th, th_size.width(), th_size.height());
    render_face(
        pix,
        text,
        kind,
        th_size,
        &v.contents[i],
        v.world,
        face_pal,
        fr,
        s,
        ox,
        oy,
        Some(THUMB_RADIUS * s),
    );

    // Name + status line.
    let tx = r[0] + THUMB_PAD + THUMB + 10.0;
    let name_w = (r[2] - 8.0 - tx).max(10.0);
    text_fit(
        pix,
        text,
        xf,
        kind.name(v.english),
        tx,
        r[1] + 27.0,
        0,
        FontId::Bold,
        12.5,
        name_w,
        pal.pri,
    );

    let on = v.on_desktop.get(i).copied().unwrap_or(false);
    let pin = v.pinned.get(i).copied().unwrap_or(false);
    let (label, color, marker) = match (on, pin) {
        (true, true) => (
            if v.english { "Desk · Dock" } else { "桌面 · Dock" },
            pal.sec,
            1u8,
        ),
        (true, false) => (
            if v.english { "On desktop" } else { "桌面" },
            pal.sec,
            1u8,
        ),
        (false, true) => (
            if v.english {
                "Pinned to dock"
            } else {
                "Dock 吸附"
            },
            pal.sec,
            2u8,
        ),
        _ => (
            if v.english { "Not added" } else { "未添加" },
            pal.ter,
            0u8,
        ),
    };
    let cy = r[1] + 52.0;
    let mut tx2 = tx;
    match marker {
        1 => {
            // solid accent dot: on desktop
            fill_circle(
                pix,
                tx + 2.5,
                cy,
                2.5,
                &solid_paint(pal.accent),
                xf,
            );
            tx2 += 9.0;
        }
        2 => {
            // accent ring: dock-pinned
            stroke_circle(pix, tx + 2.5, cy, 2.2, 1.4, pal.accent, xf);
            tx2 += 9.0;
        }
        _ => {}
    }
    let status_w = (r[2] - 8.0 - tx2).max(10.0);
    text_fit(
        pix,
        text,
        xf,
        label,
        tx2,
        cy,
        0,
        FontId::Regular,
        10.5,
        status_w,
        color,
    );
}

fn paint_detail(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    l: &GalleryLayout,
    sel: usize,
    v: &GalleryView,
    pal: &GalleryPal,
    face_pal: &Pal,
    s: f32,
    ox: f32,
    oy: f32,
) {
    let kind = WidgetKind::ALL[sel];

    // ---- header: selected widget name + one-line description ----
    text_fit(
        pix,
        text,
        xf,
        kind.name(v.english),
        PANEL_X,
        Y_TITLE,
        0,
        FontId::Bold,
        17.5,
        PANEL_W,
        pal.pri,
    );
    text_fit(
        pix,
        text,
        xf,
        desc(kind, v.english),
        PANEL_X,
        Y_DESC,
        0,
        FontId::Regular,
        11.5,
        PANEL_W,
        pal.sec,
    );

    // ---- desktop-style preview card ----
    text_fit(
        pix,
        text,
        xf,
        if v.english {
            "Desktop style"
        } else {
            "桌面样式"
        },
        PANEL_X,
        Y_LABEL1,
        0,
        FontId::Bold,
        12.0,
        PANEL_W,
        pal.sec,
    );
    let pr = l.preview;
    let pr_w = pr[2] - pr[0];
    let pr_h = pr[3] - pr[1];
    fill_r(pix, pr, CARD_RADIUS, pal.card2, xf);
    if let Some(p) = gradient_paint(
        pr[0],
        pr[1],
        pr[0],
        pr[3],
        &[
            (
                0.0,
                Rgba::new(1.0, 1.0, 1.0, if pal.dark { 0.07 } else { 0.0 }),
            ),
            (
                1.0,
                Rgba::new(0.0, 0.0, 0.0, if pal.dark { 0.12 } else { 0.06 }),
            ),
        ],
    ) {
        fill_rrect(pix, pr[0], pr[1], pr_w, pr_h, CARD_RADIUS, &p, xf);
    }
    stroke_r(
        pix,
        inset_r(pr, 0.5),
        CARD_RADIUS - 0.5,
        1.0,
        pal.border,
        xf,
    );
    let ws = kind.default_size();
    let inner = inset_r(pr, 14.0);
    let fr = fit_rect(inner, ws.width(), ws.height());
    render_face(
        pix,
        text,
        kind,
        ws,
        &v.contents[sel],
        v.world,
        face_pal,
        fr,
        s,
        ox,
        oy,
        None,
    );

    // ---- dock-attached preview ----
    text_fit(
        pix,
        text,
        xf,
        if v.english { "On the dock" } else { "吸附到 Dock" },
        PANEL_X,
        Y_LABEL2,
        0,
        FontId::Bold,
        12.0,
        PANEL_W,
        pal.sec,
    );
    let dr = l.dock_preview;
    fill_r(pix, dr, CARD_RADIUS, pal.card, xf);
    stroke_r(
        pix,
        inset_r(dr, 0.5),
        CARD_RADIUS - 0.5,
        1.0,
        pal.border,
        xf,
    );
    paint_dock_preview(
        pix,
        text,
        kind,
        &v.contents[sel],
        v.world,
        face_pal,
        dr,
        pal,
        xf,
        s,
        ox,
        oy,
    );
    text_fit(
        pix,
        text,
        xf,
        dock_caption(kind, v.english),
        (dr[0] + dr[2]) * 0.5,
        dr[1] + 114.0,
        1,
        FontId::Regular,
        10.5,
        dr[2] - dr[0] - 28.0,
        pal.sec,
    );

    // ---- action buttons ----
    // File shelves are additive: the gallery buttons keep saying "Add" so
    // several instances can be created (removal is on each widget's menu).
    let additive = kind == WidgetKind::DeskFiles;
    let on = !additive && v.on_desktop.get(sel).copied().unwrap_or(false);
    let pin = !additive && v.pinned.get(sel).copied().unwrap_or(false);

    let add_label = if on {
        if v.english {
            "Remove from desktop"
        } else {
            "从桌面移除"
        }
    } else if v.english {
        "Add to desktop"
    } else {
        "添加到桌面"
    };
    let add_style = if on {
        BtnStyle::Outline
    } else {
        BtnStyle::Primary
    };
    paint_button(
        pix,
        text,
        xf,
        l.add_btn,
        add_label,
        add_style,
        pal,
        v.hover == GalleryHit::Add,
        v.pressed == GalleryHit::Add,
    );

    let pin_label = if pin {
        if v.english {
            "Unpin from dock"
        } else {
            "从 Dock 取消吸附"
        }
    } else if v.english {
        "Pin to dock"
    } else {
        "吸附到 Dock"
    };
    let pin_style = if pin {
        BtnStyle::OutlineActive
    } else {
        BtnStyle::Outline
    };
    paint_button(
        pix,
        text,
        xf,
        l.pin_btn,
        pin_label,
        pin_style,
        pal,
        v.hover == GalleryHit::Pin,
        v.pressed == GalleryHit::Pin,
    );

    // ---- footnote ----
    let note = if v.english {
        "Select a widget to preview its desktop and dock look."
    } else {
        "选择组件，预览桌面样式与 Dock 吸附效果"
    };
    text_fit(
        pix,
        text,
        xf,
        note,
        PANEL_X,
        Y_NOTE,
        0,
        FontId::Regular,
        10.5,
        PANEL_W,
        pal.ter,
    );
}

/// Mock dock strip + glass bubble (circle, or capsule for Music) with the
/// dock-attached widget content painted inside.
#[allow(clippy::too_many_arguments)]
fn paint_dock_preview(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    kind: WidgetKind,
    content: &WidgetContent,
    world: &WidgetWorld,
    face_pal: &Pal,
    dr: R4,
    pal: &GalleryPal,
    xf: Transform,
    s: f32,
    ox: f32,
    oy: f32,
) {
    // ---- mock dock bar ----
    let bar: R4 = [dr[0] + 14.0, dr[1] + 74.0, dr[2] - 14.0, dr[1] + 102.0];
    fill_r(pix, bar, 14.0, pal.card2, xf);
    fill_r(pix, bar, 14.0, pal.hover, xf);
    stroke_r(pix, inset_r(bar, 0.5), 13.5, 1.0, pal.border, xf);

    // Decorative dock icons on both sides of the bubble.
    let dot = pal
        .sec
        .with_a(if pal.dark { 0.20 } else { 0.14 });
    let bar_cy = (bar[1] + bar[3]) * 0.5;
    let dot_sz = 15.0;
    for k in 0..3 {
        let lx = bar[0] + 14.0 + k as f32 * 21.0;
        fill_r(
            pix,
            [
                lx,
                bar_cy - dot_sz * 0.5,
                lx + dot_sz,
                bar_cy + dot_sz * 0.5,
            ],
            5.0,
            dot,
            xf,
        );
        let rx = bar[2] - 14.0 - dot_sz - k as f32 * 21.0;
        fill_r(
            pix,
            [
                rx,
                bar_cy - dot_sz * 0.5,
                rx + dot_sz,
                bar_cy + dot_sz * 0.5,
            ],
            5.0,
            dot,
            xf,
        );
    }

    // ---- bubble geometry from the fixed dock_face API ----
    let (bw0, bh0) = dock_face::dock_size(kind, DOCK_ICON);
    let bw = bw0 * DOCK_ZOOM;
    let bh = bh0 * DOCK_ZOOM;
    let cx = (dr[0] + dr[2]) * 0.5;
    let bx = cx - bw * 0.5;
    let by = dr[1] + 6.0;
    let br: R4 = [bx, by, bx + bw, by + bh];
    let radius = bh * 0.5;

    // Soft contact shadow under the bubble (physical px on the console layer).
    soft_shadow(
        pix,
        br[0] * s + ox,
        br[1] * s + oy + 2.0 * s,
        bw * s,
        bh * s,
        radius * s,
        4.5 * s,
        0.0,
        Rgba::new(0.0, 0.0, 0.0, if pal.dark { 0.32 } else { 0.12 }),
    );

    // Glass body: translucent fill + top highlight / bottom shade + rim.
    fill_r(pix, br, radius, pal.card2, xf);
    if let Some(p) = gradient_paint(
        br[0],
        br[1],
        br[0],
        br[3],
        &[
            (
                0.0,
                Rgba::new(1.0, 1.0, 1.0, if pal.dark { 0.22 } else { 0.66 }),
            ),
            (0.48, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            (
                1.0,
                Rgba::new(0.0, 0.0, 0.0, if pal.dark { 0.16 } else { 0.05 }),
            ),
        ],
    ) {
        fill_rrect(pix, br[0], br[1], bw, bh, radius, &p, xf);
    }
    let edge = if pal.dark {
        pal.border.lerp(Rgba::new(1.0, 1.0, 1.0, 0.34), 0.6)
    } else {
        pal.border.lerp(Rgba::new(0.0, 0.0, 0.0, 0.22), 0.6)
    };
    stroke_r(
        pix,
        inset_r(br, 0.6),
        (radius - 0.6).max(0.0),
        1.2,
        edge,
        xf,
    );
    stroke_r(
        pix,
        inset_r(br, 2.0),
        (radius - 2.0).max(0.0),
        1.0,
        Rgba::new(1.0, 1.0, 1.0, if pal.dark { 0.10 } else { 0.45 }),
        xf,
    );

    // ---- dock-attached content (dock_face::paint_docked) ----
    let pw = ((bw * s).round() as i32).max(1) as u32;
    let ph = ((bh * s).round() as i32).max(1) as u32;
    if let Some(tmp) = Pixmap::new(pw, ph) {
        // paint_docked lays out against the real bubble size (bw0 x bh0);
        // the canvas scale zooms it to the preview bubble.
        let mut c = Canvas::new(tmp, text, pw as f32 / bw0);
        let mut cc = content.clone();
        sanitize(&mut cc);
        dock_face::paint_docked(&mut c, kind, bw0, bh0, &mut cc, world, face_pal);
        let tmp = c.finish();
        let dx = (br[0] * s + ox).round() as i32;
        let dy = (br[1] * s + oy).round() as i32;
        blit_over(pix, &tmp, dx, dy, Some(radius * s));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnStyle {
    Primary,
    Outline,
    OutlineActive,
}

#[allow(clippy::too_many_arguments)]
fn paint_button(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    r: R4,
    label: &str,
    style: BtnStyle,
    pal: &GalleryPal,
    hovered: bool,
    pressed: bool,
) {
    let radius = (r[3] - r[1]) * 0.5;
    match style {
        BtnStyle::Primary => {
            fill_r(pix, r, radius, pal.accent, xf);
            if hovered {
                fill_r(pix, r, radius, Rgba::new(1.0, 1.0, 1.0, 0.12), xf);
            }
            if pressed {
                fill_r(pix, r, radius, Rgba::new(0.0, 0.0, 0.0, 0.12), xf);
            }
        }
        BtnStyle::Outline => {
            fill_r(pix, r, radius, pal.card, xf);
            if hovered {
                fill_r(pix, r, radius, pal.hover, xf);
            }
            if pressed {
                fill_r(pix, r, radius, Rgba::new(0.0, 0.0, 0.0, 0.08), xf);
            }
            let b = if hovered {
                pal.border.lerp(pal.accent.with_a(0.75), 0.65)
            } else {
                pal.border
            };
            stroke_r(pix, inset_r(r, 0.5), radius - 0.5, 1.0, b, xf);
        }
        BtnStyle::OutlineActive => {
            fill_r(pix, r, radius, pal.card, xf);
            fill_r(pix, r, radius, pal.accent.with_a(0.14), xf);
            if hovered {
                fill_r(pix, r, radius, pal.accent.with_a(0.10), xf);
            }
            if pressed {
                fill_r(pix, r, radius, Rgba::new(0.0, 0.0, 0.0, 0.08), xf);
            }
            stroke_r(
                pix,
                inset_r(r, 0.5),
                radius - 0.5,
                1.2,
                pal.accent.with_a(if hovered { 0.95 } else { 0.70 }),
                xf,
            );
        }
    }
    let color = match style {
        BtnStyle::Primary => pal.accent_on,
        BtnStyle::Outline => pal.pri,
        BtnStyle::OutlineActive => pal.accent,
    };
    text_fit(
        pix,
        text,
        xf,
        label,
        (r[0] + r[2]) * 0.5,
        (r[1] + r[3]) * 0.5,
        1,
        FontId::Bold,
        13.0,
        (r[2] - r[0] - 28.0).max(10.0),
        color,
    );
}

// ---------------------------------------------------------------------------
// Offscreen widget rendering
// ---------------------------------------------------------------------------

/// Clears transient editing/pointer state copied from a live widget content.
fn sanitize(c: &mut WidgetContent) {
    c.editing = false;
    c.item = -1;
    c.pointer = None;
    c.hovered = false;
    c.drop_hover = false;
    c.drag_path.clear();
    c.drag_at = None;
    c.drag_target = -1;
    c.states.clear();
}

/// Fits a widget of logical size `fw x fh` inside `box` preserving aspect.
fn fit_rect(box_r: R4, fw: f32, fh: f32) -> R4 {
    let bw = (box_r[2] - box_r[0]).max(0.0);
    let bh = (box_r[3] - box_r[1]).max(0.0);
    if bw <= 0.0 || bh <= 0.0 || fw <= 0.0 || fh <= 0.0 {
        return [box_r[0], box_r[1], box_r[0], box_r[1]];
    }
    let k = (bw / fw).min(bh / fh);
    let w = fw * k;
    let h = fh * k;
    let cx = (box_r[0] + box_r[2]) * 0.5;
    let cy = (box_r[1] + box_r[3]) * 0.5;
    [cx - w * 0.5, cy - h * 0.5, cx + w * 0.5, cy + h * 0.5]
}

/// Renders one widget face offscreen at the physical size of `rect` and
/// composites it onto `pix` (no glass background — the caller draws that).
#[allow(clippy::too_many_arguments)]
fn render_face(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    kind: WidgetKind,
    size: WidgetSize,
    content: &WidgetContent,
    world: &WidgetWorld,
    face_pal: &Pal,
    rect: R4,
    s: f32,
    ox: f32,
    oy: f32,
    clip_radius: Option<f32>,
) {
    let (fw, fh) = (size.width(), size.height());
    let dw = rect[2] - rect[0];
    let dh = rect[3] - rect[1];
    if dw <= 0.5 || dh <= 0.5 || fw <= 0.0 || fh <= 0.0 {
        return;
    }
    let pw = ((dw * s).round() as i32).max(1) as u32;
    let ph = ((dh * s).round() as i32).max(1) as u32;
    let Some(tmp) = Pixmap::new(pw, ph) else {
        return;
    };
    // Widget-logical coordinates -> offscreen physical pixels.
    let mut c = Canvas::new(tmp, text, pw as f32 / fw);
    let mut cc = content.clone();
    sanitize(&mut cc);
    let mut hits: Vec<WidgetHit> = Vec::new();
    faces::paint_widget(&mut c, kind, size, &mut cc, world, face_pal, &mut hits);
    let tmp = c.finish();
    let dx = (rect[0] * s + ox).round() as i32;
    let dy = (rect[1] * s + oy).round() as i32;
    blit_over(pix, &tmp, dx, dy, clip_radius);
}

/// Source-over composite of a premultiplied RGBA pixmap onto another,
/// optionally clipping to the rounded rectangle of the source bounds.
fn blit_over(dst: &mut Pixmap, src: &Pixmap, dx: i32, dy: i32, clip_radius: Option<f32>) {
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    if sw <= 0 || sh <= 0 {
        return;
    }
    let d = dst.data_mut();
    let s = src.data();
    let hw = sw as f32 * 0.5;
    let hh = sh as f32 * 0.5;
    for sy in 0..sh {
        let py = dy + sy;
        if py < 0 || py >= dh {
            continue;
        }
        for sx in 0..sw {
            let px = dx + sx;
            if px < 0 || px >= dw {
                continue;
            }
            let si = ((sy * sw + sx) * 4) as usize;
            let sa = s[si + 3];
            if sa == 0 {
                continue;
            }
            let mut cov = 1.0f32;
            if let Some(r) = clip_radius {
                let dist = sdf_rrect(
                    sx as f32 + 0.5 - hw,
                    sy as f32 + 0.5 - hh,
                    hw,
                    hh,
                    r,
                );
                cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
            }
            let sa_f = sa as f32 * cov;
            let inv = 1.0 - sa_f / 255.0;
            let di = ((py * dw + px) * 4) as usize;
            let sr = s[si] as f32 * cov;
            let sg = s[si + 1] as f32 * cov;
            let sb = s[si + 2] as f32 * cov;
            d[di] = (sr + d[di] as f32 * inv + 0.5).min(255.0) as u8;
            d[di + 1] = (sg + d[di + 1] as f32 * inv + 0.5).min(255.0) as u8;
            d[di + 2] = (sb + d[di + 2] as f32 * inv + 0.5).min(255.0) as u8;
            d[di + 3] = (sa_f + d[di + 3] as f32 * inv + 0.5).min(255.0) as u8;
        }
    }
}

// ---------------------------------------------------------------------------
// Self-contained drawing helpers (mirroring console.rs's private helpers)
// ---------------------------------------------------------------------------

fn fill_r(pix: &mut Pixmap, r: R4, radius: f32, color: Rgba, xf: Transform) {
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    if w > 0.0 && h > 0.0 && color.a > 0.001 {
        fill_rrect(pix, r[0], r[1], w, h, radius, &solid_paint(color), xf);
    }
}

fn stroke_r(pix: &mut Pixmap, r: R4, radius: f32, width: f32, color: Rgba, xf: Transform) {
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    if w > 0.0 && h > 0.0 && color.a > 0.001 {
        stroke_rrect(pix, r[0], r[1], w, h, radius, width, &solid_paint(color), xf);
    }
}

/// Truncates `s` with an ellipsis so it fits `max_w` logical px.
fn fit_text(ui: &mut Ui, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    if ui.width(s, font, px) <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push('…');
        if ui.width(&probe, font, px) > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// Draws `s` truncated to `max_w`, vertically centred on `center_y`.
#[allow(clippy::too_many_arguments)]
fn text_fit(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    s: &str,
    anchor_x: f32,
    center_y: f32,
    align: u8, // 0 = left, 1 = centre, 2 = right
    font: FontId,
    px: f32,
    max_w: f32,
    color: Rgba,
) {
    if s.is_empty() {
        return;
    }
    let mut ui = Ui::new(xf, text);
    let fitted = fit_text(&mut ui, s, font, px, max_w);
    let w = ui.width(&fitted, font, px);
    let x = match align {
        1 => anchor_x - w * 0.5,
        2 => anchor_x - w,
        _ => anchor_x,
    };
    let base = ui.base_center(font, px, center_y);
    ui.draw(pix, &fitted, x, base, font, px, color, 1.0);
}

// ---------------------------------------------------------------------------
// Localized copy
// ---------------------------------------------------------------------------

fn desc(kind: WidgetKind, english: bool) -> &'static str {
    if english {
        match kind {
            WidgetKind::Clock => "Analog clock with major world city times.",
            WidgetKind::Calendar => "Month view marking today and the selected day.",
            WidgetKind::Battery => "Device battery level and charging state.",
            WidgetKind::Digital => "Large digital time, optionally with world clocks.",
            WidgetKind::System => "Live CPU, memory and disk usage.",
            WidgetKind::Notes => "Quick notes with scrolling text.",
            WidgetKind::Reminders => "To-do list with checkable items.",
            WidgetKind::Photos => "Shows pictures from a local photo folder.",
            WidgetKind::Weather => "Current weather, temperature and forecast.",
            WidgetKind::Bluetooth => "Battery levels of connected Bluetooth devices.",
            WidgetKind::Network => "Network name with live up and down rates.",
            WidgetKind::Music => "Now playing with media controls.",
            WidgetKind::DeskFiles => "Collects desktop files into a grid.",
            WidgetKind::DeskApps => "Collects favorite apps into a grid.",
        }
    } else {
        match kind {
            WidgetKind::Clock => "模拟时钟，附带世界主要城市时间。",
            WidgetKind::Calendar => "月历一览，标出今天与选中日期。",
            WidgetKind::Battery => "设备电池电量与充电状态。",
            WidgetKind::Digital => "大号数字时间，可附带世界时钟。",
            WidgetKind::System => "CPU、内存与磁盘占用实时监控。",
            WidgetKind::Notes => "随手记录文字，支持滚动浏览。",
            WidgetKind::Reminders => "待办清单，勾选完成事项。",
            WidgetKind::Photos => "展示本地照片文件夹中的图片。",
            WidgetKind::Weather => "当前天气、温度与未来预报。",
            WidgetKind::Bluetooth => "已连接蓝牙设备的剩余电量。",
            WidgetKind::Network => "网络名称与实时上下行速率。",
            WidgetKind::Music => "正在播放的歌曲与媒体控制。",
            WidgetKind::DeskFiles => "把桌面文件收纳成网格。",
            WidgetKind::DeskApps => "把常用应用收纳成网格。",
        }
    }
}

fn dock_caption(kind: WidgetKind, english: bool) -> &'static str {
    match (kind, english) {
        (WidgetKind::Clock, false) => "圆形 · 显示本地时间",
        (WidgetKind::Clock, true) => "Circle · local time",
        (WidgetKind::Calendar, false) => "圆形 · 显示今日日期",
        (WidgetKind::Calendar, true) => "Circle · today's date",
        (WidgetKind::Battery, false) => "圆形 · 显示电量",
        (WidgetKind::Battery, true) => "Circle · battery level",
        (WidgetKind::Digital, false) => "圆形 · 数字时间",
        (WidgetKind::Digital, true) => "Circle · digital time",
        (WidgetKind::System, false) => "圆形 · 系统状态",
        (WidgetKind::System, true) => "Circle · system status",
        (WidgetKind::Notes, false) => "圆形 · 备忘速览",
        (WidgetKind::Notes, true) => "Circle · note peek",
        (WidgetKind::Reminders, false) => "圆形 · 待办进度",
        (WidgetKind::Reminders, true) => "Circle · to-do progress",
        (WidgetKind::Photos, false) => "圆形 · 照片缩略图",
        (WidgetKind::Photos, true) => "Circle · photo thumbnail",
        (WidgetKind::Weather, false) => "圆形 · 今日天气",
        (WidgetKind::Weather, true) => "Circle · today's weather",
        (WidgetKind::Bluetooth, false) => "圆形 · 设备电量",
        (WidgetKind::Bluetooth, true) => "Circle · device battery",
        (WidgetKind::Network, false) => "圆形 · 网络速率",
        (WidgetKind::Network, true) => "Circle · network rate",
        (WidgetKind::Music, false) => "胶囊形 · 音乐控制",
        (WidgetKind::Music, true) => "Capsule · music controls",
        (WidgetKind::DeskFiles, false) => "圆形 · 文件收纳",
        (WidgetKind::DeskFiles, true) => "Circle · file shelf",
        (WidgetKind::DeskApps, false) => "圆形 · 应用收纳",
        (WidgetKind::DeskApps, true) => "Circle · app shelf",
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::console::window_size;
    use crate::widgets::Reminder;

    const AREA: R4 = [X0, 92.0, X1, 700.0];

    fn overlaps(a: R4, b: R4) -> bool {
        a[0] < b[2] - 0.001
            && b[0] < a[2] - 0.001
            && a[1] < b[3] - 0.001
            && b[1] < a[3] - 0.001
    }

    fn inside(r: R4, outer: R4) -> bool {
        r[0] >= outer[0] - 0.01
            && r[1] >= outer[1] - 0.01
            && r[2] <= outer[2] + 0.01
            && r[3] <= outer[3] + 0.01
            && r[2] > r[0]
            && r[3] > r[1]
    }

    fn center(r: R4) -> (f32, f32) {
        ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
    }

    #[test]
    fn layout_rects_are_inside_content_and_do_not_overlap() {
        assert_eq!(WidgetKind::ALL.len(), KINDS);
        let l = layout();
        let all_ui: Vec<(&str, R4)> = vec![
            ("preview", l.preview),
            ("dock_preview", l.dock_preview),
            ("add_btn", l.add_btn),
            ("pin_btn", l.pin_btn),
        ];
        for (name, r) in &all_ui {
            assert!(inside(*r, AREA), "{name} {r:?} outside content area");
        }
        for (i, r) in l.items.iter().enumerate() {
            assert!(inside(*r, AREA), "item {i} {r:?} outside content area");
        }
        // Tiles never overlap each other.
        for i in 0..KINDS {
            for j in (i + 1)..KINDS {
                assert!(
                    !overlaps(l.items[i], l.items[j]),
                    "items {i} and {j} overlap: {:?} {:?}",
                    l.items[i],
                    l.items[j]
                );
            }
        }
        // Tiles never overlap the right-hand panel or buttons.
        for (i, r) in l.items.iter().enumerate() {
            for (name, u) in &all_ui {
                assert!(
                    !overlaps(*r, *u),
                    "item {i} overlaps {name}: {r:?} {u:?}"
                );
            }
        }
        // Panel regions never overlap each other.
        for i in 0..all_ui.len() {
            for j in (i + 1)..all_ui.len() {
                assert!(
                    !overlaps(all_ui[i].1, all_ui[j].1),
                    "{} and {} overlap",
                    all_ui[i].0,
                    all_ui[j].0
                );
            }
        }
        // Clean 2-column x 7-row grid: two distinct x positions, seven y rows.
        let mut xs: Vec<i32> = l.items.iter().map(|r| r[0].round() as i32).collect();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), 2, "expected two grid columns");
        let mut ys: Vec<i32> = l.items.iter().map(|r| r[1].round() as i32).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys.len(), 7, "expected seven grid rows");
        for (i, r) in l.items.iter().enumerate() {
            assert_eq!(i % 2, if (r[0] - X0).abs() < 1.0 { 0 } else { 1 });
        }
    }

    #[test]
    fn hit_test_matches_painted_controls() {
        let l = layout();
        for (i, r) in l.items.iter().enumerate() {
            let (cx, cy) = center(*r);
            assert_eq!(hit_test(&l, cx, cy), GalleryHit::Select(i));
            // Corner-ish interior points of the tile also select it.
            assert_eq!(
                hit_test(&l, r[0] + 2.0, r[1] + 2.0),
                GalleryHit::Select(i)
            );
            assert_eq!(
                hit_test(&l, r[2] - 2.0, r[3] - 2.0),
                GalleryHit::Select(i)
            );
        }
        let (ax, ay) = center(l.add_btn);
        assert_eq!(hit_test(&l, ax, ay), GalleryHit::Add);
        let (px, py) = center(l.pin_btn);
        assert_eq!(hit_test(&l, px, py), GalleryHit::Pin);

        // Empty points: sidebar, header area, inside the previews, grid gaps.
        assert_eq!(hit_test(&l, X0 - 20.0, 300.0), GalleryHit::None);
        assert_eq!(hit_test(&l, X0 + 10.0, 98.0), GalleryHit::None);
        assert_eq!(hit_test(&l, center(l.preview).0, center(l.preview).1), GalleryHit::None);
        assert_eq!(
            hit_test(&l, center(l.dock_preview).0, center(l.dock_preview).1),
            GalleryHit::None
        );
        let gap_x = X0 + TILE_W + TILE_GAP * 0.5;
        assert_eq!(hit_test(&l, gap_x, Y0 + 30.0), GalleryHit::None);
        let gap_y = Y0 + TILE_H + TILE_GAP * 0.5;
        assert_eq!(hit_test(&l, X0 + 30.0, gap_y), GalleryHit::None);
        assert_eq!(hit_test(&l, -5.0, -5.0), GalleryHit::None);
    }

    fn test_pal(dark: bool) -> GalleryPal {
        let accent = Rgba::hex(0x0A84FF, 1.0);
        if dark {
            GalleryPal {
                pri: Rgba::hex(0xF5F5F5, 1.0),
                sec: Rgba::hex(0xBDBDBD, 1.0),
                ter: Rgba::hex(0x919191, 1.0),
                card: Rgba::new(1.0, 1.0, 1.0, 0.060),
                card2: Rgba::new(1.0, 1.0, 1.0, 0.095),
                border: Rgba::new(1.0, 1.0, 1.0, 0.075),
                hover: Rgba::new(1.0, 1.0, 1.0, 0.070),
                accent,
                accent_on: Rgba::new(1.0, 1.0, 1.0, 1.0),
                dark: true,
            }
        } else {
            GalleryPal {
                pri: Rgba::hex(0x1A1A1A, 1.0),
                sec: Rgba::hex(0x5D5D5D, 1.0),
                ter: Rgba::hex(0x8A8A8A, 1.0),
                card: Rgba::new(1.0, 1.0, 1.0, 0.70),
                card2: Rgba::new(1.0, 1.0, 1.0, 0.94),
                border: Rgba::new(0.0, 0.0, 0.0, 0.065),
                hover: Rgba::new(0.0, 0.0, 0.0, 0.045),
                accent,
                accent_on: Rgba::new(1.0, 1.0, 1.0, 1.0),
                dark: false,
            }
        }
    }

    fn test_world() -> WidgetWorld {
        WidgetWorld {
            english: false,
            city: "北京".to_string(),
            cpu: 0.23,
            memory: 0.58,
            disk: 0.71,
            memory_gb: 9.3,
            memory_total_gb: 16.0,
            disk_free_gb: 138.0,
            bluetooth_read: true,
            status: crate::sys::sysmon::SystemStatus {
                battery: true,
                battery_percent: 76,
                charging: false,
            },
            ..WidgetWorld::default()
        }
    }

    fn test_contents() -> [WidgetContent; KINDS] {
        std::array::from_fn(|i| match WidgetKind::ALL[i] {
            WidgetKind::Notes => WidgetContent {
                text: "把桌面组件整理成画廊，方便挑选。".to_string(),
                ..WidgetContent::default()
            },
            WidgetKind::Reminders => WidgetContent {
                items: vec![
                    Reminder {
                        text: "整理桌面".to_string(),
                        done: true,
                    },
                    Reminder {
                        text: "预览 Dock 气泡".to_string(),
                        done: false,
                    },
                ],
                ..WidgetContent::default()
            },
            _ => WidgetContent::default(),
        })
    }

    /// Whether any pixel with its top-left inside `rect` (logical @ scale 1) is visible.
    fn rect_has_alpha(pix: &Pixmap, rect: R4) -> bool {
        let w = pix.width() as i32;
        let h = pix.height() as i32;
        let x0 = rect[0].floor() as i32;
        let y0 = rect[1].floor() as i32;
        let x1 = rect[2].ceil() as i32;
        let y1 = rect[3].ceil() as i32;
        let data = pix.data();
        for y in y0.max(0)..y1.min(h) {
            for x in x0.max(0)..x1.min(w) {
                if data[((y * w + x) * 4 + 3) as usize] != 0 {
                    return true;
                }
            }
        }
        false
    }

    fn max_alpha_in(pix: &Pixmap, rect: R4) -> u8 {
        let w = pix.width() as i32;
        let h = pix.height() as i32;
        let x0 = rect[0].floor() as i32;
        let y0 = rect[1].floor() as i32;
        let x1 = rect[2].ceil() as i32;
        let y1 = rect[3].ceil() as i32;
        let data = pix.data();
        let mut m = 0u8;
        for y in y0.max(0)..y1.min(h) {
            for x in x0.max(0)..x1.min(w) {
                m = m.max(data[((y * w + x) * 4 + 3) as usize]);
            }
        }
        m
    }

    #[test]
    fn gallery_paints_every_kind_in_both_themes() {
        let world = test_world();
        let contents = test_contents();
        let mut text = TextSystem::new();
        let l = layout();
        let (ww, wh) = window_size(1.0);
        let mut on_desktop = [false; KINDS];
        let mut pinned = [false; KINDS];
        for i in 0..KINDS {
            on_desktop[i] = i % 3 == 0;
            pinned[i] = i % 4 == 0;
        }

        for dark in [true, false] {
            let pal = test_pal(dark);
            for sel in 0..KINDS {
                let mut pix = Pixmap::new(ww, wh).unwrap();
                assert!(pix.data().iter().all(|&b| b == 0), "pixmap starts clear");
                let v = GalleryView {
                    sel,
                    on_desktop,
                    pinned,
                    hover: GalleryHit::Select(sel),
                    pressed: if sel % 2 == 0 {
                        GalleryHit::Select(sel)
                    } else {
                        GalleryHit::None
                    },
                    world: &world,
                    contents: &contents,
                    english: sel % 2 == 1,
                };
                paint(&mut pix, &v, &pal, &mut text, 1.0);

                // Content area has pixels, the rest of the window stays clear.
                assert!(rect_has_alpha(&pix, [X0, Y0, GRID_X1, Y1]), "grid empty sel={sel} dark={dark}");
                assert!(rect_has_alpha(&pix, l.preview), "preview empty sel={sel} dark={dark}");
                assert!(
                    rect_has_alpha(&pix, l.dock_preview),
                    "dock preview empty sel={sel} dark={dark}"
                );
                assert!(rect_has_alpha(&pix, l.add_btn), "add button empty sel={sel}");
                assert!(rect_has_alpha(&pix, l.pin_btn), "pin button empty sel={sel}");
                for (x, y) in [(10u32, 10u32), (X0 as u32 - 20, 400), (X0 as u32 + 10, 30)] {
                    assert_eq!(
                        pix.pixel(x, y).unwrap().alpha(),
                        0,
                        "paint leaked outside the content area at ({x},{y}) sel={sel} dark={dark}"
                    );
                }

                // Every thumbnail actually rendered its widget face on top of
                // the tile/thumbnail background (faces draw ink well above the
                // translucent card alphas).
                for (i, r) in l.items.iter().enumerate() {
                    let r = *r;
                    let th: R4 = [
                        r[0] + THUMB_PAD,
                        r[1] + THUMB_PAD,
                        r[0] + THUMB_PAD + THUMB,
                        r[1] + THUMB_PAD + THUMB,
                    ];
                    assert!(
                        max_alpha_in(&pix, th) > 40,
                        "thumbnail {i} looks blank sel={sel} dark={dark}"
                    );
                }
                // The large preview rendered opaque widget ink too.
                assert!(
                    max_alpha_in(&pix, l.preview) > 100,
                    "preview face missing sel={sel} dark={dark}"
                );
            }
        }
    }

    #[test]
    fn paint_scales_with_window_dpi() {
        let world = test_world();
        let contents = test_contents();
        let mut text = TextSystem::new();
        let l = layout();
        for scale in [1.25f32, 1.5] {
            let (ww, wh) = window_size(scale);
            let mut pix = Pixmap::new(ww, wh).unwrap();
            let v = GalleryView {
                sel: WidgetKind::ALL.iter().position(|k| *k == WidgetKind::Music).unwrap(),
                on_desktop: [false; KINDS],
                pinned: [false; KINDS],
                hover: GalleryHit::Add,
                pressed: GalleryHit::Pin,
                world: &world,
                contents: &contents,
                english: true,
            };
            paint(&mut pix, &v, &test_pal(true), &mut text, scale);
            let sc = |r: R4| -> R4 { [r[0] * scale, r[1] * scale, r[2] * scale, r[3] * scale] };
            assert!(rect_has_alpha(&pix, sc(l.preview)));
            assert!(rect_has_alpha(&pix, sc(l.dock_preview)));
            assert!(rect_has_alpha(&pix, sc(l.add_btn)));
            // Sidebar stays untouched at fractional scales too.
            assert_eq!(pix.pixel(4, 4).unwrap().alpha(), 0);
        }
    }
}
