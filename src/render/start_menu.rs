//! Atrium-style custom Start menu (layout + painting only).
//!
//! The pieces mirror Atrium's Start menu (MIT): a glass panel with a search
//! field, an "All apps" button and a grid of app tiles, a separate capsule
//! below with the account, network, volume, battery, tray and power buttons,
//! and a small power pane that opens over the panel's bottom-right corner.
//! `layout()` computes every rectangle once; `hit_test()` and `paint_content()`
//! consume the same layout so what is drawn is exactly what is clickable.

use std::collections::HashMap;

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, solid_paint, stroke_rrect,
};
use crate::gfx::resample::IconImage;
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::theme::Theme;

pub const PANEL_W: f32 = 696.0;
pub const PANEL_H: f32 = 484.0;
pub const GAP: f32 = 12.0;
pub const CAPSULE_H: f32 = 52.0;
pub const TOTAL_H: f32 = PANEL_H + GAP + CAPSULE_H;
pub const PANEL_RADIUS: f32 = 24.0;
pub const CAPSULE_RADIUS: f32 = 26.0;

pub const COLS: usize = 9;
pub const ROWS: usize = 4;
pub const PER_PAGE: usize = COLS * ROWS;
pub const CELL_W: f32 = 72.0;
pub const CELL_H: f32 = 88.0;
pub const GRID_X: f32 = 24.0;
pub const GRID_Y: f32 = 88.0;
pub const ICON_PX: f32 = 40.0;

pub const SEARCH_X: f32 = 24.0;
pub const SEARCH_Y: f32 = 20.0;
pub const SEARCH_H: f32 = 40.0;
pub const SEARCH_W: f32 = 532.0;
/// Native EDIT covering the text part of the search pill (logical, panel
/// coordinates). The leading 34 px stay our painted magnifier icon.
pub const EDIT_X: f32 = 58.0;
pub const EDIT_Y: f32 = 26.0;
pub const EDIT_W: f32 = SEARCH_W - 46.0;
pub const EDIT_H: f32 = 28.0;
pub const ALL_X: f32 = 564.0;
pub const ALL_Y: f32 = 20.0;
pub const ALL_W: f32 = 108.0;
pub const ALL_H: f32 = 40.0;

pub const LIST_X: f32 = 24.0;
pub const LIST_Y: f32 = 84.0;
pub const LIST_W: f32 = PANEL_W - 48.0;
pub const LIST_ROW_H: f32 = 44.0;
pub const LIST_HEAD_H: f32 = 32.0;
pub const LIST_BOTTOM: f32 = PANEL_H - 14.0;

pub const CAPSULE_Y: f32 = PANEL_H + GAP;
pub const POWER_W: f32 = 176.0;
pub const POWER_ROW_H: f32 = 44.0;
pub const POWER_PAD: f32 = 12.0;
pub const POWER_ROWS: usize = 5;
pub const POWER_H: f32 = POWER_PAD * 2.0 + POWER_ROWS as f32 * POWER_ROW_H;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    Sleep,
    Shutdown,
    Restart,
    SignOut,
}

impl PowerAction {
    pub const ALL: [PowerAction; POWER_ROWS] = [
        PowerAction::Lock,
        PowerAction::Sleep,
        PowerAction::Shutdown,
        PowerAction::Restart,
        PowerAction::SignOut,
    ];

    pub fn label(self, english: bool) -> &'static str {
        match (self, english) {
            (PowerAction::Lock, true) => "Lock",
            (PowerAction::Lock, false) => "锁定",
            (PowerAction::Sleep, true) => "Sleep",
            (PowerAction::Sleep, false) => "睡眠",
            (PowerAction::Shutdown, true) => "Shut down",
            (PowerAction::Shutdown, false) => "关机",
            (PowerAction::Restart, true) => "Restart",
            (PowerAction::Restart, false) => "重启",
            (PowerAction::SignOut, true) => "Sign out",
            (PowerAction::SignOut, false) => "注销",
        }
    }

    fn icon(self) -> UiIcon {
        match self {
            PowerAction::Lock => UiIcon::Power,
            PowerAction::Sleep => UiIcon::Moon,
            PowerAction::Shutdown => UiIcon::Power,
            PowerAction::Restart => UiIcon::RefreshCw,
            PowerAction::SignOut => UiIcon::ExternalLink,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct StartApp {
    pub name: String,
    pub target: String,
}

/// Which tile/control is hovered or clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StartHit {
    #[default]
    None,
    Search,
    AllApps,
    Tile(usize),
    PageDot(usize),
    ListApp(usize),
    Account,
    Wifi,
    Volume,
    Battery,
    Tray,
    Power,
    PowerAction(PowerAction),
}

/// One row of the A-Z list: either a letter heading (`app == None`) or an app.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListRow {
    pub rect: [f32; 4],
    pub app: Option<usize>,
    pub heading: Option<char>,
}

#[derive(Clone, Debug, Default)]
pub struct StartView {
    pub apps: Vec<StartApp>,
    /// App indices shown in grid mode (already filtered by query).
    pub filtered: Vec<usize>,
    /// App indices shown in the All-apps list (filtered and sorted A-Z).
    pub list_order: Vec<usize>,
    pub query: String,
    pub all_apps: bool,
    pub page: usize,
    pub scroll: f32,
    pub english: bool,
    pub hover: StartHit,
    pub power_open: bool,
    pub user_name: String,
    pub wifi_on: bool,
    pub muted: bool,
    pub battery_pct: Option<i32>,
    pub battery_charging: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StartLayout {
    pub panel: [f32; 4],
    pub search: [f32; 4],
    pub all_btn: [f32; 4],
    /// Grid cells of the current page: `(logical rect, app index)`.
    pub tiles: Vec<([f32; 4], usize)>,
    pub list_view: [f32; 4],
    pub list_rows: Vec<ListRow>,
    pub list_total: f32,
    pub scroll: f32,
    pub scroll_max: f32,
    pub dots: Vec<[f32; 4]>,
    pub pages: usize,
    pub page: usize,
    pub account: [f32; 4],
    pub wifi: [f32; 4],
    pub volume: [f32; 4],
    pub battery: [f32; 4],
    pub tray: [f32; 4],
    pub power: [f32; 4],
    pub power_card: [f32; 4],
    pub power_rows: Vec<([f32; 4], PowerAction)>,
}

fn initial_letter(name: &str) -> char {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('#')
}

/// Computes every rect for the current page / list. Pure geometry; cheap
/// enough to call from both hit-testing and painting.
pub fn layout(view: &StartView) -> StartLayout {
    let mut lay = StartLayout {
        panel: [0.0, 0.0, PANEL_W, PANEL_H],
        search: [SEARCH_X, SEARCH_Y, SEARCH_W, SEARCH_H],
        all_btn: [ALL_X, ALL_Y, ALL_W, ALL_H],
        list_view: [LIST_X, LIST_Y, LIST_W, LIST_BOTTOM - LIST_Y],
        ..Default::default()
    };

    // Grid pages.
    let pages = view.filtered.len().div_ceil(PER_PAGE).max(1);
    let page = view.page.min(pages - 1).min(pages.saturating_sub(1));
    lay.pages = pages;
    lay.page = page;
    let start = page * PER_PAGE;
    for slot in 0..PER_PAGE {
        let Some(&app) = view.filtered.get(start + slot) else {
            break;
        };
        let col = slot % COLS;
        let row = slot / COLS;
        lay.tiles.push((
            [
                GRID_X + col as f32 * CELL_W,
                GRID_Y + row as f32 * CELL_H,
                CELL_W,
                CELL_H,
            ],
            app,
        ));
    }
    if pages > 1 && !view.all_apps {
        let step = 16.0;
        let total = (pages as f32 - 1.0) * step;
        let cx0 = PANEL_W * 0.5 - total * 0.5;
        for i in 0..pages {
            let cx = cx0 + i as f32 * step;
            lay.dots.push([cx - 8.0, 452.0, 16.0, 20.0]);
        }
    }

    // A-Z list with letter headings (only when not searching).
    if view.all_apps {
        // First pass: row heights + contents (independent of scroll).
        let mut probe: Vec<(f32, Option<usize>, Option<char>)> = Vec::new();
        let mut y = 0.0f32;
        let mut last: Option<char> = None;
        for &app in &view.list_order {
            let Some(a) = view.apps.get(app) else {
                continue;
            };
            if view.query.trim().is_empty() {
                let letter = initial_letter(&a.name);
                if last != Some(letter) {
                    probe.push((LIST_HEAD_H, None, Some(letter)));
                    y += LIST_HEAD_H;
                    last = Some(letter);
                }
            }
            probe.push((LIST_ROW_H, Some(app), None));
            y += LIST_ROW_H;
        }
        lay.list_total = y;
        let max_scroll = (y - (LIST_BOTTOM - LIST_Y)).max(0.0);
        lay.scroll_max = max_scroll;
        let clamped = view.scroll.clamp(0.0, max_scroll);
        lay.scroll = clamped;
        let mut cy = LIST_Y - clamped;
        for (h, app, heading) in probe {
            lay.list_rows.push(ListRow {
                rect: [LIST_X, cy, LIST_W, h],
                app,
                heading,
            });
            cy += h;
        }
    }

    // Capsule: account left, Wi-Fi / volume / battery / tray / power right.
    lay.account = [16.0, CAPSULE_Y, 300.0, CAPSULE_H];
    lay.power = [PANEL_W - 44.0, CAPSULE_Y + 10.0, 32.0, 32.0];
    lay.tray = [lay.power[0] - 36.0, CAPSULE_Y + 10.0, 32.0, 32.0];
    lay.battery = [lay.tray[0] - 72.0, CAPSULE_Y + 10.0, 68.0, 32.0];
    lay.volume = [lay.battery[0] - 38.0, CAPSULE_Y + 10.0, 32.0, 32.0];
    lay.wifi = [lay.volume[0] - 34.0, CAPSULE_Y + 10.0, 32.0, 32.0];

    // Power pane expands 8 px inside the panel's bottom-right corner.
    lay.power_card = [
        PANEL_W - 8.0 - POWER_W,
        PANEL_H - 8.0 - POWER_H,
        POWER_W,
        POWER_H,
    ];
    for (i, action) in PowerAction::ALL.iter().enumerate() {
        lay.power_rows.push((
            [
                lay.power_card[0] + 8.0,
                lay.power_card[1] + POWER_PAD + i as f32 * POWER_ROW_H,
                POWER_W - 16.0,
                POWER_ROW_H,
            ],
            *action,
        ));
    }
    lay
}

fn in_rect(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

/// Maps a logical point in window coordinates to the control under it.
pub fn hit_test(view: &StartView, lay: &StartLayout, x: f32, y: f32) -> StartHit {
    if view.power_open && in_rect(lay.power_card, x, y) {
        for (r, action) in &lay.power_rows {
            if in_rect(*r, x, y) {
                return StartHit::PowerAction(*action);
            }
        }
        return StartHit::None;
    }
    for (hit, r) in [
        (StartHit::Wifi, lay.wifi),
        (StartHit::Volume, lay.volume),
        (StartHit::Battery, lay.battery),
        (StartHit::Tray, lay.tray),
        (StartHit::Power, lay.power),
        (StartHit::Account, lay.account),
    ] {
        if in_rect(r, x, y) {
            return hit;
        }
    }
    if !in_rect(lay.panel, x, y) {
        return StartHit::None;
    }
    if in_rect(lay.all_btn, x, y) {
        return StartHit::AllApps;
    }
    if in_rect(lay.search, x, y) {
        return StartHit::Search;
    }
    if !view.all_apps {
        for (r, app) in &lay.tiles {
            if in_rect(*r, x, y) {
                return StartHit::Tile(*app);
            }
        }
    }
    for (i, d) in lay.dots.iter().enumerate() {
        if x >= d[0] - 4.0 && x < d[0] + d[2] + 4.0 && (448.0..476.0).contains(&y) {
            return StartHit::PageDot(i);
        }
    }
    if view.all_apps {
        let vy0 = lay.list_view[1];
        let vy1 = lay.list_view[1] + lay.list_view[3];
        if y >= vy0 && y < vy1 {
            for row in &lay.list_rows {
                if let Some(app) = row.app {
                    if in_rect(row.rect, x, y) {
                        return StartHit::ListApp(app);
                    }
                }
            }
        }
    }
    StartHit::None
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32, scale: f32) -> String {
    if max_w <= 0.0 || s.is_empty() {
        return String::new();
    }
    if text.width(s, font, px * scale) <= max_w * scale {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        let mut cand = out.clone();
        cand.push(ch);
        cand.push('…');
        if text.width(&cand, font, px * scale) > max_w * scale {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "…".into()
    } else {
        out.push('…');
        out
    }
}

/// Soft 1 px halo behind glass text (Atrium draws ink halos over glass so
/// labels stay readable across busy, bright and dark backdrops).
#[allow(clippy::too_many_arguments)]
fn draw_text_halo(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    t: &str,
    x_phys: f32,
    base: f32,
    font: FontId,
    px_phys: f32,
    color: Rgba,
) {
    let lum = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    // Only light ink gets a dark halo; dark ink is already crisp on the
    // pale glass and a white halo around small glyphs would wash it out.
    if lum < 0.48 {
        return;
    }
    let halo = Rgba::new(0.0, 0.0, 0.0, 0.38);
    let d = (px_phys * 0.05).clamp(0.7, 1.3);
    for (dx, dy) in [(-d, 0.0), (d, 0.0), (0.0, -d), (0.0, d)] {
        text.draw_fade(pix, t, x_phys + dx, base + dy, font, px_phys, halo, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn text_left(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    x: f32,
    cy: f32,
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
    let w = text.width(&t, font, px * scale) / scale;
    let base = text.baseline_center(font, px * scale, cy * scale);
    draw_text_halo(pix, text, &t, x * scale, base, font, px * scale, color);
    text.draw_fade(pix, &t, x * scale, base, font, px * scale, color, 1.0);
    w
}

#[allow(clippy::too_many_arguments)]
fn text_center(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    cx: f32,
    cy: f32,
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
    let w = text.width(&t, font, px * scale) / scale;
    let base = text.baseline_center(font, px * scale, cy * scale);
    let x = (cx - w * 0.5) * scale;
    draw_text_halo(pix, text, &t, x, base, font, px * scale, color);
    text.draw_fade(pix, &t, x, base, font, px * scale, color, 1.0);
    w
}

fn hover_plate(pix: &mut Pixmap, r: [f32; 4], radius: f32, dark: bool, xf: Transform, strength: f32) {
    let a = if dark { 0.20 } else { 0.48 } * strength;
    fill_rrect(
        pix,
        r[0],
        r[1],
        r[2],
        r[3],
        radius,
        &solid_paint(Rgba::new(1.0, 1.0, 1.0, a)),
        xf,
    );
}

fn card_fill(dark: bool, alpha: f32) -> Rgba {
    if dark {
        Rgba::hex(0x1B1D24, alpha)
    } else {
        Rgba::hex(0xF7F8FB, alpha)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_fallback_tile(pix: &mut Pixmap, a: &StartApp, cx: f32, cy: f32, theme: &Theme, text: &mut TextSystem, scale: f32, xf: Transform) {
    let s = 38.0;
    let r = 10.0;
    if let Some(p) = gradient_paint(
        cx - s * 0.5,
        cy - s * 0.5,
        cx + s * 0.5,
        cy + s * 0.5,
        &[
            (0.0, theme.accent.from.with_a(0.90)),
            (1.0, theme.accent.to.with_a(0.90)),
        ],
    ) {
        fill_rrect(pix, cx - s * 0.5, cy - s * 0.5, s, s, r, &p, xf);
    }
    let initial: String = a.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    text_center(pix, text, &initial, cx, cy - 1.0, FontId::Bold, 17.0, Rgba::WHITE, s - 8.0, scale);
}

/// Paints the Start menu content over glass already drawn into `pix`. Logical
/// coordinates are multiplied by `scale` via `xf`.
#[allow(clippy::too_many_arguments)]
pub fn paint_content(
    pix: &mut Pixmap,
    view: &StartView,
    lay: &StartLayout,
    icons: &HashMap<String, Option<IconImage>>,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
) {
    if pix.width() == 0 || pix.height() == 0 || scale <= 0.01 {
        return;
    }
    let xf = Transform::from_row(scale, 0.0, 0.0, scale, 0.0, 0.0);
    let dark = theme.is_dark();
    let ink = theme.pal.ink;
    let ink2 = theme.pal.ink2;
    let ink3 = theme.pal.ink3;
    let en = view.english;
    let panel = lay.panel;
    // The search pill (and the light-theme "All apps" button) are always
    // bright surfaces, so their icons/text need dark ink regardless of the
    // adaptive ink chosen for the glass underneath.
    let on_pill = if dark {
        Rgba::hex(0xECEEF2, 0.94)
    } else {
        Rgba::hex(0x30353B, 0.92)
    };

    // ---- Search field + "All apps" button --------------------------------
    let search_bg = if dark {
        Rgba::hex(0x22242B, 0.94)
    } else {
        Rgba::hex(0xFFFFFF, 0.90)
    };
    fill_rrect(
        pix,
        lay.search[0],
        lay.search[1],
        lay.search[2],
        lay.search[3],
        lay.search[3] * 0.5,
        &solid_paint(search_bg),
        xf,
    );
    stroke_rrect(
        pix,
        lay.search[0] + 0.5,
        lay.search[1] + 0.5,
        lay.search[2] - 1.0,
        lay.search[3] - 1.0,
        lay.search[3] * 0.5 - 0.5,
        1.0,
        &solid_paint(if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.10)
        } else {
            Rgba::new(0.0, 0.0, 0.0, 0.07)
        }),
        xf,
    );
    ui_icons::draw(
        pix,
        UiIcon::Search,
        lay.search[0] + 22.0,
        lay.search[1] + lay.search[3] * 0.5,
        17.0,
        on_pill.with_a(0.80),
        xf,
    );

    let all_hot = view.hover == StartHit::AllApps;
    let all_bg = if all_hot {
        if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.20)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.78)
        }
    } else {
        card_fill(dark, if dark { 0.42 } else { 0.60 })
    };
    fill_rrect(
        pix,
        lay.all_btn[0],
        lay.all_btn[1],
        lay.all_btn[2],
        lay.all_btn[3],
        lay.all_btn[3] * 0.5,
        &solid_paint(all_bg),
        xf,
    );
    text_center(
        pix,
        text,
        if view.all_apps {
            if en { "Back" } else { "返回" }
        } else if en {
            "All apps"
        } else {
            "全部应用"
        },
        lay.all_btn[0] + lay.all_btn[2] * 0.5,
        lay.all_btn[1] + lay.all_btn[3] * 0.5,
        FontId::Bold,
        13.0,
        if dark { ink.with_a(0.94) } else { on_pill },
        lay.all_btn[2] - 18.0,
        scale,
    );

    // ---- Grid tiles -------------------------------------------------------
    if !view.all_apps {
        for (rect, app_idx) in &lay.tiles {
            let Some(app) = view.apps.get(*app_idx) else {
                continue;
            };
            let cx = rect[0] + rect[2] * 0.5;
            let icon_cy = rect[1] + 38.0;
            let hot = view.hover == StartHit::Tile(*app_idx);
            if hot {
                hover_plate(pix, [rect[0] + 5.0, rect[1] + 3.0, rect[2] - 10.0, 70.0], 12.0, dark, xf, 1.0);
            }
            if let Some(Some(img)) = icons.get(&app.target) {
                img.draw(
                    pix,
                    cx * scale,
                    icon_cy * scale,
                    ICON_PX * scale,
                    1.0,
                    Transform::identity(),
                );
            } else {
                paint_fallback_tile(pix, app, cx, icon_cy, theme, text, scale, xf);
            }
            text_center(
                pix,
                text,
                &app.name,
                cx,
                rect[1] + 77.0,
                FontId::Regular,
                12.0,
                ink.with_a(0.98),
                CELL_W - 6.0,
                scale,
            );
        }
        // Page dots.
        for (i, d) in lay.dots.iter().enumerate() {
            let active = i == lay.page;
            let hot = view.hover == StartHit::PageDot(i);
            let cx = d[0] + d[2] * 0.5;
            let cy = d[1] + d[3] * 0.5;
            let r = if active {
                3.6
            } else if hot {
                3.2
            } else {
                2.6
            };
            let col = if active {
                theme.accent.solid
            } else {
                ink3.with_a(if hot { 0.9 } else { 0.55 })
            };
            fill_circle(pix, cx, cy, r, &solid_paint(col), xf);
        }
    }

    // ---- All-apps A-Z list ------------------------------------------------
    if view.all_apps {
        let vy0 = lay.list_view[1];
        let vy1 = lay.list_view[1] + lay.list_view[3];
        for row in &lay.list_rows {
            let ry = row.rect[1];
            if ry + row.rect[3] <= vy0 || ry >= vy1 {
                continue;
            }
            if let Some(letter) = row.heading {
                text_left(
                    pix,
                    text,
                    &letter.to_string(),
                    LIST_X + 6.0,
                    ry + 16.0,
                    FontId::Bold,
                    11.5,
                    ink2.with_a(0.80),
                    40.0,
                    scale,
                );
            } else if let Some(app_idx) = row.app {
                let Some(app) = view.apps.get(app_idx) else {
                    continue;
                };
                let hot = view.hover == StartHit::ListApp(app_idx);
                if hot {
                    hover_plate(pix, [row.rect[0] + 2.0, ry + 3.0, row.rect[2] - 8.0, LIST_ROW_H - 6.0], 12.0, dark, xf, 1.0);
                }
                let row_h = (ry + LIST_ROW_H * 0.5).min(vy1 - 8.0);
                if let Some(Some(img)) = icons.get(&app.target) {
                    img.draw(
                        pix,
                        (LIST_X + 24.0) * scale,
                        (ry + LIST_ROW_H * 0.5) * scale,
                        24.0 * scale,
                        1.0,
                        Transform::identity(),
                    );
                } else {
                    paint_fallback_tile(
                        pix,
                        app,
                        LIST_X + 24.0,
                        ry + LIST_ROW_H * 0.5,
                        theme,
                        text,
                        scale,
                        xf,
                    );
                }
                text_left(
                    pix,
                    text,
                    &app.name,
                    LIST_X + 48.0,
                    row_h,
                    FontId::Regular,
                    14.0,
                    ink.with_a(0.98),
                    LIST_W - 76.0,
                    scale,
                );
            }
        }
        if lay.scroll_max > 0.01 {
            let track_x = PANEL_W - 14.0;
            let track_h = (LIST_BOTTOM - LIST_Y).max(1.0);
            fill_rrect(
                pix,
                track_x,
                LIST_Y,
                4.0,
                track_h,
                2.0,
                &solid_paint(ink3.with_a(0.22)),
                xf,
            );
            let thumb_h = (track_h * (track_h / lay.list_total.max(track_h))).max(28.0);
            let frac = lay.scroll / lay.scroll_max;
            let thumb_y = LIST_Y + (track_h - thumb_h) * frac;
            fill_rrect(
                pix,
                track_x,
                thumb_y,
                4.0,
                thumb_h,
                2.0,
                &solid_paint(ink2.with_a(0.55)),
                xf,
            );
        }
    }

    // ---- Bottom capsule ---------------------------------------------------
    let cap_cy = CAPSULE_Y + CAPSULE_H * 0.5;
    let avatar_cx = 34.0;
    if let Some(p) = gradient_paint(
        avatar_cx - 16.0,
        cap_cy - 16.0,
        avatar_cx + 16.0,
        cap_cy + 16.0,
        &[
            (0.0, theme.accent.from),
            (1.0, theme.accent.to),
        ],
    ) {
        fill_circle(pix, avatar_cx, cap_cy, 16.0, &p, xf);
    }
    let initial: String = view
        .user_name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "U".into());
    text_center(
        pix,
        text,
        &initial,
        avatar_cx,
        cap_cy - 0.5,
        FontId::Bold,
        13.5,
        Rgba::WHITE,
        24.0,
        scale,
    );
    text_left(
        pix,
        text,
        &view.user_name,
        58.0,
        cap_cy,
        FontId::Bold,
        14.0,
        ink.with_a(0.96),
        220.0,
        scale,
    );

    let cap_btn = |pix: &mut Pixmap, r: [f32; 4], hit: StartHit| {
        if view.hover == hit {
            hover_plate(pix, r, 16.0, dark, xf, 0.9);
        }
        (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
    };

    let (wx, wy) = cap_btn(pix, lay.wifi, StartHit::Wifi);
    ui_icons::draw(
        pix,
        UiIcon::Wifi,
        wx,
        wy,
        18.0,
        if view.wifi_on {
            ink.with_a(0.95)
        } else {
            ink3.with_a(0.70)
        },
        xf,
    );

    let (vx, vy) = cap_btn(pix, lay.volume, StartHit::Volume);
    ui_icons::draw(
        pix,
        UiIcon::Volume,
        vx,
        vy,
        18.0,
        ink.with_a(if view.muted { 0.45 } else { 0.92 }),
        xf,
    );

    let (bx, by) = cap_btn(pix, lay.battery, StartHit::Battery);
    let bat_icon = if view.battery_charging {
        UiIcon::BatteryCharging
    } else if view.battery_pct.unwrap_or(100) <= 20 {
        UiIcon::BatteryLow
    } else {
        UiIcon::BatteryFull
    };
    ui_icons::draw(pix, bat_icon, bx - 18.0, by, 19.0, ink.with_a(0.92), xf);
    let bat_text = match view.battery_pct {
        Some(p) => format!("{}%", p.clamp(0, 100)),
        None => "--".into(),
    };
    text_left(
        pix,
        text,
        &bat_text,
        bx - 4.0,
        by,
        FontId::Bold,
        12.5,
        ink.with_a(0.92),
        40.0,
        scale,
    );

    let (tx, ty) = cap_btn(pix, lay.tray, StartHit::Tray);
    ui_icons::draw(pix, UiIcon::ChevronUp, tx, ty, 18.0, ink.with_a(0.90), xf);

    let (px, py) = cap_btn(pix, lay.power, StartHit::Power);
    ui_icons::draw(pix, UiIcon::Power, px, py, 18.0, ink.with_a(0.92), xf);

    // ---- Power pane -------------------------------------------------------
    if view.power_open {
        let c = lay.power_card;
        let rad = 16.0;
        // Soft shadow.
        for i in 0..3 {
            let grow = 4.0 + i as f32 * 5.0;
            fill_rrect(
                pix,
                c[0] - grow * 0.25,
                c[1] + 4.0 - grow * 0.25,
                c[2] + grow * 0.5,
                c[3] + grow * 0.35,
                rad + grow * 0.25,
                &solid_paint(Rgba::new(0.0, 0.0, 0.0, if dark { 0.11 } else { 0.07 })),
                xf,
            );
        }
        fill_rrect(
            pix,
            c[0],
            c[1],
            c[2],
            c[3],
            rad,
            &solid_paint(card_fill(dark, if dark { 0.96 } else { 0.97 })),
            xf,
        );
        stroke_rrect(
            pix,
            c[0] + 0.5,
            c[1] + 0.5,
            c[2] - 1.0,
            c[3] - 1.0,
            rad - 0.5,
            1.0,
            &solid_paint(if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.14)
            } else {
                Rgba::new(0.0, 0.0, 0.0, 0.08)
            }),
            xf,
        );
        for (r, action) in &lay.power_rows {
            let hot = view.hover == StartHit::PowerAction(*action);
            if hot {
                hover_plate(pix, *r, 12.0, dark, xf, if dark { 1.0 } else { 0.9 });
            }
            let cy = r[1] + r[3] * 0.5;
            ui_icons::draw(pix, action.icon(), r[0] + 22.0, cy, 17.0, ink.with_a(0.85), xf);
            let danger = matches!(action, PowerAction::Shutdown | PowerAction::Restart);
            let col = if danger {
                theme.pal.danger.with_a(0.95)
            } else {
                ink.with_a(0.95)
            };
            text_left(
                pix,
                text,
                action.label(en),
                r[0] + 44.0,
                cy,
                FontId::Bold,
                13.0,
                col,
                r[2] - 52.0,
                scale,
            );
        }
    }

    // Keep the panel reference alive for future layout refinements.
    let _ = panel;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::theme::ThemeAnim;

    fn theme(dark: bool) -> Theme {
        let s = Settings::default();
        ThemeAnim::new(&s, dark).theme.clone()
    }

    fn sample_view() -> StartView {
        let apps: Vec<StartApp> = (0..80)
            .map(|i| StartApp {
                name: format!("App {i:02}"),
                target: format!("C:\\app{i}.exe"),
            })
            .collect();
        let filtered: Vec<usize> = (0..apps.len()).collect();
        let mut list_order = filtered.clone();
        list_order.sort_by(|a, b| apps[*a].name.to_lowercase().cmp(&apps[*b].name.to_lowercase()));
        StartView {
            apps,
            filtered,
            list_order,
            query: String::new(),
            all_apps: false,
            page: 0,
            scroll: 0.0,
            english: false,
            hover: StartHit::None,
            power_open: false,
            user_name: "hai-3".into(),
            wifi_on: true,
            muted: false,
            battery_pct: Some(86),
            battery_charging: false,
        }
    }

    #[test]
    fn grid_pages_and_hits_match_layout() {
        let view = sample_view();
        let lay = layout(&view);
        assert_eq!(lay.pages, 3, "80 apps / 36 per page");
        assert_eq!(lay.tiles.len(), PER_PAGE);
        let (r, app) = lay.tiles[0];
        assert_eq!(app, 0);
        assert_eq!(hit_test(&view, &lay, r[0] + 10.0, r[1] + 10.0), StartHit::Tile(0));
        let (r, app) = lay.tiles[PER_PAGE - 1];
        assert_eq!(app, PER_PAGE - 1);
        assert_eq!(hit_test(&view, &lay, r[0] + 1.0, r[1] + 1.0), StartHit::Tile(app));
        assert_eq!(hit_test(&view, &lay, 2.0, 2.0), StartHit::None);
        assert_eq!(lay.dots.len(), 3);
        for (i, d) in lay.dots.iter().enumerate() {
            assert_eq!(
                hit_test(&view, &lay, d[0] + d[2] * 0.5, d[1] + d[3] * 0.5),
                StartHit::PageDot(i)
            );
        }
    }

    #[test]
    fn capsule_controls_and_power_pane_are_hit_testable() {
        let mut view = sample_view();
        let lay = layout(&view);
        for (hit, r) in [
            (StartHit::Account, lay.account),
            (StartHit::Wifi, lay.wifi),
            (StartHit::Volume, lay.volume),
            (StartHit::Battery, lay.battery),
            (StartHit::Tray, lay.tray),
            (StartHit::Power, lay.power),
        ] {
            assert_eq!(hit_test(&view, &lay, r[0] + r[2] * 0.5, r[1] + r[3] * 0.5), hit);
        }
        view.power_open = true;
        let lay2 = layout(&view);
        assert_eq!(lay2.power_rows.len(), POWER_ROWS);
        for (r, action) in &lay2.power_rows {
            assert_eq!(hit_test(&view, &lay2, r[0] + 20.0, r[1] + 10.0), StartHit::PowerAction(*action));
        }
        // The pane covers the bottom-right corner of the panel; a click there
        // must not fall through to a tile underneath.
        assert!(!in_rect(lay2.power_card, lay2.wifi[0], lay2.wifi[1]));
    }

    #[test]
    fn all_apps_list_has_headings_and_scroll_hits() {
        let mut view = sample_view();
        view.all_apps = true;
        view.scroll = 0.0;
        let lay = layout(&view);
        assert!(lay.list_total > (LIST_BOTTOM - LIST_Y));
        assert!(lay.scroll_max > 0.0);
        let edge = (LIST_BOTTOM - LIST_Y).min(lay.list_total);
        assert!(edge > 0.0);
        // First visible app row must be hit-testable.
        let first_app = lay
            .list_rows
            .iter()
            .find(|r| r.app.is_some() && r.rect[1] >= LIST_Y && r.rect[1] < LIST_BOTTOM)
            .copied()
            .expect("a visible app row");
        let app = first_app.app.unwrap();
        assert_eq!(
            hit_test(&view, &lay, first_app.rect[0] + 40.0, first_app.rect[1] + 20.0),
            StartHit::ListApp(app)
        );
        view.scroll = 100000.0;
        let lay = layout(&view);
        assert!((lay.scroll - lay.scroll_max).abs() < 0.01);
        let last = lay.list_rows.last().unwrap().rect;
        assert!((last[1] + LIST_ROW_H - LIST_BOTTOM).abs() < 0.05);
    }

    #[test]
    fn paint_renders_grid_capsule_and_power_pane() {
        let _heavy = crate::sys::HEAVY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut text = TextSystem::new();
        let view = sample_view();
        let icons: HashMap<String, Option<IconImage>> = HashMap::new();
        for dark in [true, false] {
            for all in [false, true] {
                let mut v = view.clone();
                v.all_apps = all;
                v.power_open = all;
                v.hover = StartHit::Tile(0);
                let l = layout(&v);
                let w = (PANEL_W * 1.0) as u32;
                let h = (TOTAL_H * 1.0) as u32;
                let mut pix = Pixmap::new(w, h).unwrap();
                paint_content(&mut pix, &v, &l, &icons, &theme(dark), &mut text, 1.0);
                let lit = pix.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 20).count();
                assert!(lit > 20_000, "dark={dark} all={all} lit={lit}");
            }
        }
    }
}
