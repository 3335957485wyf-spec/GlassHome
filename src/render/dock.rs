//! The desktop Dock: a strip of the user's pinned apps floating on the same
//! glass engine as the recycle widget.
//!
//! Items come from `Settings::dock_items` (paths, `.lnk`, shell targets,
//! protocols, or the built-in `rg:console`). Icons are real application icons
//! extracted through the shell image list (with a box-filtered mip chain so
//! they stay crisp) and cached by the app controller.
//!
//! Everything is sized from one parameter — the logical icon size — so the
//! "Dock" settings page can resize the dock live without any layout drift.

use std::collections::HashMap;

use tiny_skia::{Pixmap, Transform};

use crate::anim::Ease;
use crate::color::Rgba;
use crate::config::{
    normalize_dock_widgets, DockItemCfg, DockWidget, DOCK_DISPLAY_MAX, DOCK_WIDGET_COUNT,
};
use crate::gfx::canvas::{
    fill_circle, fill_ellipse_soft, fill_rrect, gradient_paint, solid_paint,
    stroke_rrect,
};
use crate::gfx::resample::IconImage;
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::i18n::Tr;
use crate::render::glass_fx::{paint_glass, GlassSpec, Shape};
use crate::render::widgets::{mp, xf_mul, xf_scale_about, Ui};
use crate::theme::Theme;

pub const DOCK_TIP: f32 = 24.0;
pub const DOCK_PAD: f32 = 16.0;
const PAD_X: f32 = 12.0;
/// Peek height left on screen while the dock is auto-hidden.
pub const DOCK_PEEK: f32 = 10.0;
/// Gap on each side of a vertical separator (pinned/running apps and before
/// the app library entry).
pub const SEP_GAP: f32 = 10.0;
/// Thickness of the vertical separator.
pub const SEP_W: f32 = 2.2;
/// Smallest logical icon size when a long Dock has to shrink to fit the screen.
pub const ICON_FIT_MIN: f32 = 14.0;

/// Body geometry for `n` items and a logical icon size. Pure functions shared
/// by rendering, hit tests and window sizing so they can never disagree.
///
/// One glass capsule holds the pinned apps, a vertical separator and the app
/// library entry at the far right. `app_w` is the width of the app-icon zone
/// (including its left padding, capped before the separator) so top-row
/// bubbles still centre over the app icons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub icon: f32,
    pub slot_w: f32,
    /// Side of the app library entry tile (same size as an app icon).
    pub fn_btn_w: f32,
    pub dock_h: f32,
    pub icon_cy: f32,
    /// Width of the app zone (0 when there are no app tiles).
    pub app_w: f32,
    /// Centre x of the vertical separator between pinned and running apps
    /// (body-local); `None` when either group is empty.
    pub run_sep_x: Option<f32>,
    /// Centre x of the vertical separator before the app library entry
    /// (body-local); `None` without apps.
    pub sep_x: Option<f32>,
    /// Left edge of the app library tile in body-local coordinates.
    pub fn_x: Option<f32>,
    /// Width of the app library tile.
    pub fn_w: f32,
    pub body_w: f32,
    /// Number of pinned app slots (the first `pinned_n` items).
    pub pinned_n: usize,
    /// Extra horizontal offset applied to unpinned running-app slots, leaving
    /// room for the pinned/running separator with an equal gap on each side.
    pub run_shift: f32,
    /// Visual left-to-right order of the function widgets.
    pub order: [DockWidget; DOCK_WIDGET_COUNT],
    /// Centres of the function widgets in body-local x, indexed by widget
    /// kind (`DockWidget::index`). `None` = hidden.
    pub fn_centers: [Option<f32>; DOCK_WIDGET_COUNT],
}

pub fn dock_h(icon: f32) -> f32 {
    icon + 24.0
}

/// Extra spacing inserted after the pinned slots when a running-app section
/// follows: equal `SEP_GAP` on both sides of a `SEP_W` separator, replacing
/// the normal gap between two adjacent icons.
fn running_shift(n: usize, pinned_n: usize, icon: f32, slot_w: f32) -> f32 {
    if pinned_n > 0 && pinned_n < n {
        (2.0 * SEP_GAP + SEP_W) - (slot_w - icon)
    } else {
        0.0
    }
}

/// Body geometry including the separator between pinned and unpinned running
/// apps. `pinned_n` is clamped to `n`; `metrics` is the no-separator variant.
pub fn metrics_pinned(
    n: usize,
    pinned_n: usize,
    icon: f32,
    order: &[DockWidget],
) -> Metrics {
    let n = n.min(DOCK_DISPLAY_MAX);
    let pinned_n = pinned_n.min(n);
    let icon = icon.clamp(ICON_FIT_MIN, 64.0);
    let slot_w = icon * 1.25;
    let fn_btn_w = icon;
    let dh = dock_h(icon);
    let run_shift = running_shift(n, pinned_n, icon, slot_w);
    let apps_end = if n > 0 {
        PAD_X + slot_w * n as f32 + run_shift
    } else {
        0.0
    };
    let app_w = if n > 0 { apps_end + PAD_X } else { 0.0 };
    let run_sep_x = if pinned_n > 0 && pinned_n < n {
        let pinned_right =
            PAD_X + slot_w * (pinned_n as f32 - 0.5) + icon * 0.5;
        Some(pinned_right + SEP_GAP + SEP_W * 0.5)
    } else {
        None
    };
    let norm = normalize_dock_widgets(order);
    let mut vis: Vec<DockWidget> = Vec::with_capacity(DOCK_WIDGET_COUNT);
    for &w in &norm {
        // The app library entry is always available, even when the pinned-app
        // slots are full.
        vis.push(w);
    }
    let count = vis.len() as f32;
    let fn_w = (count * fn_btn_w).max(0.0);
    let (sep_x, fx, body_w) = if n > 0 {
        // Measure from the last icon's visual right edge (the slot has a
        // 0.125*icon margin), so the separator keeps the same gap on both
        // sides — including the gap to the first library tile.
        let visual_pad = (slot_w - icon) * 0.5;
        let last_icon_right = PAD_X + slot_w * n as f32 + run_shift - visual_pad;
        let sep_c = last_icon_right + SEP_GAP + SEP_W * 0.5;
        let fx = sep_c + SEP_W * 0.5 + SEP_GAP;
        // Outer margins are measured from the visible icon edges, so the first
        // app icon and the trailing app-library tile sit equally far from the
        // capsule's rounded ends and the whole group stays optically centred.
        let body_w = fx + fn_w + PAD_X + visual_pad;
        (Some(sep_c), fx, body_w)
    } else {
        (None, PAD_X, PAD_X * 2.0 + fn_w)
    };
    let fn_x = Some(fx);
    let mut fn_centers = [None; DOCK_WIDGET_COUNT];
    for (k, w) in vis.iter().enumerate() {
        fn_centers[w.index()] = Some(fx + fn_btn_w * 0.5 + k as f32 * fn_btn_w);
    }
    Metrics {
        icon,
        slot_w,
        fn_btn_w,
        dock_h: dh,
        icon_cy: dh * 0.5,
        app_w,
        run_sep_x,
        sep_x,
        fn_x,
        fn_w,
        body_w,
        pinned_n,
        run_shift,
        order: std::array::from_fn(|i| norm[i]),
        fn_centers,
    }
}

pub fn metrics(n: usize, icon: f32, order: &[DockWidget]) -> Metrics {
    metrics_pinned(n, 0, icon, order)
}

pub fn item_cx(i: usize, icon: f32) -> f32 {
    let m = metrics(0, icon, &DockWidget::ALL);
    PAD_X + m.slot_w * (i as f32 + 0.5)
}

/// Centre x of app slot `i` with a pinned/running separator after `pinned_n`.
pub fn item_cx_pinned(i: usize, n: usize, pinned_n: usize, icon: f32) -> f32 {
    let m = metrics_pinned(n, pinned_n, icon, &DockWidget::ALL);
    let shift = if i >= m.pinned_n && m.pinned_n > 0 && m.pinned_n < n {
        m.run_shift
    } else {
        0.0
    };
    PAD_X + m.slot_w * (i as f32 + 0.5) + shift
}

/// Largest icon size up to `desired` that keeps the Dock body within
/// `max_body_w`; shrinks down to `ICON_FIT_MIN` for a screen-wide Dock.
pub fn fit_icon(
    n: usize,
    pinned_n: usize,
    desired: f32,
    order: &[DockWidget],
    max_body_w: f32,
) -> f32 {
    let desired = desired.clamp(28.0, 64.0);
    let max_body_w = max_body_w.max(160.0);
    if metrics_pinned(n, pinned_n, desired, order).body_w <= max_body_w {
        return desired;
    }
    let mut lo = ICON_FIT_MIN;
    let mut hi = desired;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if metrics_pinned(n, pinned_n, mid, order).body_w <= max_body_w {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo.clamp(ICON_FIT_MIN, desired)
}

/// Index of the slot at body-local x (used while reordering).
pub fn slot_at(bx: f32, n: usize, icon: f32) -> usize {
    if n == 0 {
        return 0;
    }
    let m = metrics(n, icon, &DockWidget::ALL);
    (((bx - PAD_X) / m.slot_w).floor() as i32).clamp(0, n as i32 - 1) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockHit {
    None,
    Item(usize),
    Add,
}

/// Maps a dock widget kind index to its hit result.
pub fn widget_hit(kind: usize) -> DockHit {
    match kind {
        0 => DockHit::Add,
        _ => DockHit::None,
    }
}

/// Maps a hit on a function widget back to its kind index.
pub fn widget_kind(hit: DockHit) -> Option<usize> {
    match hit {
        DockHit::Add => Some(0),
        _ => None,
    }
}

#[cfg(test)]
pub fn window_size(scale: f32, n: usize, icon: f32, order: &[DockWidget]) -> (u32, u32) {
    window_size_pinned(scale, n, 0, icon, order)
}

pub fn window_size_pinned(
    scale: f32,
    n: usize,
    pinned_n: usize,
    icon: f32,
    order: &[DockWidget],
) -> (u32, u32) {
    let m = metrics_pinned(n, pinned_n, icon, order);
    let w = ((m.body_w + 2.0 * DOCK_PAD) * scale).round().max(64.0) as u32;
    // The window reserves room below the revealed dock so an auto-hidden dock
    // can slide down out of sight without ever leaving the window surface.
    let h = ((m.dock_h + DOCK_TIP + 2.0 * DOCK_PAD + hidden_slide(m.icon)) * scale)
        .round()
        .max(48.0) as u32;
    (w, h)
}

/// Vertical distance (logical px) the dock travels when auto-hiding.
pub fn hidden_slide(icon: f32) -> f32 {
    dock_h(icon) - DOCK_PEEK
}

/// Logical y of the dock body's top edge inside the window when revealed.
pub fn body_base_y(icon: f32) -> f32 {
    DOCK_PAD + DOCK_TIP + hidden_slide(icon)
}

/// Distance (logical px) from the revealed body's top edge to the window's
/// bottom edge — used to bottom-anchor the window on the work area.
pub fn revealed_bottom(icon: f32) -> f32 {
    body_base_y(icon) + dock_h(icon)
}

/// Window-logical point → body-local logical coordinates (with `shift` =
/// how far the dock is slid down while hidden).
pub fn body_point(lx: f32, ly: f32, icon: f32, shift: f32) -> (f32, f32) {
    (lx - DOCK_PAD, ly - body_base_y(icon) - shift)
}

/// Hit test for a window-logical point.
#[cfg(test)]
pub fn hit_test(
    lx: f32,
    ly: f32,
    n: usize,
    icon: f32,
    shift: f32,
    order: &[DockWidget],
) -> DockHit {
    hit_test_pinned(lx, ly, n, 0, icon, shift, order)
}

pub fn hit_test_pinned(
    lx: f32,
    ly: f32,
    n: usize,
    pinned_n: usize,
    icon: f32,
    shift: f32,
    order: &[DockWidget],
) -> DockHit {
    let m = metrics_pinned(n, pinned_n, icon, order);
    let (bx, by) = body_point(lx, ly, m.icon, shift);
    if by < 0.0 || by > m.dock_h || bx < 0.0 || bx > m.body_w {
        return DockHit::None;
    }
    let n = n.min(DOCK_DISPLAY_MAX);
    if bx <= m.app_w {
        for i in 0..n {
            if (bx - item_cx_pinned(i, n, m.pinned_n, m.icon)).abs() <= m.slot_w * 0.5 {
                return DockHit::Item(i);
            }
        }
    }
    if let Some(fx) = m.fn_x {
        if bx >= fx && bx <= fx + m.fn_w {
            for idx in 0..DOCK_WIDGET_COUNT {
                if let Some(cx) = m.fn_centers[idx] {
                    if (bx - cx).abs() <= m.fn_btn_w * 0.5 {
                        return widget_hit(idx);
                    }
                }
            }
        }
    }
    DockHit::None
}

pub fn inside_body_pinned(
    lx: f32,
    ly: f32,
    n: usize,
    pinned_n: usize,
    icon: f32,
    shift: f32,
    order: &[DockWidget],
) -> bool {
    let m = metrics_pinned(n, pinned_n, icon, order);
    let (bx, by) = body_point(lx, ly, m.icon, shift);
    if !(0.0..=m.dock_h).contains(&by) || bx < 0.0 || bx > m.body_w {
        return false;
    }
    if m.app_w > 0.0 && bx <= m.app_w {
        return true;
    }
    matches!(m.fn_x, Some(fx) if bx >= fx && bx <= fx + m.fn_w)
}

/// Slide distance (logical px) for an auto-hidden dock at visibility `hide`.
pub fn hidden_shift(icon: f32, hide: f32) -> f32 {
    hide.clamp(0.0, 1.0) * hidden_slide(icon)
}

/// Resolves the display name of an item (custom name > localized shell name >
/// file stem).
pub fn item_name(tr: &Tr, item: &DockItemCfg) -> String {
    if let Some(n) = &item.name {
        if !n.is_empty() {
            return n.clone();
        }
    }
    default_name(tr, &item.target)
}

pub fn default_name(tr: &Tr, target: &str) -> String {
    match target {
        "rg:console" => tr.dock_console().to_string(),
        "shell:RecycleBinFolder" | "::{645FF040-5081-101B-9F08-00AA002F954E}" => {
            tr.dock_recycle().to_string()
        }
        "shell:MyComputerFolder" | "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" => {
            tr.dock_this_pc().to_string()
        }
        "ms-settings:" => tr.dock_settings().to_string(),
        _ => {
            let p = std::path::Path::new(target);
            p.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| target.to_string())
        }
    }
}

/// Name for a newly added file target (file stem, cleaned up).
pub fn name_for_path(path: &str) -> Option<String> {
    let stem = std::path::Path::new(path).file_stem()?.to_string_lossy().trim().to_string();
    if stem.is_empty() {
        None
    } else {
        Some(stem)
    }
}

pub struct DockView<'a> {
    pub scale: f32,
    pub corner: f32,
    pub tr: Tr,
    pub intro: f32,
    /// Spring per item: 1 = hovered, neighbours get a small spill-over.
    pub hover: [f32; DOCK_DISPLAY_MAX],
    pub press: [f32; DOCK_DISPLAY_MAX],
    pub hover_idx: Option<usize>,
    /// Left-to-right order of the function widgets.
    pub order: [DockWidget; DOCK_WIDGET_COUNT],
    /// Hover / press of the function widgets, indexed by widget kind.
    pub fn_hover: [f32; DOCK_WIDGET_COUNT],
    pub fn_press: [f32; DOCK_WIDGET_COUNT],
    /// Optional tooltip pill for a hovered function button: `(kind, text, k)`.
    pub fn_label: Option<(usize, String, f32)>,
    pub time: f32,
    pub items: &'a [DockItemCfg],
    /// Number of pinned app slots at the start of `items`; any remaining
    /// items are unpinned running apps separated by a small vertical bar.
    pub pinned_n: usize,
    pub icons: &'a HashMap<String, IconImage>,
    /// Item currently being dragged to a new slot, with its pointer offset.
    pub drag: Option<(usize, f32)>,
    /// 0..1 external files hovering over the dock.
    pub drop_hint: f32,
    /// Logical icon size (customisable).
    pub icon_size: f32,
    /// 0..1 hover magnification strength (customisable).
    pub magnify: f32,
    /// Show the name bubble on hover.
    pub labels: bool,
    /// 0..1 auto-hide progress (1 = peek visible).
    pub hide: f32,
    /// Extra downward shift (logical px) used when fullscreen hiding should
    /// remove the peeking strip entirely.
    pub peek_hide: f32,
    /// Apps whose executable is currently running (dot under the icon).
    pub running: [bool; DOCK_DISPLAY_MAX],
    /// Notification/activity badge per item: 0 = none, 1 = progress
    /// (download/install/copy…), 2 = task finished / completed.
    pub activity: [u8; DOCK_DISPLAY_MAX],
    /// Dock slot containing the current foreground window (active line).
    pub foreground: Option<usize>,
    /// Launch hop spring value per item (0 at rest, negative = lifted).
    pub bounce: [f32; DOCK_DISPLAY_MAX],
    /// Temporary centred pill above the dock (e.g. "Icon size 42 px").
    pub hint: Option<(String, f32)>,
    /// Snap flash intensity on the dock's left / right edge (0..1).
    pub snap_left: f32,
    pub snap_right: f32,
}

/// Generic app tile shown when the real icon could not be extracted.
#[allow(clippy::too_many_arguments)]
fn draw_fallback_icon(
    pix: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    name: &str,
    theme: &Theme,
    text: &mut TextSystem,
) {
    let r = size * 0.26;
    let acc = theme.accent;
    let half = size * 0.5;
    if let Some(p) = crate::gfx::canvas::gradient_paint(
        cx - half,
        cy - half,
        cx + half * 0.8,
        cy + half,
        &[(0.0, acc.from), (1.0, acc.to)],
    ) {
        fill_rrect(pix, cx - half, cy - half, size, size, r, &p, Transform::identity());
    }
    let ch: String = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".to_string());
    let px = size * 0.42;
    let tw = text.width(&ch, FontId::Bold, px);
    let base = text.baseline_center(FontId::Bold, px, cy);
    text.draw_fade(
        pix,
        &ch,
        cx - tw * 0.5,
        base,
        FontId::Bold,
        px,
        Rgba::new(1.0, 1.0, 1.0, 0.96),
        1.0,
    );
}

/// Glass specification of the dock's single capsule (shared by the CPU glass
/// pass and the GPU one): pinned apps, separator and app library entry all sit
/// on the same glass body.
#[allow(clippy::too_many_arguments)]
pub fn glass_specs<'a>(
    v: &DockView,
    plane: Option<&'a crate::glass::capture::Plane>,
    blurred: Option<&'a [u32]>,
    bw: usize,
    bh: usize,
    bk: f32,
    win_x: i32,
    win_y: i32,
    theme: &'a Theme,
    style: crate::config::GlassStyle,
    material: f32,
    refraction: f32,
    surface_alpha: f32,
    sharp_backdrop: bool,
) -> Vec<GlassSpec<'a>> {
    let s = v.scale;
    let m = metrics_pinned(v.items.len(), v.pinned_n, v.icon_size, &v.order);
    let shift = hidden_shift(m.icon, v.hide) + v.peek_hide;
    let top = body_base_y(m.icon) + shift;
    let drop_glow = v.drop_hint.clamp(0.0, 1.0);
    let draw = |x: f32, w: f32, composite: bool| GlassSpec {
        win_x,
        win_y,
        shape: Shape {
            x: (DOCK_PAD + x) * s,
            y: top * s,
            w: w * s,
            h: m.dock_h * s,
            r: (v.corner * s).min(m.dock_h * s * 0.5),
        },
        plane,
        blurred,
        blur_w: bw,
        blur_h: bh,
        blur_k: bk,
        scale: s,
        dark: theme.dark_mix,
        pal: &theme.pal,
        accent_from: theme.accent.from,
        accent_to: theme.accent.to,
        style,
        material,
        refraction,
        time: v.time,
        surface_alpha,
        frost_boost: 0.04,
        // Only the external file-drag hint lights the dock rim. Hovering an
        // icon has no glow / bright flash effect.
        glow: theme.accent.solid.with_a((drop_glow * 0.85).clamp(0.0, 1.0)),
        shadow: 0.0,
        hover: 0.0,
        composite,
        sharp_backdrop,
    };
    vec![draw(0.0, m.body_w, false)]
}

#[allow(clippy::too_many_arguments)]
pub fn render_glass(
    pix: &mut Pixmap,
    v: &DockView,
    plane: Option<&crate::glass::capture::Plane>,
    blurred: Option<&[u32]>,
    bw: usize,
    bh: usize,
    bk: f32,
    win_x: i32,
    win_y: i32,
    theme: &Theme,
    style: crate::config::GlassStyle,
    material: f32,
    refraction: f32,
    surface_alpha: f32,
    sharp_backdrop: bool,
) {
    for spec in glass_specs(
        v,
        plane,
        blurred,
        bw,
        bh,
        bk,
        win_x,
        win_y,
        theme,
        style,
        material,
        refraction,
        surface_alpha,
        sharp_backdrop,
    ) {
        paint_glass(pix, &spec);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_ui(pix: &mut Pixmap, v: &DockView, theme: &Theme, text: &mut TextSystem) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    let s = v.scale;
    let n = v.items.len().min(DOCK_DISPLAY_MAX);
    let m = metrics_pinned(n, v.pinned_n, v.icon_size, &v.order);
    let base_off = hidden_slide(m.icon) + hidden_shift(m.icon, v.hide) + v.peek_hide;
    let base = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
    let ie = Ease::OutCubic.apply(v.intro.clamp(0.0, 1.0));
    let local = xf_mul(
        xf_scale_about(
            0.90 + 0.10 * ie,
            m.body_w * 0.5 + DOCK_PAD,
            (m.dock_h + DOCK_TIP) * 0.5 + DOCK_PAD + base_off,
        ),
        Transform::from_translate(0.0, (1.0 - ie) * 14.0 + base_off),
    );
    let xf = xf_mul(base, local);
    let pal = &theme.pal;
    let accent = &theme.accent;
    let body_x = DOCK_PAD;
    let body_y = DOCK_PAD + DOCK_TIP;
    let magnify = v.magnify.clamp(0.0, 1.0);

    // ---- label pill: hint, hovered item, function button, or the drop hint ----
    let label: Option<(f32, String, f32)> = if let Some((txt, k)) = &v.hint {
        Some((body_x + m.body_w * 0.5, txt.clone(), k.clamp(0.0, 1.0)))
    } else if v.drop_hint > 0.02 {
        Some((body_x + m.body_w * 0.5, v.tr.dock_drop_hint().to_string(), v.drop_hint))
    } else if v.labels {
        if let Some(h) = v.hover_idx {
            let k = v.hover[h].clamp(0.0, 1.0);
            if k > 0.01 && h < n {
                Some((
                    body_x + item_cx_pinned(h, n, v.pinned_n, m.icon),
                    item_name(&v.tr, &v.items[h]),
                    k,
                ))
            } else {
                None
            }
        } else if let Some((idx, txt, k)) = &v.fn_label {
            match m.fn_centers[*idx] {
                Some(cx) if *k > 0.01 => Some((body_x + cx, txt.clone(), k.clamp(0.0, 1.0))),
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };
    if let Some((cx, label, k)) = label {
        let mut ui = Ui::new(xf, text);
        let tw = ui.width(&label, FontId::Bold, 10.5);
        let pw = (tw + 22.0).max(30.0);
        let cy = body_y - 15.0 - 3.0 * (1.0 - k);
        let bg = if theme.is_dark() {
            Rgba::new(0.97, 0.98, 1.0, 0.95 * k)
        } else {
            Rgba::hex(0x141B27, 0.90 * k)
        };
        let fg = if theme.is_dark() {
            Rgba::hex(0x141B27, k)
        } else {
            Rgba::new(1.0, 1.0, 1.0, k)
        };
        fill_rrect(
            pix,
            cx - pw * 0.5,
            cy - 10.0,
            pw,
            20.0,
            10.0,
            &solid_paint(bg),
            xf,
        );
        let lb = ui.base_center(FontId::Bold, 10.5, cy);
        ui.draw_centered(
            pix,
            &label,
            cx,
            lb,
            FontId::Bold,
            10.5,
            fg,
            k,
        );
    }

    // ---- items ----
    for (i, item) in v.items.iter().take(n).enumerate() {
        let hov = v.hover[i].clamp(0.0, 1.3);
        let press = v.press[i].clamp(0.0, 1.0);
        let dragging = v.drag.map(|(d, _)| d == i).unwrap_or(false);
        let dx = v.drag.map(|(d, dx)| if d == i { dx } else { 0.0 }).unwrap_or(0.0);
        let cx = body_x + item_cx_pinned(i, n, v.pinned_n, m.icon) + dx;
        // Launch hop: the spring dives negative (up) then rebounds slightly
        // (down) — a short jelly bounce as feedback that the app was launched.
        let hop = -v.bounce[i].clamp(-1.2, 0.35) * 9.0;
        let scale = (1.0 + 0.26 * magnify * hov - 0.08 * press
            + if dragging { 0.10 } else { 0.0 }
            + (v.bounce[i].abs() * 0.05).min(0.07))
        .min(1.85);
        let lift = 6.0 * magnify * hov + if dragging { 7.0 } else { 0.0 };
        let cy = body_y + m.icon_cy - lift - hop;
        let xf_i = xf_mul(xf, xf_scale_about(scale, cx, cy));
        let p = mp(xf_i, cx, cy);
        let size = m.icon * xf_i.sx;

        // Grounding shadow: a soft, horizontally symmetric ellipse resting on
        // the dock floor directly under the icon's centre (it stays on the
        // floor while the icon lifts, growing wider and lighter as it rises).
        let floor = mp(xf, cx, body_y + m.dock_h - 5.0);
        let lift_k = (lift / (m.icon * 0.4)).clamp(0.0, 1.0);
        let rx = m.icon * xf.sx * (0.33 + 0.10 * lift_k);
        let ry = m.icon * xf.sy * 0.09;
        let sh_a = (0.26 - 0.10 * lift_k).clamp(0.08, 0.32);
        fill_ellipse_soft(
            pix,
            floor.x,
            floor.y,
            rx,
            ry,
            pal.shadow.with_a(sh_a),
        );

        match v.icons.get(&item.target) {
            Some(icon) => icon.draw(pix, p.x, p.y, size, 1.0, Transform::identity()),
            None => draw_fallback_icon(pix, p.x, p.y, size, &item_name(&v.tr, item), theme, text),
        }

        // Notification/activity highlight: a bright badge at the icon's
        // top-right — blue for an ongoing download/install/copy task, green
        // for a finished task.
        let badge = v.activity[i.min(DOCK_DISPLAY_MAX - 1)];
        if badge != 0 {
            let color = if badge == 2 {
                Rgba::hex(0x34D399, 1.0)
            } else {
                Rgba::hex(0x38BDF8, 1.0)
            };
            let bx = cx + m.icon * scale * 0.38;
            let by = cy - m.icon * scale * 0.38;
            let br = (m.icon * 0.085).clamp(2.4, 4.6) * scale;
            fill_circle(pix, bx, by, br * 2.6, &solid_paint(color.with_a(0.20)), xf);
            fill_circle(pix, bx, by, br * 1.55, &solid_paint(color.with_a(0.42)), xf);
            fill_circle(pix, bx, by, br, &solid_paint(color.with_a(0.98)), xf);
            fill_circle(
                pix,
                bx - br * 0.28,
                by - br * 0.28,
                br * 0.34,
                &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.75)),
                xf,
            );
        }

        // Taskbar-style indicators: a horizontal accent line under the active
        // (foreground) app, a calmer dot for apps running in the background.
        let is_running = v.running[i];
        let is_foreground = v.foreground == Some(i);
        if is_foreground {
            let w = (12.0 + 4.0 * hov).clamp(12.0, 16.0);
            fill_rrect(
                pix,
                cx - w * 0.5,
                body_y + m.dock_h - 10.6,
                w,
                3.0,
                1.5,
                &solid_paint(accent.solid.with_a(0.98)),
                xf,
            );
        } else if is_running || hov > 0.02 || dragging {
            let hot = hov > 0.02 || dragging;
            let a = if hot {
                hov.max(if dragging { 0.9 } else { 0.0 }).min(0.95)
            } else {
                0.62
            };
            let r = if hot { 2.0 } else { 1.7 };
            fill_circle(
                pix,
                cx,
                body_y + m.dock_h - 8.5,
                r,
                &solid_paint(accent.solid.with_a(a)),
                xf,
            );
        }
    }

    // ---- vertical separator between pinned and running apps ----
    let sep_h = (m.dock_h * 0.46).max(18.0);
    if let Some(run_cx) = m.run_sep_x {
        fill_rrect(
            pix,
            body_x + run_cx - SEP_W * 0.5,
            body_y + m.icon_cy - sep_h * 0.5,
            SEP_W,
            sep_h,
            SEP_W * 0.5,
            &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.46)),
            xf,
        );
    }

    // ---- vertical separator before the app library entry ----
    if let Some(sep_cx) = m.sep_x {
        fill_rrect(
            pix,
            body_x + sep_cx - SEP_W * 0.5,
            body_y + m.icon_cy - sep_h * 0.5,
            SEP_W,
            sep_h,
            SEP_W * 0.5,
            &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.50)),
            xf,
        );
    }

    // ---- app library entry (far right, same capsule as the apps) ----
    for w in m.order {
        let idx = w.index();
        let Some(axl) = m.fn_centers[idx] else { continue };
        let hov = v.fn_hover[idx].clamp(0.0, 1.0);
        let press = v.fn_press[idx].clamp(0.0, 1.0);
        let sc = 1.0 + 0.08 * hov - 0.08 * press;
        let cy = body_y + m.icon_cy;
        let ax = body_x + axl;
        let xf_a = xf_mul(xf, xf_scale_about(sc, ax, cy));
        let tile = m.fn_btn_w;
        let tr = tile * 0.32;
        // Accent tile in the same language as the "Open" pill: gradient fill,
        // top gloss and hairline rim. No hover glow / white flash.
        let f = accent.from;
        let t = accent.to;
        if let Some(p) = gradient_paint(
            ax - tile * 0.5,
            cy - tile * 0.5,
            ax + tile * 0.42,
            cy + tile * 0.5,
            &[(0.0, f), (1.0, t)],
        ) {
            fill_rrect(pix, ax - tile * 0.5, cy - tile * 0.5, tile, tile, tr, &p, xf_a);
        }
        if let Some(p) = gradient_paint(
            ax,
            cy - tile * 0.5,
            ax,
            cy - tile * 0.5 + tile * 0.58,
            &[
                (0.0, Rgba::new(1.0, 1.0, 1.0, 0.32)),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(
                pix,
                ax - tile * 0.5 + 1.0,
                cy - tile * 0.5 + 1.0,
                tile - 2.0,
                tile - 2.0,
                tr - 1.0,
                &p,
                xf_a,
            );
        }
        stroke_rrect(
            pix,
            ax - tile * 0.5 + 0.5,
            cy - tile * 0.5 + 0.5,
            tile - 1.0,
            tile - 1.0,
            tr - 0.5,
            1.0,
            &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.36)),
            xf_a,
        );
        let fg = Rgba::new(1.0, 1.0, 1.0, 0.97);
        // Lucide icon (ISC): plus (placeholder until the app library icon lands)
        let icon = UiIcon::Plus;
        let glyph = tile * 0.56;
        ui_icons::draw(pix, icon, ax, cy, glyph, fg, xf_a);
    }

    // ---- snap light effect on the dock edge that just connected
    if v.snap_left > 0.01 || v.snap_right > 0.01 {
        let bx = body_x;
        let bw = m.body_w;
        let by = body_y + 4.0;
        let bh = m.dock_h - 8.0;
        let gw = 32.0;
        let hi = accent.solid.lerp(Rgba::WHITE, 0.45);
        if v.snap_left > 0.01 {
            let a = v.snap_left.clamp(0.0, 1.0);
            if let Some(p) = crate::gfx::canvas::gradient_paint(
                bx,
                by,
                bx + gw,
                by,
                &[
                    (0.0, hi.with_a(0.40 * a)),
                    (0.35, accent.solid.with_a(0.28 * a)),
                    (1.0, accent.solid.with_a(0.0)),
                ],
            ) {
                fill_rrect(pix, bx, by, gw, bh, 13.0, &p, xf);
            }
            fill_rrect(pix, bx + 1.0, by + 12.0, 1.8, bh - 24.0, 0.9, &solid_paint(accent.solid.lerp(Rgba::WHITE, 0.55).with_a(0.55 * a)), xf);
        }
        if v.snap_right > 0.01 {
            let a = v.snap_right.clamp(0.0, 1.0);
            if let Some(p) = crate::gfx::canvas::gradient_paint(
                bx + bw - gw,
                by,
                bx + bw,
                by,
                &[
                    (0.0, accent.solid.with_a(0.0)),
                    (0.65, accent.solid.with_a(0.28 * a)),
                    (1.0, hi.with_a(0.40 * a)),
                ],
            ) {
                fill_rrect(pix, bx + bw - gw, by, gw, bh, 13.0, &p, xf);
            }
            fill_rrect(pix, bx + bw - 2.8, by + 12.0, 1.8, bh - 24.0, 0.9, &solid_paint(accent.solid.lerp(Rgba::WHITE, 0.55).with_a(0.55 * a)), xf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_and_hit_test_agree() {
        let ord = DockWidget::ALL;
        for icon in [32.0f32, 40.0, 52.0] {
            for n in 0..=DOCK_DISPLAY_MAX {
                let m = metrics(n, icon, &ord);
                let (ww, _) = window_size(1.0, n, icon, &ord);
                assert!(ww as f32 >= m.body_w);
                for i in 0..n {
                    let lx = DOCK_PAD + item_cx(i, icon);
                    let ly = body_base_y(icon) + m.icon_cy;
                    assert_eq!(hit_test(lx, ly, n, icon, 0.0, &ord), DockHit::Item(i), "n={n} i={i}");
                }
                let ly = body_base_y(icon) + m.icon_cy;
                let ax = m.fn_centers[0].expect("app library entry always present");
                assert_eq!(hit_test(DOCK_PAD + ax, ly, n, icon, 0.0, &ord), DockHit::Add, "n={n}");
                if n > 0 {
                    let sep = m.sep_x.expect("separator between apps and library");
                    assert!(sep > PAD_X + m.slot_w * n as f32 - 0.01);
                    assert!(sep + SEP_W * 0.5 < m.fn_x.unwrap());
                } else {
                    assert_eq!(m.sep_x, None);
                }
                // above the body is the label area → no hit
                assert_eq!(hit_test(DOCK_PAD + 5.0, 4.0, n, icon, 0.0, &ord), DockHit::None);
            }
        }
    }

    #[test]
    fn function_zone_sits_right_of_the_app_capsule() {
        let ord = DockWidget::ACTIVE;
        let icon = 40.0;
        let m = metrics(3, icon, &ord);
        assert_eq!(m.order, ord);
        let ly = body_base_y(icon) + m.icon_cy;
        for w in ord {
            let cx = DOCK_PAD + m.fn_centers[w.index()].expect("widget centre");
            assert_eq!(hit_test(cx, ly, 3, icon, 0.0, &ord), widget_hit(w.index()));
        }
        // The app capsule stays one contiguous block on the left.
        let min_fn = (0..DOCK_WIDGET_COUNT)
            .filter_map(|k| m.fn_centers[k])
            .fold(f32::INFINITY, f32::min);
        assert!(DOCK_PAD + min_fn > DOCK_PAD + m.app_w);
    }

    #[test]
    fn hidden_dock_moves_the_hit_area_down() {
        let ord = DockWidget::ALL;
        let icon = 40.0;
        let shift = hidden_shift(icon, 1.0);
        assert!(shift > 30.0);
        let lx = DOCK_PAD + item_cx(0, icon);
        let ly_up = body_base_y(icon) + 30.0;
        assert_eq!(hit_test(lx, ly_up, 3, icon, 0.0, &ord), DockHit::Item(0));
        assert_eq!(hit_test(lx, ly_up, 3, icon, shift, &ord), DockHit::None);
        assert_eq!(hit_test(lx, ly_up + shift, 3, icon, shift, &ord), DockHit::Item(0));
        // While hidden only the peek strip (plus the bottom padding) stays on screen.
        let (_, wh) = window_size(1.0, 3, icon, &ord);
        let visible = wh as f32 - (body_base_y(icon) + shift);
        assert!((visible - (DOCK_PEEK + DOCK_PAD)).abs() <= 1.0, "visible={visible}");
    }

    #[test]
    fn glass_body_is_as_wide_as_ui_with_running_apps() {
        use crate::config::{GlassStyle, Settings};
        use crate::theme::ThemeAnim;
        let s = Settings::default();
        let theme = ThemeAnim::new(&s, false).theme.clone();
        let items = vec![
            DockItemCfg::new("rg:console", None),
            DockItemCfg::new("C:\\Windows\\notepad.exe", None),
        ];
        let icons = HashMap::new();
        let v = DockView {
            scale: 1.5,
            corner: 34.0,
            tr: Tr { zh: true },
            intro: 1.0,
            hover: [0.0; DOCK_DISPLAY_MAX],
            press: [0.0; DOCK_DISPLAY_MAX],
            hover_idx: None,
            order: DockWidget::ACTIVE,
            fn_hover: [0.0; DOCK_WIDGET_COUNT],
            fn_press: [0.0; DOCK_WIDGET_COUNT],
            fn_label: None,
            time: 0.0,
            items: &items,
            pinned_n: 1,
            icons: &icons,
            drag: None,
            drop_hint: 0.0,
            icon_size: 40.0,
            magnify: 0.5,
            labels: true,
            hide: 0.0,
            peek_hide: 0.0,
            running: [false; DOCK_DISPLAY_MAX],
            activity: [0u8; DOCK_DISPLAY_MAX],
            foreground: None,
            bounce: [0.0; DOCK_DISPLAY_MAX],
            hint: None,
            snap_left: 0.0,
            snap_right: 0.0,
        };
        let m = metrics_pinned(2, 1, 40.0, &DockWidget::ACTIVE);
        let specs = glass_specs(
            &v,
            None,
            None,
            0,
            0,
            1.0,
            0,
            0,
            &theme,
            GlassStyle::Crystal,
            0.0,
            1.0,
            0.0,
            true,
        );
        assert!(!specs.is_empty());
        let sp = &specs[0];
        assert!((sp.shape.x - DOCK_PAD * 1.5).abs() < 0.01);
        assert!((sp.shape.w - m.body_w * 1.5).abs() < 0.01);
        let (ww, _) = window_size_pinned(1.5, 2, 1, 40.0, &DockWidget::ACTIVE);
        assert!(sp.shape.w + 2.0 * DOCK_PAD * 1.5 <= ww as f32 + 0.5);
    }

    #[test]
    fn paint_ui_stays_inside_the_body() {
        use crate::config::Settings;
        use crate::theme::ThemeAnim;
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s = Settings::default();
        let theme = ThemeAnim::new(&s, false).theme.clone();
        let items = vec![
            DockItemCfg::new("shell:RecycleBinFolder", None),
            DockItemCfg::new("ms-settings:", None),
            DockItemCfg::new("rg:console", None),
            DockItemCfg::new("shell:MyComputerFolder", None),
        ];
        let (ww, wh) = window_size(1.5, items.len(), 40.0, &DockWidget::ALL);
        let mut pix = Pixmap::new(ww, wh).unwrap();
        let mut ts = TextSystem::new();
        // a full-bleed 64 px icon: its edge texels must not smear outside the tile
        let mut icon = Pixmap::new(64, 64).unwrap();
        for chunk in icon.data_mut().as_chunks_mut::<4>().0 {
            *chunk = [200, 40, 40, 255];
        }
        let mut icons = HashMap::new();
        icons.insert("rg:console".to_string(), IconImage::new(icon));
        let v = DockView {
            scale: 1.5,
            corner: 34.0,
            tr: Tr { zh: true },
            intro: 1.0,
            hover: [0.0; DOCK_DISPLAY_MAX],
            press: [0.0; DOCK_DISPLAY_MAX],
            hover_idx: None,
            order: DockWidget::ACTIVE,
            fn_hover: [0.0; DOCK_WIDGET_COUNT],
            fn_press: [0.0; DOCK_WIDGET_COUNT],
            fn_label: None,
            time: 0.0,
            items: &items,
            pinned_n: 1,
            icons: &icons,
            drag: None,
            drop_hint: 0.0,
            icon_size: 40.0,
            magnify: 0.5,
            labels: true,
            hide: 0.0,
            peek_hide: 0.0,
            running: [false; DOCK_DISPLAY_MAX],
            activity: [0u8; DOCK_DISPLAY_MAX],
            foreground: None,
            bounce: [0.0; DOCK_DISPLAY_MAX],
            hint: None,
            snap_left: 0.0,
            snap_right: 0.0,
        };
        paint_ui(&mut pix, &v, &theme, &mut ts);
        // widgets must stay within the window; only the icon contact shadows
        // may touch the pill rim, never the outer margin
        let mut leaks = 0usize;
        let mut spots = Vec::new();
        let (wi, hi) = (ww as i32, wh as i32);
        for y in 0..hi {
            for x in 0..wi {
                let a = pix.pixel(x as u32, y as u32).unwrap().alpha();
                if a > 8 && (!(4..=wi - 5).contains(&x) || !(3..=hi - 4).contains(&y)) {
                    if spots.len() < 12 {
                        spots.push((x, y, a));
                    }
                    leaks += 1;
                }
            }
        }
        assert_eq!(leaks, 0, "ui painted far outside the pill: {spots:?} window {wi}x{hi} leaks={leaks}");
        // the first icon is centred one PAD_X + half slot from the body's left edge
        let cx = ((DOCK_PAD + item_cx(0, 40.0)) * 1.5).round() as u32;
        let cy = ((body_base_y(40.0) + dock_h(40.0) * 0.5) * 1.5).round() as u32;
        let c = pix.pixel(cx, cy).unwrap();
        assert!(c.alpha() > 200, "icon tile should sit under its centre: {c:?}");
    }

    #[test]
    fn slot_lookup_clamps() {
        assert_eq!(slot_at(-50.0, 4, 40.0), 0);
        assert_eq!(slot_at(1000.0, 4, 40.0), 3);
        assert_eq!(slot_at(item_cx(2, 40.0), 4, 40.0), 2);
    }

    #[test]
    fn running_separator_has_equal_gaps_to_both_icon_groups() {
        let icon = 40.0;
        let n = 5;
        let pinned = 2;
        let m = metrics_pinned(n, pinned, icon, &DockWidget::ACTIVE);
        let sep = m.run_sep_x.expect("running separator between pinned and running groups");
        let left_edge = item_cx_pinned(pinned - 1, n, pinned, icon) + icon * 0.5;
        let right_edge = item_cx_pinned(pinned, n, pinned, icon) - icon * 0.5;
        let gap_l = sep - SEP_W * 0.5 - left_edge;
        let gap_r = right_edge - (sep + SEP_W * 0.5);
        assert!((gap_l - SEP_GAP).abs() < 0.01, "left gap {gap_l}");
        assert!((gap_r - SEP_GAP).abs() < 0.01, "right gap {gap_r}");
        assert!((gap_l - gap_r).abs() < 0.01);
        assert!(m.sep_x.unwrap() > sep);
        // No running group → no second separator, and no shift.
        let only = metrics_pinned(4, 4, icon, &DockWidget::ACTIVE);
        assert!(only.run_sep_x.is_none());
        assert!(only.run_shift.abs() < f32::EPSILON);
    }

    #[test]
    fn left_and_right_visual_margins_are_equal() {
        // The first app icon sits half a slot-gap inside its slot; the trailing
        // app-library tile is flush with its own box. The capsule must leave
        // equal visible margins so the whole row of icons stays centred.
        for icon in [28.0f32, 40.0, 52.0] {
            for n in 1..=12usize {
                for pinned in [0usize, 1, n / 2, n] {
                    let m = metrics_pinned(n, pinned, icon, &DockWidget::ACTIVE);
                    let first_left = PAD_X + (m.slot_w - m.icon) * 0.5;
                    let last_right = m.fn_x.expect("app library") + m.fn_w;
                    let right_margin = m.body_w - last_right;
                    assert!(
                        (first_left - right_margin).abs() < 0.01,
                        "icon={icon} n={n} pinned={pinned}: left={first_left} right={right_margin}"
                    );
                    // Optically centred: capsule midpoint == icon-group midpoint.
                    let group_cx = (first_left + last_right) * 0.5;
                    assert!((group_cx - m.body_w * 0.5).abs() < 0.01);
                }
            }
            let empty = metrics_pinned(0, 0, icon, &DockWidget::ACTIVE);
            let left = empty.fn_x.expect("app library");
            let right = empty.body_w - (left + empty.fn_w);
            assert!((left - right).abs() < 0.01);
        }
    }

    #[test]
    fn dock_shrinks_icons_only_after_reaching_max_width() {
        let order = DockWidget::ACTIVE;
        let max = 900.0;
        let base = fit_icon(5, 5, 49.0, &order, max);
        assert!((base - 49.0).abs() < 0.01);
        let wide = fit_icon(30, 10, 49.0, &order, max);
        assert!((ICON_FIT_MIN..49.0).contains(&wide), "wide={wide}");
        assert!(metrics_pinned(30, 10, wide, &order).body_w <= max + 0.05);
        assert!(metrics_pinned(30, 10, wide + 0.5, &order).body_w > max);
    }

    #[test]
    fn hit_test_pinned_covers_every_slot_centre() {
        let icon = 40.0;
        let n = 6;
        let pinned = 3;
        let m = metrics_pinned(n, pinned, icon, &DockWidget::ACTIVE);
        let ly = body_base_y(icon) + m.icon_cy;
        for i in 0..n {
            let lx = DOCK_PAD + item_cx_pinned(i, n, pinned, icon);
            assert_eq!(
                hit_test_pinned(lx, ly, n, pinned, icon, 0.0, &DockWidget::ACTIVE),
                DockHit::Item(i),
                "slot {i}"
            );
        }
    }
}
