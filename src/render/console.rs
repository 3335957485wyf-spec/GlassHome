//! RecycleGlass 设置 — the settings window, designed after the Windows 11
//! Settings app: a flat solid-colour surface (no backdrop blur, no screen
//! capture, no per-frame shader work), left navigation pane, grouped cards
//! with title / description / control rows, Fluent toggles, sliders and
//! segmented controls.
//!
//! Every page is described by one pure [`layout`] function that both the
//! painter and [`hit_test`] consume, so a control's clickable area is exactly
//! the rectangle that was drawn for it.

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use crate::anim::Ease;
use crate::color::Rgba;
use crate::config::{
    dock_max_corner, Accent, GlassStyle, Settings, SizePreset, ThemeMode, DOCK_CORNER_RANGE,
    DOCK_ICON_RANGE, DOCK_MAX,
};
use crate::gfx::brand::BrandMark;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, linear_shader, solid_paint, stroke_circle, stroke_rrect,
};
use crate::gfx::resample::IconImage;
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::i18n::Tr;
use crate::render::widgets::{mp, xf_mul, xf_scale_about, xf_translate, Ui};
use crate::theme::Theme;

pub const CONSOLE_W: f32 = 1120.0;
pub const CONSOLE_H: f32 = 760.0;
/// No transparent margin: the window is the flat body itself (no drop shadow).
pub const CONSOLE_PAD: f32 = 0.0;
pub const CONSOLE_RADIUS: f32 = 14.0;
pub const PAGE_WIDGETS: usize = 0;
pub const PAGE_DOCK: usize = 1;
pub const PAGE_STUDIO: usize = 2;
pub const PAGE_SYSTEM: usize = 3;
/// Dedicated desktop-widget gallery (all 14 kinds, styles and dock previews).
pub const PAGE_GALLERY: usize = 4;
/// Status-bar items and pointer-reveal trigger.
pub const PAGE_STATUS: usize = 5;
/// Sidebar order, grouped like Atrium's settings:
/// 外观 (Appearance, Desktop) · 界面 (Status bar, Dock) · 更多 (Widgets, System).
pub const NAV_COUNT: usize = 6;
pub const NAV_STUDIO: usize = 0;
pub const NAV_DESKTOP: usize = 1;
pub const NAV_STATUS: usize = 2;
pub const NAV_DOCK: usize = 3;
pub const NAV_GALLERY: usize = 4;
pub const NAV_SYSTEM: usize = 5;

pub fn nav_page(nav: usize) -> usize {
    match nav {
        NAV_STUDIO => PAGE_STUDIO,
        NAV_DESKTOP => PAGE_WIDGETS,
        NAV_STATUS => PAGE_STATUS,
        NAV_DOCK => PAGE_DOCK,
        NAV_GALLERY => PAGE_GALLERY,
        NAV_SYSTEM => PAGE_SYSTEM,
        _ => PAGE_STUDIO,
    }
}

pub fn nav_selected(nav: usize, page: usize, _studio_tab: usize) -> bool {
    page == nav_page(nav)
}
/// Appearance sliders for the recycle card (material / blur / corners /
/// refraction).
pub const SLIDER_COUNT: usize = 4;
/// Desktop widget sliders: size / corner / material / blur / bottom gap.
pub const DESK_SLIDER_COUNT: usize = 5;
/// Dock slider slots (kept as 6 so the animation arrays also cover the
/// bottom-gap slider, which lives on the Dock page).
pub const DOCK_SLIDER_COUNT: usize = 6;
/// Dock sliders shown on the Appearance → Dock tab (icon size, magnify,
/// corner, material, blur). Bottom gap is a Dock-page setting.
pub const DOCK_TAB_SLIDER_COUNT: usize = 5;
/// Top status bar sliders on the Appearance → Top bar tab (opacity, corner;
/// material density follows the global material setting).
pub const TOPBAR_SLIDER_COUNT: usize = 3;
/// One slider card row shared by all Appearance categories.
pub const STUDIO_ROW_H: f32 = 40.0;
pub const STUDIO_TAB_COUNT: usize = 4;
const STUDIO_TAB_Y: f32 = 220.0;
const STUDIO_TAB_H: f32 = 34.0;
const STUDIO_CARD_Y: f32 = 266.0;
pub const TOGGLE_COUNT: usize = 8;
/// Toggle rows on the System page (live, motion, topmost, autostart).
pub const SYS_ROWS: usize = 4;
/// Number of status-bar item toggles on the Status bar page.
pub const STATUS_TOGGLE_COUNT: usize = 13;
/// Number of glass styles (aurora removed).
pub const STYLE_N: usize = 2;

/// Height of the draggable caption strip at the top of the window.
pub const CAPTION_H: f32 = 34.0;

type R4 = (f32, f32, f32, f32);

const SIDEBAR_W: f32 = 200.0;
const MX0: f32 = 224.0;
const MX1: f32 = 830.0;
const CW: f32 = MX1 - MX0;
/// Live preview column on the right (hidden on the full-width gallery page).
const PV_X: f32 = 852.0;
const PV_W: f32 = CONSOLE_W - PV_X - 24.0;
const PV_Y: f32 = 100.0;
const PV_H: f32 = CONSOLE_H - PV_Y - 24.0;
const NAV_X: f32 = 12.0;
const NAV_W: f32 = 176.0;
const NAV_H: f32 = 38.0;
/// Nav rows grouped under three captions (外观 / 界面 / 更多).
const NAV_YS: [f32; NAV_COUNT] = [98.0, 142.0, 210.0, 254.0, 322.0, 366.0];
const BTN_W: f32 = 42.0;
const BTN_H: f32 = 30.0;
/// Dock app tiles: four columns × three rows per page — up to 11 pinned apps
/// plus the add tile, with prev/next page buttons for the full pinned list.
pub const DOCK_PAGE_SIZE: usize = 11;
const DOCK_SLOT_COUNT: usize = 12;
const TILE_GAP: f32 = 6.0;
const TILE_H: f32 = 40.0;
const PIN_COLS: usize = 4;
const TILE_W: f32 = (CW - (PIN_COLS - 1) as f32 * TILE_GAP) / PIN_COLS as f32;
const DOCK_TOGGLE_H: f32 = 48.0;
const DOCK_GRID_GAP: f32 = 6.0;
const DOCK_OPTS_Y: f32 = 180.0;
const DOCK_BOTTOM_SLIDER_Y: f32 = 346.0;
const DOCK_BOTTOM_SLIDER_H: f32 = 40.0;
const TOPBAR_SHOW_Y: f32 = 388.0;
const TOPBAR_MODE_Y: f32 = 442.0;
const PINNED_TITLE_Y: f32 = 564.0;
const TILE_Y0: f32 = 578.0;

const SLIDER_X0: f32 = MX0 + 152.0;
const SLIDER_X1: f32 = MX1 - 76.0;
const SWATCH_X0: f32 = MX0 + 340.0;
const SWATCH_STEP: f32 = 36.0;
/// Visual radius of an accent swatch (the hit target is slightly larger).
const SWATCH_R: f32 = 11.0;
const DESK_CARD_Y: f32 = 238.0;
const DESK_TOGGLE_H: f32 = 64.0;
const SEG_CELL: f32 = 54.0;
const SEG_H: f32 = 30.0;
const TOGGLE_W: f32 = 44.0;
const TOGGLE_H: f32 = 24.0;

const STYLE_TW: f32 = (CW - (STYLE_N - 1) as f32 * TILE_GAP) / STYLE_N as f32;

fn contains(r: R4, x: f32, y: f32) -> bool {
    x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3
}

fn cx_of(r: R4) -> f32 {
    r.0 + r.2 * 0.5
}

fn cy_of(r: R4) -> f32 {
    r.1 + r.3 * 0.5
}

fn inset(r: R4, d: f32) -> R4 {
    (r.0 + d, r.1 + d, r.2 - 2.0 * d, r.3 - 2.0 * d)
}

/// Complete hit-testable geometry for one frame.
#[derive(Clone, Copy)]
pub struct Layout {
    pub close: R4,
    pub min: R4,
    pub nav: [R4; NAV_COUNT],
    // desktop page
    pub size_seg: R4,
    pub desk_toggle: R4,
    // dock page
    pub dock_on_toggle: R4,
    pub dock_labels_toggle: R4,
    pub dock_autohide_toggle: R4,
    pub dock_topmost_toggle: R4,
    pub dock_taskbar_toggle: R4,
    pub dock_fullscreen_dock_toggle: R4,
    pub top_bar_fs_seg: R4,
    pub dock_bottom_slider: R4,
    pub dock_prev: R4,
    pub dock_next: R4,
    pub top_bar_toggle: R4,
    pub top_bar_mode_seg: R4,
    pub tiles: [R4; DOCK_MAX + 1],
    // status page
    pub status_trigger_seg: R4,
    pub status_toggles: [R4; STATUS_TOGGLE_COUNT],
    // appearance page
    pub style_tiles: [R4; STYLE_N],
    pub studio_tabs: [R4; STUDIO_TAB_COUNT],
    pub sliders: [R4; DOCK_SLIDER_COUNT],
    pub swatches: [(f32, f32); 6],
    pub theme_seg: R4,
    pub accent_rim_toggle: R4,
    pub reset_btn: R4,
    // system page
    pub sys_rows: [R4; SYS_ROWS],
    pub open_cfg_btn: R4,
    /// Number of app tiles on the dock page (excluding the add tile).
    pub dock_len: usize,
    pub add_tile: Option<R4>,
}

pub fn layout(dock_len: usize) -> Layout {
    let dock_len = dock_len.min(DOCK_MAX);
    let close = (CONSOLE_W - 48.0, 3.0, BTN_W, BTN_H);
    let min = (CONSOLE_W - 92.0, 3.0, BTN_W, BTN_H);
    let nav: [R4; NAV_COUNT] =
        std::array::from_fn(|i| (NAV_X, NAV_YS[i.min(NAV_COUNT - 1)], NAV_W, NAV_H));
    let size_seg = (
        MX1 - 20.0 - 3.0 * SEG_CELL,
        110.0 + (92.0 - SEG_H) * 0.5,
        3.0 * SEG_CELL,
        SEG_H,
    );
    let dock_on_toggle = (
        MX1 - 20.0 - TOGGLE_W,
        110.0 + (68.0 - TOGGLE_H) * 0.5,
        TOGGLE_W,
        TOGGLE_H,
    );

    let tile_at = |k: usize| -> R4 {
        let col = k % PIN_COLS;
        let row = k / PIN_COLS;
        (
            MX0 + col as f32 * (TILE_W + TILE_GAP),
            TILE_Y0 + row as f32 * (TILE_H + TILE_GAP),
            TILE_W,
            TILE_H,
        )
    };
    let tiles: [R4; DOCK_MAX + 1] = std::array::from_fn(|k| {
        if k < DOCK_SLOT_COUNT {
            tile_at(k)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        }
    });
    let add_tile = if dock_len < DOCK_MAX {
        Some(tile_at(DOCK_SLOT_COUNT - 1))
    } else {
        None
    };
    let dock_prev = (MX1 - 118.0, PINNED_TITLE_Y - 15.0, 30.0, 24.0);
    let dock_next = (MX1 - 30.0, PINNED_TITLE_Y - 15.0, 30.0, 24.0);
    // Six behaviour cards in a compact two-column grid (three rows), each
    // with a title and an explanatory description, followed by the bottom-gap
    // slider and the top status bar controls.
    let grid_w = (CW - DOCK_GRID_GAP) * 0.5;
    let col0 = MX0;
    let col1 = MX0 + grid_w + DOCK_GRID_GAP;
    let dock_labels_toggle = (col0, DOCK_OPTS_Y, grid_w, DOCK_TOGGLE_H);
    let dock_autohide_toggle = (col1, DOCK_OPTS_Y, grid_w, DOCK_TOGGLE_H);
    let row1_y = DOCK_OPTS_Y + DOCK_TOGGLE_H + DOCK_GRID_GAP;
    let dock_topmost_toggle = (col0, row1_y, grid_w, DOCK_TOGGLE_H);
    let dock_taskbar_toggle = (col1, row1_y, grid_w, DOCK_TOGGLE_H);
    let row2_y = row1_y + DOCK_TOGGLE_H + DOCK_GRID_GAP;
    let dock_fullscreen_dock_toggle = (col0, row2_y, grid_w, DOCK_TOGGLE_H);
    let top_bar_fs_seg = (
        col1 + 14.0,
        row2_y + 22.0,
        grid_w - 28.0,
        22.0,
    );
    let dock_bottom_slider = (MX0, DOCK_BOTTOM_SLIDER_Y, CW, DOCK_BOTTOM_SLIDER_H);
    let top_bar_toggle = (MX0, TOPBAR_SHOW_Y, CW, DOCK_TOGGLE_H);
    let mode_w = 3.0 * 64.0;
    let top_bar_mode_seg = (
        MX1 - 16.0 - mode_w,
        TOPBAR_MODE_Y + (DOCK_TOGGLE_H - 30.0) * 0.5,
        mode_w,
        30.0,
    );

    let style_tiles: [R4; STYLE_N] = std::array::from_fn(|i| {
        (
            MX0 + i as f32 * (STYLE_TW + TILE_GAP),
            104.0,
            STYLE_TW,
            64.0,
        )
    });
    // Status bar page: trigger segmented card + two-column toggle grid.
    let trig_w = 4.0 * 74.0;
    let status_trigger_seg = (
        MX1 - 20.0 - trig_w,
        110.0 + (76.0 - 30.0) * 0.5,
        trig_w,
        30.0,
    );
    let status_toggles: [R4; STATUS_TOGGLE_COUNT] = std::array::from_fn(|i| {
        let col = i / 7;
        let row = i % 7;
        (
            MX0 + col as f32 * (CW * 0.5),
            214.0 + row as f32 * 52.0,
            CW * 0.5,
            52.0,
        )
    });
    let tab_gap = 10.0;
    let tab_w = (CW - tab_gap * (STUDIO_TAB_COUNT as f32 - 1.0)) / STUDIO_TAB_COUNT as f32;
    let studio_tabs: [R4; STUDIO_TAB_COUNT] = std::array::from_fn(|i| {
        (
            MX0 + i as f32 * (tab_w + tab_gap),
            STUDIO_TAB_Y,
            tab_w,
            STUDIO_TAB_H,
        )
    });
    let sliders: [R4; DOCK_SLIDER_COUNT] = std::array::from_fn(|i| {
        (
            MX0,
            STUDIO_CARD_Y + i as f32 * STUDIO_ROW_H,
            CW,
            STUDIO_ROW_H,
        )
    });
    let swatches: [(f32, f32); 6] =
        std::array::from_fn(|i| (SWATCH_X0 + i as f32 * SWATCH_STEP, 589.0));
    let theme_seg = (
        MX0 + 58.0,
        562.0 + (54.0 - SEG_H) * 0.5,
        3.0 * SEG_CELL,
        SEG_H,
    );
    let accent_rim_toggle = (MX0, 626.0, CW, 42.0);
    let reset_btn = (MX0, 678.0, 152.0, 32.0);
    let sys_rows: [R4; SYS_ROWS] =
        std::array::from_fn(|i| (MX0, 110.0 + i as f32 * 56.0, CW, 56.0));
    let open_cfg_btn = (MX1 - 20.0 - 144.0, 372.0 + 36.0, 144.0, 32.0);
    let desk_toggle = (
        MX1 - 20.0 - TOGGLE_W,
        DESK_CARD_Y + (DESK_TOGGLE_H - TOGGLE_H) * 0.5,
        TOGGLE_W,
        TOGGLE_H,
    );
    Layout {
        close,
        min,
        nav,
        size_seg,
        desk_toggle,
        dock_on_toggle,
        dock_labels_toggle,
        dock_autohide_toggle,
        dock_topmost_toggle,
        dock_taskbar_toggle,
        dock_fullscreen_dock_toggle,
        top_bar_fs_seg,
        dock_bottom_slider,
        dock_prev,
        dock_next,
        top_bar_toggle,
        top_bar_mode_seg,
        tiles,
        status_trigger_seg,
        status_toggles,
        style_tiles,
        studio_tabs,
        sliders,
        swatches,
        theme_seg,
        accent_rim_toggle,
        reset_btn,
        sys_rows,
        open_cfg_btn,
        dock_len,
        add_tile,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleHit {
    None,
    Close,
    Minimize,
    Nav(usize),
    SizeCell(usize),
    StyleCell(usize),
    Swatch(usize),
    ThemeCell(usize),
    /// Appearance category tab: 0 = recycle card, 1 = Dock, 2 = widgets.
    StudioTab(usize),
    /// Slider row in the active Appearance category (0..count-1).
    Slider(usize),
    Toggle(usize),
    DockToggle(usize),
    StatusToggle(usize),
    StatusTriggerCell(usize),
    TopBarModeCell(usize),
    TopBarFsCell(usize),
    Reset,
    DockTile(usize),
    RemoveItem(usize),
    AddApp,
    DockPagePrev,
    DockPageNext,
    OpenConfig,
    /// Gallery page: select a widget kind, add/remove it on the desktop or
    /// pin/unpin it on the dock.
    GallerySelect(usize),
    GalleryAdd,
    GalleryPin,
}

/// Toggle ids: 0 = Dock, 1 = live backdrop, 2 = rich motion, 3 = always on
/// top, 4 = start with Windows.
pub fn toggle_bool(s: &Settings, i: usize) -> bool {
    match i {
        0 => s.dock,
        1 => s.live,
        2 => s.motion,
        3 => s.topmost,
        4 => s.autostart,
        5 => s.widgets_on,
        6 => s.top_bar,
        _ => s.glass_accent_rim,
    }
}

/// Status-bar item toggles on the Status bar page.
pub fn status_toggle_bool(s: &Settings, i: usize) -> bool {
    match i {
        0 => s.status_start,
        1 => s.status_launchpad,
        2 => s.status_search,
        3 => s.status_weather,
        4 => s.status_task,
        5 => s.status_system,
        6 => s.status_wifi,
        7 => s.status_bluetooth,
        8 => s.status_battery,
        9 => s.status_media,
        10 => s.status_tray,
        11 => s.status_notifications,
        _ => s.status_control,
    }
}

pub fn set_status_toggle(s: &mut Settings, i: usize, on: bool) {
    match i {
        0 => s.status_start = on,
        1 => s.status_launchpad = on,
        2 => s.status_search = on,
        3 => s.status_weather = on,
        4 => s.status_task = on,
        5 => s.status_system = on,
        6 => s.status_wifi = on,
        7 => s.status_bluetooth = on,
        8 => s.status_battery = on,
        9 => s.status_media = on,
        10 => s.status_tray = on,
        11 => s.status_notifications = on,
        _ => s.status_control = on,
    }
}

/// Dock behaviour toggles: 0 = show names on hover, 1 = auto-hide,
/// 2 = keep the dock always on top, 3 = hide the native Windows taskbar,
/// 4 = hide the Dock in fullscreen.
pub fn dock_toggle_bool(s: &Settings, i: usize) -> bool {
    match i {
        0 => s.dock_labels,
        1 => s.dock_autohide,
        2 => s.dock_topmost,
        3 => s.hide_win_taskbar,
        _ => s.dock_fullscreen_autohide,
    }
}

fn cell_at(lx: f32, seg: R4, n: usize) -> usize {
    let cell = seg.2 / n as f32;
    (((lx - seg.0) / cell).floor() as i32).clamp(0, n as i32 - 1) as usize
}

/// Number of slider rows shown for one Appearance category tab.
pub fn studio_slider_count(tab: usize) -> usize {
    match tab {
        1 => DOCK_TAB_SLIDER_COUNT,
        2 => DESK_SLIDER_COUNT,
        3 => TOPBAR_SLIDER_COUNT,
        _ => SLIDER_COUNT,
    }
}

/// Number of pages of pinned-app tiles in the Dock settings page.
pub fn dock_page_count(dock_len: usize) -> usize {
    let n = dock_len.min(DOCK_MAX);
    n.div_ceil(DOCK_PAGE_SIZE).max(1)
}

/// Window-logical hit-testing for the active page.
#[cfg(test)]
pub fn hit_test(
    page: usize,
    lx: f32,
    ly: f32,
    dock_len: usize,
    studio_tab: usize,
) -> ConsoleHit {
    hit_test_page(page, lx, ly, dock_len, studio_tab, 0)
}

pub fn hit_test_page(
    page: usize,
    lx: f32,
    ly: f32,
    dock_len: usize,
    studio_tab: usize,
    dock_page: usize,
) -> ConsoleHit {
    let l = layout(dock_len);
    if contains(l.close, lx, ly) {
        return ConsoleHit::Close;
    }
    if contains(l.min, lx, ly) {
        return ConsoleHit::Minimize;
    }
            for (i, r) in l.nav.iter().enumerate() {
                if contains(*r, lx, ly) {
                    return ConsoleHit::Nav(i);
                }
            }
            match page {
                // nav/close/min handled above
        PAGE_WIDGETS => {
            if contains(l.size_seg, lx, ly) {
                return ConsoleHit::SizeCell(cell_at(lx, l.size_seg, 3));
            }
            if contains(l.desk_toggle, lx, ly) {
                return ConsoleHit::Toggle(5);
            }
        }
        PAGE_DOCK => {
            if contains(l.dock_on_toggle, lx, ly) {
                return ConsoleHit::Toggle(0);
            }
            if contains(l.dock_labels_toggle, lx, ly) {
                return ConsoleHit::DockToggle(0);
            }
            if contains(l.dock_autohide_toggle, lx, ly) {
                return ConsoleHit::DockToggle(1);
            }
            if contains(l.dock_topmost_toggle, lx, ly) {
                return ConsoleHit::DockToggle(2);
            }
            if contains(l.dock_taskbar_toggle, lx, ly) {
                return ConsoleHit::DockToggle(3);
            }
            if contains(l.dock_fullscreen_dock_toggle, lx, ly) {
                return ConsoleHit::DockToggle(4);
            }
            if contains(l.top_bar_fs_seg, lx, ly) {
                return ConsoleHit::TopBarFsCell(cell_at(lx, l.top_bar_fs_seg, 4));
            }
            if contains(l.top_bar_toggle, lx, ly) {
                return ConsoleHit::Toggle(6);
            }
            if contains(l.top_bar_mode_seg, lx, ly) {
                return ConsoleHit::TopBarModeCell(cell_at(lx, l.top_bar_mode_seg, 3));
            }
            let bs = l.dock_bottom_slider;
            if (bs.1..=bs.1 + bs.3).contains(&ly)
                && (SLIDER_X0 - 14.0..=SLIDER_X1 + 14.0).contains(&lx)
            {
                return ConsoleHit::Slider(5);
            }
            let total_pages = dock_page_count(l.dock_len);
            let page = dock_page.min(total_pages.saturating_sub(1));
            if total_pages > 1 {
                if contains(l.dock_prev, lx, ly) {
                    return ConsoleHit::DockPagePrev;
                }
                if contains(l.dock_next, lx, ly) {
                    return ConsoleHit::DockPageNext;
                }
            }
            let start = page * DOCK_PAGE_SIZE;
            let visible = l.dock_len.saturating_sub(start).min(DOCK_PAGE_SIZE);
            for (slot, t) in l.tiles.iter().take(visible).enumerate() {
                if contains(*t, lx, ly) {
                    if contains(remove_rect(*t), lx, ly) {
                        return ConsoleHit::RemoveItem(slot);
                    }
                    return ConsoleHit::DockTile(slot);
                }
            }
            if page + 1 == total_pages {
                if let Some(a) = l.add_tile {
                    if contains(a, lx, ly) {
                        return ConsoleHit::AddApp;
                    }
                }
            }
        }
        PAGE_STATUS => {
            if contains(l.status_trigger_seg, lx, ly) {
                return ConsoleHit::StatusTriggerCell(cell_at(lx, l.status_trigger_seg, 4));
            }
            for (i, r) in l.status_toggles.iter().enumerate() {
                if contains(*r, lx, ly) {
                    return ConsoleHit::StatusToggle(i);
                }
            }
        }
        PAGE_STUDIO => {
            for (i, r) in l.style_tiles.iter().enumerate() {
                if contains(*r, lx, ly) {
                    return ConsoleHit::StyleCell(i);
                }
            }
            for (i, r) in l.studio_tabs.iter().enumerate() {
                if contains(*r, lx, ly) {
                    return ConsoleHit::StudioTab(i);
                }
            }
            let rows = studio_slider_count(studio_tab).min(l.sliders.len());
            for (i, r) in l.sliders.iter().take(rows).enumerate() {
                if (r.1..=r.1 + r.3).contains(&ly)
                    && (SLIDER_X0 - 14.0..=SLIDER_X1 + 14.0).contains(&lx)
                {
                    return ConsoleHit::Slider(i);
                }
            }
            for (i, (sx, sy)) in l.swatches.iter().enumerate() {
                if (lx - sx).powi(2) + (ly - sy).powi(2) <= 16.0 * 16.0 {
                    return ConsoleHit::Swatch(i);
                }
            }
            if contains(l.theme_seg, lx, ly) {
                return ConsoleHit::ThemeCell(cell_at(lx, l.theme_seg, 3));
            }
            if contains(l.accent_rim_toggle, lx, ly) {
                return ConsoleHit::Toggle(7);
            }
            if contains(l.reset_btn, lx, ly) {
                return ConsoleHit::Reset;
            }
        }
        PAGE_SYSTEM => {
            for (i, r) in l.sys_rows.iter().enumerate() {
                if contains(*r, lx, ly) {
                    return ConsoleHit::Toggle(i + 1);
                }
            }
            if contains(l.open_cfg_btn, lx, ly) {
                return ConsoleHit::OpenConfig;
            }
        }
        PAGE_GALLERY => {
            let g = crate::render::gallery::layout();
            return match crate::render::gallery::hit_test(&g, lx, ly) {
                crate::render::gallery::GalleryHit::Select(i) => ConsoleHit::GallerySelect(i),
                crate::render::gallery::GalleryHit::Add => ConsoleHit::GalleryAdd,
                crate::render::gallery::GalleryHit::Pin => ConsoleHit::GalleryPin,
                crate::render::gallery::GalleryHit::None => ConsoleHit::None,
            };
        }
        _ => {}
    }
    ConsoleHit::None
}

/// Remove ("×") button inside an item tile.
fn remove_rect(tile: R4) -> R4 {
    (
        tile.0 + tile.2 - 30.0,
        tile.1 + (tile.3 - 24.0) * 0.5,
        24.0,
        24.0,
    )
}

pub fn slider_value_at(lx: f32) -> f32 {
    let pad = 10.0;
    ((lx - (SLIDER_X0 + pad)) / ((SLIDER_X1 - pad) - (SLIDER_X0 + pad))).clamp(0.0, 1.0)
}

fn slider_x(norm: f32) -> f32 {
    SLIDER_X0 + 10.0 + norm.clamp(0.0, 1.0) * (SLIDER_X1 - SLIDER_X0 - 20.0)
}

pub fn slider_norm(s: &Settings, idx: usize) -> f32 {
    let (lo, hi) = crate::config::CORNER_RANGE;
    match idx {
        0 => s.material.clamp(0.0, 1.0),
        1 => (s.blur / 48.0).clamp(0.0, 1.0),
        2 => ((s.corner - lo) / (hi - lo)).clamp(0.0, 1.0),
        _ => s.refraction.clamp(0.0, 1.0),
    }
}

pub fn apply_slider(s: &mut Settings, idx: usize, norm: f32) {
    let n = norm.clamp(0.0, 1.0);
    let (lo, hi) = crate::config::CORNER_RANGE;
    match idx {
        0 => s.material = n,
        1 => s.blur = (n * 48.0).round(),
        2 => s.corner = (lo + n * (hi - lo)).round(),
        _ => s.refraction = n,
    }
}

pub fn slider_text(s: &Settings, idx: usize) -> String {
    match idx {
        0 => format!("{:.0}%", s.material * 100.0),
        1 => format!("{:.0} px", s.blur),
        2 => format!("{:.0} px", s.corner),
        _ => format!("{:.0}%", s.refraction * 100.0),
    }
}

// ---- dock customisation sliders ---------------------------------------------

pub fn dock_slider_norm(s: &Settings, idx: usize) -> f32 {
    match idx {
        0 => {
            ((s.dock_icon - DOCK_ICON_RANGE.0) / (DOCK_ICON_RANGE.1 - DOCK_ICON_RANGE.0))
                .clamp(0.0, 1.0)
        }
        1 => ((s.dock_magnify - crate::config::DOCK_MAGNIFY_RANGE.0)
            / (crate::config::DOCK_MAGNIFY_RANGE.1 - crate::config::DOCK_MAGNIFY_RANGE.0))
            .clamp(0.0, 1.0),
        2 => {
            ((s.dock_corner - DOCK_CORNER_RANGE.0) / (DOCK_CORNER_RANGE.1 - DOCK_CORNER_RANGE.0))
                .clamp(0.0, 1.0)
        }
        3 => s.dock_material.clamp(0.0, 1.0),
        4 => (s.dock_blur / 48.0).clamp(0.0, 1.0),
        _ => {
            let (lo, hi) = crate::config::DOCK_BOTTOM_RANGE;
            ((s.dock_bottom - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    }
}

pub fn apply_dock_slider(s: &mut Settings, idx: usize, norm: f32) {
    let n = norm.clamp(0.0, 1.0);
    match idx {
        0 => {
            s.dock_icon = (DOCK_ICON_RANGE.0 + n * (DOCK_ICON_RANGE.1 - DOCK_ICON_RANGE.0)).round();
            // Keep the stored corner equal to what the new bar height can draw.
            s.dock_corner = s.dock_corner.min(dock_max_corner(s.dock_icon));
        }
        1 => {
            let (lo, hi) = crate::config::DOCK_MAGNIFY_RANGE;
            s.dock_magnify = lo + n * (hi - lo);
        }
        2 => {
            let want = (DOCK_CORNER_RANGE.0
                + n * (DOCK_CORNER_RANGE.1 - DOCK_CORNER_RANGE.0))
            .round();
            s.dock_corner = want.min(dock_max_corner(s.dock_icon));
        }
        3 => s.dock_material = n,
        4 => s.dock_blur = (n * 48.0).round(),
        _ => {
            let (lo, hi) = crate::config::DOCK_BOTTOM_RANGE;
            s.dock_bottom = (lo + n * (hi - lo)).round();
        }
    }
}

pub fn dock_slider_text(s: &Settings, idx: usize) -> String {
    match idx {
        0 => format!("{:.0} px", s.dock_icon),
        1 => format!("{:.0}%", s.dock_magnify * 100.0),
        2 => format!("{:.0} px", s.dock_corner),
        3 => format!("{}%", (s.dock_material.clamp(0.0, 1.0) * 100.0).round() as i32),
        4 => format!("{:.0} px", s.dock_blur),
        _ => format!("{:.0} px", s.dock_bottom),
    }
}

// ---- desktop widget sliders ------------------------------------------------

pub fn desk_slider_norm(s: &Settings, idx: usize) -> f32 {
    match idx {
        0 => {
            let (lo, hi) = crate::config::WIDGET_SCALE_RANGE;
            ((s.widget_scale - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
        1 => {
            let (lo, hi) = crate::config::WIDGET_CORNER_RANGE;
            ((s.widget_corner - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
        2 => s.widget_material.clamp(0.0, 1.0),
        3 => (s.widget_blur / 48.0).clamp(0.0, 1.0),
        _ => {
            let (lo, hi) = crate::config::WIDGET_BOTTOM_RANGE;
            ((s.widget_bottom - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    }
}

pub fn apply_desk_slider(s: &mut Settings, idx: usize, norm: f32) {
    let n = norm.clamp(0.0, 1.0);
    match idx {
        0 => {
            let (lo, hi) = crate::config::WIDGET_SCALE_RANGE;
            // 5 % steps read cleanly and round back nicely.
            let v = ((lo + n * (hi - lo)) * 20.0).round() / 20.0;
            s.widget_scale = v.clamp(lo, hi);
        }
        1 => {
            let (lo, hi) = crate::config::WIDGET_CORNER_RANGE;
            s.widget_corner = (lo + n * (hi - lo)).round();
        }
        2 => s.widget_material = n,
        3 => s.widget_blur = (n * 48.0).round(),
        _ => {
            let (lo, hi) = crate::config::WIDGET_BOTTOM_RANGE;
            s.widget_bottom = ((lo + n * (hi - lo)) / 4.0).round() * 4.0;
            s.widget_bottom = s.widget_bottom.clamp(lo, hi);
        }
    }
}

pub fn desk_slider_text(s: &Settings, idx: usize) -> String {
    match idx {
        0 => format!("{:.0}%", s.widget_scale * 100.0),
        1 => format!("{:.0} px", s.widget_corner),
        2 => format!("{:.0}%", s.widget_material * 100.0),
        3 => format!("{:.0} px", s.widget_blur),
        _ => format!("{:.0} px", s.widget_bottom),
    }
}

// ---- top status bar sliders -------------------------------------------------

pub fn top_bar_slider_norm(s: &Settings, idx: usize) -> f32 {
    match idx {
        0 => {
            let (lo, hi) = crate::config::TOPBAR_CORNER_RANGE;
            ((s.top_bar_corner - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
        1 => s.top_bar_material.clamp(0.0, 1.0),
        _ => (s.top_bar_blur / 48.0).clamp(0.0, 1.0),
    }
}

pub fn apply_top_bar_slider(s: &mut Settings, idx: usize, norm: f32) {
    let n = norm.clamp(0.0, 1.0);
    match idx {
        0 => {
            let (lo, hi) = crate::config::TOPBAR_CORNER_RANGE;
            s.top_bar_corner = (lo + n * (hi - lo)).round();
        }
        1 => s.top_bar_material = n,
        _ => s.top_bar_blur = (n * 48.0).round(),
    }
}

pub fn top_bar_slider_text(s: &Settings, idx: usize) -> String {
    match idx {
        0 => format!("{:.0} px", s.top_bar_corner),
        1 => format!("{}%", (s.top_bar_material.clamp(0.0, 1.0) * 100.0).round() as i32),
        _ => format!("{:.0} px", s.top_bar_blur),
    }
}

/// Appearance category slider helpers (tab 0 recycle, 1 Dock, 2 widgets,
/// 3 top status bar).
pub fn studio_slider_label(tr: Tr, tab: usize, idx: usize) -> &'static str {
    match tab {
        1 => tr.dock_slider_label(idx),
        2 => match idx {
            0 => tr.desk_size_label(),
            1 => tr.desk_corner_label(),
            2 => tr.desk_material_label(),
            3 => tr.desk_blur_label(),
            _ => tr.desk_bottom_label(),
        },
        3 => tr.top_bar_slider_label(idx),
        _ => tr.slider_label(idx),
    }
}

pub fn studio_slider_text(s: &Settings, tab: usize, idx: usize) -> String {
    match tab {
        1 => dock_slider_text(s, idx),
        2 => desk_slider_text(s, idx),
        3 => top_bar_slider_text(s, idx),
        _ => slider_text(s, idx),
    }
}

pub fn window_size(scale: f32) -> (u32, u32) {
    (
        ((CONSOLE_W + 2.0 * CONSOLE_PAD) * scale)
            .round()
            .max(64.0) as u32,
        ((CONSOLE_H + 2.0 * CONSOLE_PAD) * scale)
            .round()
            .max(64.0) as u32,
    )
}

pub fn logical_point(px: f32, py: f32, win_w: f32, win_h: f32, scale: f32) -> (f32, f32) {
    let ox = (win_w - CONSOLE_W * scale) * 0.5;
    let oy = (win_h - CONSOLE_H * scale) * 0.5;
    ((px - ox) / scale, (py - oy) / scale)
}

// ---------------------------------------------------------------------------
// View: animated values + current state for one frame
// ---------------------------------------------------------------------------

/// Resolved animation values handed to the painter.
#[derive(Clone)]
pub struct ConsoleFx {
    pub intro: f32,
    pub page_t: f32,
    pub h_close: f32,
    pub p_close: f32,
    pub h_min: f32,
    pub p_min: f32,
    pub h_nav: [f32; NAV_COUNT],
    pub toggle: [f32; TOGGLE_COUNT],
    pub h_toggle: [f32; TOGGLE_COUNT],
    pub size_t: f32,
    pub theme_t: f32,
    pub swatch_t: f32,
    pub h_swatch: [f32; 6],
    pub style_t: f32,
    pub h_style: [f32; STYLE_N],
    pub status_toggle: [f32; STATUS_TOGGLE_COUNT],
    pub h_status_toggle: [f32; STATUS_TOGGLE_COUNT],
    pub trigger_t: f32,
    pub slider: [f32; SLIDER_COUNT],
    pub h_slider: [f32; SLIDER_COUNT],
    pub dock_slider: [f32; DOCK_SLIDER_COUNT],
    pub h_dock_slider: [f32; DOCK_SLIDER_COUNT],
    pub desk_slider: [f32; DESK_SLIDER_COUNT],
    pub h_desk_slider: [f32; DESK_SLIDER_COUNT],
    pub dock_toggle: [f32; 5],
    pub h_dock_toggle: [f32; 5],
    pub top_bar_slider: [f32; TOPBAR_SLIDER_COUNT],
    pub h_top_bar_slider: [f32; TOPBAR_SLIDER_COUNT],
    pub top_bar_mode_t: f32,
    pub top_bar_fs_t: f32,
    pub h_tile: [f32; DOCK_MAX + 1],
    pub h_remove: [f32; DOCK_MAX],
    pub h_reset: f32,
    pub h_cfg: f32,
}

pub struct ConsoleView<'a> {
    pub scale: f32,
    pub tr: Tr,
    pub s: &'a Settings,
    /// Real application icons of the pinned dock apps (shared with the dock).
    pub dock_icons: &'a std::collections::HashMap<String, IconImage>,
    pub status_line: String,
    pub fx: &'a ConsoleFx,
    pub page: usize,
    /// Current page of the pinned-app tile grid on the Dock settings page.
    pub dock_page: usize,
    /// Appearance page active category tab (0 recycle, 1 Dock, 2 widgets).
    pub studio_tab: usize,
    pub hover: ConsoleHit,
    pub pressed: ConsoleHit,
    pub slider_active: Option<usize>,
    /// Gallery page: selected widget kind and the widgets that exist on the
    /// desktop / are pinned to the dock.
    pub gallery_sel: usize,
    pub gallery_desktop: [bool; crate::render::gallery::KINDS],
    pub gallery_pinned: [bool; crate::render::gallery::KINDS],
    /// Live widget world + sample content for the gallery previews.
    pub world: &'a crate::widgets::WidgetWorld,
    pub contents: &'a [crate::widgets::WidgetContent; crate::render::gallery::KINDS],
}

// ---------------------------------------------------------------------------
// Theme-aware tokens (Windows 11 Settings light / dark)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Ink {
    pri: Rgba,
    sec: Rgba,
    ter: Rgba,
    card: Rgba,
    card_hover: Rgba,
    border: Rgba,
    card_hover_border: Rgba,
    hover: Rgba,
    track: Rgba,
    accent: Rgba,
    accent_on: Rgba,
    main_bg: Rgba,
    side_top: Rgba,
    side_bottom: Rgba,
    seg_bg: Rgba,
    seg_knob: Rgba,
    danger: Rgba,
    divider: Rgba,
}

impl Ink {
    fn new(theme: &Theme) -> Self {
        let acc = theme.accent.solid;
        let acc_lum = 0.2126 * acc.r + 0.7152 * acc.g + 0.0722 * acc.b;
        let accent_on = if acc_lum > 0.58 {
            Rgba::hex(0x0B2115, 0.96)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.98)
        };
        if theme.is_dark() {
            let deep = Rgba::hex(0x14161A, 1.0);
            Self {
                pri: Rgba::hex(0xF7F7F7, 1.0),
                sec: Rgba::hex(0xD2D2D2, 1.0),
                ter: Rgba::hex(0xABABAB, 1.0),
                card: Rgba::new(1.0, 1.0, 1.0, 0.070),
                card_hover: Rgba::new(1.0, 1.0, 1.0, 0.11),
                border: Rgba::new(1.0, 1.0, 1.0, 0.095),
                card_hover_border: Rgba::new(1.0, 1.0, 1.0, 0.20),
                hover: Rgba::new(1.0, 1.0, 1.0, 0.085),
                track: Rgba::new(1.0, 1.0, 1.0, 0.36),
                accent: acc,
                accent_on,
                main_bg: Rgba::hex(0x17191D, 1.0),
                side_top: acc.lerp(deep, 0.84),
                side_bottom: Rgba::hex(0x1C1F24, 1.0),
                seg_bg: Rgba::new(1.0, 1.0, 1.0, 0.065),
                seg_knob: Rgba::new(1.0, 1.0, 1.0, 0.17),
                danger: Rgba::hex(0xFF6B6B, 1.0),
                divider: Rgba::new(1.0, 1.0, 1.0, 0.07),
            }
        } else {
            let pale = Rgba::hex(0xF3F7F4, 1.0);
            Self {
                pri: Rgba::hex(0x141414, 1.0),
                sec: Rgba::hex(0x424242, 1.0),
                ter: Rgba::hex(0x666666, 1.0),
                card: Rgba::new(1.0, 1.0, 1.0, 0.90),
                card_hover: Rgba::new(1.0, 1.0, 1.0, 0.99),
                border: Rgba::new(0.0, 0.0, 0.0, 0.075),
                card_hover_border: Rgba::new(0.0, 0.0, 0.0, 0.17),
                hover: Rgba::new(0.0, 0.0, 0.0, 0.05),
                track: Rgba::new(0.0, 0.0, 0.0, 0.30),
                accent: acc,
                accent_on,
                main_bg: Rgba::hex(0xF4F6F8, 1.0),
                side_top: acc.lerp(pale, 0.84),
                side_bottom: Rgba::hex(0xEEF1F3, 1.0),
                seg_bg: Rgba::new(0.0, 0.0, 0.0, 0.050),
                seg_knob: Rgba::new(1.0, 1.0, 1.0, 0.95),
                danger: Rgba::hex(0xC42B1C, 1.0),
                divider: Rgba::new(0.0, 0.0, 0.0, 0.07),
            }
        }
    }

    fn is_light(&self) -> bool {
        self.pri.r < 0.5
    }
}

fn fill_rect_r(pix: &mut Pixmap, r: R4, radius: f32, color: Rgba, xf: Transform) {
    if r.2 > 0.0 && r.3 > 0.0 && color.a > 0.001 {
        fill_rrect(pix, r.0, r.1, r.2, r.3, radius, &solid_paint(color), xf);
    }
}

fn stroke_rect_r(pix: &mut Pixmap, r: R4, radius: f32, width: f32, color: Rgba, xf: Transform) {
    if r.2 > 0.0 && r.3 > 0.0 && color.a > 0.001 {
        stroke_rrect(pix, r.0, r.1, r.2, r.3, radius, width, &solid_paint(color), xf);
    }
}

/// Draws an icon (from its mip chain) centred at `(cx, cy)` in physical px.
fn draw_icon(pix: &mut Pixmap, src: &IconImage, cx: f32, cy: f32, size: f32) {
    src.draw(pix, cx, cy, size, 1.0, Transform::identity());
}

/// Windows 11 Settings card: translucent surface + hairline border.
fn card(pix: &mut Pixmap, r: R4, radius: f32, bg: Rgba, border: Rgba, xf: Transform) {
    if r.2 <= 0.5 || r.3 <= 0.5 {
        return;
    }
    let radius = radius.max(12.0).min(r.2 * 0.5).min(r.3 * 0.5);
    fill_rect_r(pix, r, radius, bg, xf);
    stroke_rect_r(pix, inset(r, 0.5), radius - 0.5, 1.0, border, xf);
}

// ---- text helpers: horizontally aligned + vertically centred on `center_y` --

#[allow(clippy::too_many_arguments)]
fn text_at(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    s: &str,
    anchor_x: f32,
    center_y: f32,
    align: u8, // 0 = left, 1 = centre, 2 = right
    font: FontId,
    px: f32,
    color: Rgba,
) {
    if s.is_empty() {
        return;
    }
    let mut ui = Ui::new(xf, text);
    let w = ui.width(s, font, px);
    let x = match align {
        1 => anchor_x - w * 0.5,
        2 => anchor_x - w,
        _ => anchor_x,
    };
    let base = ui.base_center(font, px, center_y);
    ui.draw(pix, s, x, base, font, px, color, 1.0);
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

// ---------------------------------------------------------------------------
// Base layer: flat solid surface + static glass style swatches
// ---------------------------------------------------------------------------

/// Paints the window chrome (shadow, solid body, hairline border) and the
/// static style swatches of the Appearance page. Deliberately cheap: no screen
/// capture, no backdrop blur and no per-pixel glass shader, so the settings
/// window stays smooth on any machine.
pub fn render_base(pix: &mut Pixmap, v: &ConsoleView, theme: &Theme) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    pix.data_mut().fill(0);
    let s = v.scale;
    let dark = theme.is_dark();
    let ox = (ww - CONSOLE_W * s) * 0.5;
    let oy = (wh - CONSOLE_H * s) * 0.5;
    let body = (ox, oy, CONSOLE_W * s, CONSOLE_H * s);
    let radius = CONSOLE_RADIUS * s;

    // ---- opaque body: pastel accent sidebar fading into a calm main pane ----
    // A single horizontal multi-stop gradient keeps the rounded silhouette
    // clean while giving the left rail the subtle tinted look of Atrium's
    // settings window.
    let ink = Ink::new(theme);
    let side_f = SIDEBAR_W / CONSOLE_W;
    let stops = [
        (0.0, ink.side_top),
        (side_f * 0.94, ink.side_bottom),
        (side_f + 0.014, ink.main_bg),
        (1.0, ink.main_bg),
    ];
    if let Some(p) = gradient_paint(0.0, 0.0, CONSOLE_W, 0.0, &stops) {
        fill_rrect(
            pix,
            body.0,
            body.1,
            body.2,
            body.3,
            radius,
            &p,
            Transform::identity(),
        );
    } else {
        fill_rrect(
            pix,
            body.0,
            body.1,
            body.2,
            body.3,
            radius,
            &solid_paint(ink.main_bg),
            Transform::identity(),
        );
    }
    // Hairline divider between the rail and the main pane.
    fill_rrect(
        pix,
        body.0 + SIDEBAR_W * s,
        body.1 + 1.0,
        1.0,
        body.3 - 2.0,
        0.0,
        &solid_paint(if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.07)
        } else {
            Rgba::new(0.0, 0.0, 0.0, 0.055)
        }),
        Transform::identity(),
    );
    let border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.09)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.10)
    };
    stroke_rrect(
        pix,
        body.0 + 0.5,
        body.1 + 0.5,
        body.2 - 1.0,
        body.3 - 1.0,
        radius - 0.5,
        1.0,
        &solid_paint(border),
        Transform::identity(),
    );

    // ---- appearance page: three static material swatches ----
    if v.page == PAGE_STUDIO {
        let l = layout(v.s.dock_items.len());
        let xf = Transform::from_row(s, 0.0, 0.0, s, ox, oy);
        for (i, r) in l.style_tiles.iter().enumerate() {
            paint_style_swatch(pix, *r, GlassStyle::ALL[i], theme, xf);
        }
    }
}

/// Static vector preview of one glass material (no capture / shader):
/// - Crystal: clear refracting glass with a bright bevel on all four edges.
/// - Aurora : the same glass with a diagonal beam of accent light.
/// - Mist   : milky frosted glass with no refraction.
fn paint_style_swatch(pix: &mut Pixmap, r: R4, style: GlassStyle, theme: &Theme, xf: Transform) {
    let acc = &theme.accent;
    let dark = theme.is_dark();
    let white = Rgba::new(1.0, 1.0, 1.0, 1.0);
    let radius = 10.0;
    let path = crate::gfx::canvas::rrect_path(r.0, r.1, r.2, r.3, radius);
    let stops: Vec<(f32, Rgba)> = match style {
        GlassStyle::Crystal => vec![
            (0.0, acc.from.with_a(0.66)),
            (0.55, acc.to.with_a(0.46)),
            (1.0, white.with_a(if dark { 0.16 } else { 0.52 })),
        ],
        GlassStyle::Mist => vec![
            (0.0, white.with_a(if dark { 0.30 } else { 0.80 })),
            (0.5, Rgba::hex(0xD9E2F2, 1.0).with_a(if dark { 0.16 } else { 0.52 })),
            (1.0, Rgba::hex(0xEEF2F8, 1.0).with_a(if dark { 0.10 } else { 0.34 })),
        ],
    };
    if let Some(p) = gradient_paint(r.0, r.1, r.0 + r.2 * 0.9, r.1 + r.3, &stops) {
        fill_rrect(pix, r.0, r.1, r.2, r.3, radius, &p, xf);
    }
    let overlay = |pix: &mut Pixmap, stops: &[(f32, Rgba)], x0: f32, y0: f32, x1: f32, y1: f32| {
        if let (Some(shader), Some(path)) = (
            linear_shader(x0, y0, x1, y1, stops),
            path.as_ref(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: true,
                ..Default::default()
            };
            pix.fill_path(path, &paint, FillRule::Winding, xf, None);
        }
    };
    match style {
        GlassStyle::Crystal => {
            // Refraction cue: two soft vertical bands hugging the side edges.
            overlay(
                pix,
                &[
                    (0.0, white.with_a(0.26)),
                    (0.10, white.with_a(0.0)),
                    (0.90, white.with_a(0.0)),
                    (1.0, white.with_a(0.22)),
                ],
                r.0,
                r.1,
                r.0 + r.2,
                r.1,
            );
            overlay(
                pix,
                &[
                    (0.0, white.with_a(0.42)),
                    (0.55, white.with_a(0.0)),
                    (1.0, Rgba::new(0.0, 0.0, 0.0, 0.10)),
                ],
                r.0,
                r.1,
                r.0,
                r.1 + r.3,
            );
            // All-round bevel highlight.
            stroke_rrect(
                pix,
                r.0 + 1.4,
                r.1 + 1.4,
                r.2 - 2.8,
                r.3 - 2.8,
                radius - 1.4,
                1.6,
                &solid_paint(white.with_a(if dark { 0.34 } else { 0.72 })),
                xf,
            );
            stroke_rrect(
                pix,
                r.0 + 4.0,
                r.1 + 4.0,
                r.2 - 8.0,
                r.3 - 8.0,
                radius - 3.6,
                1.0,
                &solid_paint(white.with_a(0.16)),
                xf,
            );
        }
        GlassStyle::Mist => {
            // Flat fogged sheet: a soft diagonal haze, no refraction, no bevel.
            overlay(
                pix,
                &[
                    (0.0, white.with_a(if dark { 0.10 } else { 0.30 })),
                    (0.45, white.with_a(0.0)),
                    (0.75, white.with_a(if dark { 0.08 } else { 0.20 })),
                    (1.0, white.with_a(if dark { 0.16 } else { 0.42 })),
                ],
                r.0,
                r.1,
                r.0 + r.2,
                r.1 + r.3,
            );
            stroke_rrect(
                pix,
                r.0 + 0.5,
                r.1 + 0.5,
                r.2 - 1.0,
                r.3 - 1.0,
                radius - 0.5,
                1.0,
                &solid_paint(white.with_a(if dark { 0.22 } else { 0.50 })),
                xf,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// UI layer
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn paint_ui(
    pix: &mut Pixmap,
    v: &ConsoleView,
    theme: &Theme,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    let s = v.scale;
    let ox = (ww - CONSOLE_W * s) * 0.5;
    let oy = (wh - CONSOLE_H * s) * 0.5;
    let ie = Ease::OutCubic.apply(v.fx.intro.clamp(0.0, 1.0));
    let local = xf_mul(
        xf_scale_about(0.965 + 0.035 * ie, CONSOLE_W * 0.5, CONSOLE_H * 0.5),
        Transform::from_translate(0.0, (1.0 - ie) * 12.0),
    );
    let base_phys = Transform::from_row(s, 0.0, 0.0, s, ox, oy);
    let xf = xf_mul(base_phys, local);
    let ink = Ink::new(theme);
    let l = layout(v.s.dock_items.len());

    paint_sidebar(pix, v, &ink, &l, xf, text, brand);

    // window buttons
    paint_window_buttons(pix, v, &ink, &l, xf);

    // page header
    let (title, sub) = match v.page {
        PAGE_WIDGETS => (v.tr.console_title_widgets(), v.tr.console_sub_widgets()),
        PAGE_DOCK => (v.tr.console_title_dock(), v.tr.console_sub_dock()),
        PAGE_STATUS => (v.tr.console_title_status(), v.tr.console_sub_status()),
        PAGE_STUDIO => (v.tr.console_title_studio(), v.tr.console_sub_studio()),
        PAGE_GALLERY => (v.tr.console_title_gallery(), v.tr.console_sub_gallery()),
        _ => (v.tr.console_title_system(), v.tr.console_sub_system()),
    };
    text_at(pix, text, xf, title, MX0, 38.0, 0, FontId::Bold, 26.0, ink.pri);
    text_at(pix, text, xf, sub, MX0, 70.0, 0, FontId::Regular, 12.5, ink.ter);

    // Live indicator pill next to the window buttons.
    if v.page != PAGE_GALLERY {
        let en = !v.tr.zh;
        let pill: R4 = (CONSOLE_W - 206.0, 11.0, 94.0, 25.0);
        fill_rect_r(pix, pill, 12.5, ink.card, xf);
        stroke_rect_r(pix, inset(pill, 0.5), 12.0, 1.0, ink.border, xf);
        fill_circle(
            pix,
            pill.0 + 15.0,
            cy_of(pill),
            3.5,
            &solid_paint(Rgba::hex(0x30D158, 1.0)),
            xf,
        );
        text_at(
            pix,
            text,
            xf,
            if en { "Live preview" } else { "实时预览" },
            pill.0 + 25.0,
            cy_of(pill),
            0,
            FontId::Bold,
            11.5,
            ink.sec,
        );
    }

    // page content slides up a few pixels as the page spring settles
    let slide = (1.0 - Ease::OutCubic.apply(v.fx.page_t.clamp(0.0, 1.0))) * 10.0;
    let xf_page = xf_mul(xf, xf_translate(0.0, slide));
    match v.page {
        PAGE_WIDGETS => paint_widgets(pix, v, &ink, &l, xf_page, text, brand),
        PAGE_DOCK => paint_dock_page(pix, v, &ink, &l, xf_page, text, brand),
        PAGE_STATUS => paint_status_page(pix, v, &ink, &l, xf_page, text),
        PAGE_STUDIO => paint_studio(pix, v, &ink, &l, xf_page, text),
        PAGE_GALLERY => paint_gallery(pix, v, &ink, text),
        _ => paint_system(pix, v, &ink, &l, xf_page, text, brand),
    }
    if v.page != PAGE_GALLERY {
        paint_preview(pix, v, &ink, xf, text, theme);
    }
}

/// Right-hand live preview column: a miniature desktop scene that reacts in
/// real time to the current theme, accent, glass style and page toggles.
fn paint_preview(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    xf: Transform,
    text: &mut TextSystem,
    theme: &Theme,
) {
    let en = !v.tr.zh;
    let r: R4 = (PV_X, PV_Y, PV_W, PV_H);
    let dark0 = theme.is_dark();
    // Rounded wallpaper card: vertical gradient mixed with the accent colour
    // plus a diagonal accent sheen, all clipped to the rounded silhouette.
    let top = if dark0 {
        theme.accent.solid.lerp(Rgba::hex(0x1A2430, 1.0), 0.72).with_a(1.0)
    } else {
        theme.accent.solid.lerp(Rgba::hex(0xD7E7EF, 1.0), 0.78).with_a(1.0)
    };
    let bot = if dark0 {
        Rgba::hex(0x0D141C, 1.0)
    } else {
        theme.accent.solid.lerp(Rgba::hex(0x7EA69E, 1.0), 0.74).with_a(1.0)
    };
    if let Some(p) = gradient_paint(r.0, r.1, r.0, r.1 + r.3, &[(0.0, top), (1.0, bot)]) {
        fill_rrect(pix, r.0, r.1, r.2, r.3, 20.0, &p, xf);
    } else {
        fill_rrect(pix, r.0, r.1, r.2, r.3, 20.0, &solid_paint(ink.main_bg), xf);
    }
    if let Some(p) = gradient_paint(
        r.0,
        r.1 + r.3 * 0.12,
        r.0 + r.2,
        r.1 + r.3 * 0.56,
        &[
            (0.0, Rgba::new(1.0, 1.0, 1.0, if dark0 { 0.16 } else { 0.30 })),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_rrect(pix, r.0, r.1, r.2, r.3, 20.0, &p, xf);
    }

    // Header caption inside the preview card.
    let label = if en { "Live preview" } else { "实时预览" };
    text_at(
        pix,
        text,
        xf,
        label,
        r.0 + 16.0,
        r.1 + 24.0,
        0,
        FontId::Bold,
        11.5,
        if dark0 {
            Rgba::new(1.0, 1.0, 1.0, 0.86)
        } else {
            Rgba::hex(0x1B2A26, 0.80)
        },
    );
    let sub = match v.page {
        PAGE_STATUS => {
            if en { "Status bar · entries reflect toggles" } else { "状态栏 · 开关实时反映" }
        }
        PAGE_DOCK => {
            if en { "Dock · pinned apps" } else { "Dock 栏 · 固定应用" }
        }
        PAGE_STUDIO => {
            if en { "Material · theme" } else { "材质 · 主题" }
        }
        PAGE_WIDGETS => {
            if en { "Desktop · recycle & widgets" } else { "桌面 · 回收站与小组件" }
        }
        _ => {
            if en { "System & behaviour" } else { "系统与行为" }
        }
    };
    text_at(
        pix,
        text,
        xf,
        sub,
        r.0 + 16.0,
        r.1 + 42.0,
        0,
        FontId::Regular,
        10.5,
        if dark0 {
            Rgba::new(1.0, 1.0, 1.0, 0.64)
        } else {
            Rgba::hex(0x1B2A26, 0.60)
        },
    );

    // ---- mini desktop widgets / dock / bar depending on the page ----
    match v.page {
        PAGE_DOCK => {
            // Floating mini Dock capsule near the bottom of the preview.
            let dw = (r.2 - 36.0).min(196.0);
            let dx = r.0 + (r.2 - dw) * 0.5;
            let dy = r.1 + r.3 - 86.0;
            let cap: R4 = (dx, dy, dw, 46.0);
            fill_rect_r(
                pix,
                cap,
                23.0,
                if theme.is_dark() {
                    Rgba::new(1.0, 1.0, 1.0, 0.14)
                } else {
                    Rgba::new(1.0, 1.0, 1.0, 0.52)
                },
                xf,
            );
            stroke_rect_r(pix, inset(cap, 0.5), 22.5, 1.0, Rgba::new(1.0, 1.0, 1.0, 0.42), xf);
            let targets: Vec<&String> = v.s.dock_items.iter().map(|d| &d.target).take(6).collect();
            let n = targets.len().max(1) as f32;
            let step = (dw - 28.0) / n;
            for (i, t) in targets.iter().enumerate() {
                let icx = dx + 14.0 + step * (i as f32 + 0.5);
                let icy = dy + 23.0;
                if let Some(icon) = v.dock_icons.get(*t) {
                    draw_icon(pix, icon, icx * xf.sx, icy * xf.sx, 30.0 * xf.sx);
                } else {
                    fill_circle(
                        pix,
                        icx,
                        icy,
                        11.0,
                        &solid_paint(theme.accent.solid.with_a(0.85)),
                        xf,
                    );
                }
            }
            // Recycle dock bubble example.
            let bub: R4 = (dx + dw - 4.0, dy - 44.0, 40.0, 40.0);
            fill_circle(pix, cx_of(bub), cy_of(bub), 20.0, &solid_paint(theme.accent.solid.with_a(0.92)), xf);
            ui_icons::draw(pix, UiIcon::Trash, cx_of(bub), cy_of(bub), 18.0, Rgba::new(1.0, 1.0, 1.0, 0.95), xf);
        }
        PAGE_STUDIO => {
            // Big glass material sample card + accent / theme chips.
            let g: R4 = (r.0 + 20.0, r.1 + 78.0, r.2 - 40.0, 136.0);
            let dark = theme.is_dark();
            let mist = v.s.glass == GlassStyle::Mist;
            let mat = v.s.material.clamp(0.0, 1.0);
            let base = if mist {
                if dark {
                    Rgba::new(0.82, 0.86, 0.92, 0.20 + 0.36 * mat)
                } else {
                    Rgba::new(1.0, 1.0, 1.0, 0.34 + 0.44 * mat)
                }
            } else if dark {
                theme.accent.solid.lerp(Rgba::new(0.1, 0.14, 0.18, 1.0), 0.45).with_a(0.30 + 0.35 * mat)
            } else {
                theme.accent.solid.lerp(Rgba::WHITE, 0.55).with_a(0.30 + 0.38 * mat)
            };
            fill_rrect(pix, g.0, g.1, g.2, g.3, 18.0, &solid_paint(base), xf);
            stroke_rrect(pix, g.0 + 1.0, g.1 + 1.0, g.2 - 2.0, g.3 - 2.0, 17.0, 1.5, &solid_paint(if v.s.glass_accent_rim { theme.accent.solid.with_a(0.85) } else { Rgba::new(1.0, 1.0, 1.0, 0.45) }), xf);
            text_at(
                pix,
                text,
                xf,
                v.tr.glass_name(v.s.glass),
                cx_of(g),
                g.1 + 44.0,
                1,
                FontId::Bold,
                18.0,
                if dark || mist { Rgba::new(1.0, 1.0, 1.0, 0.94) } else { Rgba::new(0.1, 0.16, 0.14, 0.92) },
            );
            text_at(
                pix,
                text,
                xf,
                &format!("{} {:.0}%", if en { "Material" } else { "材质" }, mat * 100.0),
                cx_of(g),
                g.1 + 70.0,
                1,
                FontId::Regular,
                11.5,
                if dark {
                    Rgba::new(1.0, 1.0, 1.0, 0.72)
                } else {
                    Rgba::hex(0x1B2A26, 0.66)
                },
            );
            // Accent swatch row under the sample.
            for (i, a) in Accent::ALL.iter().enumerate() {
                let acc = crate::theme::accent_colors(*a, dark);
                let sx = r.0 + 28.0 + i as f32 * 28.0;
                let sy = r.1 + 258.0;
                fill_circle(pix, sx, sy, 9.0, &solid_paint(acc.solid), xf);
                if v.s.accent == *a {
                    stroke_circle(pix, sx, sy, 12.5, 2.0, Rgba::new(1.0, 1.0, 1.0, 0.92), xf);
                }
            }
        }
        PAGE_WIDGETS => {
            // Mini recycle card + two widget tiles.
            let c: R4 = (r.0 + 20.0, r.1 + 82.0, r.2 - 40.0, 74.0);
            fill_rrect(pix, c.0, c.1, c.2, c.3, 16.0, &solid_paint(if theme.is_dark() { Rgba::new(1.0, 1.0, 1.0, 0.12) } else { Rgba::new(1.0, 1.0, 1.0, 0.62) }), xf);
            stroke_rrect(pix, c.0 + 0.5, c.1 + 0.5, c.2 - 1.0, c.3 - 1.0, 15.5, 1.0, &solid_paint(theme.accent.solid.with_a(0.45)), xf);
            ui_icons::draw(pix, UiIcon::Trash, c.0 + 34.0, cy_of(c), 26.0, theme.accent.solid, xf);
            text_at(pix, text, xf, v.tr.widget_recycle_title(), c.0 + 62.0, c.1 + 28.0, 0, FontId::Bold, 13.0, if theme.is_dark() { Rgba::WHITE } else { Rgba::hex(0x16221E, 0.95) });
            text_at(pix, text, xf, &v.status_line, c.0 + 62.0, c.1 + 48.0, 0, FontId::Regular, 11.0, if theme.is_dark() { Rgba::new(1.0, 1.0, 1.0, 0.7) } else { Rgba::hex(0x16221E, 0.68) });
            for (i, (icon, label)) in [
                (UiIcon::CalendarDays, if en { "Calendar" } else { "日历" }),
                (UiIcon::CloudSun, if en { "Weather" } else { "天气" }),
                (UiIcon::Cpu, if en { "System" } else { "系统" }),
                (UiIcon::BatteryFull, if en { "Battery" } else { "电量" }),
            ]
            .iter()
            .enumerate()
            {
                let wx = r.0 + 18.0 + (i % 2) as f32 * (r.2 - 36.0) * 0.5 + 4.0;
                let wy = r.1 + 178.0 + (i / 2) as f32 * 86.0;
                let wr: R4 = (wx, wy, (r.2 - 44.0) * 0.5, 74.0);
                fill_rrect(pix, wr.0, wr.1, wr.2, wr.3, 16.0, &solid_paint(if theme.is_dark() { Rgba::new(1.0, 1.0, 1.0, 0.10) } else { Rgba::new(1.0, 1.0, 1.0, 0.50) }), xf);
                ui_icons::draw(pix, *icon, wr.0 + 22.0, wr.1 + 24.0, 18.0, theme.accent.solid, xf);
                text_at(
                    pix,
                    text,
                    xf,
                    label,
                    wr.0 + 42.0,
                    wr.1 + 24.0,
                    0,
                    FontId::Bold,
                    11.0,
                    if theme.is_dark() {
                        Rgba::new(1.0, 1.0, 1.0, 0.9)
                    } else {
                        Rgba::hex(0x1B2A26, 0.88)
                    },
                );
            }
        }
        _ => {
            // Mini status bar / header mock reflecting the status toggles.
            let bar: R4 = (r.0 + 12.0, r.1 + 78.0, r.2 - 24.0, 44.0);
            fill_rrect(pix, bar.0, bar.1, bar.2, bar.3, 22.0, &solid_paint(Rgba::hex(0x16221F, if dark0 { 0.42 } else { 0.56 })), xf);
            stroke_rrect(pix, bar.0 + 0.5, bar.1 + 0.5, bar.2 - 1.0, bar.3 - 1.0, 21.5, 1.0, &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.22)), xf);
            let icy = cy_of(bar);
            let mut x = bar.0 + 18.0;
            if v.s.status_start {
                ui_icons::draw(pix, UiIcon::LayoutGrid, x + 6.0, icy, 15.0, Rgba::hex(0x4DB2FF, 1.0), xf);
                x += 22.0;
            }
            if v.s.status_launchpad {
                ui_icons::draw(pix, UiIcon::LayoutGrid, x + 6.0, icy, 15.0, Rgba::new(1.0, 1.0, 1.0, 0.9), xf);
                x += 22.0;
            }
            if v.s.status_search {
                ui_icons::draw(pix, UiIcon::Search, x + 6.0, icy, 15.0, Rgba::new(1.0, 1.0, 1.0, 0.9), xf);
                x += 22.0;
            }
            if v.s.status_weather {
                ui_icons::draw(pix, UiIcon::CloudSun, x + 12.0, icy, 14.0, Rgba::new(1.0, 1.0, 1.0, 0.9), xf);
                text_at(pix, text, xf, "-5°", x + 24.0, icy, 0, FontId::Bold, 10.5, Rgba::new(1.0, 1.0, 1.0, 0.92));
            }
            // Right side icons: tray, media, battery, Wi-Fi, clock, bell.
            let mut rx = bar.0 + bar.2 - 16.0;
            let right_icon = |pix: &mut Pixmap, rx: &mut f32, icon: UiIcon, on: bool| {
                if on {
                    *rx -= 17.0;
                    ui_icons::draw(pix, icon, *rx, icy, 14.0, Rgba::new(1.0, 1.0, 1.0, 0.92), xf);
                }
            };
            right_icon(pix, &mut rx, UiIcon::Bell, v.s.status_notifications);
            if v.s.status_notifications {
                rx -= 3.0;
            }
            // Clock text block.
            rx -= 12.0;
            text_at(pix, text, xf, "21:53", rx, icy, 2, FontId::Bold, 11.5, Rgba::new(1.0, 1.0, 1.0, 0.95));
            rx -= 34.0;
            right_icon(pix, &mut rx, UiIcon::BatteryFull, v.s.status_battery);
            right_icon(pix, &mut rx, UiIcon::Bluetooth, v.s.status_bluetooth);
            right_icon(pix, &mut rx, UiIcon::Wifi, v.s.status_wifi);
            right_icon(pix, &mut rx, UiIcon::Headphones, v.s.status_media);
            right_icon(pix, &mut rx, UiIcon::ChevronUp, v.s.status_tray);
            // Trigger hotspot hint for the status page.
            if v.page == PAGE_STATUS {
                let corner = 20.0;
                let (cx0, cy0) = match v.s.top_bar_trigger {
                    crate::config::TopBarTrigger::Left => (r.0 + 10.0, r.1 + 70.0),
                    crate::config::TopBarTrigger::Right => (r.0 + r.2 - 10.0 - corner, r.1 + 70.0),
                    crate::config::TopBarTrigger::Both => (r.0 + r.2 - 10.0 - corner, r.1 + 70.0),
                    crate::config::TopBarTrigger::Edge => (r.0 + (r.2 - 44.0) * 0.5, r.1 + 70.0),
                };
                fill_circle(pix, cx0 + corner * 0.5, cy0 + corner * 0.5, 9.0, &solid_paint(theme.accent.solid.with_a(0.30)), xf);
                if v.s.top_bar_trigger == crate::config::TopBarTrigger::Both {
                    fill_circle(pix, r.0 + 20.0, cy0 + corner * 0.5, 9.0, &solid_paint(theme.accent.solid.with_a(0.30)), xf);
                }
            }
            // Page-specific caption lines.
            let lines: [(&str, &str); 2] = match v.page {
                PAGE_SYSTEM => {
                    if en {
                        [("Appearance & motion", "Live backdrop · rich motion"), ("Startup", if v.s.autostart { "Starts with Windows" } else { "Manual start" })]
                    } else {
                        [("外观与动效", "实时背景 · 丰富动效"), ("开机启动", if v.s.autostart { "随 Windows 启动" } else { "手动启动" })]
                    }
                }
                _ => {
                    if en {
                        [("Top bar", "Click to open panels"), ("Auto-hide", "Reveal from the corner")]
                    } else {
                        [("顶部状态栏", "点击打开面板"), ("自动隐藏", "从热角唤出")]
                    }
                }
            };
            let mut y = bar.1 + 68.0;
            let (c1, c2) = if dark0 {
                (Rgba::new(1.0, 1.0, 1.0, 0.92), Rgba::new(1.0, 1.0, 1.0, 0.66))
            } else {
                (Rgba::hex(0x1B2A26, 0.88), Rgba::hex(0x1B2A26, 0.60))
            };
            for (t1, t2) in lines {
                text_at(pix, text, xf, t1, r.0 + 20.0, y, 0, FontId::Bold, 11.5, c1);
                text_at(pix, text, xf, t2, r.0 + 20.0, y + 18.0, 0, FontId::Regular, 10.5, c2);
                y += 50.0;
            }
        }
    }
    // Subtle glass sheen over the preview card edge.
    stroke_rect_r(pix, inset(r, 0.5), 19.5, 1.0, Rgba::new(1.0, 1.0, 1.0, 0.28), xf);
}

/// Dedicated desktop-widget gallery: the page content itself lives in
/// `render::gallery`; this maps the console palette and hover state onto it.
fn paint_gallery(pix: &mut Pixmap, v: &ConsoleView, ink: &Ink, text: &mut TextSystem) {
    use crate::render::gallery::{GalleryHit, GalleryPal, GalleryView};
    let to_hit = |h: ConsoleHit| match h {
        ConsoleHit::GallerySelect(i) => GalleryHit::Select(i),
        ConsoleHit::GalleryAdd => GalleryHit::Add,
        ConsoleHit::GalleryPin => GalleryHit::Pin,
        _ => GalleryHit::None,
    };
    let gv = GalleryView {
        sel: v.gallery_sel,
        on_desktop: v.gallery_desktop,
        pinned: v.gallery_pinned,
        hover: to_hit(v.hover),
        pressed: to_hit(v.pressed),
        world: v.world,
        contents: v.contents,
        english: !v.tr.zh,
    };
    let pal = GalleryPal {
        pri: ink.pri,
        sec: ink.sec,
        ter: ink.ter,
        card: ink.card,
        card2: ink.card_hover,
        border: ink.border,
        hover: ink.hover,
        accent: ink.accent,
        accent_on: ink.accent_on,
        dark: !ink.is_light(),
    };
    crate::render::gallery::paint(pix, &gv, &pal, text, v.scale);
}

#[allow(clippy::too_many_arguments)]
fn paint_sidebar(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    let en = !v.tr.zh;
    // ---- brand header ----
    if let Some(m) = brand {
        let p = mp(xf, 24.0, 24.0);
        m.draw(pix, p.x, p.y, 30.0 * xf.sx, 1.0, Transform::identity());
    }
    text_at(pix, text, xf, "Glass Home", 62.0, 22.0, 0, FontId::Bold, 15.0, ink.pri);
    text_at(pix, text, xf, v.tr.console_caption(), 62.0, 41.0, 0, FontId::Regular, 11.0, ink.sec);

    // ---- grouped navigation captions (外观 · 界面 · 更多) ----
    let captions = [
        (76.0, if en { "APPEARANCE" } else { "外观" }),
        (188.0, if en { "INTERFACE" } else { "界面" }),
        (300.0, if en { "MORE" } else { "更多" }),
    ];
    for (y, label) in captions {
        text_at(pix, text, xf, label, 26.0, y, 0, FontId::Bold, 10.5, ink.ter.with_a(0.92));
    }

    // ---- navigation pills ----
    for (i, r) in l.nav.iter().enumerate() {
        let selected = nav_selected(i, v.page, v.studio_tab);
        let hover = v.fx.h_nav[i].clamp(0.0, 1.0);
        let row = (r.0 + 8.0, r.1, r.2 - 8.0, r.3);
        if selected {
            // Accent capsule (Atrium's selected sidebar pill, in the app's
            // own accent colour with a matching readable ink).
            fill_rect_r(pix, row, 12.0, ink.accent.with_a(0.93), xf);
        } else if hover > 0.01 {
            let bg = if ink.is_light() {
                Rgba::new(1.0, 1.0, 1.0, 0.58)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.075)
            };
            fill_rect_r(pix, row, 12.0, bg.fade(hover), xf);
        }
        let col = if selected {
            ink.accent_on
        } else {
            ink.sec.lerp(ink.pri, hover * 0.65)
        };
        let c = mp(xf, row.0 + 24.0, cy_of(row));
        draw_nav_icon(pix, i, c.x, c.y, 17.0 * xf.sx, col);
        text_at(
            pix,
            text,
            xf,
            v.tr.console_nav(i),
            row.0 + 46.0,
            cy_of(row),
            0,
            if selected { FontId::Bold } else { FontId::Regular },
            13.5,
            col,
        );
    }

    // ---- live status card at the bottom ----
    let foot: R4 = (14.0, CONSOLE_H - 86.0, SIDEBAR_W - 28.0, 58.0);
    card(
        pix,
        foot,
        14.0,
        if ink.is_light() {
            Rgba::new(1.0, 1.0, 1.0, 0.52)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.055)
        },
        ink.border,
        xf,
    );
    let dot_x = foot.0 + 20.0;
    let dot_y = foot.1 + 22.0;
    fill_circle(
        pix,
        dot_x,
        dot_y,
        4.0,
        &solid_paint(Rgba::hex(0x30D158, 1.0)),
        xf,
    );
    text_at(
        pix,
        text,
        xf,
        if en { "Live · auto-saved" } else { "实时生效 · 自动保存" },
        dot_x + 12.0,
        dot_y,
        0,
        FontId::Bold,
        12.0,
        ink.pri,
    );
    text_at(
        pix,
        text,
        xf,
        &v.tr.version_label(),
        foot.0 + 16.0,
        foot.1 + 43.0,
        0,
        FontId::Regular,
        11.0,
        ink.ter,
    );
}

fn paint_window_buttons(pix: &mut Pixmap, v: &ConsoleView, ink: &Ink, l: &Layout, xf: Transform) {
    {
        let hov = v.fx.h_min.clamp(0.0, 1.0);
        let pr = v.fx.p_min.clamp(0.0, 1.0);
        if hov > 0.01 {
            fill_rect_r(pix, l.min, 6.0, ink.hover.fade(hov * (1.0 - 0.5 * pr)), xf);
        }
        let col = ink.pri.fade(0.9);
        ui_icons::draw(pix, UiIcon::Minus, cx_of(l.min), cy_of(l.min), 13.0, col, xf);
    }
    {
        let hov = v.fx.h_close.clamp(0.0, 1.0);
        let pr = v.fx.p_close.clamp(0.0, 1.0);
        if hov > 0.01 {
            fill_rect_r(pix, l.close, 6.0, Rgba::hex(0xC42B1C, hov * (1.0 - 0.35 * pr)), xf);
        }
        let col = if hov > 0.5 {
            Rgba::new(1.0, 1.0, 1.0, 1.0)
        } else {
            ink.pri.fade(0.9)
        };
        ui_icons::draw(pix, UiIcon::Close, cx_of(l.close), cy_of(l.close), 12.5, col, xf);
    }
}

/// Fluent toggle switch, `t` in 0..1.
fn paint_toggle(pix: &mut Pixmap, r: R4, t: f32, hov: f32, ink: &Ink, xf: Transform) {
    let t = t.clamp(0.0, 1.0);
    let h = r.3;
    let off_fill = ink.hover;
    let track_fill = off_fill.lerp(ink.accent, t);
    let track_line = ink.sec.with_a(0.55).lerp(ink.accent, t);
    fill_rrect(pix, r.0, r.1, r.2, r.3, h * 0.5, &solid_paint(track_fill), xf);
    let b = inset(r, 0.5);
    stroke_rrect(
        pix,
        b.0,
        b.1,
        b.2,
        b.3,
        h * 0.5 - 0.5,
        1.0,
        &solid_paint(track_line.fade((0.55 + 0.25 * hov) * (1.0 - 0.85 * t))),
        xf,
    );
    let knob_r = 7.0 + 1.0 * hov;
    let x_off = r.0 + h * 0.5 - 1.0;
    let x_on = r.0 + r.2 - h * 0.5 + 1.0;
    let kx = x_off + (x_on - x_off) * t;
    let ky = cy_of(r);
    let knob = ink
        .sec
        .lerp(Rgba::new(0.42, 0.42, 0.42, 1.0), 1.0 - t)
        .lerp(Rgba::new(1.0, 1.0, 1.0, 1.0), t);
    fill_circle(pix, kx, ky, knob_r, &solid_paint(knob), xf);
}

/// Segmented control: equal cells, selected knob slides with `sel_t`.
#[allow(clippy::too_many_arguments)]
fn paint_segmented(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    r: R4,
    labels: &[&str],
    sel_t: f32,
    hov_cell: Option<usize>,
    ink: &Ink,
) {
    let n = labels.len();
    fill_rrect(pix, r.0, r.1, r.2, r.3, 6.0, &solid_paint(ink.seg_bg), xf);
    let cell = r.2 / n as f32;
    let k_in = 2.0;
    let kw = cell - 2.0 * k_in;
    let kx = (r.0 + k_in + sel_t.clamp(0.0, (n - 1) as f32) * cell)
        .clamp(r.0 + k_in, r.0 + r.2 - k_in - kw);
    let knob = (kx, r.1 + k_in, kw, r.3 - 2.0 * k_in);
    fill_rect_r(pix, knob, 4.5, ink.seg_knob, xf);
    stroke_rect_r(pix, inset(knob, 0.5), 4.0, 1.0, ink.border, xf);
    for (i, label) in labels.iter().enumerate() {
        let ccx = r.0 + cell * (i as f32 + 0.5);
        if let Some(h) = hov_cell {
            if h == i && (sel_t - i as f32).abs() > 0.5 {
                fill_rect_r(
                    pix,
                    (r.0 + cell * i as f32 + 3.0, r.1 + 3.0, cell - 6.0, r.3 - 6.0),
                    4.0,
                    ink.hover.fade(0.8),
                    xf,
                );
            }
        }
        let active = (sel_t - i as f32).abs() < 0.5;
        text_at(
            pix,
            text,
            xf,
            label,
            ccx,
            cy_of(r),
            1,
            if active { FontId::Bold } else { FontId::Regular },
            12.5,
            if active { ink.pri } else { ink.sec },
        );
    }
}

/// Standard Windows 11 push button.
#[allow(clippy::too_many_arguments)]
fn paint_button(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    r: R4,
    label: &str,
    hov: f32,
    pressed: f32,
    ink: &Ink,
) {
    let hov = hov.clamp(0.0, 1.0) * (1.0 - 0.45 * pressed.clamp(0.0, 1.0));
    let (bg, border) = if ink.is_light() {
        (
            Rgba::new(1.0, 1.0, 1.0, 0.80).lerp(Rgba::new(1.0, 1.0, 1.0, 0.98), hov),
            Rgba::new(0.0, 0.0, 0.0, 0.13),
        )
    } else {
        (
            Rgba::new(1.0, 1.0, 1.0, 0.085).lerp(Rgba::new(1.0, 1.0, 1.0, 0.17), hov),
            Rgba::new(1.0, 1.0, 1.0, 0.14),
        )
    };
    fill_rect_r(pix, r, 5.0, bg, xf);
    stroke_rect_r(pix, inset(r, 0.5), 4.5, 1.0, border, xf);
    text_at(pix, text, xf, label, cx_of(r), cy_of(r), 1, FontId::Bold, 13.5, ink.pri);
}

/// One slider row: label, track, fill, knob and value text.
#[allow(clippy::too_many_arguments)]
fn paint_slider_row(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    xf: Transform,
    row: R4,
    label: &str,
    value: &str,
    norm: f32,
    hov: f32,
    active: bool,
    divider: bool,
    ink: &Ink,
    dim: f32,
) {
    let cy = cy_of(row);
    let dim = dim.clamp(0.2, 1.0);
    let hov = if dim < 0.99 { 0.0 } else { hov };
    if hov > 0.01 {
        fill_rect_r(
            pix,
            (row.0 + 2.0, row.1 + 2.0, row.2 - 4.0, row.3 - 4.0),
            6.0,
            ink.hover.fade(hov * 0.55),
            xf,
        );
    }
    if divider {
        fill_rrect(pix, row.0 + 20.0, row.1, row.2 - 40.0, 1.0, 0.0, &solid_paint(ink.divider), xf);
    }
    text_at(pix, text, xf, label, row.0 + 22.0, cy, 0, FontId::Bold, 14.0, ink.pri.fade(dim));
    let norm = norm.clamp(0.0, 1.0);
    let tx = slider_x(norm);
    let ty = cy - 2.0;
    fill_rrect(pix, SLIDER_X0, ty, SLIDER_X1 - SLIDER_X0, 5.0, 2.5, &solid_paint(ink.track.fade(dim)), xf);
    if tx > SLIDER_X0 + 0.5 {
        fill_rrect(pix, SLIDER_X0, ty, tx - SLIDER_X0, 5.0, 2.5, &solid_paint(ink.accent.fade(dim)), xf);
    }
    let grow = 1.0 + 0.10 * hov + if active { 0.06 } else { 0.0 };
    fill_circle(pix, tx, cy, 10.5 * grow, &solid_paint(Rgba::new(1.0, 1.0, 1.0, dim)), xf);
    stroke_circle(pix, tx, cy, 10.5 * grow, 1.8, ink.accent.with_a(0.95 * dim), xf);
    fill_circle(pix, tx, cy, 5.2 * grow, &solid_paint(ink.accent.fade(dim)), xf);
    text_at(pix, text, xf, value, MX1 - 22.0, cy, 2, FontId::Regular, 13.5, ink.sec.fade(dim));
}

// ---- line icons on a 24×24 grid --------------------------------------------

fn draw_nav_icon(pix: &mut Pixmap, idx: usize, cx: f32, cy: f32, size: f32, color: Rgba) {
    // Lucide (ISC): layout-grid / panel-bottom / trash / palette / sun-moon / app-window
    let icon = match idx {
        0 => UiIcon::LayoutGrid,
        1 => UiIcon::PanelBottom,
        2 => UiIcon::Wifi,
        3 => UiIcon::Palette,
        4 => UiIcon::SunMoon,
        _ => UiIcon::AppWindow,
    };
    ui_icons::draw(pix, icon, cx, cy, size, color, Transform::identity());
}

fn draw_x_glyph(pix: &mut Pixmap, cx: f32, cy: f32, size: f32, color: Rgba, xf: Transform) {
    ui_icons::draw(pix, UiIcon::Close, cx, cy, size * 1.7, color, xf);
}

// ---- page 0: widgets ---------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_widgets(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    // Pages share one hierarchy: section heading at y = 94, rounded card at
    // y = 110. This page owns only the recycle widget and the desktop-widget
    // visibility switch; all card parameters live together in Appearance.

    // ---- section: recycle bin widget ----
    text_at(pix, text, xf, v.tr.widget_recycle_title(), MX0, 94.0, 0, FontId::Bold, 14.0, ink.sec);
    let a: R4 = (MX0, 110.0, CW, 92.0);
    card(pix, a, 8.0, ink.card, ink.border, xf);
    if let Some(m) = brand {
        let p = mp(xf, a.0 + 22.0, a.1 + 28.0);
        m.draw(pix, p.x, p.y, 36.0 * xf.sx, 1.0, Transform::identity());
    }
    text_at(pix, text, xf, v.tr.widget_recycle_title(), a.0 + 74.0, a.1 + 34.0, 0, FontId::Bold, 15.0, ink.pri);
    let desc = format!("{} · {}", v.tr.widget_recycle_desc(), v.status_line);
    text_at(pix, text, xf, &desc, a.0 + 74.0, a.1 + 60.0, 0, FontId::Regular, 13.0, ink.sec);
    let labels = [
        v.tr.size_name(SizePreset::Small),
        v.tr.size_name(SizePreset::Normal),
        v.tr.size_name(SizePreset::Large),
    ];
    let hov_cell = match v.hover {
        ConsoleHit::SizeCell(i) => Some(i),
        _ => None,
    };
    paint_segmented(pix, text, xf, l.size_seg, &labels, v.fx.size_t, hov_cell, ink);

    // ---- section: desktop widgets visibility ----
    text_at(pix, text, xf, v.tr.desk_widgets_title(), MX0, 222.0, 0, FontId::Bold, 14.0, ink.sec);
    let desk: R4 = (MX0, DESK_CARD_Y, CW, DESK_TOGGLE_H);
    card(pix, desk, 8.0, ink.card, ink.border, xf);
    let hov_d = if matches!(v.hover, ConsoleHit::Toggle(5)) {
        v.fx.h_toggle[5].clamp(0.0, 1.0)
    } else {
        0.0
    };
    if hov_d > 0.01 {
        fill_rect_r(
            pix,
            (desk.0 + 2.0, desk.1 + 2.0, desk.2 - 4.0, DESK_TOGGLE_H - 4.0),
            6.0,
            ink.hover.fade(hov_d * 0.55),
            xf,
        );
    }
    text_at(pix, text, xf, v.tr.desk_widgets_title(), desk.0 + 22.0, desk.1 + 23.0, 0, FontId::Bold, 15.0, ink.pri);
    text_at(pix, text, xf, v.tr.desk_widgets_desc(), desk.0 + 22.0, desk.1 + 45.0, 0, FontId::Regular, 13.0, ink.sec);
    paint_toggle(pix, l.desk_toggle, v.fx.toggle[5], v.fx.h_toggle[5], ink, xf);

    // ---- hints ----
    text_at(
        pix,
        text,
        xf,
        v.tr.desk_widgets_manage_hint(),
        MX0,
        desk.1 + desk.3 + 30.0,
        0,
        FontId::Regular,
        13.0,
        ink.sec,
    );
    text_at(
        pix,
        text,
        xf,
        v.tr.widget_hint(),
        MX0,
        desk.1 + desk.3 + 58.0,
        0,
        FontId::Regular,
        12.5,
        ink.ter,
    );
}

// ---- page 1: dock apps + customisation ---------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_dock_page(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    // ---- show toggle ----
    let b: R4 = (MX0, 100.0, CW, DOCK_TOGGLE_H);
    let hov_b = if matches!(v.hover, ConsoleHit::Toggle(0)) {
        v.fx.h_toggle[0]
    } else {
        0.0
    };
    card(
        pix,
        b,
        8.0,
        ink.card.lerp(ink.card_hover, hov_b * 0.6),
        ink.border.lerp(ink.card_hover_border, hov_b * 0.5),
        xf,
    );
    text_at(pix, text, xf, v.tr.dock_show_title(), b.0 + 22.0, b.1 + 18.0, 0, FontId::Bold, 14.0, ink.pri);
    text_at(pix, text, xf, v.tr.dock_show_desc(), b.0 + 22.0, b.1 + 35.0, 0, FontId::Regular, 11.0, ink.sec);
    paint_toggle(pix, l.dock_on_toggle, v.fx.toggle[0], v.fx.h_toggle[0], ink, xf);

    // ---- behaviour cards: two columns x three rows, each with title + description ----
    text_at(pix, text, xf, v.tr.dock_opts_title(), MX0, DOCK_OPTS_Y - 16.0, 0, FontId::Bold, 14.0, ink.sec);
    for (i, title, desc, r) in [
        (
            0usize,
            v.tr.dock_labels_title(),
            v.tr.dock_labels_desc(),
            l.dock_labels_toggle,
        ),
        (
            1,
            v.tr.dock_autohide_title(),
            v.tr.dock_autohide_desc(),
            l.dock_autohide_toggle,
        ),
        (
            2,
            v.tr.dock_topmost_title(),
            v.tr.dock_topmost_desc(),
            l.dock_topmost_toggle,
        ),
        (
            3,
            v.tr.dock_hide_taskbar_title(),
            v.tr.dock_hide_taskbar_desc(),
            l.dock_taskbar_toggle,
        ),
        (
            4,
            v.tr.dock_fullscreen_dock_title(),
            v.tr.dock_fullscreen_dock_desc(),
            l.dock_fullscreen_dock_toggle,
        ),
    ] {
        let hov = v.fx.h_dock_toggle[i].clamp(0.0, 1.0);
        card(
            pix,
            r,
            8.0,
            ink.card.lerp(ink.card_hover, hov * 0.65),
            ink.border.lerp(ink.card_hover_border, hov * 0.6),
            xf,
        );
        text_at(pix, text, xf, title, r.0 + 16.0, r.1 + 18.0, 0, FontId::Bold, 13.0, ink.pri);
        text_at(pix, text, xf, desc, r.0 + 16.0, r.1 + 35.0, 0, FontId::Regular, 10.5, ink.sec);
        let tr_r: R4 = (
            r.0 + r.2 - 14.0 - TOGGLE_W,
            cy_of(r) - TOGGLE_H * 0.5,
            TOGGLE_W,
            TOGGLE_H,
        );
        paint_toggle(pix, tr_r, v.fx.dock_toggle[i], v.fx.h_dock_toggle[i], ink, xf);
    }

    // Fullscreen / maximised top bar behaviour: 3-way segmented choice.
    let fs_card: R4 = (l.top_bar_fs_seg.0 - 14.0, l.top_bar_fs_seg.1 - 22.0, l.top_bar_fs_seg.2 + 28.0, DOCK_TOGGLE_H);
    let fs_hov = if matches!(v.hover, ConsoleHit::TopBarFsCell(_)) {
        0.5
    } else {
        0.0
    };
    card(
        pix,
        fs_card,
        8.0,
        ink.card.lerp(ink.card_hover, fs_hov * 0.4),
        ink.border.lerp(ink.card_hover_border, fs_hov * 0.4),
        xf,
    );
    text_at(
        pix,
        text,
        xf,
        v.tr.dock_fullscreen_topbar_title(),
        fs_card.0 + 14.0,
        fs_card.1 + 15.0,
        0,
        FontId::Bold,
        12.0,
        ink.pri,
    );
    let fs_labels = v.tr.dock_fullscreen_topbar_modes();
    let fs_cell_hov = match v.hover {
        ConsoleHit::TopBarFsCell(i) => Some(i.min(3)),
        _ => None,
    };
    paint_segmented(
        pix,
        text,
        xf,
        l.top_bar_fs_seg,
        &fs_labels,
        v.fx.top_bar_fs_t,
        fs_cell_hov,
        ink,
    );

    // ---- bottom gap slider (Dock-page setting) ----
    let bs = l.dock_bottom_slider;
    card(pix, bs, 8.0, ink.card, ink.border, xf);
    let bs_hov = if v.page == PAGE_DOCK && v.hover == ConsoleHit::Slider(5) {
        v.fx.h_dock_slider[5].clamp(0.0, 1.0)
    } else {
        0.0
    };
    paint_slider_row(
        pix,
        text,
        xf,
        bs,
        v.tr.dock_slider_label(5),
        &dock_slider_text(v.s, 5),
        v.fx.dock_slider[5],
        bs_hov,
        v.slider_active == Some(105),
        false,
        ink,
        1.0,
    );

    // ---- top status bar: visibility + display mode ----
    let tb: R4 = (MX0, TOPBAR_SHOW_Y, CW, DOCK_TOGGLE_H);
    let tb_hov = if matches!(v.hover, ConsoleHit::Toggle(6)) {
        v.fx.h_toggle[6]
    } else {
        0.0
    };
    card(
        pix,
        tb,
        8.0,
        ink.card.lerp(ink.card_hover, tb_hov * 0.6),
        ink.border.lerp(ink.card_hover_border, tb_hov * 0.5),
        xf,
    );
    text_at(pix, text, xf, v.tr.dock_top_bar_title(), tb.0 + 22.0, tb.1 + 18.0, 0, FontId::Bold, 13.0, ink.pri);
    text_at(pix, text, xf, v.tr.dock_top_bar_desc(), tb.0 + 22.0, tb.1 + 35.0, 0, FontId::Regular, 10.5, ink.sec);
    let tb_tr: R4 = (
        tb.0 + tb.2 - 22.0 - TOGGLE_W,
        cy_of(tb) - TOGGLE_H * 0.5,
        TOGGLE_W,
        TOGGLE_H,
    );
    paint_toggle(pix, tb_tr, v.fx.toggle[6], v.fx.h_toggle[6], ink, xf);

    let tbm: R4 = (MX0, TOPBAR_MODE_Y, CW, DOCK_TOGGLE_H);
    card(pix, tbm, 8.0, ink.card, ink.border, xf);
    text_at(pix, text, xf, v.tr.dock_top_bar_mode_title(), tbm.0 + 22.0, tbm.1 + 18.0, 0, FontId::Bold, 13.0, ink.pri);
    text_at(pix, text, xf, v.tr.dock_top_bar_mode_desc(), tbm.0 + 22.0, tbm.1 + 35.0, 0, FontId::Regular, 10.5, ink.sec);
    let mode_labels = v.tr.dock_top_bar_modes();
    let mode_hov = match v.hover {
        ConsoleHit::TopBarModeCell(i) => Some(i.min(2)),
        _ => None,
    };
    paint_segmented(
        pix,
        text,
        xf,
        l.top_bar_mode_seg,
        &mode_labels,
        v.fx.top_bar_mode_t,
        mode_hov,
        ink,
    );

    // ---- feature notes ----
    text_at(
        pix,
        text,
        xf,
        v.tr.dock_switcher_hint(),
        MX0,
        TOPBAR_MODE_Y + DOCK_TOGGLE_H + 20.0,
        0,
        FontId::Regular,
        11.0,
        ink.sec,
    );
    text_at(
        pix,
        text,
        xf,
        v.tr.dock_appearance_hint(),
        MX0,
        TOPBAR_MODE_Y + DOCK_TOGGLE_H + 37.0,
        0,
        FontId::Regular,
        11.0,
        ink.ter,
    );
    text_at(
        pix,
        text,
        xf,
        v.tr.dock_control_center_hint(),
        MX0,
        TOPBAR_MODE_Y + DOCK_TOGGLE_H + 55.0,
        0,
        FontId::Regular,
        11.0,
        ink.sec,
    );

    // ---- pinned apps ----
    let sec = v.tr.dock_pinned_title(l.dock_len, DOCK_MAX);
    text_at(pix, text, xf, &sec, MX0, PINNED_TITLE_Y, 0, FontId::Bold, 14.0, ink.sec);
    let total_pages = dock_page_count(l.dock_len);
    let cur_page = v.dock_page.min(total_pages.saturating_sub(1));
    if total_pages <= 1 {
        text_at(
            pix,
            text,
            xf,
            v.tr.dock_page_hint(),
            MX1,
            PINNED_TITLE_Y,
            2,
            FontId::Regular,
            12.0,
            ink.sec,
        );
    } else {
        let hov_prev = if matches!(v.hover, ConsoleHit::DockPagePrev) && cur_page > 0 {
            1.0
        } else {
            0.0
        };
        let hov_next = if matches!(v.hover, ConsoleHit::DockPageNext) && cur_page + 1 < total_pages {
            1.0
        } else {
            0.0
        };
        for (r, dir, enabled, hov) in [
            (l.dock_prev, -1.0f32, cur_page > 0, hov_prev),
            (l.dock_next, 1.0, cur_page + 1 < total_pages, hov_next),
        ] {
            fill_rect_r(
                pix,
                r,
                6.0,
                ink.card.lerp(ink.accent.with_a(0.16), hov * 0.8),
                xf,
            );
            stroke_rect_r(pix, inset(r, 0.5), 5.5, 1.0, ink.border, xf);
            let cx = cx_of(r);
            let cy = cy_of(r);
            let col = if enabled { ink.pri } else { ink.ter };
            let mut pb = PathBuilder::new();
            pb.move_to(cx - dir * 2.6, cy - 4.0);
            pb.line_to(cx + dir * 3.0, cy);
            pb.line_to(cx - dir * 2.6, cy + 4.0);
            pb.close();
            if let Some(path) = pb.finish() {
                pix.fill_path(&path, &solid_paint(col), FillRule::Winding, xf, None);
            }
        }
        let page_label = format!("{} / {}", cur_page + 1, total_pages);
        text_at(
            pix,
            text,
            xf,
            &page_label,
            l.dock_prev.0 + l.dock_prev.2 + 8.0,
            cy_of(l.dock_prev),
            0,
            FontId::Regular,
            11.5,
            ink.sec,
        );
    }

    let start = cur_page * DOCK_PAGE_SIZE;
    let visible = l.dock_len.saturating_sub(start).min(DOCK_PAGE_SIZE);
    for (slot, t) in l.tiles.iter().enumerate().take(visible) {
        let i = start + slot;
        let t = *t;
        let hov = v.fx.h_tile[i].clamp(0.0, 1.0);
        let hov_rm = v.fx.h_remove[i].clamp(0.0, 1.0);
        card(
            pix,
            t,
            8.0,
            ink.card.lerp(ink.card_hover, hov * 0.7),
            ink.border.lerp(ink.card_hover_border, hov * 0.7),
            xf,
        );
        let is = 28.0;
        let icon_x = t.0 + 10.0;
        let icon_y = t.1 + (t.3 - is) * 0.5;
        let item = &v.s.dock_items[i];
        if let Some(icon) = v.dock_icons.get(&item.target) {
            let c = mp(xf, icon_x + is * 0.5, icon_y + is * 0.5);
            draw_icon(pix, icon, c.x, c.y, is * xf.sx);
        } else if item.target == "rg:console" {
            if let Some(m) = brand {
                let p = mp(xf, icon_x, icon_y);
                m.draw(pix, p.x, p.y, is * xf.sx, 1.0, Transform::identity());
            }
        } else {
            fill_rect_r(pix, (icon_x, icon_y, is, is), 6.0, ink.accent.with_a(0.13), xf);
            let name = crate::render::dock::item_name(&v.tr, item);
            let ch: String = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_else(|| "?".to_string());
            text_at(pix, text, xf, &ch, icon_x + is * 0.5, icon_y + is * 0.5, 1, FontId::Bold, 14.0, ink.accent);
        }
        let name = crate::render::dock::item_name(&v.tr, item);
        let max_w = t.2 - 46.0 - 32.0;
        let (name, sub) = {
            let mut ui = Ui::new(xf, text);
            (
                fit_text(&mut ui, &name, FontId::Bold, 13.0, max_w),
                fit_text(&mut ui, &target_sub(&item.target), FontId::Regular, 11.0, max_w),
            )
        };
        text_at(pix, text, xf, &name, t.0 + 46.0, t.1 + 15.0, 0, FontId::Bold, 13.0, ink.pri);
        text_at(pix, text, xf, &sub, t.0 + 46.0, t.1 + 30.0, 0, FontId::Regular, 11.0, ink.sec);
        let rr = remove_rect(t);
        let rm_a = hov.max(hov_rm);
        if hov_rm > 0.01 {
            fill_rect_r(pix, rr, 6.0, ink.danger.with_a(0.14 * hov_rm), xf);
        }
        draw_x_glyph(
            pix,
            cx_of(rr),
            cy_of(rr),
            8.0,
            ink.sec.lerp(ink.danger, hov_rm).fade(0.45 + 0.5 * rm_a),
            xf,
        );
    }

    // add tile (only on the last page, right after the final pinned app)
    if let Some(a) = l.add_tile.filter(|_| cur_page + 1 == total_pages) {
        let hov = if matches!(v.hover, ConsoleHit::AddApp) {
            v.fx.h_tile[l.dock_len].clamp(0.0, 1.0)
        } else {
            0.0
        };
        fill_rect_r(pix, a, 8.0, ink.accent.with_a(0.055 + 0.075 * hov), xf);
        stroke_rect_r(pix, inset(a, 0.5), 7.5, 1.2, ink.accent.with_a(0.35 + 0.4 * hov), xf);
        let pc = (a.0 + 24.0, cy_of(a));
        fill_circle(pix, pc.0, pc.1, 10.0, &solid_paint(ink.accent.with_a(0.16)), xf);
        fill_rrect(pix, pc.0 - 4.5, pc.1 - 0.9, 9.0, 1.8, 0.9, &solid_paint(ink.accent), xf);
        fill_rrect(pix, pc.0 - 0.9, pc.1 - 4.5, 1.8, 9.0, 0.9, &solid_paint(ink.accent), xf);
        text_at(pix, text, xf, v.tr.dock_add_app(), a.0 + 42.0, cy_of(a), 0, FontId::Bold, 12.5, ink.accent);
    }

}

fn target_sub(target: &str) -> String {
    match target {
        "rg:console" => "Glass Home".to_string(),
        "shell:RecycleBinFolder" | "shell:MyComputerFolder" | "ms-settings:" => {
            "Windows".to_string()
        }
        t => t.to_string(),
    }
}

// ---- page 2: appearance ------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_status_page(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
) {
    // ---- reveal hot zone
    text_at(pix, text, xf, v.tr.status_trigger_title(), MX0, 94.0, 0, FontId::Bold, 14.0, ink.sec);
    let tc: R4 = (MX0, 110.0, CW, 76.0);
    card(pix, tc, 8.0, ink.card, ink.border, xf);
    text_at(pix, text, xf, v.tr.status_trigger_name_title(), tc.0 + 22.0, tc.1 + 26.0, 0, FontId::Bold, 14.5, ink.pri);
    text_at(pix, text, xf, v.tr.status_trigger_desc(), tc.0 + 22.0, tc.1 + 50.0, 0, FontId::Regular, 12.0, ink.sec);
    let trig_labels: Vec<&str> = (0..4).map(|i| v.tr.status_trigger_name(i)).collect();
    let hov_trig = match v.hover {
        ConsoleHit::StatusTriggerCell(i) => Some(i),
        _ => None,
    };
    paint_segmented(pix, text, xf, l.status_trigger_seg, &trig_labels, v.fx.trigger_t, hov_trig, ink);

    // ---- items card (two columns × six rows)
    text_at(pix, text, xf, v.tr.status_items_title(), MX0, 202.0, 0, FontId::Bold, 14.0, ink.sec);
    let grid: R4 = (MX0, 214.0, CW, 368.0);
    card(pix, grid, 8.0, ink.card, ink.border, xf);
    fill_rrect(
        pix,
        MX0 + CW * 0.5,
        grid.1 + 12.0,
        1.0,
        grid.3 - 24.0,
        0.0,
        &solid_paint(ink.divider),
        xf,
    );
    for (i, row) in l.status_toggles.iter().enumerate() {
        let hov = v.fx.h_status_toggle[i].clamp(0.0, 1.0);
        if hov > 0.01 {
            fill_rect_r(
                pix,
                (row.0 + 2.0, row.1 + 2.0, row.2 - 4.0, row.3 - 4.0),
                6.0,
                ink.hover.fade(hov * 0.55),
                xf,
            );
        }
        if i % 7 > 0 {
            fill_rrect(
                pix,
                row.0 + 18.0,
                row.1,
                row.2 - 36.0,
                1.0,
                0.0,
                &solid_paint(ink.divider),
                xf,
            );
        }
        text_at(pix, text, xf, v.tr.status_row_title(i), row.0 + 22.0, row.1 + 19.0, 0, FontId::Bold, 13.5, ink.pri);
        text_at(pix, text, xf, v.tr.status_row_desc(i), row.0 + 22.0, row.1 + 37.0, 0, FontId::Regular, 11.5, ink.sec);
        let tr_r: R4 = (
            row.0 + row.2 - 18.0 - TOGGLE_W,
            cy_of(*row) - TOGGLE_H * 0.5,
            TOGGLE_W,
            TOGGLE_H,
        );
        paint_toggle(pix, tr_r, v.fx.status_toggle[i], v.fx.h_status_toggle[i], ink, xf);
    }
    text_at(pix, text, xf, v.tr.status_footer_hint(), MX0, 596.0, 0, FontId::Regular, 12.0, ink.sec);
}

fn paint_studio(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
) {
    // ---- section: global glass style ----
    text_at(pix, text, xf, v.tr.label_glass_style(), MX0, 94.0, 0, FontId::Bold, 14.0, ink.sec);
    for (i, r) in l.style_tiles.iter().enumerate() {
        let selected = v.s.glass.index() == i;
        let hov = v.fx.h_style[i].clamp(0.0, 1.0);
        let sel_amt = (1.0 - (v.fx.style_t - i as f32).abs()).clamp(0.0, 1.0);
        if sel_amt > 0.01 {
            stroke_rect_r(pix, inset(*r, -3.0), 12.0, 2.2, ink.accent.fade(sel_amt), xf);
        }
        if hov > 0.01 {
            stroke_rect_r(
                pix,
                inset(*r, -3.0),
                12.0,
                1.5,
                ink.sec.fade(0.35 * hov * (1.0 - sel_amt)),
                xf,
            );
        }
        if selected {
            let bx = r.0 + r.2 - 10.0;
            let by = r.1 + 10.0;
            fill_circle(pix, bx, by, 10.0, &solid_paint(ink.accent), xf);
            ui_icons::draw(pix, UiIcon::Check, bx, by, 11.5, Rgba::new(1.0, 1.0, 1.0, 1.0), xf);
        }
        text_at(
            pix,
            text,
            xf,
            v.tr.glass_name(GlassStyle::ALL[i]),
            cx_of(*r),
            r.1 + r.3 + 17.0,
            1,
            if selected { FontId::Bold } else { FontId::Regular },
            13.5,
            if selected { ink.pri } else { ink.sec },
        );
    }

    // ---- section: category-specific card parameters ----
    text_at(pix, text, xf, v.tr.label_card_params(), MX0, 208.0, 0, FontId::Bold, 14.0, ink.sec);
    let tab = v.studio_tab.min(STUDIO_TAB_COUNT - 1);
    for (i, r) in l.studio_tabs.iter().enumerate() {
        let selected = tab == i;
        let hovered = v.hover == ConsoleHit::StudioTab(i);
        let bg = if selected {
            ink.accent.with_a(if ink.is_light() { 0.14 } else { 0.24 })
        } else if hovered {
            ink.card_hover
        } else {
            ink.card
        };
        let border = if selected {
            ink.accent.with_a(0.72)
        } else if hovered {
            ink.card_hover_border
        } else {
            ink.border
        };
        card(pix, *r, 10.0, bg, border, xf);
        text_at(
            pix,
            text,
            xf,
            v.tr.studio_tab_name(i),
            cx_of(*r),
            cy_of(*r),
            1,
            if selected { FontId::Bold } else { FontId::Regular },
            13.5,
            if selected { ink.pri } else { ink.pri.with_a(0.82) },
        );
    }
    let rows = studio_slider_count(tab).min(l.sliders.len());
    let card_r: R4 = (
        MX0,
        STUDIO_CARD_Y,
        CW,
        rows as f32 * STUDIO_ROW_H,
    );
    card(pix, card_r, 8.0, ink.card, ink.border, xf);
    for i in 0..rows {
        let row = l.sliders[i];
        let (norm, hov, id, mut dim) = match tab {
            1 => (
                v.fx.dock_slider[i],
                v.fx.h_dock_slider[i].clamp(0.0, 1.0),
                100 + i,
                1.0,
            ),
            2 => (
                v.fx.desk_slider[i],
                v.fx.h_desk_slider[i].clamp(0.0, 1.0),
                200 + i,
                1.0,
            ),
            3 => (
                v.fx.top_bar_slider[i],
                v.fx.h_top_bar_slider[i].clamp(0.0, 1.0),
                300 + i,
                1.0,
            ),
            _ => (
                v.fx.slider[i],
                v.fx.h_slider[i].clamp(0.0, 1.0),
                i,
                if v.s.glass == GlassStyle::Mist && i == 3 {
                    0.36
                } else {
                    1.0
                },
            ),
        };
        if tab == 2 && !v.s.widgets_on {
            dim = 0.62;
        }
        paint_slider_row(
            pix,
            text,
            xf,
            row,
            studio_slider_label(v.tr, tab, i),
            &studio_slider_text(v.s, tab, i),
            norm,
            hov,
            v.slider_active == Some(id),
            i > 0,
            ink,
            dim,
        );
    }
    text_at(
        pix,
        text,
        xf,
        v.tr.studio_tab_hint(tab),
        MX0,
        card_r.1 + card_r.3 + 20.0,
        0,
        FontId::Regular,
        12.5,
        ink.sec,
    );

    // ---- section: global colour & theme ----
    text_at(pix, text, xf, v.tr.label_color_theme(), MX0, 548.0, 0, FontId::Bold, 14.0, ink.sec);
    let cc: R4 = (MX0, 562.0, CW, 54.0);
    card(pix, cc, 8.0, ink.card, ink.border, xf);
    let ccy = cy_of(cc);
    text_at(pix, text, xf, v.tr.label_theme(), cc.0 + 22.0, ccy, 0, FontId::Bold, 14.0, ink.pri);
    let theme_labels = [
        v.tr.theme_name(ThemeMode::Auto),
        v.tr.theme_name(ThemeMode::Light),
        v.tr.theme_name(ThemeMode::Dark),
    ];
    let hov_cell = match v.hover {
        ConsoleHit::ThemeCell(i) => Some(i),
        _ => None,
    };
    paint_segmented(pix, text, xf, l.theme_seg, &theme_labels, v.fx.theme_t, hov_cell, ink);
    text_at(pix, text, xf, v.tr.label_accent(), MX0 + 254.0, ccy, 0, FontId::Bold, 14.0, ink.pri);
    // Accent swatches: gradient discs (from → to, the same gradient the
    // buttons and aurora ribbons use) with a soft halo on hover and a check on
    // the selected one. The name of the hovered / active accent is shown at
    // the right edge of the card so every click gives instant feedback.
    let dark = ink.is_light();
    let hovered_accent = match v.hover {
        ConsoleHit::Swatch(i) => Some(i),
        _ => None,
    };
    for (i, (sx, sy)) in l.swatches.iter().enumerate() {
        let a = Accent::ALL[i];
        let acc = crate::theme::accent_colors(a, dark);
        let hov = v.fx.h_swatch[i].clamp(0.0, 1.0);
        let r = SWATCH_R + 1.6 * hov;
        if hov > 0.01 {
            fill_circle(pix, *sx, *sy, r + 5.0, &solid_paint(acc.solid.with_a(0.18 * hov)), xf);
        }
        // white seat ring, then the gradient disc
        fill_circle(pix, *sx, *sy, r + 0.8, &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.95)), xf);
        fill_circle_grad(pix, *sx, *sy, r - 0.6, acc.from, acc.to, xf);
        if hovered_accent == Some(i) && v.s.accent != a {
            stroke_circle(pix, *sx, *sy, r + 2.6, 1.5, acc.solid.with_a(0.55 * hov.max(0.4)), xf);
        }
    }
    // selection ring + tick ride the swatch spring
    let ring_i = v.fx.swatch_t.clamp(0.0, 5.0);
    let ring_x = SWATCH_X0 + ring_i * SWATCH_STEP;
    let ring_y = l.swatches[0].1;
    stroke_circle(pix, ring_x, ring_y, SWATCH_R + 4.6, 2.0, ink.pri.with_a(0.88), xf);
    let cur = ring_i.round().clamp(0.0, 5.0) as usize;
    if (ring_i - cur as f32).abs() < 0.35 {
        let a = (1.0 - (ring_i - cur as f32).abs() / 0.35).clamp(0.0, 1.0);
        ui_icons::draw(
            pix,
            UiIcon::Check,
            ring_x,
            ring_y,
            10.5,
            Rgba::new(1.0, 1.0, 1.0, 0.96 * a),
            xf,
        );
    }
    let shown = hovered_accent
        .map(|i| Accent::ALL[i])
        .unwrap_or(v.s.accent);
    text_at(
        pix,
        text,
        xf,
        v.tr.accent_name(shown),
        MX1 - 22.0,
        ccy,
        2,
        FontId::Bold,
        13.5,
        ink.sec,
    );

    // theme-coloured glass rim switch
    let rim = l.accent_rim_toggle;
    let rim_hov = if matches!(v.hover, ConsoleHit::Toggle(7)) {
        v.fx.h_toggle[7].clamp(0.0, 1.0)
    } else {
        0.0
    };
    if rim_hov > 0.01 {
        fill_rect_r(
            pix,
            (rim.0 + 2.0, rim.1 + 2.0, rim.2 - 4.0, rim.3 - 4.0),
            6.0,
            ink.hover.fade(rim_hov * 0.55),
            xf,
        );
    }
    text_at(
        pix,
        text,
        xf,
        v.tr.glass_accent_rim_label(),
        rim.0 + 22.0,
        rim.1 + 14.0,
        0,
        FontId::Bold,
        13.5,
        ink.pri,
    );
    text_at(
        pix,
        text,
        xf,
        v.tr.glass_accent_rim_desc(),
        rim.0 + 22.0,
        rim.1 + 31.0,
        0,
        FontId::Regular,
        11.5,
        ink.sec,
    );
    let rim_tr: R4 = (
        rim.0 + rim.2 - 20.0 - TOGGLE_W,
        cy_of(rim) - TOGGLE_H * 0.5,
        TOGGLE_W,
        TOGGLE_H,
    );
    paint_toggle(pix, rim_tr, v.fx.toggle[7], v.fx.h_toggle[7], ink, xf);

    // reset button + auto-save note
    let hov_reset = if matches!(v.hover, ConsoleHit::Reset) {
        v.fx.h_reset.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let press_reset = if matches!(v.pressed, ConsoleHit::Reset) { 1.0 } else { 0.0 };
    paint_button(pix, text, xf, l.reset_btn, v.tr.reset_defaults(), hov_reset, press_reset, ink);
    text_at(pix, text, xf, v.tr.auto_save_note(), MX1, cy_of(l.reset_btn), 2, FontId::Regular, 12.5, ink.sec);
}

/// Fills a circle with a diagonal two-stop gradient (accent swatches).
fn fill_circle_grad(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, from: Rgba, to: Rgba, xf: Transform) {
    if r <= 0.0 {
        return;
    }
    if let (Some(p), Some(path)) = (
        gradient_paint(cx - r, cy - r, cx + r, cy + r, &[(0.0, from), (1.0, to)]),
        PathBuilder::from_circle(cx, cy, r),
    ) {
        pix.fill_path(&path, &p, FillRule::Winding, xf, None);
    }
}

// ---- page 3: system ----------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_system(
    pix: &mut Pixmap,
    v: &ConsoleView,
    ink: &Ink,
    l: &Layout,
    xf: Transform,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    // section heading + four toggle rows in one card
    text_at(pix, text, xf, v.tr.system_behavior_title(), MX0, 94.0, 0, FontId::Bold, 13.0, ink.sec);
    let card_r: R4 = (MX0, 110.0, CW, 56.0 * SYS_ROWS as f32);
    card(pix, card_r, 8.0, ink.card, ink.border, xf);
    for (i, row) in l.sys_rows.iter().enumerate() {
        let tid = i + 1;
        let hov = v.fx.h_toggle[tid].clamp(0.0, 1.0);
        if hov > 0.01 {
            fill_rect_r(
                pix,
                (row.0 + 2.0, row.1 + 2.0, row.2 - 4.0, row.3 - 4.0),
                6.0,
                ink.hover.fade(hov * 0.55),
                xf,
            );
        }
        if i > 0 {
            fill_rrect(pix, row.0 + 20.0, row.1, CW - 40.0, 1.0, 0.0, &solid_paint(ink.divider), xf);
        }
        text_at(pix, text, xf, v.tr.system_row_title(tid), row.0 + 22.0, row.1 + 21.0, 0, FontId::Bold, 14.5, ink.pri);
        text_at(pix, text, xf, v.tr.system_row_desc(tid), row.0 + 22.0, row.1 + 40.0, 0, FontId::Regular, 12.5, ink.sec);
        let tr_r: R4 = (
            row.0 + row.2 - 20.0 - TOGGLE_W,
            cy_of(*row) - TOGGLE_H * 0.5,
            TOGGLE_W,
            TOGGLE_H,
        );
        paint_toggle(pix, tr_r, v.fx.toggle[tid], v.fx.h_toggle[tid], ink, xf);
    }

    // about
    text_at(pix, text, xf, v.tr.label_about(), MX0, 358.0, 0, FontId::Bold, 13.0, ink.sec);
    let a: R4 = (MX0, 372.0, CW, 104.0);
    card(pix, a, 8.0, ink.card, ink.border, xf);
    if let Some(m) = brand {
        let p = mp(xf, a.0 + 20.0, a.1 + 18.0);
        m.draw(pix, p.x, p.y, 36.0 * xf.sx, 1.0, Transform::identity());
    }
    text_at(pix, text, xf, &v.tr.console_about(), a.0 + 68.0, a.1 + 30.0, 0, FontId::Bold, 14.5, ink.pri);
    text_at(pix, text, xf, v.tr.about_line1(), a.0 + 68.0, a.1 + 52.0, 0, FontId::Regular, 12.5, ink.sec);
    text_at(pix, text, xf, v.tr.about_line2(), a.0 + 68.0, a.1 + 71.0, 0, FontId::Regular, 12.5, ink.sec);
    let hov_cfg = if matches!(v.hover, ConsoleHit::OpenConfig) {
        v.fx.h_cfg.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let press_cfg = if matches!(v.pressed, ConsoleHit::OpenConfig) { 1.0 } else { 0.0 };
    paint_button(pix, text, xf, l.open_cfg_btn, v.tr.open_config_dir(), hov_cfg, press_cfg, ink);

    text_at(pix, text, xf, v.tr.sys_footer_note(), MX0, 500.0, 0, FontId::Regular, 12.5, ink.sec);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_matches_layout() {
        for n in 0..=DOCK_MAX {
            let l = layout(n);
            for (i, r) in l.nav.iter().enumerate() {
                assert_eq!(hit_test(PAGE_WIDGETS, cx_of(*r), cy_of(*r), n, 0), ConsoleHit::Nav(i));
            }
            assert_eq!(hit_test(PAGE_WIDGETS, cx_of(l.close), cy_of(l.close), n, 0), ConsoleHit::Close);
            assert_eq!(hit_test(PAGE_WIDGETS, cx_of(l.min), cy_of(l.min), n, 0), ConsoleHit::Minimize);
            assert_eq!(hit_test(PAGE_WIDGETS, cx_of(l.desk_toggle), cy_of(l.desk_toggle), n, 0), ConsoleHit::Toggle(5));
            for i in 0..3 {
                let x = l.size_seg.0 + l.size_seg.2 / 3.0 * (i as f32 + 0.5);
                assert_eq!(hit_test(PAGE_WIDGETS, x, cy_of(l.size_seg), n, 0), ConsoleHit::SizeCell(i));
            }
            // The Dock on/off toggle lives only on the Dock page now.
            assert_eq!(hit_test(PAGE_DOCK, cx_of(l.dock_on_toggle), cy_of(l.dock_on_toggle), n, 0), ConsoleHit::Toggle(0));
            for (i, r) in [
                l.dock_labels_toggle,
                l.dock_autohide_toggle,
                l.dock_topmost_toggle,
                l.dock_taskbar_toggle,
                l.dock_fullscreen_dock_toggle,
            ]
            .iter()
            .enumerate()
            {
                assert_eq!(hit_test(PAGE_DOCK, r.0 + 80.0, cy_of(*r), n, 0), ConsoleHit::DockToggle(i));
            }
            for i in 0..4 {
                let x = l.top_bar_fs_seg.0 + l.top_bar_fs_seg.2 / 4.0 * (i as f32 + 0.5);
                assert_eq!(
                    hit_test(PAGE_DOCK, x, cy_of(l.top_bar_fs_seg), n, 0),
                    ConsoleHit::TopBarFsCell(i)
                );
            }
            assert_eq!(
                hit_test(PAGE_DOCK, cx_of(l.top_bar_toggle), cy_of(l.top_bar_toggle), n, 0),
                ConsoleHit::Toggle(6)
            );
            for i in 0..3 {
                let x = l.top_bar_mode_seg.0 + l.top_bar_mode_seg.2 / 3.0 * (i as f32 + 0.5);
                assert_eq!(
                    hit_test(PAGE_DOCK, x, cy_of(l.top_bar_mode_seg), n, 0),
                    ConsoleHit::TopBarModeCell(i)
                );
            }
            // Bottom-gap slider lives on the Dock page.
            assert_eq!(
                hit_test(PAGE_DOCK, SLIDER_X0 + 20.0, cy_of(l.dock_bottom_slider), n, 0),
                ConsoleHit::Slider(5)
            );
            let pages = dock_page_count(n);
            for page in 0..pages {
                let start = page * DOCK_PAGE_SIZE;
                let visible = n.saturating_sub(start).min(DOCK_PAGE_SIZE);
                for (slot, t) in l.tiles.iter().enumerate().take(visible) {
                    let t = *t;
                    assert_eq!(
                        hit_test_page(PAGE_DOCK, t.0 + 60.0, cy_of(t), n, 0, page),
                        ConsoleHit::DockTile(slot)
                    );
                    let rr = remove_rect(t);
                    assert_eq!(
                        hit_test_page(PAGE_DOCK, cx_of(rr), cy_of(rr), n, 0, page),
                        ConsoleHit::RemoveItem(slot)
                    );
                }
                if pages > 1 {
                    assert_eq!(
                        hit_test_page(PAGE_DOCK, cx_of(l.dock_prev), cy_of(l.dock_prev), n, 0, page),
                        ConsoleHit::DockPagePrev
                    );
                    assert_eq!(
                        hit_test_page(PAGE_DOCK, cx_of(l.dock_next), cy_of(l.dock_next), n, 0, page),
                        ConsoleHit::DockPageNext
                    );
                }
            }
            if let Some(a) = l.add_tile {
                assert_eq!(
                    hit_test_page(PAGE_DOCK, cx_of(a), cy_of(a), n, 0, pages - 1),
                    ConsoleHit::AddApp
                );
            }
            for (i, r) in l.style_tiles.iter().enumerate() {
                assert_eq!(hit_test(PAGE_STUDIO, cx_of(*r), cy_of(*r), n, 0), ConsoleHit::StyleCell(i));
            }
            for tab in 0..STUDIO_TAB_COUNT {
                for (i, r) in l.studio_tabs.iter().enumerate() {
                    assert_eq!(hit_test(PAGE_STUDIO, cx_of(*r), cy_of(*r), n, tab), ConsoleHit::StudioTab(i));
                }
                for (i, row) in l.sliders.iter().take(studio_slider_count(tab)).enumerate() {
                    assert_eq!(hit_test(PAGE_STUDIO, SLIDER_X0 + 20.0, cy_of(*row), n, tab), ConsoleHit::Slider(i));
                }
            }
            // Appearance → Dock no longer has the bottom-gap row.
            let old_sixth_y = STUDIO_CARD_Y + 5.0 * STUDIO_ROW_H + STUDIO_ROW_H * 0.5;
            assert_eq!(
                hit_test(PAGE_STUDIO, SLIDER_X0 + 20.0, old_sixth_y, n, 1),
                ConsoleHit::None
            );
            for (i, (sx, sy)) in l.swatches.iter().enumerate() {
                assert_eq!(hit_test(PAGE_STUDIO, *sx, *sy, n, 0), ConsoleHit::Swatch(i));
            }
            assert_eq!(hit_test(PAGE_STUDIO, cx_of(l.theme_seg), cy_of(l.theme_seg), n, 0), ConsoleHit::ThemeCell(1));
            assert_eq!(hit_test(PAGE_STUDIO, cx_of(l.accent_rim_toggle), cy_of(l.accent_rim_toggle), n, 0), ConsoleHit::Toggle(7));
            assert_eq!(hit_test(PAGE_STUDIO, cx_of(l.reset_btn), cy_of(l.reset_btn), n, 0), ConsoleHit::Reset);
            for (i, row) in l.sys_rows.iter().enumerate() {
                assert_eq!(hit_test(PAGE_SYSTEM, row.0 + 80.0, cy_of(*row), n, 0), ConsoleHit::Toggle(i + 1));
            }
            assert_eq!(hit_test(PAGE_SYSTEM, cx_of(l.open_cfg_btn), cy_of(l.open_cfg_btn), n, 0), ConsoleHit::OpenConfig);
            // every dock tile stays inside the window body
            for t in l.tiles.iter() {
                assert!(t.0 + t.2 <= MX1 + 0.01 && t.1 + t.3 <= CONSOLE_H - 10.0, "{t:?}");
            }
        }
    }

    #[test]
    fn dock_grid_pages_cover_full_capacity() {
        assert_eq!(DOCK_MAX, 30);
        assert_eq!(dock_page_count(0), 1);
        assert_eq!(dock_page_count(DOCK_PAGE_SIZE), 1);
        assert_eq!(dock_page_count(DOCK_PAGE_SIZE + 1), 2);
        assert_eq!(dock_page_count(DOCK_MAX), 3);
        let full = layout(DOCK_MAX);
        assert!(full.add_tile.is_none(), "no room for an add tile at capacity");
        let almost = layout(DOCK_MAX - 1);
        let a = almost.add_tile.expect("add tile on the last page");
        assert_eq!(
            hit_test_page(PAGE_DOCK, cx_of(a), cy_of(a), DOCK_MAX - 1, 0, 2),
            ConsoleHit::AddApp
        );
        // Page 2 slots 0..6 map to pinned apps 22..28.
        let last = &almost.tiles[DOCK_MAX - 2 - 2 * DOCK_PAGE_SIZE];
        assert_eq!(
            hit_test_page(PAGE_DOCK, last.0 + 60.0, cy_of(*last), DOCK_MAX - 1, 0, 2),
            ConsoleHit::DockTile(6)
        );
        // The add tile only exists on the last page.
        let two_pages = layout(DOCK_PAGE_SIZE + 1);
        let add = two_pages.add_tile.expect("add tile present");
        assert_eq!(
            hit_test_page(PAGE_DOCK, cx_of(add), cy_of(add), DOCK_PAGE_SIZE + 1, 0, 0),
            ConsoleHit::None
        );
        assert_eq!(
            hit_test_page(PAGE_DOCK, cx_of(add), cy_of(add), DOCK_PAGE_SIZE + 1, 0, 1),
            ConsoleHit::AddApp
        );
        // Page buttons are only active beyond one page.
        let small = layout(DOCK_PAGE_SIZE);
        assert_eq!(
            hit_test_page(PAGE_DOCK, cx_of(small.dock_next), cy_of(small.dock_next), DOCK_PAGE_SIZE, 0, 0),
            ConsoleHit::None
        );
    }

    #[test]
    fn empty_space_is_not_clickable() {
        assert_eq!(hit_test(PAGE_WIDGETS, MX0 + 4.0, 470.0, 4, 0), ConsoleHit::None);
        assert_eq!(hit_test(PAGE_STUDIO, MX0 + 4.0, 100.0, 4, 0), ConsoleHit::None);
    }

    #[test]
    fn slider_roundtrip() {
        let mut s = Settings::default();
        for i in 0..SLIDER_COUNT {
            let n = slider_norm(&s, i);
            apply_slider(&mut s, i, n);
            assert!((slider_norm(&s, i) - n).abs() < 0.02, "slider {i}");
        }
        let x = slider_x(0.37);
        assert!((slider_value_at(x) - 0.37).abs() < 0.01);
        apply_slider(&mut s, 1, 0.5);
        assert_eq!(s.blur, 24.0);
        for i in 0..DOCK_SLIDER_COUNT {
            let n = dock_slider_norm(&s, i);
            apply_dock_slider(&mut s, i, n);
            assert!((dock_slider_norm(&s, i) - n).abs() < 0.02, "dock slider {i}");
        }
        apply_dock_slider(&mut s, 0, 1.0);
        assert_eq!(s.dock_icon, DOCK_ICON_RANGE.1);
        apply_dock_slider(&mut s, 0, 0.0);
        assert_eq!(s.dock_icon, DOCK_ICON_RANGE.0);
        apply_dock_slider(&mut s, 4, 1.0);
        assert_eq!(s.dock_blur, crate::config::BLUR_RANGE.1);
        apply_dock_slider(&mut s, 5, 1.0);
        assert_eq!(s.dock_bottom, crate::config::DOCK_BOTTOM_RANGE.1);
        for i in 0..DESK_SLIDER_COUNT {
            let n = desk_slider_norm(&s, i);
            apply_desk_slider(&mut s, i, n);
            assert!((desk_slider_norm(&s, i) - n).abs() < 0.03, "desk slider {i}");
        }
        apply_desk_slider(&mut s, 3, 1.0);
        assert_eq!(s.widget_blur, crate::config::BLUR_RANGE.1);
        apply_desk_slider(&mut s, 4, 1.0);
        assert_eq!(s.widget_bottom, crate::config::WIDGET_BOTTOM_RANGE.1);
        apply_desk_slider(&mut s, 4, 0.0);
        assert_eq!(s.widget_bottom, crate::config::WIDGET_BOTTOM_RANGE.0);
        for i in 0..TOPBAR_SLIDER_COUNT {
            let n = top_bar_slider_norm(&s, i);
            apply_top_bar_slider(&mut s, i, n);
            assert!(
                (top_bar_slider_norm(&s, i) - n).abs() < 0.02,
                "top bar slider {i}"
            );
        }
        // The top bar's material row is independent from the card material.
        let card_material = s.material;
        apply_top_bar_slider(&mut s, 1, 0.75);
        assert!((s.top_bar_material - 0.75).abs() < 0.01);
        assert!((s.material - card_material).abs() < 1e-6);
        apply_top_bar_slider(&mut s, 2, 0.5);
        assert_eq!(s.top_bar_blur, 24.0);
    }

    #[test]
    fn dock_corner_never_exceeds_half_height() {
        // Default icon 40 → bar height 64 → a full capsule is 32 px.
        let mut s = Settings::default();
        apply_dock_slider(&mut s, 2, 1.0);
        assert_eq!(s.dock_corner, 32.0);
        // Smallest icon 32 → bar height 56 → the radius can only be 28 px,
        // and the stored / displayed value follows what is drawn.
        apply_dock_slider(&mut s, 0, 0.0);
        assert_eq!(s.dock_icon, 32.0);
        assert_eq!(s.dock_corner, 28.0);
        apply_dock_slider(&mut s, 2, 1.0);
        assert_eq!(s.dock_corner, 28.0);
        // A hand-edited config is clamped on load the same way.
        let mut c = Settings {
            dock_icon: 32.0,
            dock_corner: 32.0,
            ..Default::default()
        };
        c.sanitise();
        assert_eq!(c.dock_corner, 28.0);
        // Growing the icons again lets the corner grow back to 32 px.
        apply_dock_slider(&mut s, 0, 1.0);
        apply_dock_slider(&mut s, 2, 1.0);
        assert_eq!(s.dock_corner, 32.0);
    }

    /// Regression: the Dock page has three inline toggles (labels / auto-hide /
    /// always-on-top) and five rows' worth of animation slots. An older build
    /// sized the dock-toggle animation arrays to 2 while the painter indexed
    /// `[i]` for i in 0..3, panicking with "index out of bounds: the len is 2
    /// but the index is 2" whenever the third toggle (or the Dock page) was
    /// painted with hover state.
    #[test]
    fn every_page_paints_with_every_hover_state() {
        fn hot_fx() -> ConsoleFx {
            ConsoleFx {
                intro: 1.0,
                page_t: 1.0,
                h_close: 1.0,
                p_close: 1.0,
                h_min: 1.0,
                p_min: 1.0,
                h_nav: [1.0; NAV_COUNT],
                toggle: [1.0; TOGGLE_COUNT],
                h_toggle: [1.0; TOGGLE_COUNT],
                size_t: 1.0,
                theme_t: 1.0,
                swatch_t: 1.0,
                h_swatch: [1.0; 6],
                style_t: 1.0,
                h_style: [1.0; STYLE_N],
                status_toggle: [1.0; STATUS_TOGGLE_COUNT],
                h_status_toggle: [1.0; STATUS_TOGGLE_COUNT],
                trigger_t: 2.0,
                slider: [0.5; SLIDER_COUNT],
                h_slider: [1.0; SLIDER_COUNT],
                dock_slider: [0.5; DOCK_SLIDER_COUNT],
                h_dock_slider: [1.0; DOCK_SLIDER_COUNT],
                desk_slider: [0.5; DESK_SLIDER_COUNT],
                h_desk_slider: [1.0; DESK_SLIDER_COUNT],
                dock_toggle: [1.0; 5],
                h_dock_toggle: [1.0; 5],
                top_bar_slider: [0.5; TOPBAR_SLIDER_COUNT],
                h_top_bar_slider: [1.0; TOPBAR_SLIDER_COUNT],
                top_bar_mode_t: 1.0,
                top_bar_fs_t: 2.0,
                h_tile: [1.0; DOCK_MAX + 1],
                h_remove: [1.0; DOCK_MAX],
                h_reset: 1.0,
                h_cfg: 1.0,
            }
        }
        let s = Settings::default();
        let tr = Tr::resolve(crate::config::Lang::Auto);
        let theme = crate::theme::ThemeAnim::new(&s, false).theme.clone();
        let fx = hot_fx();
        let icons: std::collections::HashMap<String, IconImage> =
            std::collections::HashMap::new();
        let world = crate::widgets::WidgetWorld::default();
        let contents: [crate::widgets::WidgetContent; crate::render::gallery::KINDS] =
            std::array::from_fn(|_| crate::widgets::WidgetContent::default());
        let mut text = TextSystem::new();
        let (ww, wh) = window_size(1.0);
        let mut base = Pixmap::new(ww, wh).unwrap();
        let mut ui = Pixmap::new(ww, wh).unwrap();
        let hits = [
            ConsoleHit::None,
            ConsoleHit::Close,
            ConsoleHit::Minimize,
            ConsoleHit::Nav(NAV_COUNT - 1),
            ConsoleHit::SizeCell(2),
            ConsoleHit::StyleCell(2),
            ConsoleHit::Swatch(5),
            ConsoleHit::ThemeCell(2),
            ConsoleHit::StudioTab(2),
            ConsoleHit::Slider(DOCK_SLIDER_COUNT - 1),
            ConsoleHit::Toggle(TOGGLE_COUNT - 1),
            ConsoleHit::DockToggle(2),
            ConsoleHit::DockToggle(4),
            ConsoleHit::TopBarFsCell(2),
            ConsoleHit::Reset,
            ConsoleHit::DockTile(DOCK_MAX - 1),
            ConsoleHit::RemoveItem(DOCK_MAX - 1),
            ConsoleHit::AddApp,
            ConsoleHit::OpenConfig,
            ConsoleHit::GallerySelect(crate::render::gallery::KINDS - 1),
            ConsoleHit::GalleryAdd,
            ConsoleHit::GalleryPin,
        ];
        for page in [PAGE_WIDGETS, PAGE_DOCK, PAGE_STUDIO, PAGE_SYSTEM, PAGE_GALLERY] {
            for studio_tab in 0..STUDIO_TAB_COUNT {
                for hit in hits {
                    let v = ConsoleView {
                        scale: 1.0,
                        tr,
                        s: &s,
                        dock_icons: &icons,
                        status_line: String::new(),
                        fx: &fx,
                        page,
                        dock_page: 0,
                        studio_tab,
                        hover: hit,
                        pressed: hit,
                        slider_active: Some(100 + DOCK_SLIDER_COUNT - 1),
                        gallery_sel: 0,
                        gallery_desktop: [false; crate::render::gallery::KINDS],
                        gallery_pinned: [false; crate::render::gallery::KINDS],
                        world: &world,
                        contents: &contents,
                    };
                    render_base(&mut base, &v, &theme);
                    paint_ui(&mut ui, &v, &theme, &mut text, None);
                }
            }
        }
    }

    #[test]
    fn status_page_hit_testing_matches_layout() {
        let l = layout(0);
        assert_eq!(nav_page(NAV_STATUS), PAGE_STATUS);
        for i in 0..4 {
            let x = l.status_trigger_seg.0
                + l.status_trigger_seg.2 / 4.0 * (i as f32 + 0.5);
            assert_eq!(
                hit_test(PAGE_STATUS, x, cy_of(l.status_trigger_seg), 0, 0),
                ConsoleHit::StatusTriggerCell(i)
            );
        }
        for (i, r) in l.status_toggles.iter().enumerate() {
            assert_eq!(
                hit_test(PAGE_STATUS, cx_of(*r), cy_of(*r), 0, 0),
                ConsoleHit::StatusToggle(i)
            );
        }
        // Each status toggle maps to its own Settings field.
        let mut s = Settings::default();
        for i in 0..STATUS_TOGGLE_COUNT {
            set_status_toggle(&mut s, i, false);
            assert!(!status_toggle_bool(&s, i), "toggle {i} off");
            set_status_toggle(&mut s, i, true);
            assert!(status_toggle_bool(&s, i), "toggle {i} on");
        }
    }
}
