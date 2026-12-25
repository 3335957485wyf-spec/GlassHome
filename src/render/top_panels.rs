//! Dedicated popup panels opened from the blocks of the top status bar:
//! Weather, System occupancy, Battery, Calendar / date-time and Media.
//!
//! This module is pure painting, layout and hit-testing in logical
//! coordinates. The host owns the popup window:
//!
//! 1. ask [`layout`] for the logical size (`visible = [0, 0, w, h]`),
//! 2. allocate a `Pixmap` of `visible[2] * scale × visible[3] * scale` and call
//!    [`paint_top_panel`],
//! 3. map clicks through [`hit_test`].
//!
//! [`layout`], [`hit_test`] and [`paint_top_panel`] share one private [`plan`],
//! so what is sized, drawn and clickable can never drift apart. Media
//! transport rects are reported even when `media_can_*` is false (the button
//! is drawn disabled); the host decides whether to act on them.
//!
//! The card matches the top status bar and the glass widgets: a translucent
//! tinted gradient, an accent sheen, an inner rim highlight and hairline
//! border, with Lucide icons and the shared [`TextSystem`].

use std::sync::Arc;

use tiny_skia::{FillRule, FilterQuality, Paint, Pattern, Pixmap, SpreadMode, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, rrect_path, soft_shadow, solid_paint, stroke_circle,
    stroke_rrect,
};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::render::widgets::mp;
use crate::theme::Theme;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Which popup panel is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    Weather,
    System,
    Battery,
    Calendar,
    Media,
    Notifications,
}

/// One row in the notification center.
#[derive(Clone, Debug, Default)]
pub struct PanelNotice {
    pub title: String,
    pub body: String,
    pub time: String,
}

/// Everything a panel may show for one frame. `Default` is a valid (mostly
/// empty) dataset: every panel renders a friendly empty state for it.
#[derive(Clone, Debug, Default)]
pub struct PanelData {
    pub english: bool,
    // date/time
    pub time: String,     // "15:59"
    pub date_long: String, // "2026年12月21日 周一" or "Monday, Dec 21, 2026"
    pub lunar: String,    // may be empty
    pub city: String,     // local city for clock/date panel
    pub year: i32,
    pub month: u32, // 1..12
    pub day: u32,   // 1..31
    pub weekday: i32, // 0 = Monday .. 6 = Sunday
    /// Calendar month being viewed (0 = today's month).
    pub cal_view_year: i32,
    pub cal_view_month: u32,
    /// Selected day in the viewed month (0 = none).
    pub cal_selected: u32,
    // weather
    pub weather_ok: bool,
    pub weather_city: String,
    pub weather_temp: f32,
    pub weather_hi: f32,
    pub weather_lo: f32,
    pub weather_code: i32,
    pub weather_day: bool,
    pub weather_hours: Vec<(String, i32, bool, f32)>, // (label, WMO code, day, temp)
    pub weather_days: Vec<(String, i32, f32, f32)>,   // (label, WMO code, lo, hi)
    pub weather_error: String,
    // system
    pub cpu: f32,    // 0..1
    pub memory: f32, // 0..1
    pub disk: f32,   // 0..1 used
    pub memory_gb: f64,
    pub memory_total_gb: f64,
    pub disk_free_gb: f64,
    // battery
    pub battery_present: bool,
    pub battery_pct: i32, // 0..100
    pub charging: bool,
    // media
    pub media_active: bool,
    pub media_title: String,
    pub media_artist: String,
    pub media_app: String,
    pub media_playing: bool,
    pub media_pos: f32,
    pub media_dur: f32,
    pub media_art: Option<Arc<Pixmap>>,
    pub media_can_prev: bool,
    pub media_can_play: bool,
    pub media_can_next: bool,
    // notifications (newest first)
    pub notifications: Vec<PanelNotice>,
}

/// What a logical point inside a panel hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelHit {
    None,
    Close,
    MediaPrev,
    MediaPlay,
    MediaNext,
    CalendarPrev,
    CalendarNext,
    CalendarToday,
    CalendarDay(u32),
}

/// Logical rectangles `[x, y, w, h]` of the popup. A rect that is not present
/// (media controls when nothing is playing, weather rows when there is no
/// forecast) is all zeros. Every rect is clamped inside `visible`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelLayout {
    /// Full panel card rect: always `[0, 0, w, h]`.
    pub visible: [f32; 4],
    /// Close pill at the top-right.
    pub close: [f32; 4],
    /// Media transport buttons (zero when the Media panel is idle).
    pub media_prev: [f32; 4],
    pub media_play: [f32; 4],
    pub media_next: [f32; 4],
    /// Weather hourly columns (up to 6; only the first `weather_hours_n` are used).
    pub weather_hours: [[f32; 4]; 6],
    pub weather_hours_n: usize,
    /// Weather daily forecast rows (up to 4; only the first `weather_days_n` are used).
    pub weather_days: [[f32; 4]; 4],
    pub weather_days_n: usize,
    /// Calendar navigation buttons and day cells (zero for other panels).
    pub cal_prev: [f32; 4],
    pub cal_next: [f32; 4],
    pub cal_today: [f32; 4],
    pub cal_cells: [[f32; 4]; 42],
    /// Day of month for each cell (0 for leading/trailing days of the
    /// adjacent months, which are not clickable).
    pub cal_cell_days: [u32; 42],
    pub cal_cells_n: usize,
}

impl Default for PanelLayout {
    fn default() -> Self {
        Self {
            visible: [0.0; 4],
            close: [0.0; 4],
            media_prev: [0.0; 4],
            media_play: [0.0; 4],
            media_next: [0.0; 4],
            weather_hours: [[0.0; 4]; 6],
            weather_hours_n: 0,
            weather_days: [[0.0; 4]; 4],
            weather_days_n: 0,
            cal_prev: [0.0; 4],
            cal_next: [0.0; 4],
            cal_today: [0.0; 4],
            cal_cells: [[0.0; 4]; 42],
            cal_cell_days: [0; 42],
            cal_cells_n: 0,
        }
    }
}

/// Logical layout of `kind` for `data`, sized to its content and capped at
/// `max_width`. The panel is never wider than `max_width` (clamped to 0 for
/// non-finite / negative input).
pub fn layout(kind: PanelKind, data: &PanelData, text: &mut TextSystem, max_width: f32) -> PanelLayout {
    let p = plan(kind, data, text, max_width);
    PanelLayout {
        visible: [0.0, 0.0, p.w, p.h],
        close: p.close,
        media_prev: p.media_prev,
        media_play: p.media_play,
        media_next: p.media_next,
        weather_hours: p.weather_hours,
        weather_hours_n: p.weather_hours_n,
        weather_days: p.weather_days,
        weather_days_n: p.weather_days_n,
        cal_prev: p.cal_prev,
        cal_next: p.cal_next,
        cal_today: p.cal_today,
        cal_cells: p.cal_cells,
        cal_cell_days: p.cal_cell_days,
        cal_cells_n: p.cal_cells_n,
    }
}

/// Maps a logical point `(lx, ly)` in panel space to the control under it.
/// The close pill wins over everything; media controls are only hit-tested on
/// an active Media panel. Points outside the panel always return `None`.
pub fn hit_test(
    kind: PanelKind,
    data: &PanelData,
    text: &mut TextSystem,
    max_width: f32,
    lx: f32,
    ly: f32,
) -> PanelHit {
    if !lx.is_finite() || !ly.is_finite() {
        return PanelHit::None;
    }
    let p = plan(kind, data, text, max_width);
    let inside = |r: [f32; 4]| {
        r[2] > 0.0 && r[3] > 0.0 && lx >= r[0] && lx < r[0] + r[2] && ly >= r[1] && ly < r[1] + r[3]
    };
    if inside(p.close) {
        return PanelHit::Close;
    }
    if kind == PanelKind::Media && data.media_active {
        if inside(p.media_prev) {
            return PanelHit::MediaPrev;
        }
        if inside(p.media_play) {
            return PanelHit::MediaPlay;
        }
        if inside(p.media_next) {
            return PanelHit::MediaNext;
        }
    }
    if kind == PanelKind::Calendar {
        if inside(p.cal_prev) {
            return PanelHit::CalendarPrev;
        }
        if inside(p.cal_next) {
            return PanelHit::CalendarNext;
        }
        if inside(p.cal_today) {
            return PanelHit::CalendarToday;
        }
        for i in 0..p.cal_cells_n.min(42) {
            if p.cal_cell_days[i] > 0 && inside(p.cal_cells[i]) {
                return PanelHit::CalendarDay(p.cal_cell_days[i]);
            }
        }
    }
    PanelHit::None
}

/// Paints `kind` into `pix` (physical size = logical size × `scale`), clearing
/// it to transparent first. The card fills the layout's `visible` rect at the
/// origin; a pixmap smaller than the layout simply clips.
#[allow(clippy::too_many_arguments)]
pub fn paint_top_panel(
    pix: &mut Pixmap,
    kind: PanelKind,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: PanelHit,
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
    let avail_w = pix.width() as f32 / s;
    let p = plan(kind, data, text, avail_w);
    if p.w <= 1.0 || p.h <= 1.0 {
        return;
    }
    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);

    paint_card(pix, p.w, p.h, theme, xf);

    // Header: title on the left, close pill on the right.
    let title_max = (p.close[0] - 10.0 - p.pad).max(0.0);
    draw_text(
        pix,
        text,
        p.title,
        p.pad,
        HEADER_CY,
        FontId::Bold,
        15.0,
        theme.pal.ink.with_a(0.98),
        title_max,
        s,
    );
    paint_close(pix, p.close, theme, xf, hover == PanelHit::Close);

    // Degenerate panels (tiny max_width) keep only the card and header.
    if p.w < 140.0 || p.h < 80.0 {
        return;
    }
    match kind {
        PanelKind::Weather => paint_weather(pix, &p, data, theme, text, s, xf),
        PanelKind::System => paint_system(pix, &p, data, theme, text, s, xf),
        PanelKind::Battery => paint_battery(pix, &p, data, theme, text, s, xf),
        PanelKind::Calendar => paint_calendar(pix, &p, data, theme, text, s, xf, hover),
        PanelKind::Media => paint_media(pix, &p, data, theme, text, s, xf, hover),
        PanelKind::Notifications => paint_notifications(pix, &p, data, theme, text, s, xf),
    }
}

// ---------------------------------------------------------------------------
// Geometry constants
// ---------------------------------------------------------------------------

const PAD: f32 = 18.0;
const RADIUS: f32 = 22.0;
const HEADER_CY: f32 = 28.0;
const CLOSE_D: f32 = 28.0;
const BODY_TOP: f32 = 56.0;
const BODY_GAP: f32 = 10.0;
const BOTTOM_PAD: f32 = 14.0;

// Weather
const WEATHER_HERO_H: f32 = 84.0;
const WEATHER_HOUR_H: f32 = 68.0;
const WEATHER_DAY_H: f32 = 29.0;
const WEATHER_DAILY_PAD: f32 = 4.0;
const WEATHER_EMPTY_H: f32 = 104.0;
const WEATHER_EMPTY_ERR_H: f32 = 124.0;

// System
const SYSTEM_ROW_H: f32 = 74.0;
const SYSTEM_GAP: f32 = 10.0;

// Battery
const BATTERY_HERO_H: f32 = 104.0;
const BATTERY_BAR_GAP: f32 = 18.0;
const BATTERY_BAR_H: f32 = 12.0;
const BATTERY_EMPTY_H: f32 = 106.0;

// Calendar
const CAL_HERO_H: f32 = 102.0;
const CAL_GAP: f32 = 12.0;
const CAL_NAV_H: f32 = 40.0;
const CAL_WEEK_H: f32 = 24.0;
/// Two-line cells: the day number sits in a pill above a small lunar/festival
/// caption.
const CAL_CELL_H: f32 = 50.0;
const CAL_NOTE_H: f32 = 16.0;

// Media
const MEDIA_ART: f32 = 104.0;
const MEDIA_ART_GAP: f32 = 16.0;
const MEDIA_ART_Y: f32 = 56.0;
const MEDIA_CTRL_CY: f32 = 142.0;
const MEDIA_BAR_Y: f32 = 176.0;
const MEDIA_BAR_H: f32 = 5.0;
const MEDIA_TIMES_CY: f32 = 196.0;
const MEDIA_EMPTY_H: f32 = 102.0;

// ---------------------------------------------------------------------------
// Plan (shared by layout / hit_test / paint)
// ---------------------------------------------------------------------------

struct Plan {
    w: f32,
    h: f32,
    pad: f32,
    close: [f32; 4],
    title: &'static str,
    weather_hours: [[f32; 4]; 6],
    weather_hours_n: usize,
    weather_days: [[f32; 4]; 4],
    weather_days_n: usize,
    media_prev: [f32; 4],
    media_play: [f32; 4],
    media_next: [f32; 4],
    cal_prev: [f32; 4],
    cal_next: [f32; 4],
    cal_today: [f32; 4],
    cal_cells: [[f32; 4]; 42],
    cal_cell_days: [u32; 42],
    cal_cells_n: usize,
}

fn panel_title(kind: PanelKind, english: bool) -> &'static str {
    match (kind, english) {
        (PanelKind::Weather, false) => "天气",
        (PanelKind::Weather, true) => "Weather",
        (PanelKind::System, false) => "系统占用",
        (PanelKind::System, true) => "System",
        (PanelKind::Battery, false) => "电量",
        (PanelKind::Battery, true) => "Battery",
        (PanelKind::Calendar, false) => "日期与时间",
        (PanelKind::Calendar, true) => "Date & Time",
        (PanelKind::Media, false) => "媒体",
        (PanelKind::Media, true) => "Media",
        (PanelKind::Notifications, false) => "通知",
        (PanelKind::Notifications, true) => "Notifications",
    }
}

fn pref_width(kind: PanelKind) -> f32 {
    match kind {
        PanelKind::Weather => 432.0,
        PanelKind::System => 412.0,
        PanelKind::Battery => 372.0,
        PanelKind::Calendar => 408.0,
        PanelKind::Media => 432.0,
        PanelKind::Notifications => 388.0,
    }
}

/// Clamps a logical rectangle inside `[0, 0, pw, ph]`, normalising non-finite
/// values to zero. Used for every hit/extra rect so nothing can leak out of
/// the card even for degenerate widths.
fn fit_rect(x: f32, y: f32, w: f32, h: f32, pw: f32, ph: f32) -> [f32; 4] {
    let pw = if pw.is_finite() { pw.max(0.0) } else { 0.0 };
    let ph = if ph.is_finite() { ph.max(0.0) } else { 0.0 };
    let w = if w.is_finite() { w.max(0.0).min(pw) } else { 0.0 };
    let h = if h.is_finite() { h.max(0.0).min(ph) } else { 0.0 };
    let x = if x.is_finite() { x.max(0.0).min(pw - w) } else { 0.0 };
    let y = if y.is_finite() { y.max(0.0).min(ph - h) } else { 0.0 };
    [x, y, w, h]
}

fn plan(kind: PanelKind, data: &PanelData, _text: &mut TextSystem, max_width: f32) -> Plan {
    let mw = if max_width.is_finite() {
        max_width.max(0.0)
    } else {
        0.0
    };
    let w = pref_width(kind).min(mw).floor();
    let pad = if w >= 140.0 {
        PAD
    } else {
        (w * 0.12).clamp(0.0, PAD)
    };
    let mut p = Plan {
        w,
        h: 0.0,
        pad,
        close: [0.0; 4],
        title: panel_title(kind, data.english),
        weather_hours: [[0.0; 4]; 6],
        weather_hours_n: 0,
        weather_days: [[0.0; 4]; 4],
        weather_days_n: 0,
        media_prev: [0.0; 4],
        media_play: [0.0; 4],
        media_next: [0.0; 4],
        cal_prev: [0.0; 4],
        cal_next: [0.0; 4],
        cal_today: [0.0; 4],
        cal_cells: [[0.0; 4]; 42],
        cal_cell_days: [0; 42],
        cal_cells_n: 0,
    };
    let h = match kind {
        PanelKind::Weather => plan_weather(&mut p, data),
        PanelKind::System => plan_system(&p),
        PanelKind::Battery => plan_battery(&p, data),
        PanelKind::Calendar => plan_calendar(&mut p, data),
        PanelKind::Media => plan_media(&mut p, data),
        PanelKind::Notifications => plan_notifications(data),
    };
    p.h = if h.is_finite() { h.max(0.0) } else { 0.0 };

    // Close pill in the top-right corner.
    p.close = fit_rect(
        w - pad - CLOSE_D,
        HEADER_CY - CLOSE_D * 0.5,
        CLOSE_D,
        CLOSE_D,
        w,
        p.h,
    );
    // Every extra rect is clamped to the visible card.
    for r in p.weather_hours.iter_mut().take(p.weather_hours_n) {
        *r = fit_rect(r[0], r[1], r[2], r[3], p.w, p.h);
    }
    for r in p.weather_days.iter_mut().take(p.weather_days_n) {
        *r = fit_rect(r[0], r[1], r[2], r[3], p.w, p.h);
    }
    for r in [&mut p.media_prev, &mut p.media_play, &mut p.media_next] {
        *r = fit_rect(r[0], r[1], r[2], r[3], p.w, p.h);
    }
    for r in [&mut p.cal_prev, &mut p.cal_next, &mut p.cal_today] {
        *r = fit_rect(r[0], r[1], r[2], r[3], p.w, p.h);
    }
    let cells_n = p.cal_cells_n.min(42);
    for i in 0..cells_n {
        let r = p.cal_cells[i];
        p.cal_cells[i] = fit_rect(r[0], r[1], r[2], r[3], p.w, p.h);
    }
    p
}

fn plan_weather(p: &mut Plan, data: &PanelData) -> f32 {
    let iw = (p.w - 2.0 * p.pad).max(0.0);
    if !data.weather_ok {
        let box_h = if data.weather_error.trim().is_empty() {
            WEATHER_EMPTY_H
        } else {
            WEATHER_EMPTY_ERR_H
        };
        return BODY_TOP + box_h + BOTTOM_PAD;
    }
    let mut y = BODY_TOP + WEATHER_HERO_H;
    let hours = data.weather_hours.len().min(6);
    p.weather_hours_n = hours;
    if hours > 0 {
        let hy = y + BODY_GAP;
        let col_w = iw / hours as f32;
        for (i, r) in p.weather_hours.iter_mut().take(hours).enumerate() {
            *r = [
                p.pad + col_w * i as f32,
                hy,
                col_w.max(0.0),
                WEATHER_HOUR_H,
            ];
        }
        y = hy + WEATHER_HOUR_H;
    }
    let days = data.weather_days.len().min(4);
    p.weather_days_n = days;
    if days > 0 {
        let dy = y + BODY_GAP;
        let box_h = WEATHER_DAILY_PAD * 2.0 + WEATHER_DAY_H * days as f32;
        for (i, r) in p.weather_days.iter_mut().take(days).enumerate() {
            *r = [
                p.pad + 6.0,
                dy + WEATHER_DAILY_PAD + WEATHER_DAY_H * i as f32,
                (iw - 12.0).max(0.0),
                WEATHER_DAY_H,
            ];
        }
        y = dy + box_h;
    }
    y + BOTTOM_PAD
}

fn plan_system(_p: &Plan) -> f32 {
    BODY_TOP + SYSTEM_ROW_H * 3.0 + SYSTEM_GAP * 2.0 + BOTTOM_PAD
}

fn plan_battery(_p: &Plan, data: &PanelData) -> f32 {
    if data.battery_present {
        BODY_TOP + BATTERY_HERO_H + BATTERY_BAR_GAP + BATTERY_BAR_H + BOTTOM_PAD
    } else {
        BODY_TOP + 2.0 + BATTERY_EMPTY_H + BOTTOM_PAD
    }
}

fn plan_calendar(p: &mut Plan, data: &PanelData) -> f32 {
    let c = calendar_state(data);
    let iw = (p.w - 2.0 * p.pad).max(0.0);
    let nav_y = BODY_TOP + CAL_HERO_H + CAL_GAP;
    p.cal_prev = [p.pad, nav_y + 4.0, 30.0, 30.0];
    p.cal_next = [p.pad + 34.0, nav_y + 4.0, 30.0, 30.0];
    p.cal_today = [p.w - p.pad - 62.0, nav_y + 6.0, 62.0, 26.0];
    let week_y = nav_y + CAL_NAV_H;
    let days_y = week_y + CAL_WEEK_H;
    let col_w = iw / 7.0;
    let total = (c.weeks * 7).min(42);
    p.cal_cells_n = total;
    let dim_i = c.dim as i32;
    for idx in 0..total {
        let row = idx / 7;
        let col = idx % 7;
        let raw = idx as i32 - c.first + 1;
        let day = if raw >= 1 && raw <= dim_i { raw as u32 } else { 0 };
        p.cal_cell_days[idx] = day;
        p.cal_cells[idx] = [
            p.pad + col_w * col as f32,
            days_y + CAL_CELL_H * row as f32,
            col_w,
            CAL_CELL_H,
        ];
    }
    let grid_bottom = days_y + CAL_CELL_H * c.weeks as f32;
    let note = if c.weekday_mismatch {
        CAL_NOTE_H + 8.0
    } else {
        0.0
    };
    grid_bottom + note + BOTTOM_PAD
}

const NOTICE_ROW_H: f32 = 66.0;

fn plan_notifications(data: &PanelData) -> f32 {
    let n = data.notifications.len().min(6);
    if n == 0 {
        return BODY_TOP + 2.0 + 78.0 + BOTTOM_PAD;
    }
    BODY_TOP + NOTICE_ROW_H * n as f32 + BOTTOM_PAD
}

fn plan_media(p: &mut Plan, data: &PanelData) -> f32 {
    if !data.media_active {
        return BODY_TOP + 2.0 + MEDIA_EMPTY_H + BOTTOM_PAD;
    }
    let info_x = p.pad + MEDIA_ART + MEDIA_ART_GAP;
    let side_r = 15.0;
    let play_r = 18.0;
    let gap = 10.0;
    let prev_cx = info_x + side_r;
    let play_cx = prev_cx + side_r + gap + play_r;
    let next_cx = play_cx + play_r + gap + side_r;
    let cy = MEDIA_CTRL_CY;
    p.media_prev = [prev_cx - side_r, cy - side_r, side_r * 2.0, side_r * 2.0];
    p.media_play = [play_cx - play_r, cy - play_r, play_r * 2.0, play_r * 2.0];
    p.media_next = [next_cx - side_r, cy - side_r, side_r * 2.0, side_r * 2.0];
    MEDIA_TIMES_CY + 10.0 + BOTTOM_PAD
}

// ---------------------------------------------------------------------------
// Calendar math (pure, unit-tested below)
// ---------------------------------------------------------------------------

/// Gregorian leap year (proleptic).
fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days in `month` (1..=12) of `year`; 0 for an invalid month.
fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = if month <= 2 {
        year as i64 - 1
    } else {
        year as i64
    };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let m = month as i64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Day of week of a Gregorian date: 0 = Monday .. 6 = Sunday.
fn weekday_of(year: i32, month: u32, day: u32) -> i32 {
    (days_from_civil(year, month, day) + 3).rem_euclid(7) as i32
}

/// Resolved calendar state for the date-time panel. Out-of-range date fields
/// fall back to January 2026 so the grid is always well-formed.
struct CalState {
    year: i32,
    month: u32,
    day: u32,
    /// Raw day when it is valid for the month (used to highlight "today").
    today: Option<u32>,
    /// Weekday of the 1st: 0 = Monday .. 6 = Sunday.
    first: i32,
    dim: u32,
    /// Number of week rows needed (4..=6).
    weeks: usize,
    /// True when the supplied `weekday` disagrees with the actual date.
    weekday_mismatch: bool,
}

fn calendar_state(data: &PanelData) -> CalState {
    let valid_year = (1..=9999).contains(&data.year);
    let valid_month = (1..=12).contains(&data.month);
    let today_year = if valid_year { data.year } else { 2026 };
    let today_month = if valid_month { data.month } else { 1 };
    let today_dim = days_in_month(today_year, today_month);
    let date_valid = valid_year && valid_month && data.day >= 1 && data.day <= today_dim;
    let day = if date_valid { data.day } else { 1 };
    // The grid can be navigated to any month; 0/0 (or out-of-range) means
    // "follow today's month".
    let (year, month) = if (1..=9999).contains(&data.cal_view_year)
        && (1..=12).contains(&data.cal_view_month)
    {
        (data.cal_view_year, data.cal_view_month)
    } else {
        (today_year, today_month)
    };
    let dim = days_in_month(year, month);
    let first = weekday_of(year, month, 1);
    let weeks = ((first as u32 + dim).div_ceil(7) as usize).clamp(4, 6);
    let viewing_today = year == today_year && month == today_month;
    let weekday_mismatch = date_valid
        && viewing_today
        && (0..=6).contains(&data.weekday)
        && data.weekday != weekday_of(today_year, today_month, day);
    CalState {
        year,
        month,
        day,
        today: if date_valid && viewing_today {
            Some(data.day)
        } else {
            None
        },
        first,
        dim,
        weeks,
        weekday_mismatch,
    }
}

fn prev_year_month(year: i32, month: u32) -> (i32, u32) {
    if month <= 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

fn month_name_en(month: u32) -> &'static str {
    const MO: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September",
        "October", "November", "December",
    ];
    MO[(month.clamp(1, 12) - 1) as usize]
}

fn fallback_date(cal: &CalState, english: bool) -> String {
    let wd = weekday_of(cal.year, cal.month, cal.day);
    if english {
        const WD: [&str; 7] = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        const MO: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        format!(
            "{}, {} {}, {}",
            WD[wd as usize],
            MO[(cal.month - 1) as usize],
            cal.day,
            cal.year
        )
    } else {
        const WD: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
        format!(
            "{}年{}月{}日 {}",
            cal.year, cal.month, cal.day, WD[wd as usize]
        )
    }
}

// ---------------------------------------------------------------------------
// Weather mapping
// ---------------------------------------------------------------------------

/// WMO weather code -> Lucide weather glyph.
fn wmo_icon(code: i32, day: bool) -> UiIcon {
    match code {
        0 => {
            if day {
                UiIcon::Sun
            } else {
                UiIcon::Moon
            }
        }
        1 | 2 => UiIcon::CloudSun,
        3 => UiIcon::Cloud,
        45 | 48 => UiIcon::CloudFog,
        51..=57 => UiIcon::CloudRain,
        61..=67 => UiIcon::CloudRain,
        71..=77 => UiIcon::CloudSnow,
        80..=82 => UiIcon::CloudRain,
        85 | 86 => UiIcon::CloudSnow,
        c if c >= 95 => UiIcon::CloudLightning,
        _ => UiIcon::Cloud,
    }
}

/// Tint for a weather glyph: a warm sun, a cool moon, the accent otherwise.
fn weather_tint(icon: UiIcon, theme: &Theme) -> Rgba {
    match icon {
        UiIcon::Sun => Rgba::hex(0xF2A93B, 1.0),
        UiIcon::Moon => {
            if theme.is_dark() {
                Rgba::hex(0xBFD0FF, 1.0)
            } else {
                Rgba::hex(0x5B6FD6, 1.0)
            }
        }
        _ => theme.accent.solid,
    }
}

fn degrees(t: f32) -> String {
    if !t.is_finite() {
        return "—".to_string();
    }
    let v = t.round();
    let v = if v == 0.0 { 0.0 } else { v };
    format!("{v:.0}°")
}

fn range_text(hi: f32, lo: f32, english: bool) -> String {
    if english {
        format!("H {}  L {}", degrees(hi), degrees(lo))
    } else {
        format!("高 {}  低 {}", degrees(hi), degrees(lo))
    }
}

// ---------------------------------------------------------------------------
// Small numeric / string helpers
// ---------------------------------------------------------------------------

fn clean_frac(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn gb(v: f64) -> String {
    let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
    format!("{v:.1}")
}

fn memory_sub_text(data: &PanelData) -> String {
    let used = if data.memory_gb.is_finite() {
        data.memory_gb.max(0.0)
    } else {
        0.0
    };
    let total = if data.memory_total_gb.is_finite() {
        data.memory_total_gb.max(0.0)
    } else {
        0.0
    };
    if total > 0.0 {
        if data.english {
            format!("{} / {} GB used", gb(used), gb(total))
        } else {
            format!("已用 {} / {} GB", gb(used), gb(total))
        }
    } else if used > 0.0 {
        format!("{} GB", gb(used))
    } else {
        "—".to_string()
    }
}

/// `mm:ss` (or `h:mm:ss` past one hour); non-finite / negative values -> `00:00`.
fn format_time(secs: f32) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Logical width of `s` at logical `px`.
fn measure(text: &mut TextSystem, s: &str, font: FontId, px: f32, scale: f32) -> f32 {
    if s.is_empty() || px <= 0.0 || scale <= 0.0 {
        0.0
    } else {
        text.width(s, font, px * scale) / scale
    }
}

/// Truncates `s` with an ellipsis so it fits logical `max_w`.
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

/// Draws `s` left-aligned at logical `x`, vertically centred on logical
/// `center_y`, ellipsized to `max_w`. Returns the logical width drawn.
#[allow(clippy::too_many_arguments)]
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
#[allow(clippy::too_many_arguments)]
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
#[allow(clippy::too_many_arguments)]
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

// ---------------------------------------------------------------------------
// Painting: glass primitives
// ---------------------------------------------------------------------------

fn card_bg(dark: bool) -> Rgba {
    if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.055)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 0.50)
    }
}

fn card_line(dark: bool) -> Rgba {
    if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.075)
    } else {
        Rgba::hex(0x0B1220, 0.075)
    }
}

/// The outer glass card: tinted gradient, two accent washes, gloss, bottom
/// shade, hairline border and an inner rim highlight — all inside `[0,0,w,h]`
/// so the rounded silhouette never leaks.
fn paint_card(pix: &mut Pixmap, w: f32, h: f32, theme: &Theme, xf: Transform) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let dark = theme.is_dark();
    let r = RADIUS.min(w * 0.5).min(h * 0.5);

    // Base tinted glass gradient.
    // The detail panels have no backdrop blur of their own, so the body is
    // fully opaque: any translucency let high-contrast text of a window behind
    // the panel ghost through the card.  The tinted gradient, accent washes,
    // gloss and rim still give it the frosted-glass look.
    let base = if dark {
        [
            (0.0, Rgba::hex(0x2B3652, 1.0)),
            (0.50, Rgba::hex(0x182032, 1.0)),
            (1.0, Rgba::hex(0x0B101B, 1.0)),
        ]
    } else {
        [
            (0.0, Rgba::new(1.0, 1.0, 1.0, 1.0)),
            (0.50, Rgba::hex(0xF4F7FC, 1.0)),
            (1.0, Rgba::hex(0xDEE5F2, 1.0)),
        ]
    };
    if let Some(p) = gradient_paint(0.0, 0.0, 0.0, h, &base) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Soft accent glow from the top-left.
    let wash = if dark { 0.17 } else { 0.085 };
    if let Some(p) = gradient_paint(
        0.0,
        0.0,
        w * 0.72,
        h * 0.55,
        &[
            (0.0, theme.accent.from.with_a(wash)),
            (0.55, theme.accent.from.with_a(wash * 0.35)),
            (1.0, theme.accent.to.with_a(0.0)),
        ],
    ) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Softer counter-glow from the bottom-right.
    let wash2 = if dark { 0.11 } else { 0.055 };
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
                    Rgba::new(0.0, 0.0, 0.0, if dark { 0.26 } else { 0.07 }),
                ),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, iw, ih, ir, &p, xf);
        }
    }

    // Hairline border + inner rim highlight along the top.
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
    if w > 4.0 && h > 4.0 {
        let rim = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.28)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.85)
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

/// Subtle inner card (lifted group row) with a faint top gloss.
#[allow(clippy::too_many_arguments)]
fn draw_card_box(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    theme: &Theme,
    xf: Transform,
) {
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    fill_rrect(pix, x, y, w, h, radius, &solid_paint(card_bg(dark)), xf);
    if let Some(gp) = gradient_paint(
        0.0,
        y,
        0.0,
        y + h * 0.55,
        &[
            (
                0.0,
                Rgba::new(1.0, 1.0, 1.0, if dark { 0.055 } else { 0.26 }),
            ),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_rrect(pix, x, y, w, h, radius, &gp, xf);
    }
    stroke_rrect(
        pix,
        x + 0.5,
        y + 0.5,
        (w - 1.0).max(0.0),
        (h - 1.0).max(0.0),
        (radius - 0.5).max(0.0),
        1.0,
        &solid_paint(card_line(dark)),
        xf,
    );
}

/// Hero card: like [`draw_card_box`] plus an accent wash from the left.
#[allow(clippy::too_many_arguments)]
fn draw_hero_box(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    theme: &Theme,
    xf: Transform,
) {
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    fill_rrect(pix, x, y, w, h, radius, &solid_paint(card_bg(dark)), xf);
    let wash = if dark { 0.13 } else { 0.065 };
    if let Some(gp) = gradient_paint(
        x,
        y,
        x + w * 0.72,
        y + h,
        &[
            (0.0, theme.accent.from.with_a(wash)),
            (0.55, theme.accent.from.with_a(wash * 0.35)),
            (1.0, theme.accent.to.with_a(0.0)),
        ],
    ) {
        fill_rrect(pix, x, y, w, h, radius, &gp, xf);
    }
    if let Some(gp) = gradient_paint(
        0.0,
        y,
        0.0,
        y + h * 0.55,
        &[
            (
                0.0,
                Rgba::new(1.0, 1.0, 1.0, if dark { 0.07 } else { 0.30 }),
            ),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_rrect(pix, x, y, w, h, radius, &gp, xf);
    }
    stroke_rrect(
        pix,
        x + 0.5,
        y + 0.5,
        (w - 1.0).max(0.0),
        (h - 1.0).max(0.0),
        (radius - 0.5).max(0.0),
        1.0,
        &solid_paint(card_line(dark)),
        xf,
    );
}

fn paint_close(pix: &mut Pixmap, r: [f32; 4], theme: &Theme, xf: Transform, hot: bool) {
    let (w, h) = (r[2], r[3]);
    if w < 4.0 || h < 4.0 {
        return;
    }
    let cx = r[0] + w * 0.5;
    let cy = r[1] + h * 0.5;
    let rad = (w.min(h) * 0.5 - 0.5).max(0.0);
    if rad <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let accent = theme.accent;
    let (fill, line, icol) = if hot {
        (
            if dark {
                accent.solid.with_a(0.30)
            } else {
                accent.solid.with_a(0.16)
            },
            accent.solid.with_a(0.55),
            if dark { Rgba::WHITE } else { accent.solid },
        )
    } else {
        (
            if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.09)
            } else {
                Rgba::hex(0x0B1220, 0.055)
            },
            if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.12)
            } else {
                Rgba::hex(0x0B1220, 0.10)
            },
            pal.ink2.with_a(0.90),
        )
    };
    fill_circle(pix, cx, cy, rad, &solid_paint(fill), xf);
    if hot {
        if let Some(gp) = gradient_paint(
            0.0,
            cy - rad,
            0.0,
            cy,
            &[
                (0.0, Rgba::new(1.0, 1.0, 1.0, 0.20)),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_circle(pix, cx, cy, rad, &gp, xf);
        }
    }
    stroke_circle(pix, cx, cy, rad, 1.0, line, xf);
    ui_icons::draw(
        pix,
        UiIcon::Close,
        cx,
        cy,
        (rad * 1.05).clamp(10.0, 14.0),
        icol,
        xf,
    );
}

/// Draws `src` cover-scaled and centre-cropped into the logical rounded rect
/// `(x, y, w, h)`.
#[allow(clippy::too_many_arguments)]
fn draw_art_rounded(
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
    // Cover: the shorter source edge fills the box, the longer edge is cropped.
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

/// Usage-dependent colour triple `(gradient from, gradient to, solid)` for the
/// System and Battery meters.
fn usage_colors(frac: f32, theme: &Theme) -> (Rgba, Rgba, Rgba) {
    let dark = theme.is_dark();
    if frac >= 0.90 {
        let d = theme.pal.danger;
        (d, d.lerp(Rgba::WHITE, 0.22), d)
    } else if frac >= 0.75 {
        if dark {
            (
                Rgba::hex(0xFFB648, 1.0),
                Rgba::hex(0xFFD27A, 1.0),
                Rgba::hex(0xFFBE5C, 1.0),
            )
        } else {
            (
                Rgba::hex(0xE89018, 1.0),
                Rgba::hex(0xFFB848, 1.0),
                Rgba::hex(0xD98400, 1.0),
            )
        }
    } else {
        (theme.accent.from, theme.accent.to, theme.accent.solid)
    }
}

/// Rounded horizontal meter with a gradient fill, a gloss highlight and an
/// optional white knob near the end of the fill.
#[allow(clippy::too_many_arguments)]
fn paint_meter(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    frac: f32,
    from: Rgba,
    to: Rgba,
    track: Rgba,
    knob: bool,
    xf: Transform,
) {
    if w <= 1.0 || h <= 0.5 {
        return;
    }
    let rad = h * 0.5;
    fill_rrect(pix, x, y, w, h, rad, &solid_paint(track), xf);
    let fw = (clean_frac(frac) * w).max(0.0);
    if fw < 0.8 {
        return;
    }
    let fw = fw.max(rad * 2.0).min(w);
    if let Some(gp) = gradient_paint(x, 0.0, x + fw, 0.0, &[(0.0, from), (1.0, to)]) {
        fill_rrect(pix, x, y, fw, h, rad, &gp, xf);
    }
    if let Some(gp) = gradient_paint(
        0.0,
        y,
        0.0,
        y + h,
        &[
            (0.0, Rgba::new(1.0, 1.0, 1.0, 0.30)),
            (0.5, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_rrect(pix, x, y, fw, h, rad, &gp, xf);
    }
    if knob && fw > rad * 3.0 {
        let kx = x + fw - rad;
        fill_circle(
            pix,
            kx,
            y + h * 0.5,
            (rad - 2.2).max(1.0),
            &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.92)),
            xf,
        );
    }
}

// ---------------------------------------------------------------------------
// Weather panel
// ---------------------------------------------------------------------------

fn paint_weather(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let pad = p.pad;
    let iw = (p.w - 2.0 * pad).max(0.0);
    let hero_right = p.w - pad;
    let hy = BODY_TOP;

    // Header trailing city with a MapPin.
    let city = data.weather_city.trim();
    if !city.is_empty() {
        let title_w = measure(text, p.title, FontId::Bold, 15.0, s);
        let right = p.close[0] - 10.0;
        let left_limit = pad + title_w + 14.0;
        let avail = right - left_limit;
        if avail >= 34.0 {
            let city_s = ellipsize(text, city, FontId::Regular, 12.0, avail - 17.0, s);
            let cw = measure(text, &city_s, FontId::Regular, 12.0, s);
            if !city_s.is_empty() {
                let tx = right - cw;
                ui_icons::draw(
                    pix,
                    UiIcon::MapPin,
                    tx - 10.0,
                    HEADER_CY,
                    13.0,
                    pal.ink3.with_a(0.95),
                    xf,
                );
                draw_text(
                    pix,
                    text,
                    &city_s,
                    tx,
                    HEADER_CY,
                    FontId::Regular,
                    12.0,
                    pal.ink2.with_a(0.95),
                    cw + 1.0,
                    s,
                );
            }
        }
    }

    if !data.weather_ok {
        let err = data.weather_error.trim();
        let box_h = if err.is_empty() {
            WEATHER_EMPTY_H
        } else {
            WEATHER_EMPTY_ERR_H
        };
        draw_hero_box(pix, pad, hy, iw, box_h, 16.0, theme, xf);
        let cx = p.w * 0.5;
        ui_icons::draw(
            pix,
            UiIcon::CloudSun,
            cx,
            hy + 32.0,
            40.0,
            pal.ink3.with_a(0.80),
            xf,
        );
        let title = if data.english {
            "Weather unavailable"
        } else {
            "暂无天气数据"
        };
        draw_text_center(
            pix,
            text,
            title,
            cx,
            hy + 68.0,
            FontId::Bold,
            14.5,
            pal.ink.with_a(0.95),
            (iw - 24.0).max(0.0),
            s,
        );
        if !err.is_empty() {
            draw_text_center(
                pix,
                text,
                err,
                cx,
                hy + 92.0,
                FontId::Regular,
                11.5,
                pal.ink2.with_a(0.90),
                (iw - 28.0).max(0.0),
                s,
            );
        }
        return;
    }

    // ---- hero: big temperature, condition, hi/lo, sky glyph ----
    draw_hero_box(pix, pad, hy, iw, WEATHER_HERO_H, 16.0, theme, xf);
    let hero_cy = hy + WEATHER_HERO_H * 0.5;
    let icon_cx = hero_right - 40.0;
    let info_right = icon_cx - 28.0;
    let temp_x = pad + 16.0;
    let temp_s = degrees(data.weather_temp);
    let temp_max = (info_right - temp_x).max(0.0);
    let temp_w = draw_text(
        pix,
        text,
        &temp_s,
        temp_x,
        hero_cy,
        FontId::Bold,
        42.0,
        pal.ink,
        temp_max,
        s,
    );
    let info_x = temp_x + temp_w + 10.0;
    let info_w = (info_right - info_x).max(0.0);
    if info_w >= 24.0 {
        draw_text(
            pix,
            text,
            crate::sys::weather::condition(data.weather_code, data.english),
            info_x,
            hy + 30.0,
            FontId::Bold,
            14.5,
            pal.ink.with_a(0.95),
            info_w,
            s,
        );
        let range = range_text(data.weather_hi, data.weather_lo, data.english);
        let tx = info_x + 6.5;
        ui_icons::draw(
            pix,
            UiIcon::Thermometer,
            tx,
            hy + 60.0,
            12.0,
            pal.ink2.with_a(0.95),
            xf,
        );
        draw_text(
            pix,
            text,
            &range,
            tx + 9.5,
            hy + 60.0,
            FontId::Regular,
            12.0,
            pal.ink2.with_a(0.95),
            (info_w - 16.0).max(0.0),
            s,
        );
    }
    let sky = wmo_icon(data.weather_code, data.weather_day);
    ui_icons::draw(pix, sky, icon_cx, hero_cy, 48.0, weather_tint(sky, theme), xf);

    // ---- hourly strip (up to 6) ----
    let mut y = hy + WEATHER_HERO_H;
    if p.weather_hours_n > 0 {
        let hour_y = y + BODY_GAP;
        draw_card_box(pix, pad, hour_y, iw, WEATHER_HOUR_H, 16.0, theme, xf);
        for i in 0..p.weather_hours_n {
            let r = p.weather_hours[i];
            if r[2] < 22.0 {
                continue;
            }
            let cx = r[0] + r[2] * 0.5;
            let (label, code, day, temp) = &data.weather_hours[i];
            let ic = wmo_icon(*code, *day);
            ui_icons::draw(
                pix,
                ic,
                cx,
                r[1] + 20.0,
                21.0,
                weather_tint(ic, theme).with_a(0.95),
                xf,
            );
            draw_text_center(
                pix,
                text,
                label,
                cx,
                r[1] + 42.0,
                FontId::Regular,
                11.0,
                pal.ink2.with_a(0.94),
                (r[2] - 6.0).max(0.0),
                s,
            );
            draw_text_center(
                pix,
                text,
                &degrees(*temp),
                cx,
                r[1] + 57.0,
                FontId::Bold,
                12.5,
                pal.ink.with_a(0.95),
                (r[2] - 4.0).max(0.0),
                s,
            );
        }
        y = hour_y + WEATHER_HOUR_H;
    }

    // ---- daily forecast rows (up to 4) ----
    if p.weather_days_n > 0 {
        let n = p.weather_days_n;
        let days_y = y + BODY_GAP;
        let box_h = WEATHER_DAILY_PAD * 2.0 + WEATHER_DAY_H * n as f32;
        draw_card_box(pix, pad, days_y, iw, box_h, 16.0, theme, xf);

        // Shared temperature scale across today and the listed days.
        let mut lo_min = data.weather_lo.min(0.0);
        let mut hi_max = data.weather_hi.max(0.0);
        for (_, _, lo, hi) in data.weather_days.iter().take(n) {
            if lo.is_finite() {
                lo_min = lo_min.min(*lo);
            }
            if hi.is_finite() {
                hi_max = hi_max.max(*hi);
            }
        }
        if !lo_min.is_finite() {
            lo_min = 0.0;
        }
        if !hi_max.is_finite() {
            hi_max = 0.0;
        }
        let span = (hi_max - lo_min).max(1.0);

        for i in 0..n {
            let r = p.weather_days[i];
            if r[2] < 110.0 || r[3] < 12.0 {
                continue;
            }
            let (label, code, lo, hi) = &data.weather_days[i];
            let cy = r[1] + r[3] * 0.5;
            if i == 0 {
                fill_rrect(
                    pix,
                    r[0] + 2.0,
                    r[1] + 1.0,
                    (r[2] - 4.0).max(0.0),
                    r[3] - 2.0,
                    9.0,
                    &solid_paint(theme.accent.solid.with_a(if dark { 0.10 } else { 0.07 })),
                    xf,
                );
            }
            if i > 0 {
                fill_rrect(
                    pix,
                    r[0] + 10.0,
                    r[1] - 0.5,
                    (r[2] - 20.0).max(0.0),
                    1.0,
                    0.0,
                    &solid_paint(pal.divider.with_a(if dark { 0.07 } else { 0.08 })),
                    xf,
                );
            }
            let x0 = r[0] + 10.0;
            let label_col = (r[2] * 0.30).clamp(0.0, 62.0);
            draw_text(
                pix,
                text,
                label,
                x0,
                cy,
                if i == 0 { FontId::Bold } else { FontId::Regular },
                12.0,
                if i == 0 {
                    pal.ink.with_a(0.96)
                } else {
                    pal.ink2.with_a(0.95)
                },
                (label_col - 4.0).max(0.0),
                s,
            );
            let ic = wmo_icon(*code, true);
            let icx = x0 + label_col + 10.0;
            ui_icons::draw(
                pix,
                ic,
                icx,
                cy,
                17.0,
                weather_tint(ic, theme).with_a(0.95),
                xf,
            );

            let tmp_w = 28.0;
            let bar_left = icx + 13.0 + tmp_w + 6.0;
            let bar_right = r[0] + r[2] - 10.0 - tmp_w - 6.0;
            draw_text_right(
                pix,
                text,
                &degrees(*lo),
                bar_left - 6.0,
                cy,
                FontId::Regular,
                11.5,
                pal.ink3.with_a(0.95),
                tmp_w,
                s,
            );
            draw_text_right(
                pix,
                text,
                &degrees(*hi),
                r[0] + r[2] - 10.0,
                cy,
                FontId::Bold,
                11.5,
                pal.ink.with_a(0.95),
                tmp_w,
                s,
            );
            let bw = (bar_right - bar_left).max(0.0);
            if bw >= 12.0 {
                let ty = cy - 2.5;
                fill_rrect(
                    pix,
                    bar_left,
                    ty,
                    bw,
                    5.0,
                    2.5,
                    &solid_paint(pal.track.with_a(if dark { 0.16 } else { 0.12 })),
                    xf,
                );
                let lo_c = if lo.is_finite() { *lo } else { lo_min };
                let hi_c = if hi.is_finite() { *hi } else { lo_c };
                let a = ((lo_c - lo_min) / span).clamp(0.0, 1.0);
                let b = ((hi_c.max(lo_c) - lo_min) / span).clamp(0.0, 1.0);
                let fx = bar_left + a * bw;
                let fw = ((b - a) * bw).max(6.0).min((bar_left + bw - fx).max(0.0));
                if fw > 0.5 {
                    if let Some(gp) = gradient_paint(
                        fx,
                        0.0,
                        fx + fw,
                        0.0,
                        &[
                            (0.0, theme.accent.from.with_a(0.90)),
                            (1.0, theme.accent.to.with_a(0.95)),
                        ],
                    ) {
                        fill_rrect(pix, fx, ty, fw, 5.0, 2.5, &gp, xf);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// System / occupancy panel
// ---------------------------------------------------------------------------

fn paint_system(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let pad = p.pad;
    let iw = (p.w - 2.0 * pad).max(0.0);
    let labels: [&str; 3] = if data.english {
        ["CPU", "Memory", "Disk"]
    } else {
        ["CPU", "内存", "磁盘"]
    };
    let icons = [UiIcon::Cpu, UiIcon::MemoryStick, UiIcon::HardDrive];
    let fracs = [
        clean_frac(data.cpu),
        clean_frac(data.memory),
        clean_frac(data.disk),
    ];
    let subs = [
        if data.english { "Processor" } else { "处理器" }.to_string(),
        memory_sub_text(data),
        if data.english {
            format!("{} GB free", gb(data.disk_free_gb))
        } else {
            format!("可用 {} GB", gb(data.disk_free_gb))
        },
    ];
    let track = pal.track.with_a(if dark { 0.16 } else { 0.12 });

    for i in 0..3 {
        let y = BODY_TOP + i as f32 * (SYSTEM_ROW_H + SYSTEM_GAP);
        if y + SYSTEM_ROW_H > p.h - 2.0 {
            break;
        }
        let row_x = pad;
        let row_w = iw;
        draw_card_box(pix, row_x, y, row_w, SYSTEM_ROW_H, 16.0, theme, xf);
        let frac = fracs[i];
        let (from, to, solid) = usage_colors(frac, theme);

        // Icon tile.
        let tx = row_x + 14.0;
        let ty = y + (SYSTEM_ROW_H - 32.0) * 0.5;
        fill_rrect(
            pix,
            tx,
            ty,
            32.0,
            32.0,
            10.0,
            &solid_paint(solid.with_a(if dark { 0.20 } else { 0.13 })),
            xf,
        );
        stroke_rrect(
            pix,
            tx + 0.5,
            ty + 0.5,
            31.0,
            31.0,
            9.5,
            1.0,
            &solid_paint(solid.with_a(if dark { 0.28 } else { 0.18 })),
            xf,
        );
        ui_icons::draw(pix, icons[i], tx + 16.0, ty + 16.0, 18.0, solid, xf);

        // Large percentage, right aligned.
        let pct_s = format!("{:.0}%", frac * 100.0);
        let pct_px = 23.0;
        let pct_w = measure(text, &pct_s, FontId::Bold, pct_px, s);
        let pct_right = row_x + row_w - 16.0;
        draw_text_right(
            pix,
            text,
            &pct_s,
            pct_right,
            y + 27.0,
            FontId::Bold,
            pct_px,
            if frac >= 0.90 {
                solid
            } else {
                pal.ink.with_a(0.97)
            },
            pct_w + 1.0,
            s,
        );

        // Label + detail line.
        let text_x = tx + 32.0 + 12.0;
        let text_max = (pct_right - pct_w - 10.0 - text_x).max(0.0);
        draw_text(
            pix,
            text,
            labels[i],
            text_x,
            y + 26.0,
            FontId::Bold,
            13.0,
            pal.ink.with_a(0.96),
            text_max,
            s,
        );
        draw_text(
            pix,
            text,
            &subs[i],
            text_x,
            y + 47.0,
            FontId::Regular,
            11.5,
            pal.ink2.with_a(0.92),
            text_max,
            s,
        );

        // Meter.
        paint_meter(
            pix,
            row_x + 14.0,
            y + SYSTEM_ROW_H - 17.0,
            (row_w - 28.0).max(0.0),
            6.0,
            frac,
            from,
            to,
            track,
            false,
            xf,
        );
    }
}

// ---------------------------------------------------------------------------
// Battery panel
// ---------------------------------------------------------------------------

fn paint_battery(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let pad = p.pad;
    let iw = (p.w - 2.0 * pad).max(0.0);
    let box_y = BODY_TOP + 2.0;

    if !data.battery_present {
        draw_hero_box(pix, pad, box_y, iw, BATTERY_EMPTY_H, 16.0, theme, xf);
        let cx = p.w * 0.5;
        ui_icons::draw(
            pix,
            UiIcon::Power,
            cx,
            box_y + 32.0,
            36.0,
            pal.ink3.with_a(0.82),
            xf,
        );
        draw_text_center(
            pix,
            text,
            if data.english {
                "No battery detected"
            } else {
                "未检测到电池"
            },
            cx,
            box_y + 68.0,
            FontId::Bold,
            14.5,
            pal.ink.with_a(0.95),
            (iw - 24.0).max(0.0),
            s,
        );
        draw_text_center(
            pix,
            text,
            if data.english {
                "This device has no battery"
            } else {
                "当前设备没有可用的电池"
            },
            cx,
            box_y + 90.0,
            FontId::Regular,
            11.5,
            pal.ink2.with_a(0.90),
            (iw - 28.0).max(0.0),
            s,
        );
        return;
    }

    let pct = data.battery_pct.clamp(0, 100);
    let frac = pct as f32 / 100.0;
    let charging = data.charging;
    let low = !charging && pct <= 20;

    // ---- hero: battery glyph + big percentage + status line ----
    let hero_y = BODY_TOP;
    draw_hero_box(pix, pad, hero_y, iw, BATTERY_HERO_H, 16.0, theme, xf);
    let icon = if charging {
        UiIcon::BatteryCharging
    } else if pct <= 20 {
        UiIcon::BatteryLow
    } else {
        UiIcon::BatteryFull
    };
    let (from, to, solid) = if low {
        usage_colors(1.0, theme)
    } else {
        (theme.accent.from, theme.accent.to, theme.accent.solid)
    };
    let ic_cx = pad + 14.0 + 25.0;
    let ic_cy = hero_y + BATTERY_HERO_H * 0.5;
    fill_circle(
        pix,
        ic_cx,
        ic_cy,
        27.0,
        &solid_paint(solid.with_a(if dark { 0.14 } else { 0.09 })),
        xf,
    );
    ui_icons::draw(pix, icon, ic_cx, ic_cy, 50.0, solid, xf);

    let px_x = pad + 80.0;
    let pct_s = format!("{pct}%");
    let pct_max = (p.w - pad - 16.0 - px_x).max(0.0);
    draw_text(
        pix,
        text,
        &pct_s,
        px_x,
        hero_y + 42.0,
        FontId::Bold,
        38.0,
        if low { pal.danger } else { pal.ink },
        pct_max,
        s,
    );
    let (st_icon, st_text, st_col) = if charging {
        (
            UiIcon::Zap,
            if data.english { "Charging" } else { "正在充电" },
            solid,
        )
    } else {
        (
            UiIcon::Power,
            if data.english { "On battery" } else { "使用电池" },
            pal.ink2,
        )
    };
    let sx = px_x + 7.0;
    ui_icons::draw(pix, st_icon, sx, hero_y + 76.0, 13.0, st_col.with_a(0.95), xf);
    draw_text(
        pix,
        text,
        st_text,
        sx + 10.0,
        hero_y + 76.0,
        FontId::Regular,
        12.5,
        st_col.with_a(0.95),
        (p.w - pad - 14.0 - (sx + 10.0)).max(0.0),
        s,
    );

    // ---- charge meter ----
    let bar_y = hero_y + BATTERY_HERO_H + BATTERY_BAR_GAP;
    paint_meter(
        pix,
        pad,
        bar_y,
        iw,
        BATTERY_BAR_H,
        frac,
        from,
        to,
        pal.track.with_a(if dark { 0.16 } else { 0.12 }),
        true,
        xf,
    );
}

// ---------------------------------------------------------------------------
// Calendar / date-time panel
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_calendar(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: PanelHit,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let pad = p.pad;
    let iw = (p.w - 2.0 * pad).max(0.0);
    let cal = calendar_state(data);
    let hy = BODY_TOP;
    draw_hero_box(pix, pad, hy, iw, CAL_HERO_H, 16.0, theme, xf);

    let x0 = pad + 16.0;
    let right_pad = p.w - pad - 14.0;
    let mut time_max = (p.w - pad - 16.0 - x0).max(0.0);

    // City (top-right of the hero) or a decorative calendar glyph.
    let city = data.city.trim();
    let mut placed_city = false;
    if !city.is_empty() && iw >= 180.0 {
        let city_s = ellipsize(text, city, FontId::Regular, 12.5, iw * 0.42, s);
        let cw = measure(text, &city_s, FontId::Regular, 12.5, s);
        if cw > 0.0 {
            let total = cw + 17.0;
            let cx0 = right_pad - total;
            ui_icons::draw(
                pix,
                UiIcon::MapPin,
                cx0 + 6.5,
                hy + 32.0,
                13.0,
                pal.ink3.with_a(0.95),
                xf,
            );
            draw_text(
                pix,
                text,
                &city_s,
                cx0 + 17.0,
                hy + 32.0,
                FontId::Regular,
                12.5,
                pal.ink2.with_a(0.95),
                cw + 1.0,
                s,
            );
            time_max = (cx0 - 12.0 - x0).max(0.0);
            placed_city = true;
        }
    }
    if !placed_city {
        ui_icons::draw(
            pix,
            UiIcon::CalendarDays,
            right_pad - 13.0,
            hy + 32.0,
            26.0,
            theme.accent.solid.with_a(if dark { 0.55 } else { 0.45 }),
            xf,
        );
        time_max = (right_pad - 36.0 - x0).max(0.0);
    }

    // Big time.
    let time_raw = data.time.trim();
    let time_s = if time_raw.is_empty() { "--:--" } else { time_raw };
    draw_text(
        pix,
        text,
        time_s,
        x0,
        hy + 32.0,
        FontId::Bold,
        36.0,
        pal.ink.with_a(0.98),
        time_max,
        s,
    );

    // Full date + lunar line.
    let date_owned;
    let date_s: &str = if data.date_long.trim().is_empty() {
        date_owned = fallback_date(&cal, data.english);
        &date_owned
    } else {
        data.date_long.trim()
    };
    let lunar = data.lunar.trim();
    let date_cy = if lunar.is_empty() {
        hy + 66.0
    } else {
        hy + 60.0
    };
    draw_text(
        pix,
        text,
        date_s,
        x0,
        date_cy,
        FontId::Regular,
        13.0,
        pal.ink2.with_a(0.96),
        (iw - 32.0).max(0.0),
        s,
    );
    if !lunar.is_empty() {
        draw_text(
            pix,
            text,
            lunar,
            x0,
            hy + 81.0,
            FontId::Regular,
            11.5,
            pal.ink3.with_a(0.95),
            (iw - 32.0).max(0.0),
            s,
        );
    }

    // ---- month navigation: < 2026年12月 >        [今天] ------------------
    let nav_y = hy + CAL_HERO_H + CAL_GAP;
    let nav_cy = nav_y + 19.0;
    for (hit, r, icon) in [
        (PanelHit::CalendarPrev, p.cal_prev, UiIcon::ChevronLeft),
        (PanelHit::CalendarNext, p.cal_next, UiIcon::ChevronRight),
    ] {
        if r[2] <= 1.0 {
            continue;
        }
        let hot = hover == hit;
        let cx = r[0] + r[2] * 0.5;
        let cy = r[1] + r[3] * 0.5;
        if hot {
            fill_circle(
                pix,
                cx,
                cy,
                13.5,
                &solid_paint(pal.ink.with_a(if dark { 0.12 } else { 0.08 })),
                xf,
            );
        }
        ui_icons::draw(
            pix,
            icon,
            cx,
            cy,
            16.5,
            if hot {
                theme.accent.solid
            } else {
                pal.ink2.with_a(0.92)
            },
            xf,
        );
    }
    let title_s = if data.english {
        format!("{} {}", month_name_en(cal.month), cal.year)
    } else {
        format!("{}年{}月", cal.year, cal.month)
    };
    draw_text(
        pix,
        text,
        &title_s,
        pad + 76.0,
        nav_cy,
        FontId::Bold,
        14.5,
        pal.ink.with_a(0.97),
        (p.cal_today[0] - 10.0 - (pad + 76.0)).max(0.0),
        s,
    );
    if p.cal_today[2] > 1.0 {
        let hot = hover == PanelHit::CalendarToday;
        fill_rrect(
            pix,
            p.cal_today[0],
            p.cal_today[1],
            p.cal_today[2],
            p.cal_today[3],
            13.0,
            &solid_paint(if hot {
                theme.accent.solid.with_a(if dark { 0.26 } else { 0.16 })
            } else if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.08)
            } else {
                Rgba::new(0.0, 0.0, 0.0, 0.045)
            }),
            xf,
        );
        draw_text_center(
            pix,
            text,
            if data.english { "Today" } else { "今天" },
            p.cal_today[0] + p.cal_today[2] * 0.5,
            p.cal_today[1] + p.cal_today[3] * 0.5,
            FontId::Bold,
            11.5,
            if hot {
                theme.accent.solid
            } else {
                pal.ink2.with_a(0.95)
            },
            p.cal_today[2] - 14.0,
            s,
        );
    }

    // ---- month grid (Monday first) ----
    let grid_y = nav_y + CAL_NAV_H;
    let col_w = iw / 7.0;
    let wk_labels: [&str; 7] = if data.english {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
    } else {
        ["一", "二", "三", "四", "五", "六", "日"]
    };
    let wk_cy = grid_y + CAL_WEEK_H * 0.5;
    for (c, label) in wk_labels.iter().enumerate() {
        let cx = pad + col_w * (c as f32 + 0.5);
        let col = if c >= 5 {
            pal.ink2.with_a(0.82)
        } else {
            pal.ink3.with_a(0.95)
        };
        draw_text_center(
            pix,
            text,
            label,
            cx,
            wk_cy,
            FontId::Regular,
            11.0,
            col,
            (col_w - 4.0).max(0.0),
            s,
        );
    }
    fill_rrect(
        pix,
        pad + 6.0,
        grid_y + CAL_WEEK_H - 1.0,
        (iw - 12.0).max(0.0),
        1.0,
        0.0,
        &solid_paint(pal.divider.with_a(if dark { 0.08 } else { 0.09 })),
        xf,
    );

    let days_y = grid_y + CAL_WEEK_H;
    let cell_h = CAL_CELL_H;
    let pill_r = 15.0_f32.min((col_w * 0.5 - 2.0).max(10.0));
    let (prev_y, prev_m) = prev_year_month(cal.year, cal.month);
    let prev_dim = days_in_month(prev_y, prev_m) as i32;
    let dim_i = cal.dim as i32;
    let selected = if (1..=cal.dim).contains(&data.cal_selected) {
        Some(data.cal_selected)
    } else {
        None
    };
    let calen = crate::sys::lunar::ChineseCalendar::new();

    for idx in 0..(cal.weeks * 7) {
        let row = (idx / 7) as i32;
        let col = (idx % 7) as i32;
        let raw = idx as i32 - cal.first + 1;
        let cx = pad + col_w * (col as f32 + 0.5);
        let cy = days_y + cell_h * row as f32 + cell_h * 0.5;
        let pill_cy = cy - 8.0;
        let (num, current) = if raw < 1 {
            (prev_dim + raw, false)
        } else if raw > dim_i {
            (raw - dim_i, false)
        } else {
            (raw, true)
        };
        let is_today = current && Some(num as u32) == cal.today;
        let is_selected = current && selected == Some(num as u32);
        let num_s = num.to_string();
        let tw = (col_w - 4.0).max(0.0);
        if is_today {
            // Soft accent halo under the pill, then the gradient pill.
            let halo = theme.accent.glow.with_a(if dark { 0.38 } else { 0.26 });
            soft_shadow(
                pix,
                (cx - pill_r) * s,
                (pill_cy - pill_r) * s,
                pill_r * 2.0 * s,
                pill_r * 2.0 * s,
                pill_r * s,
                5.0 * s,
                0.0,
                halo,
            );
            if let Some(gp) = gradient_paint(
                cx,
                pill_cy - pill_r,
                cx,
                pill_cy + pill_r,
                &[(0.0, theme.accent.from), (1.0, theme.accent.to)],
            ) {
                fill_circle(pix, cx, pill_cy, pill_r, &gp, xf);
            }
            if let Some(gp) = gradient_paint(
                cx,
                pill_cy - pill_r,
                cx,
                pill_cy,
                &[
                    (0.0, Rgba::new(1.0, 1.0, 1.0, 0.30)),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_circle(pix, cx, pill_cy, pill_r, &gp, xf);
            }
            draw_text_center(
                pix,
                text,
                &num_s,
                cx,
                pill_cy,
                FontId::Bold,
                13.0,
                pal.on_accent,
                tw,
                s,
            );
        } else {
            if is_selected {
                fill_circle(
                    pix,
                    cx,
                    pill_cy,
                    pill_r,
                    &solid_paint(theme.accent.solid.with_a(if dark { 0.22 } else { 0.13 })),
                    xf,
                );
                stroke_circle(
                    pix,
                    cx,
                    pill_cy,
                    pill_r,
                    1.8,
                    theme.accent.solid.with_a(0.95),
                    xf,
                );
            }
            let color = if !current {
                pal.ink3.with_a(0.42)
            } else if is_selected {
                theme.accent.solid
            } else if col >= 5 {
                pal.ink2.with_a(0.86)
            } else {
                pal.ink.with_a(0.92)
            };
            draw_text_center(
                pix,
                text,
                &num_s,
                cx,
                pill_cy,
                if is_selected {
                    FontId::Bold
                } else {
                    FontId::Regular
                },
                12.5,
                color,
                tw,
                s,
            );
        }
        // Small lunar day / festival caption under the number.
        if current {
            if let Some(lbl) = calen.day_label(cal.year, cal.month as i32, num) {
                let cap_col = if lbl.festival || is_today || is_selected {
                    theme.accent.solid.with_a(0.95)
                } else {
                    pal.ink3.with_a(0.90)
                };
                draw_text_center(
                    pix,
                    text,
                    &lbl.text,
                    cx,
                    cy + 16.0,
                    FontId::Regular,
                    9.5,
                    cap_col,
                    (col_w - 2.0).max(0.0),
                    s,
                );
            }
        }
    }

    // Footnote when the supplied weekday disagreed with the date.
    if cal.weekday_mismatch {
        let grid_bottom = days_y + cell_h * cal.weeks as f32;
        let note = if data.english {
            "Weekday did not match the date; corrected"
        } else {
            "星期信息与日期不一致，已按日期校正"
        };
        draw_text_center(
            pix,
            text,
            note,
            p.w * 0.5,
            grid_bottom + 8.0 + CAL_NOTE_H * 0.5,
            FontId::Regular,
            10.5,
            pal.ink3.with_a(0.92),
            (iw - 16.0).max(0.0),
            s,
        );
    }
}

// ---------------------------------------------------------------------------
// Notifications panel
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_notifications(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let iw = (p.w - 2.0 * p.pad).max(0.0);
    let y0 = BODY_TOP;
    if data.notifications.is_empty() {
        let cy = y0 + 38.0;
        ui_icons::draw(
            pix,
            UiIcon::BellOff,
            p.w * 0.5,
            cy - 8.0,
            26.0,
            pal.ink3.with_a(0.8),
            xf,
        );
        draw_text_center(
            pix,
            text,
            if data.english {
                "No new notifications"
            } else {
                "暂无新通知"
            },
            p.w * 0.5,
            cy + 20.0,
            FontId::Regular,
            12.5,
            pal.ink2.with_a(0.9),
            iw,
            s,
        );
        return;
    }
    let shown = data.notifications.len().min(6);
    let mut y = y0;
    for (i, n) in data.notifications.iter().take(shown).enumerate() {
        let cy = y + 22.0;
        fill_circle(
            pix,
            p.pad + 14.0,
            cy,
            13.0,
            &solid_paint(theme.accent.solid.with_a(0.18)),
            xf,
        );
        ui_icons::draw(
            pix,
            UiIcon::Bell,
            p.pad + 14.0,
            cy,
            13.0,
            theme.accent.solid,
            xf,
        );
        let title_max = (iw - 100.0).max(0.0);
        draw_text(
            pix,
            text,
            &n.title,
            p.pad + 36.0,
            cy - 7.0,
            FontId::Bold,
            13.0,
            pal.ink.with_a(0.98),
            title_max,
            s,
        );
        draw_text_right(
            pix,
            text,
            &n.time,
            p.w - p.pad,
            cy - 7.0,
            FontId::Regular,
            10.5,
            pal.ink3.with_a(0.9),
            46.0,
            s,
        );
        draw_text(
            pix,
            text,
            &n.body,
            p.pad + 36.0,
            cy + 12.0,
            FontId::Regular,
            11.0,
            pal.ink2.with_a(0.92),
            (iw - 36.0).max(0.0),
            s,
        );
        if i + 1 < shown {
            fill_rrect(
                pix,
                p.pad,
                y + NOTICE_ROW_H - 1.0,
                iw,
                1.0,
                0.0,
                &solid_paint(pal.divider.with_a(if dark { 0.08 } else { 0.09 })),
                xf,
            );
        }
        y += NOTICE_ROW_H;
    }
}

// ---------------------------------------------------------------------------
// Media panel
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_media(
    pix: &mut Pixmap,
    p: &Plan,
    data: &PanelData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: PanelHit,
) {
    let pal = &theme.pal;
    let dark = theme.is_dark();
    let pad = p.pad;
    let iw = (p.w - 2.0 * pad).max(0.0);
    let box_y = BODY_TOP + 2.0;

    if !data.media_active {
        draw_hero_box(pix, pad, box_y, iw, MEDIA_EMPTY_H, 16.0, theme, xf);
        let cx = p.w * 0.5;
        ui_icons::draw(
            pix,
            UiIcon::Headphones,
            cx,
            box_y + 32.0,
            36.0,
            theme.accent.solid.with_a(if dark { 0.88 } else { 0.80 }),
            xf,
        );
        draw_text_center(
            pix,
            text,
            if data.english {
                "Not playing"
            } else {
                "未在播放"
            },
            cx,
            box_y + 66.0,
            FontId::Bold,
            14.5,
            pal.ink.with_a(0.95),
            (iw - 24.0).max(0.0),
            s,
        );
        draw_text_center(
            pix,
            text,
            if data.english {
                "Play something in any app to see it here"
            } else {
                "从任意应用播放媒体后会显示在这里"
            },
            cx,
            box_y + 88.0,
            FontId::Regular,
            11.5,
            pal.ink2.with_a(0.90),
            (iw - 28.0).max(0.0),
            s,
        );
        return;
    }

    // ---- album art tile ----
    let art_x = pad;
    let art_y = MEDIA_ART_Y;
    let art = MEDIA_ART;
    let art_r = 18.0;
    match data.media_art.as_deref().filter(|a| a.width() > 0 && a.height() > 0) {
        Some(src) => {
            fill_rrect(
                pix,
                art_x,
                art_y,
                art,
                art,
                art_r,
                &solid_paint(card_bg(dark)),
                xf,
            );
            draw_art_rounded(pix, src, art_x, art_y, art, art, art_r, xf);
            // Glass gloss over the top half.
            if let Some(gp) = gradient_paint(
                0.0,
                art_y,
                0.0,
                art_y + art * 0.55,
                &[
                    (
                        0.0,
                        Rgba::new(1.0, 1.0, 1.0, if dark { 0.16 } else { 0.22 }),
                    ),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_rrect(pix, art_x, art_y, art, art, art_r, &gp, xf);
            }
            // Grounding shade at the bottom.
            if let Some(gp) = gradient_paint(
                0.0,
                art_y + art * 0.6,
                0.0,
                art_y + art,
                &[
                    (0.0, Rgba::new(0.0, 0.0, 0.0, 0.0)),
                    (
                        1.0,
                        Rgba::new(0.0, 0.0, 0.0, if dark { 0.20 } else { 0.08 }),
                    ),
                ],
            ) {
                fill_rrect(pix, art_x, art_y, art, art, art_r, &gp, xf);
            }
            let line = if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.20)
            } else {
                Rgba::hex(0x0B1220, 0.12)
            };
            stroke_rrect(
                pix,
                art_x + 0.5,
                art_y + 0.5,
                art - 1.0,
                art - 1.0,
                art_r - 0.5,
                1.0,
                &solid_paint(line),
                xf,
            );
        }
        None => {
            // Accent tile with a Lucide music glyph.
            if let Some(gp) = gradient_paint(
                art_x,
                art_y,
                art_x + art,
                art_y + art,
                &[
                    (0.0, theme.accent.from.with_a(0.92)),
                    (1.0, theme.accent.to.with_a(0.88)),
                ],
            ) {
                fill_rrect(pix, art_x, art_y, art, art, art_r, &gp, xf);
            }
            if let Some(gp) = gradient_paint(
                art_x,
                art_y,
                art_x + art * 0.8,
                art_y + art * 0.7,
                &[
                    (0.0, Rgba::new(1.0, 1.0, 1.0, 0.28)),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_rrect(pix, art_x, art_y, art, art, art_r, &gp, xf);
            }
            ui_icons::draw(
                pix,
                UiIcon::Music,
                art_x + art * 0.5,
                art_y + art * 0.5,
                42.0,
                Rgba::new(1.0, 1.0, 1.0, 0.94),
                xf,
            );
            stroke_rrect(
                pix,
                art_x + 0.5,
                art_y + 0.5,
                art - 1.0,
                art - 1.0,
                art_r - 0.5,
                1.0,
                &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.28)),
                xf,
            );
        }
    }

    // ---- info column: title, artist, app pill, transport ----
    let info_x = art_x + art + MEDIA_ART_GAP;
    let info_w = (p.w - pad - info_x).max(0.0);
    if info_w >= 40.0 {
        let title = data.media_title.trim();
        let title_s = if title.is_empty() {
            if data.english {
                "Unknown title"
            } else {
                "未知曲目"
            }
        } else {
            title
        };
        draw_text(
            pix,
            text,
            title_s,
            info_x,
            70.0,
            FontId::Bold,
            16.5,
            pal.ink.with_a(0.98),
            info_w,
            s,
        );
        let artist = data.media_artist.trim();
        let artist_s = if artist.is_empty() {
            if data.english {
                "Unknown artist"
            } else {
                "未知艺术家"
            }
        } else {
            artist
        };
        draw_text(
            pix,
            text,
            artist_s,
            info_x,
            92.0,
            FontId::Regular,
            12.5,
            pal.ink2.with_a(0.95),
            info_w,
            s,
        );

        // App pill with a small accent dot.
        let app = data.media_app.trim();
        let app_s = if app.is_empty() {
            if data.english {
                "Unknown app"
            } else {
                "未知应用"
            }
        } else {
            app
        };
        let app_txt = ellipsize(text, app_s, FontId::Regular, 10.5, (info_w - 28.0).max(0.0), s);
        let app_w = measure(text, &app_txt, FontId::Regular, 10.5, s);
        let pill_w = (app_w + 28.0).min(info_w);
        if pill_w >= 24.0 {
            let pill_y = 102.0;
            fill_rrect(
                pix,
                info_x,
                pill_y,
                pill_w,
                20.0,
                10.0,
                &solid_paint(if dark {
                    Rgba::new(1.0, 1.0, 1.0, 0.08)
                } else {
                    Rgba::hex(0x0B1220, 0.055)
                }),
                xf,
            );
            fill_circle(
                pix,
                info_x + 11.0,
                pill_y + 10.0,
                2.5,
                &solid_paint(theme.accent.solid.with_a(0.95)),
                xf,
            );
            draw_text(
                pix,
                text,
                &app_txt,
                info_x + 18.0,
                pill_y + 10.0,
                FontId::Regular,
                10.5,
                pal.ink2.with_a(0.95),
                (pill_w - 23.0).max(0.0),
                s,
            );
        }
    }

    // Transport controls (drawn circles match their hit rects).
    paint_side_button(
        pix,
        p.media_prev,
        UiIcon::SkipBack,
        data.media_can_prev,
        hover == PanelHit::MediaPrev && data.media_can_prev,
        theme,
        xf,
    );
    paint_side_button(
        pix,
        p.media_next,
        UiIcon::SkipForward,
        data.media_can_next,
        hover == PanelHit::MediaNext && data.media_can_next,
        theme,
        xf,
    );
    paint_play_button(
        pix,
        p.media_play,
        data.media_playing,
        data.media_can_play,
        hover == PanelHit::MediaPlay && data.media_can_play,
        theme,
        xf,
        s,
    );

    // ---- progress bar + times ----
    let dur = if data.media_dur.is_finite() {
        data.media_dur.max(0.0)
    } else {
        0.0
    };
    let pos = if data.media_pos.is_finite() {
        data.media_pos.max(0.0)
    } else {
        0.0
    };
    let frac = if dur > 0.0 {
        (pos / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_x = pad;
    let bar_y = MEDIA_BAR_Y;
    let bar_w = iw;
    let bar_h = MEDIA_BAR_H;
    if bar_w > 10.0 {
        fill_rrect(
            pix,
            bar_x,
            bar_y,
            bar_w,
            bar_h,
            bar_h * 0.5,
            &solid_paint(pal.track.with_a(if dark { 0.16 } else { 0.12 })),
            xf,
        );
        let fw = frac * bar_w;
        if fw > 0.5 {
            if let Some(gp) = gradient_paint(
                bar_x,
                0.0,
                bar_x + bar_w,
                0.0,
                &[(0.0, theme.accent.from), (1.0, theme.accent.to)],
            ) {
                fill_rrect(
                    pix,
                    bar_x,
                    bar_y,
                    fw.max(bar_h).min(bar_w),
                    bar_h,
                    bar_h * 0.5,
                    &gp,
                    xf,
                );
            }
            let kx = (bar_x + fw).clamp(bar_x + bar_h * 0.5, bar_x + bar_w - bar_h * 0.5);
            fill_circle(
                pix,
                kx,
                bar_y + bar_h * 0.5,
                5.2,
                &solid_paint(theme.accent.solid.with_a(if dark { 0.98 } else { 0.95 })),
                xf,
            );
            fill_circle(
                pix,
                kx,
                bar_y + bar_h * 0.5,
                3.0,
                &solid_paint(Rgba::WHITE),
                xf,
            );
        }
    }
    let cur_s = format_time(pos);
    let tot_s = format_time(dur);
    let tot_w = measure(text, &tot_s, FontId::Regular, 11.0, s);
    draw_text(
        pix,
        text,
        &cur_s,
        bar_x,
        MEDIA_TIMES_CY,
        FontId::Regular,
        11.0,
        pal.ink2.with_a(0.90),
        (bar_w - tot_w - 14.0).max(0.0),
        s,
    );
    draw_text_right(
        pix,
        text,
        &tot_s,
        bar_x + bar_w,
        MEDIA_TIMES_CY,
        FontId::Regular,
        11.0,
        pal.ink3.with_a(0.95),
        (bar_w * 0.5).max(0.0),
        s,
    );
}

fn paint_side_button(
    pix: &mut Pixmap,
    r: [f32; 4],
    icon: UiIcon,
    enabled: bool,
    hot: bool,
    theme: &Theme,
    xf: Transform,
) {
    let (w, h) = (r[2], r[3]);
    if w < 4.0 || h < 4.0 {
        return;
    }
    let cx = r[0] + w * 0.5;
    let cy = r[1] + h * 0.5;
    let rad = (w.min(h) * 0.5 - 0.5).max(0.0);
    if rad <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let accent = theme.accent.solid;
    let hot = hot && enabled;
    let fill = if !enabled {
        pal.btn.with_a(pal.btn.a * 0.55)
    } else if hot {
        if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.10).lerp(accent.with_a(0.32), 0.55)
        } else {
            accent
                .with_a(0.16)
                .lerp(Rgba::new(1.0, 1.0, 1.0, 0.70), 0.35)
        }
    } else {
        pal.btn
    };
    let line = if !enabled {
        pal.btn_line.with_a(pal.btn_line.a * 0.55)
    } else if hot {
        accent.with_a(if dark { 0.50 } else { 0.42 })
    } else {
        pal.btn_line
    };
    let icol = if !enabled {
        pal.ink3.with_a(0.50)
    } else if hot {
        accent
    } else {
        pal.ink.with_a(0.86)
    };
    fill_circle(pix, cx, cy, rad, &solid_paint(fill), xf);
    if enabled {
        if let Some(gp) = gradient_paint(
            0.0,
            cy - rad,
            0.0,
            cy,
            &[
                (
                    0.0,
                    Rgba::new(1.0, 1.0, 1.0, if dark { 0.14 } else { 0.35 }),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_circle(pix, cx, cy, rad, &gp, xf);
        }
    }
    stroke_circle(pix, cx, cy, rad, 1.0, line, xf);
    ui_icons::draw(pix, icon, cx, cy, (rad * 1.05).clamp(10.0, 16.0), icol, xf);
}

#[allow(clippy::too_many_arguments)]
fn paint_play_button(
    pix: &mut Pixmap,
    r: [f32; 4],
    playing: bool,
    enabled: bool,
    hot: bool,
    theme: &Theme,
    xf: Transform,
    s: f32,
) {
    let (w, h) = (r[2], r[3]);
    if w < 4.0 || h < 4.0 {
        return;
    }
    let cx = r[0] + w * 0.5;
    let cy = r[1] + h * 0.5;
    let rad = (w.min(h) * 0.5 - 0.5).max(0.0);
    if rad <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let accent = theme.accent;
    let icon = if playing { UiIcon::Pause } else { UiIcon::Play };
    let icon_dx = if playing { 0.0 } else { rad * 0.05 };
    let icon_sz = (rad * 1.05).clamp(12.0, 19.0);
    if !enabled {
        fill_circle(
            pix,
            cx,
            cy,
            rad,
            &solid_paint(pal.track.with_a(if dark { 0.14 } else { 0.12 })),
            xf,
        );
        stroke_circle(
            pix,
            cx,
            cy,
            rad,
            1.0,
            pal.btn_line.with_a(pal.btn_line.a * 0.6),
            xf,
        );
        ui_icons::draw(pix, icon, cx + icon_dx, cy, icon_sz, pal.ink3.with_a(0.55), xf);
        return;
    }
    if hot {
        // Soft accent halo + ring around the play disc.
        let halo = theme.accent.glow.with_a(if dark { 0.26 } else { 0.16 });
        soft_shadow(
            pix,
            (cx - rad) * s,
            (cy - rad) * s,
            rad * 2.0 * s,
            rad * 2.0 * s,
            rad * s,
            6.0 * s,
            2.0 * s,
            halo,
        );
        stroke_circle(
            pix,
            cx,
            cy,
            rad + 3.0,
            2.0,
            accent.glow.with_a(if dark { 0.50 } else { 0.38 }),
            xf,
        );
    }
    let lift = if hot { 0.12 } else { 0.0 };
    if let Some(gp) = gradient_paint(
        cx,
        cy - rad,
        cx,
        cy + rad,
        &[
            (0.0, accent.from.lerp(Rgba::WHITE, lift)),
            (1.0, accent.to.lerp(Rgba::WHITE, lift)),
        ],
    ) {
        fill_circle(pix, cx, cy, rad, &gp, xf);
    }
    // Top gloss.
    if let Some(gp) = gradient_paint(
        cx,
        cy - rad,
        cx,
        cy + rad * 0.2,
        &[
            (0.0, Rgba::new(1.0, 1.0, 1.0, 0.32)),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
        ],
    ) {
        fill_circle(pix, cx, cy, rad, &gp, xf);
    }
    stroke_circle(
        pix,
        cx,
        cy,
        rad,
        1.0,
        Rgba::new(1.0, 1.0, 1.0, if dark { 0.26 } else { 0.45 }),
        xf,
    );
    ui_icons::draw(pix, icon, cx + icon_dx, cy, icon_sz, pal.on_accent, xf);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::theme::ThemeAnim;

    const KINDS: [PanelKind; 5] = [
        PanelKind::Weather,
        PanelKind::System,
        PanelKind::Battery,
        PanelKind::Calendar,
        PanelKind::Media,
    ];

    fn theme(dark: bool) -> Theme {
        let s = Settings::default();
        ThemeAnim::new(&s, dark).theme.clone()
    }

    fn populated(english: bool) -> PanelData {
        PanelData {
            english,
            time: "15:59".into(),
            date_long: if english {
                "Monday, Dec 21, 2026".into()
            } else {
                "2026年12月21日 周一".into()
            },
            lunar: if english { String::new() } else { "冬月初二".into() },
            city: if english { "Shanghai".into() } else { "上海".into() },
            year: 2026,
            month: 12,
            day: 21,
            weekday: 0,
            cal_view_year: 0,
            cal_view_month: 0,
            cal_selected: 0,
            weather_ok: true,
            weather_city: if english { "Shanghai".into() } else { "上海".into() },
            weather_temp: 5.4,
            weather_hi: 8.0,
            weather_lo: -1.0,
            weather_code: 2,
            weather_day: true,
            weather_hours: vec![
                ("现在".into(), 2, true, 5.4),
                ("16时".into(), 3, true, 5.0),
                ("17时".into(), 61, true, 4.0),
                ("18时".into(), 71, false, 1.0),
                ("19时".into(), 0, false, 0.0),
                ("20时".into(), 95, false, -1.0),
            ],
            weather_days: vec![
                ("今天".into(), 2, -1.0, 8.0),
                ("周二".into(), 61, 0.0, 7.0),
                ("周三".into(), 0, -2.0, 9.0),
                ("周四".into(), 71, -3.0, 2.0),
            ],
            weather_error: String::new(),
            cpu: 0.37,
            memory: 0.62,
            disk: 0.81,
            memory_gb: 9.9,
            memory_total_gb: 16.0,
            disk_free_gb: 128.4,
            battery_present: true,
            battery_pct: 86,
            charging: false,
            media_active: true,
            media_title: "晴天".into(),
            media_artist: "周杰伦".into(),
            media_app: "Spotify".into(),
            media_playing: true,
            media_pos: 65.0,
            media_dur: 269.0,
            media_art: None,
            media_can_prev: true,
            media_can_play: true,
            media_can_next: true,
            notifications: vec![
                PanelNotice {
                    title: if english { "Task complete" } else { "任务完成" }.into(),
                    body: if english { "Download finished · Chrome" } else { "下载完成 · Chrome" }.into(),
                    time: "15:58".into(),
                },
                PanelNotice {
                    title: if english { "Task complete" } else { "任务完成" }.into(),
                    body: if english { "Moved 3 files to Recycle Bin" } else { "已移到回收站 · 3 个文件" }.into(),
                    time: "15:40".into(),
                },
            ],
        }
    }

    fn rect_inside(r: [f32; 4], v: [f32; 4]) -> bool {
        r.iter().all(|x| x.is_finite())
            && r[2] >= 0.0
            && r[3] >= 0.0
            && r[0] >= v[0] - 0.01
            && r[1] >= v[1] - 0.01
            && r[0] + r[2] <= v[0] + v[2] + 0.01
            && r[1] + r[3] <= v[1] + v[3] + 0.01
    }

    fn all_rects(l: &PanelLayout) -> Vec<(&'static str, [f32; 4])> {
        let mut v: Vec<(&'static str, [f32; 4])> = vec![
            ("visible", l.visible),
            ("close", l.close),
            ("media_prev", l.media_prev),
            ("media_play", l.media_play),
            ("media_next", l.media_next),
        ];
        for r in l.weather_hours {
            v.push(("weather_hour", r));
        }
        for r in l.weather_days {
            v.push(("weather_day", r));
        }
        v
    }

    fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
        if a[2] <= 0.0 || a[3] <= 0.0 || b[2] <= 0.0 || b[3] <= 0.0 {
            return false;
        }
        let ax1 = a[0] + a[2];
        let bx1 = b[0] + b[2];
        a[0] < bx1 - 0.001
            && b[0] < ax1 - 0.001
            && a[1] < b[1] + b[3] - 0.001
            && b[1] < a[1] + a[3] - 0.001
    }

    fn render(
        kind: PanelKind,
        data: &PanelData,
        th: &Theme,
        max_width: f32,
        scale: f32,
        hover: PanelHit,
        ts: &mut TextSystem,
    ) -> (Pixmap, PanelLayout) {
        let lay = layout(kind, data, ts, max_width);
        let pw = (lay.visible[2] * scale).round().max(1.0) as u32;
        let ph = (lay.visible[3] * scale).round().max(1.0) as u32;
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_top_panel(&mut pix, kind, data, th, ts, scale, hover);
        (pix, lay)
    }

    fn opaque_count(pix: &Pixmap) -> usize {
        pix.data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count()
    }

    fn px(pix: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * pix.width() + x) * 4) as usize;
        let d = pix.data();
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    fn pixel_diff(a: &Pixmap, b: &Pixmap) -> u64 {
        a.data()
            .iter()
            .zip(b.data().iter())
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum()
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- weather mapping -------------------------------------------------

    #[test]
    fn wmo_codes_map_to_lucide_weather_icons() {
        assert_eq!(wmo_icon(0, true), UiIcon::Sun);
        assert_eq!(wmo_icon(0, false), UiIcon::Moon);
        for c in [1, 2] {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudSun, "code {c}");
            assert_eq!(wmo_icon(c, false), UiIcon::CloudSun, "code {c}");
        }
        assert_eq!(wmo_icon(3, true), UiIcon::Cloud);
        for c in [45, 48] {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudFog, "code {c}");
        }
        for c in 51..=57 {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudRain, "code {c}");
        }
        for c in 61..=67 {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudRain, "code {c}");
        }
        for c in 71..=77 {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudSnow, "code {c}");
        }
        for c in 80..=82 {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudRain, "code {c}");
        }
        for c in [85, 86] {
            assert_eq!(wmo_icon(c, false), UiIcon::CloudSnow, "code {c}");
        }
        for c in [95, 96, 99, 120] {
            assert_eq!(wmo_icon(c, true), UiIcon::CloudLightning, "code {c}");
        }
        // Unknown / malformed codes fall back to a plain cloud.
        assert_eq!(wmo_icon(-3, true), UiIcon::Cloud);
        assert_eq!(wmo_icon(4, true), UiIcon::Cloud);
        assert_eq!(wmo_icon(70, true), UiIcon::Cloud);
    }

    // ---- calendar math ---------------------------------------------------

    #[test]
    fn calendar_math_handles_leap_years_and_month_lengths() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2026));
        assert!(!is_leap_year(2100));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!([1, 3, 5, 7, 8, 10, 12].map(|m| days_in_month(2026, m)), [31; 7]);
        assert_eq!([4, 6, 9, 11].map(|m| days_in_month(2026, m)), [30; 4]);
        assert_eq!(days_in_month(2026, 0), 0);
        assert_eq!(days_in_month(2026, 13), 0);
    }

    #[test]
    fn calendar_math_known_dates_and_first_weekdays() {
        assert_eq!(weekday_of(1970, 1, 1), 3, "1970-01-01 was a Thursday");
        assert_eq!(weekday_of(2000, 1, 1), 5, "2000-01-01 was a Saturday");
        assert_eq!(weekday_of(2024, 2, 29), 3, "2024-02-29 was a Thursday");
        assert_eq!(weekday_of(2026, 12, 21), 0, "2026-12-21 is a Monday");
        assert_eq!(weekday_of(2026, 12, 1), 1, "2026-12-01 is a Tuesday");
        assert_eq!(weekday_of(2026, 12, 27), 6, "2026-12-27 is a Sunday");
        assert_eq!(weekday_of(2021, 2, 1), 0, "2021-02-01 was a Monday");

        // (year, month, first weekday, days in month)
        let cases = [
            (2026, 12, 1, 31),
            (2024, 2, 3, 29),
            (2021, 2, 0, 28),
            (2026, 1, 3, 31),
            (2026, 2, 6, 28),
            (2026, 8, 5, 31),
        ];
        for (y, m, first, dim) in cases {
            let c = calendar_state(&PanelData {
                year: y,
                month: m,
                day: 1,
                weekday: weekday_of(y, m, 1),
                ..Default::default()
            });
            assert_eq!((c.first, c.dim), (first, dim), "{y}-{m}");
        }
    }

    #[test]
    fn calendar_grid_rows_cover_every_day() {
        for year in 1996..=2030 {
            for month in 1..=12u32 {
                let dim = days_in_month(year, month);
                let first = weekday_of(year, month, 1);
                assert!((0..=6).contains(&first));
                let weeks = ((first as u32 + dim).div_ceil(7) as usize).clamp(4, 6);
                let cells = weeks * 7;
                assert!(
                    first as u32 + dim <= cells as u32,
                    "{year}-{month} grid too short"
                );
                assert!(
                    cells < (first as u32 + dim + 7) as usize,
                    "{year}-{month} grid too tall"
                );
                assert!((4..=6).contains(&weeks));
                if month < 12 {
                    let next_first = weekday_of(year, month + 1, 1);
                    assert_eq!(
                        next_first,
                        (first + dim as i32) % 7,
                        "{year}-{month} rolls over to the next month"
                    );
                }
            }
        }
        // A February starting on Monday fits in exactly four rows.
        let c = calendar_state(&PanelData {
            year: 2021,
            month: 2,
            day: 1,
            weekday: 0,
            ..Default::default()
        });
        assert_eq!((c.first, c.weeks, c.dim), (0, 4, 28));
        // August 2026 starts on Saturday and needs six rows.
        let c = calendar_state(&PanelData {
            year: 2026,
            month: 8,
            day: 1,
            weekday: 5,
            ..Default::default()
        });
        assert_eq!((c.first, c.weeks), (5, 6));
        assert!(!c.weekday_mismatch);
    }

    // ---- hit testing -----------------------------------------------------

    #[test]
    fn hit_test_close_and_media_buttons() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        for kind in KINDS {
            for data in [PanelData::default(), populated(false), populated(true)] {
                for mw in [380.0f32, 600.0] {
                    let l = layout(kind, &data, &mut ts, mw);
                    let [cx, cy, cw, ch] = l.close;
                    assert!(cw > 20.0 && ch > 20.0, "{kind:?} close too small: {l:?}");
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, cx + cw * 0.5, cy + ch * 0.5),
                        PanelHit::Close,
                        "{kind:?} close centre at {mw}"
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, cx + 1.0, cy + ch - 1.0),
                        PanelHit::Close
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, cx - 0.5, cy + ch * 0.5),
                        PanelHit::None
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, 0.5, 0.5),
                        PanelHit::None
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, -1.0, 10.0),
                        PanelHit::None
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, l.visible[2] + 1.0, 10.0),
                        PanelHit::None
                    );
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, 10.0, l.visible[3] + 1.0),
                        PanelHit::None
                    );
                    // Non-finite points never hit.
                    assert_eq!(
                        hit_test(kind, &data, &mut ts, mw, f32::NAN, 10.0),
                        PanelHit::None
                    );
                }
            }
        }

        // Media transport buttons.
        let data = populated(false);
        for mw in [380.0f32, 600.0] {
            let l = layout(PanelKind::Media, &data, &mut ts, mw);
            for (rect, hit) in [
                (l.media_prev, PanelHit::MediaPrev),
                (l.media_play, PanelHit::MediaPlay),
                (l.media_next, PanelHit::MediaNext),
            ] {
                assert!(rect[2] > 20.0 && rect[3] > 20.0, "{hit:?} too small: {rect:?}");
                let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
                assert_eq!(hit_test(PanelKind::Media, &data, &mut ts, mw, cx, cy), hit);
                assert_eq!(
                    hit_test(PanelKind::Media, &data, &mut ts, mw, rect[0] + 0.5, cy),
                    hit
                );
                assert_eq!(
                    hit_test(
                        PanelKind::Media,
                        &data,
                        &mut ts,
                        mw,
                        cx,
                        rect[1] + rect[3] - 0.5
                    ),
                    hit
                );
                // Just outside the rect is not the button.
                assert_ne!(
                    hit_test(
                        PanelKind::Media,
                        &data,
                        &mut ts,
                        mw,
                        rect[0] + rect[2] + 1.0,
                        cy
                    ),
                    hit
                );
            }
            assert!(l.media_prev[0] + l.media_prev[2] <= l.media_play[0]);
            assert!(l.media_play[0] + l.media_play[2] <= l.media_next[0]);
            // Close wins even where a control would otherwise be.
            assert_eq!(
                hit_test(
                    PanelKind::Media,
                    &data,
                    &mut ts,
                    mw,
                    l.close[0] + 2.0,
                    l.close[1] + 2.0
                ),
                PanelHit::Close
            );
        }

        // Inactive media has no transport rects and no media hits.
        let idle = PanelData::default();
        for mw in [380.0f32, 600.0] {
            let l = layout(PanelKind::Media, &idle, &mut ts, mw);
            assert_eq!(l.media_prev, [0.0; 4]);
            assert_eq!(l.media_play, [0.0; 4]);
            assert_eq!(l.media_next, [0.0; 4]);
            assert_eq!(
                hit_test(PanelKind::Media, &idle, &mut ts, mw, mw * 0.3, 140.0),
                PanelHit::None
            );
        }

        // Calendar cells are clickable, but never report media hits.
        let lc = layout(PanelKind::Calendar, &data, &mut ts, 600.0);
        assert_eq!(lc.media_prev, [0.0; 4]);
        assert_eq!(lc.media_play, [0.0; 4]);
        assert_eq!(lc.media_next, [0.0; 4]);
        assert!(matches!(
            hit_test(
                PanelKind::Calendar,
                &data,
                &mut ts,
                600.0,
                lc.visible[2] * 0.5,
                lc.visible[3] * 0.6
            ),
            PanelHit::CalendarDay(_) | PanelHit::None
        ));
        // Non-media, non-calendar panels never report hits in the body.
        for kind in [PanelKind::Weather, PanelKind::System, PanelKind::Battery] {
            let l = layout(kind, &data, &mut ts, 600.0);
            assert_eq!(l.media_prev, [0.0; 4]);
            assert_eq!(l.media_play, [0.0; 4]);
            assert_eq!(l.media_next, [0.0; 4]);
            assert_eq!(
                hit_test(
                    kind,
                    &data,
                    &mut ts,
                    600.0,
                    l.visible[2] * 0.5,
                    l.visible[3] * 0.6
                ),
                PanelHit::None
            );
        }
    }

    // ---- layout bounds ---------------------------------------------------

    #[test]
    fn layout_stays_inside_visible_for_every_kind_and_width() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let datasets = [
            PanelData::default(),
            PanelData {
                english: true,
                ..PanelData::default()
            },
            populated(false),
            populated(true),
        ];
        for kind in KINDS {
            for data in &datasets {
                for mw in [380.0f32, 600.0] {
                    let l = layout(kind, data, &mut ts, mw);
                    let v = l.visible;
                    assert_eq!((v[0], v[1]), (0.0, 0.0), "{kind:?}");
                    assert!(
                        v[2] > 200.0 && v[2] <= mw + 0.001,
                        "{kind:?} width {} at {mw}",
                        v[2]
                    );
                    assert!(
                        v[3] > 140.0 && v[3] <= 520.0,
                        "{kind:?} height {} at {mw}",
                        v[3]
                    );
                    for (name, r) in all_rects(&l) {
                        assert!(
                            r.iter().all(|x| x.is_finite()),
                            "{kind:?} {name} non-finite {r:?}"
                        );
                        assert!(
                            rect_inside(r, v),
                            "{kind:?} {name} {r:?} outside visible {v:?} (mw={mw})"
                        );
                    }
                    // Close pill is top-right and collides with nothing.
                    assert!(
                        l.close[0] > v[2] * 0.7,
                        "{kind:?} close not top-right: {:?}",
                        l.close
                    );
                    assert!(l.close[1] < 30.0, "{kind:?} close y: {:?}", l.close);
                    for r in [
                        l.media_prev,
                        l.media_play,
                        l.media_next,
                        l.weather_hours[0],
                        l.weather_days[0],
                    ] {
                        assert!(
                            !overlaps(l.close, r),
                            "{kind:?} close {:?} overlaps {r:?}",
                            l.close
                        );
                    }
                    // Weather extras stay inside the panel and never overlap each other.
                    for i in 0..l.weather_days_n {
                        for j in 0..l.weather_hours_n {
                            assert!(!overlaps(l.weather_days[i], l.weather_hours[j]));
                        }
                        for j in (i + 1)..l.weather_days_n {
                            assert!(!overlaps(l.weather_days[i], l.weather_days[j]));
                        }
                    }
                    for i in 0..l.weather_hours_n {
                        for j in (i + 1)..l.weather_hours_n {
                            assert!(!overlaps(l.weather_hours[i], l.weather_hours[j]));
                        }
                    }
                }
            }
        }
        // Width adapts to a narrow max_width but never exceeds it.
        let l = layout(PanelKind::Weather, &populated(false), &mut ts, 320.0);
        assert!(l.visible[2] <= 320.0 + 0.001 && l.visible[2] > 300.0);
        // The preferred width is kept when there is room.
        let l = layout(PanelKind::Weather, &populated(false), &mut ts, 600.0);
        assert_eq!(l.visible[2], 432.0);
        assert!(l.visible[3] <= 520.0);
    }

    #[test]
    fn weather_panel_size_adapts_to_content_and_is_bounded() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let mut d = populated(false);
        let full = layout(PanelKind::Weather, &d, &mut ts, 600.0);
        assert_eq!(full.weather_hours_n, 6);
        assert_eq!(full.weather_days_n, 4);
        assert!(full.weather_hours[0][2] > 40.0);
        assert!(full.weather_days[0][2] > 200.0);

        d.weather_hours.truncate(3);
        d.weather_days.truncate(2);
        let fewer = layout(PanelKind::Weather, &d, &mut ts, 600.0);
        assert_eq!((fewer.weather_hours_n, fewer.weather_days_n), (3, 2));
        assert!(fewer.visible[3] < full.visible[3]);
        for r in &fewer.weather_hours[3..] {
            assert_eq!(*r, [0.0; 4]);
        }
        for r in &fewer.weather_days[2..] {
            assert_eq!(*r, [0.0; 4]);
        }

        d.weather_hours.clear();
        d.weather_days.clear();
        let none = layout(PanelKind::Weather, &d, &mut ts, 600.0);
        assert_eq!((none.weather_hours_n, none.weather_days_n), (0, 0));
        assert!(none.visible[3] < fewer.visible[3]);

        // More than 6 hours / 4 days are capped to the budget.
        d.weather_hours = (0..9).map(|i| (format!("{i}时"), 0, true, i as f32)).collect();
        d.weather_days = (0..7).map(|i| (format!("D{i}"), 0, 0.0, 5.0)).collect();
        let capped = layout(PanelKind::Weather, &d, &mut ts, 600.0);
        assert_eq!((capped.weather_hours_n, capped.weather_days_n), (6, 4));
        assert_eq!(capped.visible[3], full.visible[3]);

        // Unavailable weather is compact and grows one line for the error.
        let mut off = populated(false);
        off.weather_ok = false;
        let no_err = layout(PanelKind::Weather, &off, &mut ts, 600.0);
        assert_eq!((no_err.weather_hours_n, no_err.weather_days_n), (0, 0));
        off.weather_error = "Network timeout".into();
        let with_err = layout(PanelKind::Weather, &off, &mut ts, 600.0);
        assert!(no_err.visible[3] < 200.0);
        assert!(with_err.visible[3] > no_err.visible[3]);
        for (name, r) in all_rects(&no_err).into_iter().chain(all_rects(&with_err)) {
            assert!(rect_inside(r, no_err.visible) || rect_inside(r, with_err.visible), "{name}");
        }
    }

    #[test]
    fn calendar_flags_an_inconsistent_weekday_and_stays_bounded() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let ok = PanelData {
            year: 2026,
            month: 12,
            day: 21,
            weekday: 0,
            ..Default::default()
        };
        let wrong = PanelData {
            weekday: 3,
            ..ok.clone()
        };
        let unknown = PanelData {
            weekday: -1,
            ..ok.clone()
        };
        let normal = calendar_state(&ok);
        assert!(!normal.weekday_mismatch);
        assert_eq!((normal.first, normal.weeks, normal.today), (1, 5, Some(21)));
        assert!(calendar_state(&wrong).weekday_mismatch);
        assert!(!calendar_state(&unknown).weekday_mismatch);

        // Out-of-range dates fall back to a sane month without a highlight.
        let junk = calendar_state(&PanelData {
            year: 0,
            month: 0,
            day: 0,
            weekday: 0,
            ..Default::default()
        });
        assert_eq!(junk.month, 1);
        assert!(junk.dim >= 28);
        assert_eq!(junk.today, None);
        let overflow = calendar_state(&PanelData {
            year: 100_000,
            month: 13,
            day: 40,
            weekday: 9,
            ..Default::default()
        });
        assert_eq!((overflow.year, overflow.month), (2026, 1));
        assert!(!overflow.weekday_mismatch);

        let l_ok = layout(PanelKind::Calendar, &ok, &mut ts, 600.0);
        let l_wrong = layout(PanelKind::Calendar, &wrong, &mut ts, 600.0);
        assert!(
            l_wrong.visible[3] > l_ok.visible[3],
            "inconsistent weekday adds a note line"
        );
        for d in [&ok, &wrong] {
            let (pix, _) = render(
                PanelKind::Calendar,
                d,
                &theme(true),
                420.0,
                1.5,
                PanelHit::None,
                &mut ts,
            );
            assert!(opaque_count(&pix) > 3000);
        }
        // Six-week months stay bounded.
        let six = PanelData {
            year: 2026,
            month: 8,
            day: 1,
            weekday: 5,
            ..Default::default()
        };
        let l6 = layout(PanelKind::Calendar, &six, &mut ts, 600.0);
        assert_eq!(calendar_state(&six).weeks, 6);
        assert!(l6.visible[3] <= 560.0);
        let l6w = layout(
            PanelKind::Calendar,
            &PanelData {
                weekday: 2,
                ..six
            },
            &mut ts,
            600.0,
        );
        assert!(l6w.visible[3] <= 580.0);
    }

    // ---- painting --------------------------------------------------------

    #[test]
    fn paints_every_panel_non_empty_with_rounded_transparent_corners() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let dark = theme(true);
        let light = theme(false);
        for kind in KINDS {
            for (th, data) in [
                (&dark, populated(false)),
                (&light, populated(true)),
                (&dark, PanelData::default()),
                (&light, PanelData::default()),
            ] {
                for scale in [1.0f32, 1.5] {
                    let (pix, _lay) = render(kind, &data, th, 600.0, scale, PanelHit::None, &mut ts);
                    let lit = opaque_count(&pix);
                    assert!(
                        lit > 3000,
                        "{kind:?} painted too few pixels: {lit} (dark={}, en={}, scale={scale})",
                        th.is_dark(),
                        data.english
                    );
                    let (w, h) = (pix.width(), pix.height());
                    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                        assert_eq!(
                            px(&pix, x, y)[3],
                            0,
                            "{kind:?} corner ({x},{y}) should be transparent (scale={scale})"
                        );
                    }
                    // Centre of the card and the header interior are nearly opaque.
                    let a = px(&pix, w / 2, h / 2)[3];
                    assert!(a > 200, "{kind:?} centre alpha {a} (scale={scale})");
                    let ix = (30.0 * scale) as u32;
                    let iy = (30.0 * scale) as u32;
                    let a = px(&pix, ix, iy)[3];
                    assert!(a > 100, "{kind:?} header interior alpha {a}");
                }
            }
        }
    }

    #[test]
    fn hover_highlights_close_and_media_controls() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);

        // Close pill reacts on every panel.
        for kind in KINDS {
            let data = populated(false);
            let (base, lay) = render(kind, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
            let (hov, _) = render(kind, &data, &th, 600.0, 1.0, PanelHit::Close, &mut ts);
            let c = lay.close;
            let mut changed = false;
            for y in (c[1] as u32)..((c[1] + c[3]) as u32) {
                for x in (c[0] as u32)..((c[0] + c[2]) as u32) {
                    if px(&base, x, y) != px(&hov, x, y) {
                        changed = true;
                        break;
                    }
                }
            }
            assert!(changed, "{kind:?} close hover did not change its pill");
            assert!(pixel_diff(&base, &hov) > 100);
        }

        // Media controls react individually.
        let data = populated(false);
        let (base, lay) = render(PanelKind::Media, &data, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        for (hit, rect) in [
            (PanelHit::MediaPrev, lay.media_prev),
            (PanelHit::MediaPlay, lay.media_play),
            (PanelHit::MediaNext, lay.media_next),
        ] {
            let (hov, _) = render(PanelKind::Media, &data, &th, 600.0, 1.5, hit, &mut ts);
            assert!(pixel_diff(&base, &hov) > 60, "{hit:?} hover changed too little");
            // The change is visible around the button centre.
            let cx = ((rect[0] + rect[2] * 0.5) * 1.5) as u32;
            let cy = ((rect[1] + rect[3] * 0.5) * 1.5) as u32;
            let changed = ((cy - 20)..=(cy + 20)).any(|y| {
                ((cx - 20)..=(cx + 20)).any(|x| px(&base, x, y) != px(&hov, x, y))
            });
            assert!(changed, "{hit:?} hover should paint around its button");
        }

        // Disabled controls ignore hover.
        let mut d = data.clone();
        d.media_can_prev = false;
        d.media_can_play = false;
        d.media_can_next = false;
        let (b2, _) = render(PanelKind::Media, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        for hit in [
            PanelHit::MediaPrev,
            PanelHit::MediaPlay,
            PanelHit::MediaNext,
        ] {
            let (h2, _) = render(PanelKind::Media, &d, &th, 600.0, 1.5, hit, &mut ts);
            assert_eq!(pixel_diff(&b2, &h2), 0, "disabled {hit:?} should ignore hover");
        }

        // Media hover on a non-media panel is a no-op.
        let (wb, _) = render(PanelKind::Weather, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        let (wh, _) = render(
            PanelKind::Weather,
            &data,
            &th,
            600.0,
            1.0,
            PanelHit::MediaPlay,
            &mut ts,
        );
        assert_eq!(pixel_diff(&wb, &wh), 0);
    }

    #[test]
    fn media_panel_draws_cover_cropped_art_or_placeholder() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let mut data = populated(false);

        // Placeholder tile (no art).
        let (no_art, _) = render(PanelKind::Media, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        assert!(opaque_count(&no_art) > 3000);

        // Square red art fills the tile centre.
        let mut art = Pixmap::new(64, 64).unwrap();
        for c in art.data_mut().as_chunks_mut::<4>().0 {
            *c = [220, 40, 40, 255];
        }
        data.media_art = Some(Arc::new(art));
        let (with_art, _) =
            render(PanelKind::Media, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        let p = px(&with_art, 18 + 52, 56 + 52);
        assert!(
            p[0] > 150 && p[1] < 110 && p[2] < 110,
            "square art should tint the tile centre: {p:?}"
        );
        assert!(pixel_diff(&no_art, &with_art) > 5000);

        // Wide green art is cover-cropped: the centre is still green.
        let mut wide = Pixmap::new(96, 48).unwrap();
        for c in wide.data_mut().as_chunks_mut::<4>().0 {
            *c = [40, 200, 80, 255];
        }
        data.media_art = Some(Arc::new(wide));
        let (wide_pix, _) =
            render(PanelKind::Media, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        let p = px(&wide_pix, 18 + 52, 56 + 52);
        assert!(
            p[1] > 130 && p[0] < 130,
            "cover-cropped wide art should fill the centre: {p:?}"
        );
        // The tile's square top-left corner is clipped by the rounded corner,
        // so the panel card (not the green art) shows there.
        let corner = px(&wide_pix, 19, 57);
        assert!(
            corner[1] < 140,
            "art must not spill past the tile's rounded corner: {corner:?}"
        );

        // Inactive media renders gracefully without controls.
        data.media_active = false;
        let (idle, lay_idle) =
            render(PanelKind::Media, &data, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        assert_eq!(lay_idle.media_play, [0.0; 4]);
        assert!(opaque_count(&idle) > 2500);
        assert!(lay_idle.visible[3] < 200.0);
    }

    #[test]
    fn weather_unavailable_state_renders_with_and_without_error() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(false);
        let mut d = populated(false);
        d.weather_ok = false;
        d.weather_hours.clear();
        d.weather_days.clear();
        let (pix, lay) = render(PanelKind::Weather, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        assert!(opaque_count(&pix) > 3000);
        assert!(lay.visible[3] < 200.0);
        d.weather_error = "无法连接到天气服务，请稍后重试".into();
        let (pix2, lay2) =
            render(PanelKind::Weather, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        assert!(opaque_count(&pix2) > 3000);
        assert!(lay2.visible[3] > lay.visible[3]);
        assert!(pixel_diff(&pix, &pix2) > 500);
        // Corrected English empty state also paints.
        let mut en = d.clone();
        en.english = true;
        let (pix3, _) = render(PanelKind::Weather, &en, &theme(true), 380.0, 1.5, PanelHit::Close, &mut ts);
        assert!(opaque_count(&pix3) > 3000);
    }

    #[test]
    fn battery_states_paint_and_adapt() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let mut d = populated(true);
        // Charging, low, full and absent all produce valid, differently sized panels.
        d.charging = true;
        let (charging, lc) = render(PanelKind::Battery, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        d.charging = false;
        d.battery_pct = 12;
        let (low, ll) = render(PanelKind::Battery, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        d.battery_pct = 86;
        let (normal, ln) = render(PanelKind::Battery, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        d.battery_present = false;
        let (absent, la) = render(PanelKind::Battery, &d, &th, 600.0, 1.5, PanelHit::None, &mut ts);
        assert!(opaque_count(&charging) > 3000);
        assert!(opaque_count(&low) > 3000);
        assert!(opaque_count(&normal) > 3000);
        assert!(opaque_count(&absent) > 3000);
        assert_eq!(lc.visible[3], ll.visible[3]);
        assert_eq!(lc.visible[3], ln.visible[3]);
        assert!(la.visible[3] < lc.visible[3]);
        assert!(pixel_diff(&low, &normal) > 1000, "low battery should look different");
        assert!(pixel_diff(&charging, &normal) > 1000, "charging should look different");
        // Out-of-range percentages clamp safely (no panic, still paints).
        d.battery_present = true;
        d.battery_pct = 32767;
        let (over, _) = render(PanelKind::Battery, &d, &th, 600.0, 1.0, PanelHit::None, &mut ts);
        assert!(opaque_count(&over) > 3000);
    }

    #[test]
    fn temperature_time_and_ratio_formatting_are_stable() {
        assert_eq!(degrees(5.4), "5°");
        assert_eq!(degrees(-1.0), "-1°");
        assert_eq!(degrees(-0.2), "0°");
        assert_eq!(degrees(f32::NAN), "—");
        assert_eq!(degrees(f32::INFINITY), "—");
        assert_eq!(range_text(8.0, -1.0, false), "高 8°  低 -1°");
        assert_eq!(range_text(8.0, -1.0, true), "H 8°  L -1°");
        assert_eq!(format_time(0.0), "00:00");
        assert_eq!(format_time(-4.0), "00:00");
        assert_eq!(format_time(f32::NAN), "00:00");
        assert_eq!(format_time(5.9), "00:05");
        assert_eq!(format_time(65.0), "01:05");
        assert_eq!(format_time(269.0), "04:29");
        assert_eq!(format_time(3600.0), "1:00:00");
        assert_eq!(format_time(3661.0), "1:01:01");
        assert_eq!(clean_frac(f32::NAN), 0.0);
        assert_eq!(clean_frac(1.7), 1.0);
        assert_eq!(clean_frac(-0.3), 0.0);
        assert_eq!(clean_frac(0.37), 0.37);
        let fallback = calendar_state(&PanelData {
            year: 2026,
            month: 12,
            day: 21,
            ..Default::default()
        });
        assert_eq!(fallback_date(&fallback, false), "2026年12月21日 周一");
        assert_eq!(fallback_date(&fallback, true), "Monday, Dec 21, 2026");
        let mem = memory_sub_text(&populated(false));
        assert!(mem.contains("9.9") && mem.contains("16.0") && mem.contains("GB"), "{mem}");
    }

    #[test]
    fn ellipsize_respects_the_slot_width() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let max_w = 60.0;
        let s = ellipsize(
            &mut ts,
            "超长的一段文本不应该超过这个宽度",
            FontId::Regular,
            12.0,
            max_w,
            1.5,
        );
        assert!(s.ends_with('…'), "expected an ellipsis: {s:?}");
        assert!(measure(&mut ts, &s, FontId::Regular, 12.0, 1.5) <= max_w + 0.01);
        assert_eq!(
            ellipsize(&mut ts, "short", FontId::Regular, 12.0, max_w, 1.5),
            "short"
        );
        assert!(ellipsize(&mut ts, "anything", FontId::Regular, 12.0, 0.0, 1.5).is_empty());
        assert!(ellipsize(&mut ts, "", FontId::Regular, 12.0, max_w, 1.5).is_empty());
        assert!(ellipsize(&mut ts, "longer", FontId::Regular, 12.0, 2.0, 1.5).is_empty());
    }

    #[test]
    fn extreme_and_tiny_inputs_never_panic_or_leak_rects() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let long = PanelData {
            english: true,
            time: "23:59:59".into(),
            date_long: "一个非常非常长的日期字符串".repeat(8),
            lunar: "冬月初二".repeat(6),
            city: "一个名字特别特别长的城市".repeat(4),
            year: 9999,
            month: 12,
            day: 31,
            weekday: 5,
            cal_view_year: 0,
            cal_view_month: 0,
            cal_selected: 0,
            weather_ok: true,
            weather_city: "Very Long City Name That Keeps Going".repeat(3),
            weather_temp: f32::NAN,
            weather_hi: 1e9,
            weather_lo: -1e9,
            weather_code: 999,
            weather_day: false,
            weather_hours: (0..8)
                .map(|_| ("很长的标签".repeat(3), 61, true, f32::NAN))
                .collect(),
            weather_days: (0..6)
                .map(|_| ("很长的标签".repeat(3), 71, f32::NAN, 1e6))
                .collect(),
            weather_error: "错误信息".repeat(20),
            cpu: f32::NAN,
            memory: 5.0,
            disk: -2.0,
            memory_gb: f64::NAN,
            memory_total_gb: f64::INFINITY,
            disk_free_gb: -4.0,
            battery_present: true,
            battery_pct: 999,
            charging: true,
            media_active: true,
            media_title: "超长歌曲标题".repeat(30),
            media_artist: "超长艺术家".repeat(20),
            media_app: "Application".repeat(10),
            media_playing: false,
            media_pos: f32::NAN,
            media_dur: f32::INFINITY,
            media_art: None,
            media_can_prev: false,
            media_can_play: false,
            media_can_next: false,
            notifications: Vec::new(),
        };
        let th = theme(false);
        for kind in KINDS {
            for mw in [380.0f32, 600.0] {
                let l = layout(kind, &long, &mut ts, mw);
                let v = l.visible;
                assert!(v.iter().all(|x| x.is_finite()), "{kind:?} visible {v:?}");
                for (name, r) in all_rects(&l) {
                    assert!(
                        r.iter().all(|x| x.is_finite()),
                        "{kind:?} {name} non-finite {r:?}"
                    );
                    assert!(
                        rect_inside(r, v),
                        "{kind:?} {name} {r:?} outside {v:?}"
                    );
                }
                let (pix, _) = render(kind, &long, &th, mw, 1.5, PanelHit::Close, &mut ts);
                assert!(opaque_count(&pix) > 3000, "{kind:?} long data painted too little");
            }
            // Tiny widths: rects stay bounded and painting never panics.
            for mw in [0.0f32, 1.0, 12.0, 60.0, 140.0] {
                let l = layout(kind, &long, &mut ts, mw);
                let v = l.visible;
                assert!(v[2] <= mw.max(0.0) + 0.001, "{kind:?} width {} at {mw}", v[2]);
                for (name, r) in all_rects(&l) {
                    assert!(
                        rect_inside(r, v),
                        "{kind:?} tiny {mw}: {name} {r:?} outside {v:?}"
                    );
                }
                let _ = hit_test(kind, &long, &mut ts, mw, 1.0, 1.0);
                let pw = (v[2] * 1.5).round().max(1.0) as u32;
                let ph = (v[3] * 1.5).round().max(1.0) as u32;
                let mut pix = Pixmap::new(pw, ph).unwrap();
                paint_top_panel(&mut pix, kind, &long, &th, &mut ts, 1.5, PanelHit::None);
            }
        }
        // A degenerate 1×1 pixmap never panics (tiny-skia refuses to build a
        // zero-sized one, so 1×1 stands in for "no room at all").
        let mut tiny = Pixmap::new(1, 1).unwrap();
        for kind in KINDS {
            paint_top_panel(&mut tiny, kind, &long, &th, &mut ts, 1.5, PanelHit::Close);
        }
        assert_eq!(opaque_count(&tiny), 0, "no panel fits in a single pixel");
        // Non-finite max_width collapses to a zero-width panel instead of NaN.
        let l = layout(PanelKind::System, &long, &mut ts, f32::NAN);
        assert_eq!(l.visible[2], 0.0);
        for (name, r) in all_rects(&l) {
            assert!(rect_inside(r, l.visible), "{name} {r:?} outside {:?}", l.visible);
        }
        // Non-positive scale falls back to 1.0.
        let data = populated(false);
        let l = layout(PanelKind::Battery, &data, &mut ts, 600.0);
        let mut pix = Pixmap::new(l.visible[2] as u32, l.visible[3] as u32).unwrap();
        paint_top_panel(&mut pix, PanelKind::Battery, &data, &th, &mut ts, -2.0, PanelHit::None);
        assert!(opaque_count(&pix) > 3000);
    }

    #[test]
    fn paint_clears_previous_pixels_and_keeps_corners_transparent() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(true);
        let data = populated(true);
        let l = layout(PanelKind::System, &data, &mut ts, 600.0);
        let (pw, ph) = (
            (l.visible[2] * 1.5).round() as u32,
            (l.visible[3] * 1.5).round() as u32,
        );
        let mut pix = Pixmap::new(pw, ph).unwrap();
        for c in pix.data_mut().as_chunks_mut::<4>().0 {
            *c = [255, 0, 255, 255];
        }
        paint_top_panel(&mut pix, PanelKind::System, &data, &th, &mut ts, 1.5, PanelHit::None);
        assert_eq!(px(&pix, 0, 0)[3], 0, "stale corner pixel must be cleared");
        let p = px(&pix, pw / 2, ph / 2);
        assert!(
            !(p[0] > 240 && p[1] < 30 && p[2] > 240),
            "stale magenta leaked through: {p:?}"
        );
    }

    #[test]
    fn notifications_panel_lays_out_paints_and_invites_close() {
        let _guard = lock();
        let mut ts = TextSystem::new();
        let th = theme(false);
        let mut data = populated(false);
        assert!(data.notifications.len() >= 2);
        let l = layout(PanelKind::Notifications, &data, &mut ts, 600.0);
        assert!(l.visible[2] >= 300.0 && l.visible[3] > 190.0, "layout {:?}", l.visible);
        assert_eq!(
            hit_test(
                PanelKind::Notifications,
                &data,
                &mut ts,
                600.0,
                l.close[0] + l.close[2] * 0.5,
                l.close[1] + l.close[3] * 0.5
            ),
            PanelHit::Close
        );
        let pw = (l.visible[2] * 1.25).round() as u32;
        let ph = (l.visible[3] * 1.25).round() as u32;
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_top_panel(
            &mut pix,
            PanelKind::Notifications,
            &data,
            &th,
            &mut ts,
            1.25,
            PanelHit::None,
        );
        assert!(pix.data().iter().any(|b| *b > 0));
        // Empty state is shorter but still paints.
        data.notifications.clear();
        let le = layout(PanelKind::Notifications, &data, &mut ts, 600.0);
        assert!(le.visible[3] < l.visible[3] && le.visible[3] > 100.0);
        let mut pix2 = Pixmap::new(
            (le.visible[2] * 1.25).round() as u32,
            (le.visible[3] * 1.25).round() as u32,
        )
        .unwrap();
        paint_top_panel(
            &mut pix2,
            PanelKind::Notifications,
            &data,
            &th,
            &mut ts,
            1.25,
            PanelHit::None,
        );
        assert!(pix2.data().iter().any(|b| *b > 0));
    }
}
