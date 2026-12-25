//! Desktop top status bar: pure painting and hit-testing.
//!
//! The bar is [`TOPBAR_H`] logical pixels tall and spans `0..width` of the
//! supplied logical width; the host places it in a layered window. One
//! internal [`plan`] computes every rectangle once, and both [`layout`] /
//! [`hit_test`] and [`paint_status_bar`] consume it, so a block's clickable
//! area is always the rectangle that was drawn (and highlighted on hover).
//!
//! Blocks, left to right:
//! - **Weather** (left): Lucide weather icon + summary (or a compact
//!   `"天气"` / `"Weather"` placeholder) in a glass pill, clickable through
//!   [`TopBarHit::Weather`].
//! - **Clock** (centred): large bold time plus date / lunar text; the sub line
//!   shrinks step by step when narrow, and the block always stays centred.
//! - **Right**: system status (CPU + memory), battery percentage and now
//!   playing, right-aligned in individual glass pills, with a permanent
//!   Control Center icon button at the far right edge. Each pill has its own
//!   hit block and accent-tinted hover, and is omitted in priority order
//!   (media first, then the weather text shortens, then system details) so
//!   blocks never overlap. The Control button stays visible whenever the bar
//!   is wide enough for it (`width >= 220`).

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{fill_circle, fill_rrect, gradient_paint, solid_paint, stroke_rrect};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::theme::Theme;

/// Logical height of the top bar (also the capsule radius × 2).
pub const TOPBAR_H: f32 = 42.0;

const CHIP_H: f32 = 30.0;
const CHIP_Y: f32 = (TOPBAR_H - CHIP_H) * 0.5;
const CHIP_PAD: f32 = 9.0;
const CHIP_GAP: f32 = 4.0;
const CHIP_ICON: f32 = 14.0;
const ICON_GAP: f32 = 5.0;
const SEG_GAP: f32 = 9.0;
const EDGE_PAD: f32 = 8.0;
/// Minimum clear gap between a side block and the centred clock.
const SIDE_GAP: f32 = 8.0;
const CHIP_PX: f32 = 11.5;

const CLOCK_PAD: f32 = 12.0;
const CLOCK_MIN_W: f32 = 64.0;
const CLOCK_TIME_GAP: f32 = 8.0;
const TIME_PX: f32 = 17.0;
const SUB_PX: f32 = 11.5;

/// Width of the square Control Center button at the far right edge.
const CONTROL_W: f32 = 30.0;
/// Width of the square background-apps (system tray overflow) button just
/// left of the Control Center button.
const TRAY_W: f32 = 30.0;
/// Minimum bar width at which the Control button is shown; below this the bar
/// is too tiny for a usable button and it is hidden gracefully.
const CONTROL_MIN_WIDTH: f32 = 220.0;

const MIN_WEATHER_TEXT_W: f32 = 14.0;
const WEATHER_SHORT_FRACTIONS: [f32; 4] = [0.75, 0.55, 0.38, 0.22];

const HOVER_INSET: f32 = 1.0;

/// One background task indicator shown in the top bar: an ongoing download /
/// install / copy with its progress, or a recently completed task reminder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TopBarTask {
    /// Already-localised line, e.g. `"下载中 45% · Chrome"`.
    pub text: String,
    /// 0..100 while a task is running.
    pub percent: Option<u32>,
    /// True for a completion reminder (check icon, no progress bar).
    pub done: bool,
}

/// Everything the top bar needs to draw one frame. All fields are optional;
/// sensible Chinese/English fallbacks are used for empty weather or media.
#[derive(Clone, Debug, Default)]
pub struct TopBarData {
    /// Wall clock time, e.g. `"14:32"`.
    pub time: String,
    /// Date line, e.g. `"12月21日 周日"` / `"Dec 21 Sun"`.
    pub date: String,
    /// Lunar date, e.g. `"冬月初二"` (may be empty).
    pub lunar: String,
    /// Weather summary, e.g. `"5°C 晴"` (empty shows a clickable placeholder).
    pub weather: String,
    /// WMO weather code used to choose the Lucide weather icon.
    pub weather_code: i32,
    /// Daytime (true) or night-time (false), for clear/partly-cloudy icons.
    pub weather_day: bool,
    /// CPU load `0..100`; `None` hides the CPU detail.
    pub cpu_pct: Option<f32>,
    /// Memory load `0..100`; `None` hides the memory detail.
    pub memory_pct: Option<f32>,
    /// Battery charge `0..100`; `None` hides the battery block.
    pub battery_pct: Option<i32>,
    /// Whether the battery is charging.
    pub battery_charging: bool,
    /// Now-playing line; empty shows `"未播放"` / `"Not playing"`.
    pub media: String,
    /// Selects English labels and fallback strings.
    pub english: bool,
    /// Active progress / recent completion task indicators; empty hides the
    /// task pill. The first entry is the primary one shown in the bar.
    pub tasks: Vec<TopBarTask>,
    // ---- status-bar items (system-tray style controls) ----
    pub show_start: bool,
    /// Atrium-style Launchpad button (opens the app library).
    pub show_launchpad: bool,
    pub show_search: bool,
    pub show_weather: bool,
    pub show_task: bool,
    pub show_system: bool,
    pub show_wifi: bool,
    pub wifi_text: String,
    pub show_bluetooth: bool,
    pub bluetooth_text: String,
    pub show_battery: bool,
    pub show_media: bool,
    pub show_tray: bool,
    pub show_notifications: bool,
    pub unread_notifications: usize,
    pub show_control: bool,
}

/// Which block of the bar was hit (or is hovered).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopBarHit {
    None,
    Start,
    Launchpad,
    Search,
    Weather,
    Task,
    Clock,
    System,
    Wifi,
    Bluetooth,
    Battery,
    Media,
    Tray,
    Notifications,
    Control,
}

/// Logical hit rectangles `[x, y, w, h]` of the blocks. A hidden block
/// (no data, omitted for space, or bar too narrow) has `w == 0`.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct TopBarLayout {
    pub start: [f32; 4],
    pub launchpad: [f32; 4],
    pub search: [f32; 4],
    pub weather: [f32; 4],
    pub task: [f32; 4],
    pub clock: [f32; 4],
    pub system: [f32; 4],
    pub wifi: [f32; 4],
    pub bluetooth: [f32; 4],
    pub battery: [f32; 4],
    pub media: [f32; 4],
    pub tray: [f32; 4],
    pub notifications: [f32; 4],
    pub control: [f32; 4],
}

/// A single icon + text pair inside a chip.
#[derive(Clone)]
struct Seg {
    icon: UiIcon,
    text: String,
    text_w: f32,
}

/// Resolved content of a standalone chip (weather, battery, media).
#[derive(Clone)]
struct ChipContent {
    icon: UiIcon,
    text: String,
    text_w: f32,
}

impl ChipContent {
    fn chip_w(&self) -> f32 {
        let text_part = if self.text.is_empty() {
            0.0
        } else {
            ICON_GAP + self.text_w
        };
        CHIP_PAD * 2.0 + CHIP_ICON + text_part
    }
}

fn seg_w(seg: &Seg) -> f32 {
    CHIP_ICON + ICON_GAP + seg.text_w
}

fn system_chip_w(segs: &[Seg]) -> f32 {
    if segs.is_empty() {
        return 0.0;
    }
    let mut w = CHIP_PAD * 2.0;
    for (i, seg) in segs.iter().enumerate() {
        if i > 0 {
            w += SEG_GAP;
        }
        w += seg_w(seg);
    }
    w
}

fn hidden_rect() -> [f32; 4] {
    [0.0, CHIP_Y, 0.0, CHIP_H]
}

/// How much of the clock a layout attempt insists on keeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockNeed {
    /// Show date / lunar whenever that data exists.
    Sub,
    /// Keep the full time, but allow the sub line to be dropped.
    FullTime,
    /// Anything, including an ellipsized time (last resort).
    Any,
}

#[derive(Clone, Default)]
struct ClockFit {
    time: String,
    sub: String,
    time_w: f32,
    sub_w: f32,
    width: f32,
    ok: bool,
}

/// What the paint pass needs, derived from [`plan`].
struct Plan {
    lay: TopBarLayout,
    weather: ChipContent,
    weather_placeholder: bool,
    clock_time: String,
    clock_time_w: f32,
    clock_sub: String,
    clock_sub_w: f32,
    system_segs: Vec<Seg>,
    wifi: Option<ChipContent>,
    bluetooth: Option<ChipContent>,
    battery: ChipContent,
    media: ChipContent,
    task: Option<ChipContent>,
    task_percent: Option<u32>,
    task_done: bool,
    notify_count: usize,
}

/// Optional extra status-bar controls passed into the layout attempt.
#[derive(Clone, Copy)]
struct ExtraBlocks<'a> {
    start: bool,
    launchpad: bool,
    search: bool,
    wifi: Option<&'a ChipContent>,
    bluetooth: Option<&'a ChipContent>,
    notify: Option<usize>,
    tray: bool,
    control: bool,
}

fn pct_round(v: f32) -> i32 {
    if v.is_finite() {
        v.clamp(0.0, 100.0).round() as i32
    } else {
        0
    }
}

fn weather_icon_for(code: i32, day: bool) -> UiIcon {
    match code {
        ..=1 => {
            if day {
                UiIcon::Sun
            } else {
                UiIcon::Moon
            }
        }
        2 => {
            if day {
                UiIcon::CloudSun
            } else {
                UiIcon::Cloud
            }
        }
        3 => UiIcon::Cloud,
        45 | 48 => UiIcon::CloudFog,
        71..=77 | 85 | 86 => UiIcon::CloudSnow,
        95..=99 => UiIcon::CloudLightning,
        51..=67 | 80..=82 => UiIcon::CloudRain,
        _ => UiIcon::Cloud,
    }
}

fn battery_icon_for(pct: i32, charging: bool) -> UiIcon {
    if charging {
        UiIcon::BatteryCharging
    } else if pct <= 20 {
        UiIcon::BatteryLow
    } else {
        UiIcon::BatteryFull
    }
}

fn fallback_media(data: &TopBarData) -> String {
    let m = data.media.trim();
    if m.is_empty() {
        if data.english {
            "Not playing".to_string()
        } else {
            "未播放".to_string()
        }
    } else {
        m.to_string()
    }
}

fn join_date_lunar(date: &str, lunar: &str) -> String {
    match (date.is_empty(), lunar.is_empty()) {
        (true, true) => String::new(),
        (false, true) => date.to_string(),
        (true, false) => lunar.to_string(),
        (false, false) => format!("{date} · {lunar}"),
    }
}

fn measure(text: &mut TextSystem, s: &str, font: FontId, px: f32) -> f32 {
    if s.is_empty() {
        0.0
    } else {
        text.width(s, font, px)
    }
}

/// Truncates `s` with an ellipsis so it fits `max_w`; returns an empty string
/// when not even the ellipsis fits. Measured in the same units as `px`.
fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    if s.is_empty() || max_w <= 0.0 {
        return String::new();
    }
    if text.width(s, font, px) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        n -= 1;
        let mut cand: String = chars[..n].iter().collect();
        cand.push('…');
        if text.width(&cand, font, px) <= max_w {
            return cand;
        }
    }
    String::new()
}

/// Fits the clock content into `max_w` logical pixels, keeping it centred
/// later. All measurements use logical font sizes so decisions are identical
/// at every DPI scale.
fn fit_clock(
    time_raw: &str,
    date_raw: &str,
    lunar_raw: &str,
    max_w: f32,
    need: ClockNeed,
    text: &mut TextSystem,
) -> ClockFit {
    let mut out = ClockFit::default();
    if max_w <= 0.0 {
        return out;
    }
    let has_time_data = !time_raw.is_empty();
    let has_sub_data = !date_raw.is_empty() || !lunar_raw.is_empty();
    let no_data = !has_time_data && !has_sub_data;
    let max_content = max_w - 2.0 * CLOCK_PAD;

    if no_data {
        out.width = CLOCK_MIN_W.min(max_w);
        out.ok = out.width > 0.0;
        return out;
    }
    if max_content <= 0.0 {
        return out;
    }

    let mut time = String::new();
    let mut time_w = 0.0f32;
    if has_time_data {
        let full_w = measure(text, time_raw, FontId::Bold, TIME_PX);
        if full_w <= max_content + 0.01 {
            time = time_raw.to_string();
            time_w = full_w;
        } else if need == ClockNeed::Any {
            let cut = ellipsize(text, time_raw, FontId::Bold, TIME_PX, max_content);
            if !cut.is_empty() {
                time_w = measure(text, &cut, FontId::Bold, TIME_PX);
                time = cut;
            }
        }
        if time.is_empty() && need != ClockNeed::Any {
            return out;
        }
    }

    let gap = if !time.is_empty() && has_sub_data {
        CLOCK_TIME_GAP
    } else {
        0.0
    };
    let rem = (max_content - time_w - gap).max(0.0);
    let mut sub = String::new();
    let mut sub_w = 0.0f32;
    if has_sub_data && rem > 0.0 {
        let both = join_date_lunar(date_raw, lunar_raw);
        let cands: [&str; 3] = [both.as_str(), date_raw, lunar_raw];
        // Prefer date + lunar, then date alone, then lunar alone.
        for cand in cands {
            if cand.is_empty() {
                continue;
            }
            let w = measure(text, cand, FontId::Regular, SUB_PX);
            if w <= rem + 0.01 {
                sub = cand.to_string();
                sub_w = w;
                break;
            }
        }
        if sub.is_empty() {
            // Last resort: a readable ellipsized sub line (at least one real
            // character plus the ellipsis).
            for cand in cands {
                if cand.is_empty() {
                    continue;
                }
                let cut = ellipsize(text, cand, FontId::Regular, SUB_PX, rem);
                if cut.chars().count() >= 3 {
                    let w = measure(text, &cut, FontId::Regular, SUB_PX);
                    if w <= rem + 0.01 {
                        sub = cut;
                        sub_w = w;
                        break;
                    }
                }
            }
        }
    }

    if need == ClockNeed::Sub && has_sub_data && sub.is_empty() {
        return out;
    }

    let time_gap = if !time.is_empty() && !sub.is_empty() {
        CLOCK_TIME_GAP
    } else {
        0.0
    };
    let content_w = time_w + time_gap + sub_w;
    if content_w <= 0.0 {
        return out;
    }
    let width = (content_w + 2.0 * CLOCK_PAD).max(CLOCK_MIN_W).min(max_w);
    if width <= 0.0 {
        return out;
    }
    out.time = time;
    out.sub = sub;
    out.time_w = time_w;
    out.sub_w = sub_w;
    out.width = width;
    out.ok = true;
    out
}

/// Tries to place one combination of visible blocks. Returns `None` when the
/// centred clock (with the requested [`ClockNeed`]) cannot fit between the
/// weather chip and the right-hand pills without overlap.
#[allow(clippy::too_many_arguments)]
fn build_plan(
    width: f32,
    time_raw: &str,
    date_raw: &str,
    lunar_raw: &str,
    weather: Option<(&ChipContent, bool)>,
    task: Option<(&ChipContent, Option<u32>, bool)>,
    system: &[Seg],
    battery: Option<&ChipContent>,
    media: Option<&ChipContent>,
    extra: &ExtraBlocks<'_>,
    need: ClockNeed,
    text: &mut TextSystem,
) -> Option<Plan> {
    if width <= 0.0 {
        return None;
    }
    let weather_w = weather.map(|(c, _)| c.chip_w()).unwrap_or(0.0);
    let task_w = task.map(|(c, _, _)| c.chip_w()).unwrap_or(0.0);
    let start_w = if extra.start && width >= 240.0 {
        CONTROL_W
    } else {
        0.0
    };
    let launchpad_w = if extra.launchpad && width >= 260.0 {
        CONTROL_W
    } else {
        0.0
    };
    let search_w = if extra.search && width >= 260.0 {
        CONTROL_W
    } else {
        0.0
    };
    let mut left_w = 0.0f32;
    let mut left_count = 0usize;
    for w in [start_w, launchpad_w, search_w, weather_w, task_w] {
        if w > 0.0 {
            left_w += w;
            left_count += 1;
        }
    }
    if left_count > 1 {
        left_w += CHIP_GAP * (left_count - 1) as f32;
    }

    let system_w = system_chip_w(system);
    let wifi_w = extra.wifi.map(|c| c.chip_w()).unwrap_or(0.0);
    let bluetooth_w = extra.bluetooth.map(|c| c.chip_w()).unwrap_or(0.0);
    let battery_w = battery.map(|c| c.chip_w()).unwrap_or(0.0);
    let media_w = media.map(|c| c.chip_w()).unwrap_or(0.0);
    // The Control button is permanent: shown at every width that can hold it.
    let control_w = if extra.control && width >= CONTROL_MIN_WIDTH {
        CONTROL_W
    } else {
        0.0
    };
    let tray_w = if extra.tray && width >= 320.0 {
        TRAY_W
    } else {
        0.0
    };
    let notify_w = if extra.notify.is_some() && width >= 300.0 {
        TRAY_W
    } else {
        0.0
    };

    let mut right_w = 0.0f32;
    let mut right_count = 0usize;
    for w in [
        control_w,
        notify_w,
        tray_w,
        media_w,
        battery_w,
        bluetooth_w,
        wifi_w,
        system_w,
    ] {
        if w > 0.0 {
            right_w += w;
            right_count += 1;
        }
    }
    if right_count > 1 {
        right_w += CHIP_GAP * (right_count - 1) as f32;
    }

    // The clock is dead-centre, so it must clear the wider of the two sides
    // symmetrically. `right_w` already includes the Control button and its
    // gap, so the clock is kept centred without overlapping the button.
    let side = left_w.max(right_w);
    let max_clock_w = width - 2.0 * (EDGE_PAD + SIDE_GAP + side);
    let clock = fit_clock(time_raw, date_raw, lunar_raw, max_clock_w, need, text);
    if !clock.ok {
        return None;
    }
    let clock_x = (width - clock.width) * 0.5;
    let clock_rect = [clock_x, CHIP_Y, clock.width, CHIP_H];

    let mut lx = EDGE_PAD;
    let start_rect = if start_w > 0.0 {
        let r = [lx, CHIP_Y, start_w, CHIP_H];
        lx += start_w + CHIP_GAP;
        r
    } else {
        hidden_rect()
    };
    let launchpad_rect = if launchpad_w > 0.0 {
        let r = [lx, CHIP_Y, launchpad_w, CHIP_H];
        lx += launchpad_w + CHIP_GAP;
        r
    } else {
        hidden_rect()
    };
    let search_rect = if search_w > 0.0 {
        let r = [lx, CHIP_Y, search_w, CHIP_H];
        lx += search_w + CHIP_GAP;
        r
    } else {
        hidden_rect()
    };
    let weather_rect = if weather.is_some() && weather_w > 0.0 {
        let r = [lx, CHIP_Y, weather_w, CHIP_H];
        lx += weather_w + CHIP_GAP;
        r
    } else {
        hidden_rect()
    };
    let task_rect = if task.is_some() && task_w > 0.0 {
        [lx, CHIP_Y, task_w, CHIP_H]
    } else {
        hidden_rect()
    };

    // Right group is laid out right to left: Control (rightmost), then the
    // notification bell, tray overflow button, media, battery, Bluetooth,
    // Wi-Fi and the system occupancy chip.
    let mut control_rect = hidden_rect();
    let mut notify_rect = hidden_rect();
    let mut tray_rect = hidden_rect();
    let mut media_rect = hidden_rect();
    let mut battery_rect = hidden_rect();
    let mut bluetooth_rect = hidden_rect();
    let mut wifi_rect = hidden_rect();
    let mut system_rect = hidden_rect();
    let mut cursor = width - EDGE_PAD;
    let mut place = |w: f32, slot: &mut [f32; 4]| {
        if w > 0.0 {
            *slot = [cursor - w, CHIP_Y, w, CHIP_H];
            cursor -= w + CHIP_GAP;
        }
    };
    place(control_w, &mut control_rect);
    place(notify_w, &mut notify_rect);
    place(tray_w, &mut tray_rect);
    place(media_w, &mut media_rect);
    place(battery_w, &mut battery_rect);
    place(bluetooth_w, &mut bluetooth_rect);
    place(wifi_w, &mut wifi_rect);
    place(system_w, &mut system_rect);

    let weather_content = match weather {
        Some((c, _)) => c.clone(),
        None => ChipContent {
            icon: UiIcon::CloudSun,
            text: String::new(),
            text_w: 0.0,
        },
    };
    let battery_content = match battery {
        Some(c) => c.clone(),
        None => ChipContent {
            icon: UiIcon::BatteryFull,
            text: String::new(),
            text_w: 0.0,
        },
    };
    let media_content = match media {
        Some(c) => c.clone(),
        None => ChipContent {
            icon: UiIcon::Headphones,
            text: String::new(),
            text_w: 0.0,
        },
    };

    Some(Plan {
        lay: TopBarLayout {
            start: start_rect,
            launchpad: launchpad_rect,
            search: search_rect,
            weather: weather_rect,
            task: task_rect,
            clock: clock_rect,
            system: system_rect,
            wifi: wifi_rect,
            bluetooth: bluetooth_rect,
            battery: battery_rect,
            media: media_rect,
            tray: tray_rect,
            notifications: notify_rect,
            control: control_rect,
        },
        weather: weather_content,
        weather_placeholder: weather.map(|(_, ph)| ph).unwrap_or(false),
        clock_time: clock.time,
        clock_time_w: clock.time_w,
        clock_sub: clock.sub,
        clock_sub_w: clock.sub_w,
        system_segs: if system_rect[2] > 0.0 {
            system.to_vec()
        } else {
            Vec::new()
        },
        wifi: extra
            .wifi
            .filter(|_| wifi_rect[2] > 0.0)
            .cloned(),
        bluetooth: extra
            .bluetooth
            .filter(|_| bluetooth_rect[2] > 0.0)
            .cloned(),
        battery: battery_content,
        media: media_content,
        task: if task_rect[2] > 0.0 {
            task.map(|(c, _, _)| c.clone())
        } else {
            None
        },
        task_percent: task.and_then(|(_, p, _)| p),
        task_done: task.map(|(_, _, d)| d).unwrap_or(false),
        notify_count: if notify_rect[2] > 0.0 {
            extra.notify.unwrap_or(0)
        } else {
            0
        },
    })
}

fn hidden_plan() -> Plan {
    Plan {
        lay: TopBarLayout::default(),
        weather: ChipContent {
            icon: UiIcon::CloudSun,
            text: String::new(),
            text_w: 0.0,
        },
        weather_placeholder: false,
        clock_time: String::new(),
        clock_time_w: 0.0,
        clock_sub: String::new(),
        clock_sub_w: 0.0,
        system_segs: Vec::new(),
        wifi: None,
        bluetooth: None,
        battery: ChipContent {
            icon: UiIcon::BatteryFull,
            text: String::new(),
            text_w: 0.0,
        },
        media: ChipContent {
            icon: UiIcon::Headphones,
            text: String::new(),
            text_w: 0.0,
        },
        task: None,
        task_percent: None,
        task_done: false,
        notify_count: 0,
    }
}

/// Shared geometry for painting, [`layout`] and [`hit_test`].
fn plan(data: &TopBarData, width: f32, text: &mut TextSystem) -> Plan {
    let width = if width.is_finite() && width > 0.0 {
        width
    } else {
        0.0
    };
    let en = data.english;
    let time_raw = data.time.trim();
    let date_raw = data.date.trim();
    let lunar_raw = data.lunar.trim();

    // ---- weather content (placeholder keeps the chip clickable when empty)
    let weather_placeholder = data.weather.trim().is_empty();
    let weather_full_text = if weather_placeholder {
        if en { "Weather" } else { "天气" }.to_string()
    } else {
        data.weather.trim().to_string()
    };
    let weather_icon = if weather_placeholder {
        UiIcon::CloudSun
    } else {
        weather_icon_for(data.weather_code, data.weather_day)
    };
    let weather_full_w = measure(text, &weather_full_text, FontId::Regular, CHIP_PX);
    let weather_full = ChipContent {
        icon: weather_icon,
        text: weather_full_text,
        text_w: weather_full_w,
    };

    // ---- system content
    let mut sys_full: Vec<Seg> = Vec::new();
    if let Some(v) = data.cpu_pct {
        let t = format!("CPU {}%", pct_round(v));
        let w = measure(text, &t, FontId::Regular, CHIP_PX);
        sys_full.push(Seg {
            icon: UiIcon::Cpu,
            text: t,
            text_w: w,
        });
    }
    if let Some(v) = data.memory_pct {
        let t = format!("{} {}%", if en { "RAM" } else { "内存" }, pct_round(v));
        let w = measure(text, &t, FontId::Regular, CHIP_PX);
        sys_full.push(Seg {
            icon: UiIcon::MemoryStick,
            text: t,
            text_w: w,
        });
    }
    // Degraded system chip: CPU alone when present, else the memory line
    // (built after the `show_system` visibility gate below).

    // ---- battery content (None hides the block entirely)
    let battery = data.battery_pct.map(|raw| {
        let pct = raw.clamp(0, 100);
        let icon = battery_icon_for(pct, data.battery_charging);
        let t = format!("{pct}%");
        let w = measure(text, &t, FontId::Regular, CHIP_PX);
        ChipContent {
            icon,
            text: t,
            text_w: w,
        }
    });

    // ---- media content (empty shows the fallback line)
    let media_icon = if data.media.trim().is_empty() {
        UiIcon::Music
    } else {
        UiIcon::Headphones
    };
    let media_text = fallback_media(data);
    let media_w = measure(text, &media_text, FontId::Regular, CHIP_PX);
    let media = ChipContent {
        icon: media_icon,
        text: media_text,
        text_w: media_w,
    };

    // ---- task pill (active download / install progress or completion reminder)
    let primary_task = data.tasks.first();
    let task_chip = primary_task.map(|t| {
        let mut label = t.text.trim().to_string();
        if data.tasks.len() > 1 {
            label.push_str(&format!(" +{}", data.tasks.len() - 1));
        }
        let max_text_w = 228.0f32;
        let mut tw = measure(text, &label, FontId::Regular, CHIP_PX);
        if tw > max_text_w {
            label = ellipsize(text, &label, FontId::Regular, CHIP_PX, max_text_w);
            tw = measure(text, &label, FontId::Regular, CHIP_PX);
        }
        ChipContent {
            icon: if t.done { UiIcon::Check } else { UiIcon::ArrowDownUp },
            text: label,
            text_w: tw,
        }
    });
    let task_tuple_raw: Option<(&ChipContent, Option<u32>, bool)> =
        primary_task.zip(task_chip.as_ref()).map(|(t, chip)| {
            (
                chip,
                if t.done { None } else { t.percent },
                t.done,
            )
        });

    // ---- Wi-Fi / Bluetooth status chips
    let wifi_chip = if data.show_wifi {
        let raw = data.wifi_text.trim();
        let mut label = if raw.is_empty() {
            "Wi-Fi".to_string()
        } else {
            raw.to_string()
        };
        let max_w = 112.0f32;
        let mut tw = measure(text, &label, FontId::Regular, CHIP_PX);
        if tw > max_w {
            label = ellipsize(text, &label, FontId::Regular, CHIP_PX, max_w);
            tw = measure(text, &label, FontId::Regular, CHIP_PX);
        }
        Some(ChipContent {
            icon: UiIcon::Wifi,
            text: label,
            text_w: tw,
        })
    } else {
        None
    };
    let bluetooth_chip = if data.show_bluetooth {
        let raw = data.bluetooth_text.trim();
        let max_w = 64.0f32;
        let mut label = raw.to_string();
        let mut tw = measure(text, &label, FontId::Regular, CHIP_PX);
        if tw > max_w {
            label = ellipsize(text, &label, FontId::Regular, CHIP_PX, max_w);
            tw = measure(text, &label, FontId::Regular, CHIP_PX);
        }
        Some(ChipContent {
            icon: UiIcon::Bluetooth,
            text: label,
            text_w: tw,
        })
    } else {
        None
    };

    let weather_opt = if data.show_weather {
        Some((&weather_full, weather_placeholder))
    } else {
        None
    };
    let task_opt = if data.show_task { task_tuple_raw } else { None };
    let sys_full: Vec<Seg> = if data.show_system {
        sys_full
    } else {
        Vec::new()
    };
    let sys_cpu: Vec<Seg> = sys_full.first().cloned().into_iter().collect();
    let battery_opt = if data.show_battery {
        battery.as_ref()
    } else {
        None
    };
    let media_opt = if data.show_media {
        Some(&media)
    } else {
        None
    };

    let ex_full = ExtraBlocks {
        start: data.show_start,
        launchpad: data.show_launchpad,
        search: data.show_search,
        wifi: wifi_chip.as_ref(),
        bluetooth: bluetooth_chip.as_ref(),
        notify: if data.show_notifications {
            Some(data.unread_notifications)
        } else {
            None
        },
        tray: data.show_tray,
        control: data.show_control,
    };
    let ex_no_bt = ExtraBlocks {
        bluetooth: None,
        ..ex_full
    };
    let ex_no_wifi = ExtraBlocks {
        wifi: None,
        ..ex_no_bt
    };
    let ex_no_start = ExtraBlocks {
        start: false,
        ..ex_no_wifi
    };
    let ex_no_launchpad = ExtraBlocks {
        launchpad: false,
        ..ex_no_start
    };
    let ex_no_search = ExtraBlocks {
        search: false,
        ..ex_no_launchpad
    };
    let ex_no_notify = ExtraBlocks {
        notify: None,
        ..ex_no_search
    };
    let ex_min = ExtraBlocks {
        start: false,
        launchpad: false,
        search: false,
        wifi: None,
        bluetooth: None,
        notify: None,
        tray: ex_full.tray,
        control: ex_full.control,
    };
    let levels = [
        &ex_full,
        &ex_no_bt,
        &ex_no_wifi,
        &ex_no_start,
        &ex_no_launchpad,
        &ex_no_search,
        &ex_no_notify,
        &ex_min,
    ];

    // 0. Everything at full size (clock keeps its sub line when available).
    for ex in levels {
        if let Some(p) = build_plan(
            width,
            time_raw,
            date_raw,
            lunar_raw,
            weather_opt,
            task_opt,
            &sys_full,
            battery_opt,
            media_opt,
            ex,
            ClockNeed::Sub,
            text,
        ) {
            return p;
        }
    }

    // 1. Drop media first.
    for ex in levels {
        if let Some(p) = build_plan(
            width,
            time_raw,
            date_raw,
            lunar_raw,
            weather_opt,
            task_opt,
            &sys_full,
            battery_opt,
            None,
            ex,
            ClockNeed::Sub,
            text,
        ) {
            return p;
        }
    }

    // 2. Shorten the weather text progressively (ellipsis), still keeping
    //    the full system and battery pills.
    let half_limit = (width * 0.5 - EDGE_PAD - SIDE_GAP).max(0.0);
    let task_reserve = task_opt
        .map(|(c, _, _)| c.chip_w() + CHIP_GAP)
        .unwrap_or(0.0);
    let max_text_by_half =
        (half_limit - task_reserve - (CHIP_PAD * 2.0 + CHIP_ICON + ICON_GAP)).max(0.0);
    if data.show_weather && !weather_full.text.is_empty() {
        for frac in WEATHER_SHORT_FRACTIONS {
            let lim = (weather_full.text_w * frac).min(max_text_by_half);
            if lim < MIN_WEATHER_TEXT_W || lim >= weather_full.text_w - 0.5 {
                continue;
            }
            let short = ellipsize(text, &weather_full.text, FontId::Regular, CHIP_PX, lim);
            if short.is_empty() || short == weather_full.text {
                continue;
            }
            let sw = measure(text, &short, FontId::Regular, CHIP_PX);
            if sw < MIN_WEATHER_TEXT_W * 0.5 {
                continue;
            }
            let weather_short = ChipContent {
                icon: weather_icon,
                text: short,
                text_w: sw,
            };
            if let Some(p) = build_plan(
                width,
                time_raw,
                date_raw,
                lunar_raw,
                Some((&weather_short, weather_placeholder)),
                task_opt,
                &sys_full,
                battery_opt,
                None,
                &ex_min,
                ClockNeed::Sub,
                text,
            ) {
                return p;
            }
        }
    }

    // 3. Weather icon only; system still full.
    let weather_icon_only = ChipContent {
        icon: weather_icon,
        text: String::new(),
        text_w: 0.0,
    };
    let weather_icon_opt = if data.show_weather {
        Some((&weather_icon_only, weather_placeholder))
    } else {
        None
    };
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        weather_icon_opt,
        task_opt,
        &sys_full,
        battery_opt,
        None,
        &ex_min,
        ClockNeed::Sub,
        text,
    ) {
        return p;
    }

    // 4. Drop the memory detail, keeping CPU (or the memory line if CPU is
    //    absent). Still keeps the clock's sub line.
    if sys_cpu.len() < sys_full.len() {
        if let Some(p) = build_plan(
            width,
            time_raw,
            date_raw,
            lunar_raw,
            weather_icon_opt,
            task_opt,
            &sys_cpu,
            battery_opt,
            None,
            &ex_min,
            ClockNeed::Sub,
            text,
        ) {
            return p;
        }
    }

    // 5. Drop the system chip entirely; the clock may now fall back to the
    //    time alone, but it never gets truncated yet.
    let weather_off = if data.show_weather {
        Some((&weather_icon_only, weather_placeholder))
    } else {
        None
    };
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        weather_off,
        task_opt,
        &[],
        battery_opt,
        None,
        &ex_min,
        ClockNeed::FullTime,
        text,
    ) {
        return p;
    }

    // 6. Drop the weather chip too; task and battery stay as long as they fit.
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        None,
        task_opt,
        &[],
        battery_opt,
        None,
        &ex_min,
        ClockNeed::FullTime,
        text,
    ) {
        return p;
    }

    // 6b. Drop the task pill, keeping the battery.
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        None,
        None,
        &[],
        battery_opt,
        None,
        &ex_min,
        ClockNeed::FullTime,
        text,
    ) {
        return p;
    }

    // 7. Battery also hidden; only the centred clock remains.
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        None,
        None,
        &[],
        None,
        None,
        &ex_min,
        ClockNeed::FullTime,
        text,
    ) {
        return p;
    }

    // 8. Last resort: ellipsize the time itself so the clock still shows.
    if let Some(p) = build_plan(
        width,
        time_raw,
        date_raw,
        lunar_raw,
        None,
        None,
        &[],
        None,
        None,
        &ex_min,
        ClockNeed::Any,
        text,
    ) {
        return p;
    }

    hidden_plan()
}

/// Logical hit rectangles of the bar for `data` at `width`. Shared with
/// [`hit_test`] and [`paint_status_bar`] so drawing and clicks agree.
pub fn layout(data: &TopBarData, width: f32, text: &mut TextSystem) -> TopBarLayout {
    plan(data, width, text).lay
}

/// Maps a logical point `(lx, ly)` in bar space to the block under it.
pub fn hit_test(
    data: &TopBarData,
    width: f32,
    lx: f32,
    ly: f32,
    text: &mut TextSystem,
) -> TopBarHit {
    if !width.is_finite() || width <= 0.0 || !lx.is_finite() || !ly.is_finite() {
        return TopBarHit::None;
    }
    let lay = layout(data, width, text);
    let inside = |r: [f32; 4]| {
        r[2] > 0.0 && lx >= r[0] && lx < r[0] + r[2] && ly >= r[1] && ly < r[1] + r[3]
    };
    if inside(lay.start) {
        TopBarHit::Start
    } else if inside(lay.launchpad) {
        TopBarHit::Launchpad
    } else if inside(lay.search) {
        TopBarHit::Search
    } else if inside(lay.weather) {
        TopBarHit::Weather
    } else if inside(lay.task) {
        TopBarHit::Task
    } else if inside(lay.clock) {
        TopBarHit::Clock
    } else if inside(lay.system) {
        TopBarHit::System
    } else if inside(lay.wifi) {
        TopBarHit::Wifi
    } else if inside(lay.bluetooth) {
        TopBarHit::Bluetooth
    } else if inside(lay.battery) {
        TopBarHit::Battery
    } else if inside(lay.media) {
        TopBarHit::Media
    } else if inside(lay.tray) {
        TopBarHit::Tray
    } else if inside(lay.notifications) {
        TopBarHit::Notifications
    } else if inside(lay.control) {
        TopBarHit::Control
    } else {
        TopBarHit::None
    }
}

/// Material / opacity / corner customization of the top status bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusBarStyle {
    /// 0..1 — denser, more frosted body.
    pub material: f32,
    /// 0.35..1 — overall glass opacity.
    pub opacity: f32,
    /// Corner radius in logical pixels (clamped to the bar height / 2).
    pub corner: f32,
}

impl Default for StatusBarStyle {
    fn default() -> Self {
        Self {
            material: 0.0,
            opacity: 1.0,
            corner: TOPBAR_H * 0.5,
        }
    }
}

/// Paints the whole bar with the default material into `pix`.
#[cfg(test)]
pub fn paint_status_bar(
    pix: &mut Pixmap,
    data: &TopBarData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<TopBarHit>,
) {
    paint_status_bar_styled(
        pix,
        data,
        theme,
        text,
        scale,
        hover,
        &StatusBarStyle::default(),
    );
}

/// Paints the whole bar into `pix` (physical size `width*scale` ×
/// `TOPBAR_H*scale`), clearing it to transparent first, with the user's
/// material / opacity / corner settings applied.
#[allow(clippy::too_many_arguments)]
pub fn paint_status_bar_styled(
    pix: &mut Pixmap,
    data: &TopBarData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<TopBarHit>,
    style: &StatusBarStyle,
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
    let width = pix.width() as f32 / s;
    let h = pix.height() as f32 / s;
    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
    paint_background(pix, width, h, theme, xf, style);
    paint_bar_contents(pix, data, theme, text, scale, hover, style.opacity);
}

/// Paints only the top-bar UI (weather, clock, chips, control button) over a
/// glass background that the host already rendered with the shared glass
/// shader (matching the Dock and desktop widgets).
#[allow(clippy::too_many_arguments)]
pub fn paint_status_bar_over_glass(
    pix: &mut Pixmap,
    data: &TopBarData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<TopBarHit>,
    opacity: f32,
) {
    if pix.width() == 0 || pix.height() == 0 {
        return;
    }
    paint_bar_contents(pix, data, theme, text, scale, hover, opacity);
}

#[allow(clippy::too_many_arguments)]
fn paint_bar_contents(
    pix: &mut Pixmap,
    data: &TopBarData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: Option<TopBarHit>,
    opacity: f32,
) {
    let s = if scale.is_finite() && scale > 0.01 {
        scale
    } else {
        1.0
    };
    let width = pix.width() as f32 / s;
    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
    let plan = plan(data, width, text);

    paint_start(
        pix,
        &plan,
        theme,
        xf,
        hover == Some(TopBarHit::Start),
    );
    paint_launchpad(
        pix,
        &plan,
        theme,
        xf,
        hover == Some(TopBarHit::Launchpad),
    );
    paint_search(
        pix,
        &plan,
        theme,
        xf,
        hover == Some(TopBarHit::Search),
    );
    paint_weather(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Weather),
    );
    paint_task(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Task),
    );
    paint_clock(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Clock),
    );
    paint_system(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::System),
    );
    paint_wifi(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Wifi),
    );
    paint_bluetooth(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Bluetooth),
    );
    paint_battery(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Battery),
    );
    paint_media(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Media),
    );
    paint_tray(
        pix,
        &plan,
        theme,
        xf,
        hover == Some(TopBarHit::Tray),
    );
    paint_notifications(
        pix,
        &plan,
        theme,
        text,
        s,
        xf,
        hover == Some(TopBarHit::Notifications),
    );
    paint_control(
        pix,
        &plan,
        theme,
        xf,
        hover == Some(TopBarHit::Control),
    );
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity < 0.999 {
        for px in pix.data_mut().as_chunks_mut::<4>().0 {
            for c in px.iter_mut() {
                *c = (*c as f32 * opacity + 0.5).min(255.0) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

fn paint_background(
    pix: &mut Pixmap,
    width: f32,
    h: f32,
    theme: &Theme,
    xf: Transform,
    style: &StatusBarStyle,
) {
    let dark = theme.is_dark();
    let mat = style.material.clamp(0.0, 1.0);
    let op = style.opacity.clamp(0.0, 1.0);
    let radius = style.corner.clamp(4.0, h * 0.5);
    let base_a = |a: f32| ((a + (0.97 - a) * mat) * op).clamp(0.0, 1.0);

    // Base capsule: translucent deep blue-black (dark) or white-grey (light).
    // Material density blends the body toward a fuller, more frosted glass.
    let stops = if dark {
        [
            (0.0, Rgba::hex(0x28324A, 1.0).with_a(base_a(0.88))),
            (0.48, Rgba::hex(0x161E2E, 1.0).with_a(base_a(0.90))),
            (1.0, Rgba::hex(0x0A0F19, 1.0).with_a(base_a(0.93))),
        ]
    } else {
        [
            (0.0, Rgba::new(1.0, 1.0, 1.0, base_a(0.88))),
            (0.52, Rgba::hex(0xF2F5FB, 1.0).with_a(base_a(0.82))),
            (1.0, Rgba::hex(0xDCE3F0, 1.0).with_a(base_a(0.80))),
        ]
    };
    if let Some(p) = gradient_paint(0.0, 0.0, 0.0, h, &stops) {
        fill_rrect(pix, 0.0, 0.0, width, h, radius, &p, xf);
    }

    // Soft accent sheen bleeding in from the left, like the glass widgets.
    let sheen = (if dark { 0.15 } else { 0.08 }) * (1.0 - 0.35 * mat) * op;
    if width > 1.0 {
        if let Some(p) = gradient_paint(
            0.0,
            0.0,
            width * 0.6,
            0.0,
            &[
                (0.0, theme.accent.from.with_a(sheen)),
                (1.0, theme.accent.to.with_a(0.0)),
            ],
        ) {
            fill_rrect(pix, 0.0, 0.0, width, h, radius, &p, xf);
        }
    }

    // Subtle accent sheen from the right so the right-hand pills sit on a
    // gently tinted rim as well.
    if width > 1.0 {
        if let Some(p) = gradient_paint(
            width,
            0.0,
            width * 0.55,
            0.0,
            &[
                (0.0, theme.accent.to.with_a(sheen * 0.55)),
                (1.0, theme.accent.to.with_a(0.0)),
            ],
        ) {
            fill_rrect(pix, 0.0, 0.0, width, h, radius, &p, xf);
        }
    }

    // Frost layer driven by the material slider.
    if mat > 0.01 {
        let frost = if dark {
            Rgba::hex(0x34415C, 0.30 * mat * op)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.34 * mat * op)
        };
        fill_rrect(pix, 0.0, 0.0, width, h, radius, &solid_paint(frost), xf);
    }

    let inset_w = (width - 2.0).max(0.0);
    let inset_h = (h - 2.0).max(0.0);
    if inset_w > 0.0 && inset_h > 0.0 {
        let inner_r = (radius - 1.0).clamp(0.0, inset_h * 0.5);
        // Top gloss.
        if let Some(p) = gradient_paint(
            0.0,
            1.0,
            0.0,
            h * 0.55,
            &[
                (
                    0.0,
                    Rgba::new(
                        1.0,
                        1.0,
                        1.0,
                        (if dark { 0.17 } else { 0.55 }) * op,
                    ),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, inset_w, inset_h, inner_r, &p, xf);
        }
        // Bottom inner shade for volume.
        if let Some(p) = gradient_paint(
            0.0,
            h * 0.55,
            0.0,
            h - 1.0,
            &[
                (0.0, Rgba::new(0.0, 0.0, 0.0, 0.0)),
                (
                    1.0,
                    Rgba::new(
                        0.0,
                        0.0,
                        0.0,
                        (if dark { 0.24 } else { 0.055 }) * op,
                    ),
                ),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, inset_w, inset_h, inner_r, &p, xf);
        }
        // Bottom rim highlight.
        if let Some(p) = gradient_paint(
            0.0,
            h - 1.0,
            0.0,
            h - 7.0,
            &[
                (
                    0.0,
                    Rgba::new(
                        1.0,
                        1.0,
                        1.0,
                        (if dark { 0.12 } else { 0.55 }) * op,
                    ),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, inset_w, inset_h, inner_r, &p, xf);
        }
    }

    // Hairline border, 1 logical px.
    let border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.15 * op)
    } else {
        Rgba::hex(0x0B1220, 0.10 * op)
    };
    stroke_rrect(
        pix,
        0.5,
        0.5,
        (width - 1.0).max(0.0),
        (h - 1.0).max(0.0),
        (radius - 0.5).clamp(0.0, (h - 1.0).max(0.0) * 0.5),
        1.0,
        &solid_paint(border),
        xf,
    );
}

/// Paints a pill background for `r`: a subtle resting glass tint for chips, or
/// an accent-tinted highlight when hovered. The clock only uses the hover
/// variant (`resting = false`).
fn paint_chip_bg(
    pix: &mut Pixmap,
    r: [f32; 4],
    theme: &Theme,
    xf: Transform,
    hot: bool,
    resting: bool,
) {
    if r[2] <= 0.5 || r[3] <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    let accent = theme.accent.solid;
    let x = r[0] + HOVER_INSET;
    let y = r[1] + HOVER_INSET;
    let w = r[2] - HOVER_INSET * 2.0;
    let h = r[3] - HOVER_INSET * 2.0;
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let rad = h * 0.5;
    if hot {
        let fill = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.07).lerp(accent.with_a(0.26), 0.55)
        } else {
            Rgba::hex(0x17202E, 0.05).lerp(accent.with_a(0.16), 0.55)
        };
        let line = if dark {
            accent.with_a(0.46)
        } else {
            accent.with_a(0.36)
        };
        fill_rrect(pix, x, y, w, h, rad, &solid_paint(fill), xf);
        stroke_rrect(
            pix,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            h - 1.0,
            (h - 1.0) * 0.5,
            1.0,
            &solid_paint(line),
            xf,
        );
    } else if resting {
        let fill = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.055)
        } else {
            Rgba::hex(0x17202E, 0.045)
        };
        let line = if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.06)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.35)
        };
        fill_rrect(pix, x, y, w, h, rad, &solid_paint(fill), xf);
        stroke_rrect(
            pix,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            h - 1.0,
            (h - 1.0) * 0.5,
            1.0,
            &solid_paint(line),
            xf,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_chip(
    pix: &mut Pixmap,
    r: [f32; 4],
    chip: &ChipContent,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
    placeholder: bool,
) {
    let pal = &theme.pal;
    let cy = r[1] + r[3] * 0.5;
    let icon_cx = r[0] + CHIP_PAD + CHIP_ICON * 0.5;
    let icon_col = if hot {
        theme.accent.solid
    } else if placeholder {
        pal.ink2.with_a(0.82)
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    ui_icons::draw(pix, chip.icon, icon_cx, cy, CHIP_ICON, icon_col, xf);
    if chip.text.is_empty() {
        return;
    }
    let tx = r[0] + CHIP_PAD + CHIP_ICON + ICON_GAP;
    let px = CHIP_PX * s;
    let base = text.baseline_center(FontId::Regular, px, cy * s);
    let col = if hot {
        pal.ink.with_a(0.99)
    } else if placeholder {
        pal.ink2.with_a(0.88)
    } else {
        pal.ink.with_a(0.93)
    };
    text.draw_fade(pix, &chip.text, tx * s, base, FontId::Regular, px, col, 1.0);
}

fn paint_start(pix: &mut Pixmap, plan: &Plan, theme: &Theme, xf: Transform, hot: bool) {
    let r = plan.lay.start;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    // Windows Start mark: four rounded blue panes.
    let size = 6.2f32;
    let gap = 1.3f32;
    let x0 = cx - size - gap * 0.5;
    let y0 = cy - size - gap * 0.5;
    let bright = Rgba::hex(0x4DB2FF, 1.0);
    let deep = Rgba::hex(0x1678E6, 1.0);
    fill_rrect(pix, x0, y0, size, size, 1.3, &solid_paint(bright), xf);
    fill_rrect(pix, x0 + size + gap, y0, size, size, 1.3, &solid_paint(bright), xf);
    fill_rrect(pix, x0, y0 + size + gap, size, size, 1.3, &solid_paint(deep), xf);
    fill_rrect(
        pix,
        x0 + size + gap,
        y0 + size + gap,
        size,
        size,
        1.3,
        &solid_paint(deep),
        xf,
    );
}

/// Atrium-style Launchpad entry: a 2×2 grid of rounded cells.
fn paint_launchpad(pix: &mut Pixmap, plan: &Plan, theme: &Theme, xf: Transform, hot: bool) {
    let r = plan.lay.launchpad;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    ui_icons::draw(pix, UiIcon::LayoutGrid, cx, cy, CHIP_ICON, icon_col, xf);
}

fn paint_search(pix: &mut Pixmap, plan: &Plan, theme: &Theme, xf: Transform, hot: bool) {
    let r = plan.lay.search;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    ui_icons::draw(pix, UiIcon::Search, cx, cy, CHIP_ICON, icon_col, xf);
}

#[allow(clippy::too_many_arguments)]
fn paint_wifi(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.wifi;
    if r[2] <= 0.5 {
        return;
    }
    let Some(chip) = plan.wifi.as_ref() else {
        return;
    };
    paint_chip_bg(pix, r, theme, xf, hot, false);
    draw_chip(pix, r, chip, theme, text, s, xf, hot, false);
}

#[allow(clippy::too_many_arguments)]
fn paint_bluetooth(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.bluetooth;
    if r[2] <= 0.5 {
        return;
    }
    let Some(chip) = plan.bluetooth.as_ref() else {
        return;
    };
    paint_chip_bg(pix, r, theme, xf, hot, false);
    draw_chip(pix, r, chip, theme, text, s, xf, hot, false);
}

#[allow(clippy::too_many_arguments)]
fn paint_notifications(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.notifications;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    ui_icons::draw(pix, UiIcon::Bell, cx, cy, CHIP_ICON, icon_col, xf);
    if plan.notify_count > 0 {
        let label = if plan.notify_count > 99 {
            "99+".to_string()
        } else {
            plan.notify_count.to_string()
        };
        let ac = theme.accent.solid;
        let luma = 0.299 * ac.r + 0.587 * ac.g + 0.114 * ac.b;
        let txt_col = if luma > 0.62 {
            Rgba::hex(0x08211B, 1.0)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 1.0)
        };
        let bx = r[0] + r[2] - 7.5;
        let by = r[1] + 8.0;
        fill_circle(pix, bx, by, 6.4, &solid_paint(ac), xf);
        let px = 8.2 * s;
        let tw = text.width(&label, FontId::Bold, px);
        let base = text.baseline_center(FontId::Bold, px, by * s);
        text.draw_fade(pix, &label, bx * s - tw * 0.5, base, FontId::Bold, px, txt_col, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_weather(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.weather;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    draw_chip(
        pix,
        r,
        &plan.weather,
        theme,
        text,
        s,
        xf,
        hot,
        plan.weather_placeholder,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_task(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let Some(chip) = plan.task.as_ref() else {
        return;
    };
    let r = plan.lay.task;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    if !plan.task_done {
        if let Some(pct) = plan.task_percent {
            let frac = pct.min(100) as f32 / 100.0;
            let track = if theme.is_dark() {
                Rgba::new(1.0, 1.0, 1.0, 0.14)
            } else {
                Rgba::hex(0x0B1220, 0.12)
            };
            let tx0 = r[0] + 10.0;
            let tw = (r[2] - 20.0).max(0.0);
            let ty = r[1] + r[3] - 5.0;
            fill_rrect(pix, tx0, ty, tw, 2.0, 1.0, &solid_paint(track), xf);
            if frac > 0.0 {
                fill_rrect(
                    pix,
                    tx0,
                    ty,
                    tw * frac,
                    2.0,
                    1.0,
                    &solid_paint(theme.accent.solid.with_a(0.95)),
                    xf,
                );
            }
        }
    }
    let pal = &theme.pal;
    let cy = r[1] + r[3] * 0.5;
    let icon_cx = r[0] + CHIP_PAD + CHIP_ICON * 0.5;
    let icon_col = if plan.task_done {
        pal.ok
    } else if hot {
        theme.accent.solid
    } else {
        theme.accent.solid.with_a(0.92)
    };
    ui_icons::draw(pix, chip.icon, icon_cx, cy, CHIP_ICON, icon_col, xf);
    if !chip.text.is_empty() {
        let tx = r[0] + CHIP_PAD + CHIP_ICON + ICON_GAP;
        let px = CHIP_PX * s;
        let base = text.baseline_center(FontId::Regular, px, cy * s);
        let col = if hot {
            pal.ink.with_a(0.99)
        } else {
            pal.ink.with_a(0.94)
        };
        text.draw_fade(pix, &chip.text, tx * s, base, FontId::Regular, px, col, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_clock(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.clock;
    if r[2] <= 0.5 {
        return;
    }
    if hot {
        paint_chip_bg(pix, r, theme, xf, true, false);
    }
    let time = &plan.clock_time;
    let sub = &plan.clock_sub;
    if time.is_empty() && sub.is_empty() {
        return;
    }
    let pal = &theme.pal;
    let cy = r[1] + r[3] * 0.5;
    let time_px = TIME_PX * s;
    let sub_px = SUB_PX * s;
    let tw = plan.clock_time_w * s;
    let sw = plan.clock_sub_w * s;
    let gap = if !time.is_empty() && !sub.is_empty() {
        CLOCK_TIME_GAP * s
    } else {
        0.0
    };
    let total = tw + gap + sw;
    let cx = (r[0] + r[2] * 0.5) * s;
    let mut pen = cx - total * 0.5;
    let base = if !time.is_empty() {
        text.baseline_center(FontId::Bold, time_px, cy * s)
    } else {
        text.baseline_center(FontId::Regular, sub_px, cy * s)
    };
    if !time.is_empty() {
        text.draw_fade(
            pix,
            time,
            pen,
            base,
            FontId::Bold,
            time_px,
            pal.ink.with_a(0.98),
            1.0,
        );
        pen += tw + gap;
    }
    if !sub.is_empty() {
        let col = if hot {
            pal.ink.with_a(0.92)
        } else {
            pal.ink2.with_a(0.88)
        };
        text.draw_fade(pix, sub, pen, base, FontId::Regular, sub_px, col, 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_system(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.system;
    if r[2] <= 0.5 || plan.system_segs.is_empty() {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let cy = r[1] + r[3] * 0.5;
    let px = CHIP_PX * s;
    let base = text.baseline_center(FontId::Regular, px, cy * s);
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let col = if hot {
        pal.ink.with_a(0.99)
    } else {
        pal.ink.with_a(0.93)
    };
    let dot_col = pal.ink3.with_a(if theme.is_dark() { 0.55 } else { 0.42 });
    let mut x = r[0] + CHIP_PAD;
    let n = plan.system_segs.len();
    for (i, seg) in plan.system_segs.iter().enumerate() {
        ui_icons::draw(
            pix,
            seg.icon,
            x + CHIP_ICON * 0.5,
            cy,
            CHIP_ICON,
            icon_col,
            xf,
        );
        let tx = x + CHIP_ICON + ICON_GAP;
        text.draw_fade(pix, &seg.text, tx * s, base, FontId::Regular, px, col, 1.0);
        x = tx + seg.text_w;
        if i + 1 < n {
            fill_circle(pix, x + SEG_GAP * 0.5, cy, 1.3, &solid_paint(dot_col), xf);
            x += SEG_GAP;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_battery(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.battery;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    draw_chip(pix, r, &plan.battery, theme, text, s, xf, hot, false);
}

#[allow(clippy::too_many_arguments)]
fn paint_media(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.media;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    draw_chip(pix, r, &plan.media, theme, text, s, xf, hot, false);
}

/// Paints the background-apps button (system tray overflow): a neutral glass
/// pill with a centred chevron-up, matching the Control Center button.
fn paint_tray(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.tray;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    ui_icons::draw(pix, UiIcon::ChevronUp, cx, cy, CHIP_ICON, icon_col, xf);
}

/// Paints the Control Center button: a neutral glass pill with a centred
/// sliders icon and an accent-tinted hover, no text label.
fn paint_control(
    pix: &mut Pixmap,
    plan: &Plan,
    theme: &Theme,
    xf: Transform,
    hot: bool,
) {
    let r = plan.lay.control;
    if r[2] <= 0.5 {
        return;
    }
    paint_chip_bg(pix, r, theme, xf, hot, false);
    let pal = &theme.pal;
    let icon_col = if hot {
        theme.accent.solid
    } else {
        pal.ink2.lerp(pal.ink, 0.25).with_a(0.92)
    };
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    ui_icons::draw(pix, UiIcon::Sliders, cx, cy, CHIP_ICON, icon_col, xf);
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

    fn legacy_flags(mut d: TopBarData) -> TopBarData {
        d.show_weather = true;
        d.show_task = true;
        d.show_system = true;
        d.show_battery = true;
        d.show_media = true;
        d.show_tray = true;
        d.show_control = true;
        d
    }

    fn zh_data() -> TopBarData {
        legacy_flags(TopBarData {
            time: "14:32".into(),
            date: "12月21日 周日".into(),
            lunar: "冬月初二".into(),
            weather: "5°C 晴".into(),
            weather_code: 0,
            weather_day: true,
            cpu_pct: Some(19.0),
            memory_pct: Some(49.0),
            battery_pct: Some(86),
            battery_charging: false,
            media: "晴天 - 周杰伦".into(),
            english: false,
            tasks: Vec::new(),
            ..Default::default()
        })
    }

    fn en_data() -> TopBarData {
        legacy_flags(TopBarData {
            time: "14:32".into(),
            date: "Dec 21 Sun".into(),
            lunar: String::new(),
            weather: "5°C Clear".into(),
            weather_code: 1,
            weather_day: true,
            cpu_pct: Some(12.0),
            memory_pct: Some(45.0),
            battery_pct: Some(86),
            battery_charging: false,
            media: "Sunny Day - Jay".into(),
            english: true,
            tasks: Vec::new(),
            ..Default::default()
        })
    }

    const WIDTHS: [f32; 3] = [800.0, 1200.0, 1700.0];

    fn rects(l: &TopBarLayout) -> [(&'static str, [f32; 4], TopBarHit); 6] {
        [
            ("weather", l.weather, TopBarHit::Weather),
            ("clock", l.clock, TopBarHit::Clock),
            ("system", l.system, TopBarHit::System),
            ("battery", l.battery, TopBarHit::Battery),
            ("media", l.media, TopBarHit::Media),
            ("control", l.control, TopBarHit::Control),
        ]
    }

    fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
        let ax1 = a[0] + a[2];
        let bx1 = b[0] + b[2];
        a[0] < bx1 - 0.001
            && b[0] < ax1 - 0.001
            && a[1] < b[1] + b[3] - 0.001
            && b[1] < a[1] + a[3] - 0.001
    }

    fn render(
        data: &TopBarData,
        theme: &Theme,
        width: f32,
        scale: f32,
        hover: Option<TopBarHit>,
        ts: &mut TextSystem,
    ) -> Pixmap {
        let pw = (width * scale).round().max(1.0) as u32;
        let ph = (TOPBAR_H * scale).round().max(1.0) as u32;
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_status_bar(&mut pix, data, theme, ts, scale, hover);
        pix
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

    fn assert_clean_layout(l: &TopBarLayout, width: f32, label: &str) {
        let rs = rects(l);
        for (name, r, _) in rs {
            assert!(
                r.iter().all(|v| v.is_finite()),
                "{label}: {name} has non-finite rect {r:?}"
            );
            assert!(
                r[0] >= -0.01 && r[1] >= -0.01,
                "{label}: {name} out of bounds: {r:?}"
            );
            assert!(
                r[0] + r[2] <= width + 0.01,
                "{label}: {name} overflows width {width}: {r:?}"
            );
            assert!(
                r[1] + r[3] <= TOPBAR_H + 0.01,
                "{label}: {name} taller than the bar: {r:?}"
            );
            assert!(r[2] >= 0.0 && r[3] >= 0.0, "{label}: {name} negative size: {r:?}");
        }
        if l.clock[2] > 0.0 {
            let cx = l.clock[0] + l.clock[2] * 0.5;
            assert!(
                (cx - width * 0.5).abs() < 0.011,
                "{label}: clock centre {cx} != bar centre {} (width {width})",
                width * 0.5
            );
        }
        for i in 0..rs.len() {
            for j in i + 1..rs.len() {
                let (na, ra, _) = rs[i];
                let (nb, rb, _) = rs[j];
                if ra[2] > 0.0 && rb[2] > 0.0 {
                    assert!(
                        !overlaps(ra, rb),
                        "{label}: {na} {ra:?} overlaps {nb} {rb:?} at width {width}"
                    );
                }
            }
        }
    }

    #[test]
    fn layout_is_centered_bounded_and_never_overlaps() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let long = TopBarData {
            time: "23:59:59".into(),
            date: "12月21日 周日 冬至".into(),
            lunar: "冬月初二".into(),
            weather: "5°C 晴转多云伴有大风".repeat(4),
            weather_code: 95,
            weather_day: false,
            cpu_pct: Some(99.0),
            memory_pct: Some(99.0),
            battery_pct: Some(100),
            battery_charging: true,
            media: "很长的歌曲标题".repeat(20),
            english: false,
            tasks: Vec::new(),
            ..zh_data()
        };
        let no_battery = TopBarData {
            battery_pct: None,
            ..zh_data()
        };
        let cases = [zh_data(), en_data(), TopBarData::default(), long, no_battery];
        let widths = WIDTHS
            .into_iter()
            .chain([1000.0, 700.0, 540.0, 420.0, 300.0, 200.0, 120.0, 40.0]);
        for data in &cases {
            for width in widths.clone() {
                let l = layout(data, width, &mut ts);
                assert_clean_layout(&l, width, "layout_case");
            }
        }
        // At a comfortable width every block is visible and individually hit.
        let l = layout(&zh_data(), 1400.0, &mut ts);
        for (name, r, _) in rects(&l) {
            assert!(r[2] > 0.0, "expected {name} visible at 1400: {l:?}");
        }
        assert!(l.weather[0] >= EDGE_PAD - 0.01);
        assert!(l.media[0] + l.media[2] <= 1400.0 - EDGE_PAD + 0.01);
        // Right group sits to the right of the clock, weather to the left.
        assert!(l.weather[0] + l.weather[2] < l.clock[0]);
        assert!(l.clock[0] + l.clock[2] < l.system[0]);
        assert!(l.system[0] + l.system[2] < l.battery[0]);
        assert!(l.battery[0] + l.battery[2] < l.media[0]);
        assert!(l.media[0] + l.media[2] < l.control[0]);
        // Control is the rightmost block, flush to the right edge padding.
        assert!((l.control[2] - 30.0).abs() < 0.01);
        assert!((l.control[0] - (1400.0 - EDGE_PAD - 30.0)).abs() < 0.01);
        assert!((l.control[0] + l.control[2] - (1400.0 - EDGE_PAD)).abs() < 0.01);
    }

    #[test]
    fn hit_test_agrees_with_layout_and_respects_gaps() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let cases = [zh_data(), en_data(), TopBarData::default()];
        for data in &cases {
            for width in [1700.0, 1200.0, 800.0, 600.0, 480.0, 360.0, 300.0] {
                let l = layout(data, width, &mut ts);
                for (name, r, hit) in rects(&l) {
                    if r[2] <= 0.0 {
                        continue;
                    }
                    let cx = r[0] + r[2] * 0.5;
                    let cy = r[1] + r[3] * 0.5;
                    assert_eq!(
                        hit_test(data, width, cx, cy, &mut ts),
                        hit,
                        "{name} centre at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, r[0] + 0.25, cy, &mut ts),
                        hit,
                        "{name} left edge at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, r[0] + r[2] - 0.25, cy, &mut ts),
                        hit,
                        "{name} right edge at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, cx, r[1] + 0.25, &mut ts),
                        hit,
                        "{name} top edge at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, cx, r[1] + r[3] - 0.25, &mut ts),
                        hit,
                        "{name} bottom edge at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, cx, r[1] - 0.5, &mut ts),
                        TopBarHit::None,
                        "{name} leaks above its rect at width {width}"
                    );
                    assert_eq!(
                        hit_test(data, width, cx, r[1] + r[3] + 0.5, &mut ts),
                        TopBarHit::None,
                        "{name} leaks below its rect at width {width}"
                    );
                    if r[0] > 0.5 {
                        assert_ne!(
                            hit_test(data, width, r[0] - 0.5, cy, &mut ts),
                            hit,
                            "{name} leaks past its left edge at width {width}"
                        );
                    }
                    if r[0] + r[2] < width - 0.5 {
                        assert_ne!(
                            hit_test(data, width, r[0] + r[2] + 0.5, cy, &mut ts),
                            hit,
                            "{name} leaks past its right edge at width {width}"
                        );
                    }
                }
                // vertical and horizontal bounds
                assert_eq!(
                    hit_test(data, width, width * 0.5, -1.0, &mut ts),
                    TopBarHit::None
                );
                assert_eq!(
                    hit_test(data, width, width * 0.5, TOPBAR_H + 0.5, &mut ts),
                    TopBarHit::None
                );
                assert_eq!(hit_test(data, width, -2.0, TOPBAR_H * 0.5, &mut ts), TopBarHit::None);
                assert_eq!(
                    hit_test(data, width, width + 2.0, TOPBAR_H * 0.5, &mut ts),
                    TopBarHit::None
                );
                // Inside the capsule but above the chip row: no block.
                assert_eq!(
                    hit_test(data, width, width * 0.5, 1.0, &mut ts),
                    TopBarHit::None
                );
                // Dead centre always belongs to the centred clock.
                assert_eq!(
                    hit_test(data, width, width * 0.5, TOPBAR_H * 0.5, &mut ts),
                    TopBarHit::Clock
                );
            }
        }
        // Clear space between the weather chip and the clock is not clickable.
        let data = zh_data();
        for width in [1700.0, 1200.0, 800.0] {
            let l = layout(&data, width, &mut ts);
            if l.weather[2] > 0.0 && l.clock[2] > 0.0 {
                let gap = l.clock[0] - (l.weather[0] + l.weather[2]);
                if gap > 2.0 {
                    let x = l.weather[0] + l.weather[2] + gap * 0.5;
                    assert_eq!(
                        hit_test(&data, width, x, TOPBAR_H * 0.5, &mut ts),
                        TopBarHit::None
                    );
                }
            }
            if l.system[2] > 0.0 && l.clock[2] > 0.0 {
                let gap = l.system[0] - (l.clock[0] + l.clock[2]);
                if gap > 2.0 {
                    let x = l.clock[0] + l.clock[2] + gap * 0.5;
                    assert_eq!(
                        hit_test(&data, width, x, TOPBAR_H * 0.5, &mut ts),
                        TopBarHit::None
                    );
                }
            }
        }
    }

    #[test]
    fn control_button_is_rightmost_inside_bar_and_hit_test_agrees() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let cases = [zh_data(), en_data(), legacy_flags(TopBarData::default())];
        for data in &cases {
            for width in [1700.0, 1200.0, 800.0, 480.0, 360.0] {
                let l = layout(data, width, &mut ts);
                let c = l.control;
                assert!(
                    (c[2] - 30.0).abs() < 0.01 && (c[3] - 30.0).abs() < 0.01,
                    "control must be 30x30 at width {width}: {c:?}"
                );
                assert!(
                    (c[0] - (width - EDGE_PAD - 30.0)).abs() < 0.01,
                    "control must sit at the right edge at width {width}: {c:?}"
                );
                assert!(
                    c[0] >= 0.0 && c[0] + c[2] <= width - EDGE_PAD + 0.01,
                    "control must stay inside the bar at width {width}: {c:?}"
                );
                assert!(c[1] >= 0.0 && c[1] + c[3] <= TOPBAR_H + 0.01);
                // Rightmost: no other visible block extends past the control's left edge.
                for (name, r, _) in rects(&l) {
                    if name == "control" || r[2] <= 0.0 {
                        continue;
                    }
                    assert!(
                        r[0] + r[2] <= c[0] + 0.01,
                        "{name} {r:?} extends past control {c:?} at width {width}"
                    );
                    assert!(
                        !overlaps(r, c),
                        "{name} {r:?} overlaps control {c:?} at width {width}"
                    );
                }
                // Media and clock never collide with the control button.
                for (name, r) in [("media", l.media), ("clock", l.clock)] {
                    if r[2] > 0.0 {
                        assert!(
                            !overlaps(r, c),
                            "{name} {r:?} overlaps control {c:?} at width {width}"
                        );
                    }
                }
                if l.tray[2] > 0.0 {
                    let gap = c[0] - (l.tray[0] + l.tray[2]);
                    assert!(
                        (gap - CHIP_GAP).abs() < 0.01,
                        "tray/control gap {gap} != {CHIP_GAP} at width {width}"
                    );
                }
                if l.media[2] > 0.0 {
                    let next_left = if l.tray[2] > 0.0 { l.tray[0] } else { c[0] };
                    let gap = next_left - (l.media[0] + l.media[2]);
                    assert!(
                        (gap - CHIP_GAP).abs() < 0.01,
                        "media/next gap {gap} != {CHIP_GAP} at width {width}"
                    );
                }
                if l.clock[2] > 0.0 {
                    assert!(
                        l.clock[0] + l.clock[2] <= c[0] - SIDE_GAP + 0.01,
                        "clock must keep clear of control at width {width}: clock {:?} control {c:?}",
                        l.clock
                    );
                }
                // hit_test agrees across the control rect.
                let cx = c[0] + c[2] * 0.5;
                let cy = c[1] + c[3] * 0.5;
                for (x, y) in [
                    (cx, cy),
                    (c[0] + 0.25, cy),
                    (c[0] + c[2] - 0.25, cy),
                    (cx, c[1] + 0.25),
                    (cx, c[1] + c[3] - 0.25),
                ] {
                    assert_eq!(
                        hit_test(data, width, x, y, &mut ts),
                        TopBarHit::Control,
                        "control hit at ({x}, {y}) width {width}"
                    );
                }
                // Just outside the control rect is not Control.
                assert_ne!(
                    hit_test(data, width, c[0] - 0.5, cy, &mut ts),
                    TopBarHit::Control
                );
                assert_ne!(
                    hit_test(data, width, c[0] + c[2] + 0.5, cy, &mut ts),
                    TopBarHit::Control
                );
                assert_clean_layout(&l, width, "control_layout");
            }
        }
        // Too tiny to hold the button: hidden gracefully, never hit.
        for width in [200.0, 120.0, 40.0] {
            let l = layout(&zh_data(), width, &mut ts);
            assert_eq!(
                l.control[2], 0.0,
                "control hidden at width {width}: {:?}",
                l.control
            );
            let x = (width - EDGE_PAD - 15.0).max(0.0);
            assert_ne!(
                hit_test(&zh_data(), width, x, TOPBAR_H * 0.5, &mut ts),
                TopBarHit::Control
            );
            assert_clean_layout(&l, width, "control_hidden");
        }
    }

    #[test]
    fn control_hover_paints_inside_control_rect_only() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let data = zh_data();
        for dark in [true, false] {
            let th = theme(dark);
            for width in [1700.0, 800.0, 360.0] {
                let l = layout(&data, width, &mut ts);
                let r = l.control;
                assert!(r[2] > 0.0, "control visible at {width}");
                let base = render(&data, &th, width, 1.0, None, &mut ts);
                let hov = render(&data, &th, width, 1.0, Some(TopBarHit::Control), &mut ts);
                assert!(opaque_count(&hov) > 1000);
                let mut inside_diff = 0u64;
                let (mut min_x, mut max_x, mut min_y, mut max_y) =
                    (u32::MAX, 0u32, u32::MAX, 0u32);
                for y in 0..base.height() {
                    for x in 0..base.width() {
                        let (a, b) = (px(&base, x, y), px(&hov, x, y));
                        if a != b {
                            min_x = min_x.min(x);
                            max_x = max_x.max(x);
                            min_y = min_y.min(y);
                            max_y = max_y.max(y);
                            if (x as f32) >= r[0]
                                && (x as f32) < r[0] + r[2]
                                && (y as f32) >= r[1]
                                && (y as f32) < r[1] + r[3]
                            {
                                let (a, b) = (px(&base, x, y), px(&hov, x, y));
                                inside_diff += (0..4)
                                    .map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs() as u64)
                                    .sum::<u64>();
                            }
                        }
                    }
                }
                assert!(
                    inside_diff > 500,
                    "control hover did not paint inside its rect (dark={dark}, width={width})"
                );
                let tol = 2.0;
                assert!(
                    min_x as f32 >= r[0] - tol
                        && max_x as f32 <= r[0] + r[2] + tol
                        && min_y as f32 >= r[1] - tol
                        && max_y as f32 <= r[1] + r[3] + tol,
                    "control hover changed pixels outside its rect {r:?}: \
                     x {min_x}..{max_x}, y {min_y}..{max_y} (dark={dark}, width={width})"
                );
            }
        }
        // Hovering Control when it is hidden is a no-op.
        let th = theme(true);
        let base = render(&data, &th, 200.0, 1.0, None, &mut ts);
        let hov = render(&data, &th, 200.0, 1.0, Some(TopBarHit::Control), &mut ts);
        assert_eq!(pixel_diff(&base, &hov), 0);
    }

    #[test]
    fn battery_is_hidden_when_none_and_icons_follow_state() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        for width in [1700.0, 1200.0, 800.0, 600.0] {
            let with_b = layout(&zh_data(), width, &mut ts);
            assert!(with_b.battery[2] > 0.0, "battery visible at {width}");
            let bc = [
                with_b.battery[0] + with_b.battery[2] * 0.5,
                with_b.battery[1] + with_b.battery[3] * 0.5,
            ];
            assert_eq!(
                hit_test(&zh_data(), width, bc[0], bc[1], &mut ts),
                TopBarHit::Battery
            );
            let no_b = TopBarData {
                battery_pct: None,
                ..zh_data()
            };
            let l = layout(&no_b, width, &mut ts);
            assert_eq!(l.battery[2], 0.0, "battery hidden when None at {width}");
            assert_ne!(
                hit_test(&no_b, width, bc[0], bc[1], &mut ts),
                TopBarHit::Battery,
                "no battery hit when battery_pct is None at {width}"
            );
            // The rest of the right side stays bounded and non-overlapping.
            assert_clean_layout(&l, width, "no_battery");
        }
        assert_eq!(battery_icon_for(86, false), UiIcon::BatteryFull);
        assert_eq!(battery_icon_for(21, false), UiIcon::BatteryFull);
        assert_eq!(battery_icon_for(20, false), UiIcon::BatteryLow);
        assert_eq!(battery_icon_for(10, false), UiIcon::BatteryLow);
        assert_eq!(battery_icon_for(10, true), UiIcon::BatteryCharging);
        assert_eq!(battery_icon_for(86, true), UiIcon::BatteryCharging);

        assert_eq!(weather_icon_for(0, true), UiIcon::Sun);
        assert_eq!(weather_icon_for(0, false), UiIcon::Moon);
        assert_eq!(weather_icon_for(1, true), UiIcon::Sun);
        assert_eq!(weather_icon_for(2, true), UiIcon::CloudSun);
        assert_eq!(weather_icon_for(2, false), UiIcon::Cloud);
        assert_eq!(weather_icon_for(3, true), UiIcon::Cloud);
        assert_eq!(weather_icon_for(45, true), UiIcon::CloudFog);
        assert_eq!(weather_icon_for(48, false), UiIcon::CloudFog);
        assert_eq!(weather_icon_for(63, true), UiIcon::CloudRain);
        assert_eq!(weather_icon_for(81, true), UiIcon::CloudRain);
        assert_eq!(weather_icon_for(73, true), UiIcon::CloudSnow);
        assert_eq!(weather_icon_for(86, true), UiIcon::CloudSnow);
        assert_eq!(weather_icon_for(96, true), UiIcon::CloudLightning);
    }

    #[test]
    fn defaults_use_english_chinese_fallbacks_and_stay_clickable() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let zh = legacy_flags(TopBarData::default());
        assert_eq!(fallback_media(&zh), "未播放");
        let en = legacy_flags(TopBarData {
            english: true,
            ..Default::default()
        });
        assert_eq!(fallback_media(&en), "Not playing");
        let custom = TopBarData {
            media: "  歌 - 手  ".into(),
            english: true,
            ..Default::default()
        };
        assert_eq!(fallback_media(&custom), "歌 - 手");

        let mut ts = TextSystem::new();
        for (data, expected) in [(&zh, "天气"), (&en, "Weather")] {
            for width in [1700.0, 1200.0, 800.0, 600.0] {
                let l = layout(data, width, &mut ts);
                assert!(l.weather[2] > 0.0, "weather placeholder at {width}");
                assert!(l.clock[2] > 0.0, "clock region at {width}");
                assert!(l.media[2] > 0.0, "fallback media at {width}");
                assert_eq!(l.system[2], 0.0);
                assert_eq!(l.battery[2], 0.0);
                let wc = [
                    l.weather[0] + l.weather[2] * 0.5,
                    l.weather[1] + l.weather[3] * 0.5,
                ];
                assert_eq!(
                    hit_test(data, width, wc[0], wc[1], &mut ts),
                    TopBarHit::Weather
                );
                let mc = [
                    l.media[0] + l.media[2] * 0.5,
                    l.media[1] + l.media[3] * 0.5,
                ];
                assert_eq!(hit_test(data, width, mc[0], mc[1], &mut ts), TopBarHit::Media);
                assert_eq!(
                    hit_test(data, width, width * 0.5, TOPBAR_H * 0.5, &mut ts),
                    TopBarHit::Clock
                );
                let p = plan(data, width, &mut ts);
                assert!(p.weather_placeholder);
                assert_eq!(p.weather.text, expected);
                assert_eq!(p.weather.icon, UiIcon::CloudSun);
                assert_eq!(p.media.text, fallback_media(data));
            }
        }
    }

    #[test]
    fn responsive_layout_drops_media_then_shortens_weather_then_system_details() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();

        let wide = layout(&zh_data(), 1400.0, &mut ts);
        for (name, r, _) in rects(&wide) {
            assert!(r[2] > 0.0, "wide layout should show {name}: {wide:?}");
        }

        // 1) Media is the first block to go, while weather keeps its full text
        //    and system/battery stay intact.
        let mid = layout(&zh_data(), 700.0, &mut ts);
        assert_eq!(
            mid.media[2], 0.0,
            "media should be omitted at 700 with full system+battery"
        );
        assert!(mid.weather[2] > 0.0 && mid.clock[2] > 0.0);
        assert!(mid.system[2] > 0.0 && mid.battery[2] > 0.0);
        assert!(
            (mid.weather[2] - wide.weather[2]).abs() < 0.01,
            "weather keeps its full text when only media is dropped"
        );
        assert!(
            (mid.system[2] - wide.system[2]).abs() < 0.01,
            "system keeps both CPU and memory when only media is dropped"
        );

        // Oversized media is dropped before anything else.
        let long_media = TopBarData {
            media: "很长的歌曲标题".repeat(20),
            ..zh_data()
        };
        let lm = layout(&long_media, 1200.0, &mut ts);
        assert_eq!(lm.media[2], 0.0);
        assert!(lm.weather[2] > 0.0 && lm.clock[2] > 0.0);
        assert!(lm.system[2] > 0.0 && lm.battery[2] > 0.0);
        assert!((lm.system[2] - wide.system[2]).abs() < 0.01);

        // 2) A long weather line is shortened with an ellipsis while the
        //    system chip stays full and the battery stays visible.
        let long_weather = TopBarData {
            weather: "5°C 晴转多云伴有轻微雾霾和阵风".repeat(3),
            weather_code: 3,
            ..zh_data()
        };
        let wfull = layout(&long_weather, 1700.0, &mut ts);
        assert!(wfull.clock[2] > 0.0);
        let icon_only_w = CHIP_PAD * 2.0 + CHIP_ICON;
        let mut saw_shortened = false;
        for step in 0..80 {
            let width = 1400.0 - step as f32 * 10.0;
            let l = layout(&long_weather, width, &mut ts);
            assert_clean_layout(&l, width, "long_weather_sweep");
            if l.weather[2] > icon_only_w + 0.5
                && l.weather[2] < wfull.weather[2] - 0.5
                && l.system[2] > 0.0
                && l.battery[2] > 0.0
            {
                assert!(
                    (l.system[2] - wfull.system[2]).abs() < 0.01,
                    "weather shortens before system details drop (width {width})"
                );
                saw_shortened = true;
                break;
            }
        }
        assert!(
            saw_shortened,
            "expected an intermediate width with shortened weather text"
        );

        // 3) When width keeps shrinking, system details drop before weather
        //    disappears entirely, and nothing overlaps at any step.
        let mut saw_system_dropped = false;
        let mut saw_all_narrow_clean = true;
        for step in 0..130 {
            let width = 1400.0 - step as f32 * 10.0;
            let l = layout(&zh_data(), width, &mut ts);
            assert_clean_layout(&l, width, "responsive_sweep");
            if l.system[2] == 0.0 && width >= 300.0 {
                saw_system_dropped = true;
                saw_all_narrow_clean &= l.battery[2] > 0.0 || l.clock[2] > 0.0;
            }
        }
        assert!(saw_system_dropped, "system chip should drop at narrow widths");
        assert!(saw_all_narrow_clean);

        // CPU-only fallback keeps a system chip even when memory is absent.
        let cpu_only = TopBarData {
            memory_pct: None,
            ..zh_data()
        };
        let lc = layout(&cpu_only, 1400.0, &mut ts);
        assert!(lc.system[2] > 0.0);
        assert!(lc.system[2] < wide.system[2]);
        let mem_only = TopBarData {
            cpu_pct: None,
            ..zh_data()
        };
        let lm2 = layout(&mem_only, 1400.0, &mut ts);
        assert!(lm2.system[2] > 0.0);
        assert!(lm2.system[2] < wide.system[2]);
    }

    #[test]
    fn paints_bar_with_rounded_transparent_corners() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            for data in [zh_data(), en_data(), TopBarData::default()] {
                for scale in [1.0f32, 1.25, 1.5] {
                    let pix = render(&data, &th, 1200.0, scale, None, &mut ts);
                    assert_eq!(pix.width(), (1200.0 * scale).round() as u32);
                    assert_eq!(pix.height(), (TOPBAR_H * scale).round() as u32);
                    let lit = opaque_count(&pix);
                    assert!(
                        lit > 1000,
                        "bar painted too few pixels: {lit} (dark={dark}, scale={scale})"
                    );
                    let (w, h) = (pix.width(), pix.height());
                    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                        assert_eq!(
                            px(&pix, x, y)[3],
                            0,
                            "corner ({x},{y}) should be transparent at scale {scale} (dark={dark})"
                        );
                    }
                    // Centre of the capsule is nearly opaque.
                    let a = px(&pix, w / 2, h / 2)[3];
                    assert!(a > 180, "centre should be nearly opaque, got alpha {a}");
                }
            }
        }
    }

    #[test]
    fn hover_highlights_only_the_hovered_chip() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let data = zh_data();
        let width = 1700.0;
        for dark in [true, false] {
            let th = theme(dark);
            let base = render(&data, &th, width, 1.0, None, &mut ts);
            let l = layout(&data, width, &mut ts);
            for (name, r, hit) in rects(&l) {
                assert!(r[2] > 0.0, "{name} should be visible at {width}: {l:?}");
                let hov = render(&data, &th, width, 1.0, Some(hit), &mut ts);
                assert!(opaque_count(&hov) > 1000);
                let diff = pixel_diff(&base, &hov);
                assert!(
                    diff > 500,
                    "{hit:?} hover did not change pixels ({diff}, dark={dark})"
                );
                // Changed pixels stay inside the hovered block: no shared
                // giant hover across several right-hand items.
                let (mut min_x, mut max_x, mut min_y, mut max_y) =
                    (u32::MAX, 0u32, u32::MAX, 0u32);
                for y in 0..base.height() {
                    for x in 0..base.width() {
                        if px(&base, x, y) != px(&hov, x, y) {
                            min_x = min_x.min(x);
                            max_x = max_x.max(x);
                            min_y = min_y.min(y);
                            max_y = max_y.max(y);
                        }
                    }
                }
                let tol = 2.0;
                assert!(
                    min_x as f32 >= r[0] - tol
                        && max_x as f32 <= r[0] + r[2] + tol
                        && min_y as f32 >= r[1] - tol
                        && max_y as f32 <= r[1] + r[3] + tol,
                    "{hit:?} hover changed pixels outside its rect {r:?}: \
                     x {min_x}..{max_x}, y {min_y}..{max_y} (dark={dark})"
                );
            }
            // Some(TopBarHit::None) is identical to no hover.
            let none_a = render(&data, &th, width, 1.0, Some(TopBarHit::None), &mut ts);
            assert_eq!(pixel_diff(&base, &none_a), 0);
        }

        // Hovering a block omitted for space is a no-op (media at 700).
        let th = theme(true);
        let narrow = layout(&data, 700.0, &mut ts);
        assert_eq!(narrow.media[2], 0.0);
        let base_n = render(&data, &th, 700.0, 1.0, None, &mut ts);
        let hov_n = render(&data, &th, 700.0, 1.0, Some(TopBarHit::Media), &mut ts);
        assert_eq!(pixel_diff(&base_n, &hov_n), 0);

        // Hovering Battery when no battery exists is a no-op.
        let no_b = TopBarData {
            battery_pct: None,
            ..zh_data()
        };
        assert_eq!(layout(&no_b, 1700.0, &mut ts).battery[2], 0.0);
        let base_b = render(&no_b, &th, 1700.0, 1.0, None, &mut ts);
        let hov_b = render(&no_b, &th, 1700.0, 1.0, Some(TopBarHit::Battery), &mut ts);
        assert_eq!(pixel_diff(&base_b, &hov_b), 0);
    }

    #[test]
    fn renders_empty_long_and_narrow_data_without_panicking() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let th = theme(true);

        // Empty data (Chinese and English fallbacks).
        let mut empty = TopBarData::default();
        for width in [1700.0, 800.0, 360.0] {
            let pix = render(&empty, &th, width, 1.0, None, &mut ts);
            assert!(opaque_count(&pix) > 1000);
        }
        empty.english = true;
        let pix = render(&empty, &theme(false), 800.0, 1.25, Some(TopBarHit::Clock), &mut ts);
        assert!(opaque_count(&pix) > 1000);

        // Long data in every field: layout stays bounded and every hover state
        // renders without panicking.
        let long = TopBarData {
            time: "23:59:59".into(),
            date: "12月21日 周日 冬至".into(),
            lunar: "冬月初二".into(),
            weather: "5°C 晴转多云伴有大风".repeat(4),
            weather_code: 95,
            weather_day: false,
            cpu_pct: Some(100.0),
            memory_pct: Some(99.5),
            battery_pct: Some(5),
            battery_charging: true,
            media: "超长的歌曲标题".repeat(30),
            english: false,
            tasks: Vec::new(),
            ..zh_data()
        };
        for width in [1700.0, 1200.0, 800.0, 480.0, 360.0] {
            let l = layout(&long, width, &mut ts);
            assert_clean_layout(&l, width, "long_data");
            for hover in [
                None,
                Some(TopBarHit::Weather),
                Some(TopBarHit::Clock),
                Some(TopBarHit::System),
                Some(TopBarHit::Battery),
                Some(TopBarHit::Media),
                Some(TopBarHit::Control),
            ] {
                let pix = render(&long, &th, width, 1.0, hover, &mut ts);
                assert!(
                    opaque_count(&pix) > 1000,
                    "paint at width {width} hover {hover:?}"
                );
            }
        }

        // Degenerate widths never panic and stay bounded.
        for width in [0.0f32, 1.0, 20.0, 60.0, 100.0, 120.0, 180.0] {
            let l = layout(&long, width, &mut ts);
            for (name, r, _) in rects(&l) {
                assert!(
                    r.iter().all(|v| v.is_finite()),
                    "{name} non-finite at {width}: {r:?}"
                );
                assert!(
                    r[0] >= -0.01 && r[0] + r[2] <= width + 0.01,
                    "{name} {r:?} at {width}"
                );
                assert!(
                    r[1] >= -0.01 && r[1] + r[3] <= TOPBAR_H + 0.01,
                    "{name} {r:?} at {width}"
                );
            }
            let _ = hit_test(&long, width, width * 0.5, TOPBAR_H * 0.5, &mut ts);
            let _ = hit_test(&long, width, -1.0, -1.0, &mut ts);
            let _ = hit_test(&long, f32::NAN, 0.0, 0.0, &mut ts);
            let pix = render(&long, &th, width.max(1.0), 1.0, None, &mut ts);
            assert!(pix.width() >= 1 && pix.height() >= 1);
        }

        // The ellipsizer never exceeds its slot.
        let fitted = ellipsize(&mut ts, "一个非常非常长的标题", FontId::Regular, CHIP_PX, 60.0);
        assert!(ts.width(&fitted, FontId::Regular, CHIP_PX) <= 60.01);
        assert!(fitted.ends_with('…'));
        assert_eq!(
            ellipsize(&mut ts, "short", FontId::Regular, CHIP_PX, 60.0),
            "short"
        );
        assert!(ellipsize(&mut ts, "long title", FontId::Regular, CHIP_PX, 0.0).is_empty());
    }

    #[test]
    fn material_opacity_and_corner_style_change_the_painted_bar() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let th = theme(false);
        let data = zh_data();
        let w = 900u32;
        let h = TOPBAR_H as u32;
        let render_styled = |style: &StatusBarStyle, ts: &mut TextSystem| {
            let mut pix = Pixmap::new(w, h).unwrap();
            paint_status_bar_styled(&mut pix, &data, &th, ts, 1.0, None, style);
            pix
        };
        let default_pix = render_styled(&StatusBarStyle::default(), &mut ts);
        let dense = render_styled(
            &StatusBarStyle {
                material: 1.0,
                opacity: 1.0,
                corner: 21.0,
            },
            &mut ts,
        );
        let faded = render_styled(
            &StatusBarStyle {
                material: 0.0,
                opacity: 0.5,
                corner: 21.0,
            },
            &mut ts,
        );
        let square = render_styled(
            &StatusBarStyle {
                material: 0.0,
                opacity: 1.0,
                corner: 8.0,
            },
            &mut ts,
        );
        let alpha_sum = |p: &Pixmap| -> u64 {
            p.data()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u64::from(c[3]))
                .sum()
        };
        assert!(alpha_sum(&dense) > alpha_sum(&default_pix));
        assert!(alpha_sum(&faded) < alpha_sum(&default_pix) * 7 / 10);
        assert!(pixel_diff(&default_pix, &square) > 500);
        // Smaller corners fill what the capsule corner used to leave transparent.
        let corner_a = default_pix.pixel(2, 2).unwrap().alpha();
        let corner_b = square.pixel(2, 2).unwrap().alpha();
        assert!(corner_b > corner_a, "{corner_a} vs {corner_b}");
    }

    #[test]
    fn task_pill_layouts_hits_and_paints_progress_and_done() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let th = theme(false);
        let mut data = zh_data();
        data.tasks = vec![TopBarTask {
            text: "下载中 45% · Chrome".into(),
            percent: Some(45),
            done: false,
        }];
        let l = layout(&data, 1700.0, &mut ts);
        assert!(l.task[2] > 0.0, "task pill must be visible");
        assert!(!overlaps(l.weather, l.task));
        assert!(!overlaps(l.task, l.clock));
        let cx = l.task[0] + l.task[2] * 0.5;
        let cy = l.task[1] + l.task[3] * 0.5;
        assert_eq!(hit_test(&data, 1700.0, cx, cy, &mut ts), TopBarHit::Task);
        let pix = render(&data, &th, 1700.0, 1.0, Some(TopBarHit::Task), &mut ts);
        let x0 = l.task[0].floor() as u32;
        let x1 = (l.task[0] + l.task[2] - 10.0).floor() as u32;
        let y = (l.task[1] + 5.0) as u32;
        assert!((x0..x1).any(|x| px(&pix, x, y)[3] > 0), "task chip must paint");
        data.tasks = vec![TopBarTask {
            text: "下载完成 · Chrome".into(),
            percent: None,
            done: true,
        }];
        let l2 = layout(&data, 1700.0, &mut ts);
        assert!(l2.task[2] > 0.0);
        let pix2 = render(&data, &th, 1700.0, 1.0, None, &mut ts);
        assert!((x0..x1.max(x0 + 1)).any(|x| x < pix2.width() && px(&pix2, x, y)[3] > 0));
        // In a very narrow bar the task pill drops gracefully before the clock.
        let narrow = layout(&data, 260.0, &mut ts);
        assert_eq!(narrow.task[2], 0.0);
    }

    #[test]
    fn tray_items_show_hit_paint_and_can_be_hidden() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let mut d = zh_data();
        d.show_start = true;
        d.show_launchpad = true;
        d.show_search = true;
        d.show_wifi = true;
        d.wifi_text = "1703-5G".into();
        d.show_bluetooth = true;
        d.bluetooth_text = "已开".into();
        d.show_notifications = true;
        d.unread_notifications = 3;
        let width = 1700.0;
        let l = layout(&d, width, &mut ts);
        let items = [
            ("start", l.start, TopBarHit::Start),
            ("launchpad", l.launchpad, TopBarHit::Launchpad),
            ("search", l.search, TopBarHit::Search),
            ("wifi", l.wifi, TopBarHit::Wifi),
            ("bluetooth", l.bluetooth, TopBarHit::Bluetooth),
            ("notifications", l.notifications, TopBarHit::Notifications),
        ];
        for (name, r, hit) in items {
            assert!(r[2] > 0.0 && r[3] > 0.0, "{name} should be visible: {r:?}");
            let cx = r[0] + r[2] * 0.5;
            let cy = r[1] + r[3] * 0.5;
            assert_eq!(hit_test(&d, width, cx, cy, &mut ts), hit, "{name} hit");
        }
        let all = [
            l.start, l.launchpad, l.search, l.weather, l.task, l.clock, l.system, l.wifi,
            l.bluetooth, l.battery, l.media, l.tray, l.notifications, l.control,
        ];
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                if all[i][2] > 0.0 && all[j][2] > 0.0 {
                    assert!(!overlaps(all[i], all[j]), "blocks {i} and {j} overlap");
                }
            }
        }
        let th = theme(true);
        for hover in [
            TopBarHit::Start,
            TopBarHit::Launchpad,
            TopBarHit::Search,
            TopBarHit::Wifi,
            TopBarHit::Bluetooth,
            TopBarHit::Notifications,
        ] {
            let pix = render(&d, &th, width, 1.0, Some(hover), &mut ts);
            assert!(opaque_count(&pix) > 1000);
        }
        // Narrow bar never overlaps and keeps its clock centred.
        for w in [1200.0, 900.0, 700.0, 480.0] {
            let ln = layout(&d, w, &mut ts);
            assert_clean_layout(&ln, w, "tray_items_narrow");
        }
        // Each item can be switched off independently.
        d.show_start = false;
        d.show_launchpad = false;
        d.show_search = false;
        d.show_wifi = false;
        d.show_bluetooth = false;
        d.show_notifications = false;
        let l2 = layout(&d, width, &mut ts);
        assert_eq!(l2.start[2], 0.0);
        assert_eq!(l2.launchpad[2], 0.0);
        assert_eq!(l2.search[2], 0.0);
        assert_eq!(l2.wifi[2], 0.0);
        assert_eq!(l2.bluetooth[2], 0.0);
        assert_eq!(l2.notifications[2], 0.0);
    }
}
