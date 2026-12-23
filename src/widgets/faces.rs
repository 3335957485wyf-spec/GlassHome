//! What each core desktop widget draws: clock, digital clock, calendar,
//! battery, system monitor, notes, reminders, photos, bluetooth and network.
//!
//! Ported from Atrium Desktop's `widget_faces.cpp` (MIT). Faces paint only
//! the content with the measured ink palette `Pal`; the glass card itself is
//! drawn by RecycleGlass.

use windows::core::PCWSTR;
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK, LOCALE_RETURN_NUMBER};

use crate::color::Rgba;
use crate::gfx::ui_icons::UiIcon;
use crate::sys::lunar::{days_in, weekday};
use crate::sys::sysmon::{BluetoothKind, NetworkRate, NetworkSnapshot, NETWORK_POINTS};
use crate::sys::tz::{self, WTime};
use crate::widgets::canvas::{self, alpha, Canvas, Weight};
use crate::widgets::{
    CityClock, Pal, WidgetContent, WidgetHit, WidgetKind, WidgetSize, WidgetWorld, PAD, RADIUS_S, SPACE_XS,
    TYPE_BODY, TYPE_CAPTION, TYPE_FOOTNOTE, TYPE_HEADLINE, TYPE_HERO, TYPE_LARGE_TITLE, TYPE_TITLE,
};

/// Reminder list layout (content DIP).
pub const REMINDER_TOP: f32 = 42.0;
pub const REMINDER_ROW: f32 = 27.0;
pub const REMINDER_BOTTOM: f32 = 14.0;

/// Where a reminder list's top edge can scroll to.
pub fn reminder_scroll_max(content: &WidgetContent, size: WidgetSize) -> f32 {
    let content_h = (content.items.len() + 1) as f32 * REMINDER_ROW;
    let view = size.height() - REMINDER_TOP - REMINDER_BOTTOM;
    (content_h - view).max(0.0)
}

// --- Localised strings ---

fn tr<'a>(english: bool, en: &'a str, zh: &'a str) -> &'a str {
    if english {
        en
    } else {
        zh
    }
}

const WEEK_LONG_ZH: [&str; 7] = ["星期一", "星期二", "星期三", "星期四", "星期五", "星期六", "星期日"];
const WEEK_LONG_EN: [&str; 7] = [
    "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday",
];
const WEEK_SHORT_ZH: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
const WEEK_SHORT_EN: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];
const MONTHS_ZH: [&str; 12] = [
    "一月", "二月", "三月", "四月", "五月", "六月", "七月", "八月", "九月", "十月", "十一月", "十二月",
];
const MONTHS_EN: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

fn week_long(wd: i32, english: bool) -> &'static str {
    let i = wd.rem_euclid(7) as usize;
    if english {
        WEEK_LONG_EN[i]
    } else {
        WEEK_LONG_ZH[i]
    }
}

fn week_short(wd: i32, english: bool) -> &'static str {
    let i = wd.rem_euclid(7) as usize;
    if english {
        WEEK_SHORT_EN[i]
    } else {
        WEEK_SHORT_ZH[i]
    }
}

fn month_name(m: i32, english: bool) -> &'static str {
    let i = (m.clamp(1, 12) - 1) as usize;
    if english {
        MONTHS_EN[i]
    } else {
        MONTHS_ZH[i]
    }
}

// --- Colour and small helpers ---

/// Ink on an accent disc (today's date, a done reminder's check): Atrium's
/// glass `accentText` is white 98 %.
fn on_accent_ink() -> Rgba {
    Rgba::new(1.0, 1.0, 1.0, 0.98)
}

/// Atrium's theme divider: white 24 % on dark glass, black 12 % on bright glass.
fn divider(pal: &Pal) -> Rgba {
    if pal.light {
        Rgba::new(0.0, 0.0, 0.0, 0.12)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 0.24)
    }
}

const ICON_SM: f32 = 16.0;
const ICON_LG: f32 = 24.0;

/// Draws a Lucide icon of box side `side` centred in a rectangle.
#[allow(clippy::too_many_arguments)]
fn icon_in_rect(c: &mut Canvas, icon: UiIcon, x0: f32, y0: f32, x1: f32, y1: f32, side: f32, color: Rgba) {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let g = side * 0.5;
    c.icon(icon, cx - g, cy - g, cx + g, cy + g, color);
}

fn hour_minute(t: &WTime) -> String {
    format!("{}:{:02}", t.hour, t.minute)
}

fn first_weekday() -> i32 {
    // Windows' LOCALE_IFIRSTDAYOFWEEK: 0 = Monday .. 6 = Sunday.
    let mut buf = [0u16; 2];
    let n = unsafe {
        GetLocaleInfoEx(
            PCWSTR::null(),
            LOCALE_IFIRSTDAYOFWEEK | LOCALE_RETURN_NUMBER,
            Some(&mut buf),
        )
    };
    if n > 0 {
        let fd = buf[0] as u32 | ((buf[1] as u32) << 16);
        (fd % 7) as i32
    } else {
        0
    }
}

/// The time in a world city, falling back to local time when the zone is unknown.
fn clock_for(world: &WidgetWorld, city: &str) -> CityClock {
    world.city_clock(city).unwrap_or_else(|| CityClock {
        name: city.to_string(),
        time: world.now,
        when: tz::city_when(&world.now, &world.now, world.english),
    })
}

// --- Clock ---

/// An analogue face: hands as on macOS (a thin neck, then the blade), the
/// second hand in orange over the others. `numbers`: 1-12 inside the rim, else ticks.
#[allow(clippy::too_many_arguments)]
fn clock_face(
    c: &mut Canvas,
    cx: f32,
    cy: f32,
    rad: f32,
    t: &WTime,
    pal: &Pal,
    face: Rgba,
    ink: Rgba,
    numbers: bool,
    label: &str,
    label_ink: Rgba,
) {
    let deg = std::f32::consts::PI / 180.0;
    c.circle(cx, cy, rad, face);
    for h in 1..=12 {
        let a = (h as f32 * 30.0 - 90.0) * deg;
        if numbers {
            let r = rad * 0.78;
            let fs = rad * 0.21;
            let n = h.to_string();
            c.text(
                &n,
                cx + r * a.cos() - fs,
                cy + r * a.sin() - fs * 0.72,
                cx + r * a.cos() + fs,
                cy + r * a.sin() + fs * 0.72,
                fs,
                ink,
                Weight::SemiBold,
                1,
                false,
            );
        } else {
            let r0 = rad * 0.80;
            let r1 = rad * 0.92;
            let tick = alpha(ink, if h % 3 != 0 { 0.45 } else { 0.9 });
            c.capsule(
                cx + r0 * a.cos(),
                cy + r0 * a.sin(),
                cx + r1 * a.cos(),
                cy + r1 * a.sin(),
                tick,
                (rad * 0.045).max(1.0),
            );
        }
    }
    if !label.is_empty() {
        c.text(
            label,
            cx - rad,
            cy + rad * 0.26,
            cx + rad,
            cy + rad * 0.26 + rad * 0.2,
            rad * 0.15,
            label_ink,
            Weight::SemiBold,
            1,
            false,
        );
    }
    let sec = t.second as f32;
    let min = t.minute as f32 + sec / 60.0;
    let hour = (t.hour % 12) as f32 + min / 60.0;
    let hand = |c: &mut Canvas, angle: f32, length: f32, width: f32| {
        let a = (angle - 90.0) * deg;
        let neck = rad * 0.16;
        let (dx, dy) = (a.cos(), a.sin());
        c.capsule(cx, cy, cx + dx * neck, cy + dy * neck, ink, (width * 0.36).max(1.2));
        c.capsule(
            cx + dx * neck,
            cy + dy * neck,
            cx + dx * length,
            cy + dy * length,
            ink,
            width,
        );
    };
    hand(c, hour * 30.0, rad * 0.52, (rad * 0.075).max(2.5));
    hand(c, min * 6.0, rad * 0.80, (rad * 0.075).max(2.5));
    c.circle(cx, cy, (rad * 0.055).max(2.2), ink);
    let a = (sec * 6.0 - 90.0) * deg;
    c.capsule(
        cx - a.cos() * rad * 0.18,
        cy - a.sin() * rad * 0.18,
        cx + a.cos() * rad * 0.86,
        cy + a.sin() * rad * 0.86,
        pal.orange,
        (rad * 0.02).max(1.0),
    );
    c.circle(cx, cy, (rad * 0.04).max(1.8), pal.orange);
    c.circle(cx, cy, (rad * 0.016).max(0.8), face);
}

fn paint_clock(c: &mut Canvas, size: WidgetSize, content: &WidgetContent, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    if size == WidgetSize::Small {
        let label = if world.city.is_empty() { "" } else { &world.city };
        clock_face(
            c,
            fw / 2.0,
            fh / 2.0,
            fh / 2.0 - 9.0,
            &world.now,
            pal,
            pal.face,
            pal.text,
            true,
            label,
            pal.sub,
        );
        return;
    }
    // The world clock: four faces, dark where it is night.
    let col_w = (fw - 2.0 * PAD) / 4.0;
    let rad = 31.0;
    let cities = tz::widget_cities(WidgetKind::Clock, &content.cities);
    for i in 0..4 {
        let Some(name) = cities.get(i) else { break };
        let ck = clock_for(world, name);
        let night = ck.time.hour < 6 || ck.time.hour >= 18;
        let cx = PAD + col_w * (i as f32 + 0.5);
        let cy = (fh - 2.0 * rad - 42.0) / 2.0 + rad - 2.0;
        let face = if night { pal.night_face } else { pal.face };
        let ink = if night { Rgba::new(1.0, 1.0, 1.0, 0.96) } else { pal.text };
        clock_face(c, cx, cy, rad, &ck.time, pal, face, ink, false, "", ink);
        c.text(
            &ck.name,
            cx - col_w / 2.0,
            cy + rad + 8.0,
            cx + col_w / 2.0,
            cy + rad + 26.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
        c.text(
            &ck.when,
            cx - col_w / 2.0,
            cy + rad + 26.0,
            cx + col_w / 2.0,
            cy + rad + 42.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            1,
            false,
        );
    }
}

// --- Digital clock ---

/// Digits instead of hands: the time large, the day under it; the medium one
/// lists three more cities on the right.
fn paint_digital(c: &mut Canvas, size: WidgetSize, content: &WidgetContent, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let now = &world.now;
    let english = world.english;
    let wd = world.weekday.rem_euclid(7);
    let left_w = if size == WidgetSize::Small { fw - 2.0 * PAD } else { 150.0 };
    let city = if world.city.is_empty() {
        tr(english, "Local", "本地").to_string()
    } else {
        world.city.clone()
    };
    c.text(
        &city,
        PAD + 2.0,
        PAD,
        PAD + left_w,
        PAD + 18.0,
        TYPE_BODY,
        pal.sub,
        Weight::SemiBold,
        0,
        false,
    );
    // Keep one size all day. Leave one DIP for glyph placement / rounding:
    // tabular figures can still differ slightly at the exact trimming boundary.
    let fit = c.text_width("00:00", TYPE_HERO, Weight::SemiBold);
    let time_w = left_w - 1.0;
    let time_size = if fit > time_w { TYPE_HERO * time_w / fit } else { TYPE_HERO };
    c.text(
        &hour_minute(now),
        PAD,
        PAD + 22.0,
        PAD + left_w,
        PAD + 84.0,
        time_size,
        pal.text,
        Weight::SemiBold,
        1,
        false,
    );
    c.text(
        week_long(wd, english),
        PAD + 2.0,
        fh - PAD - 40.0,
        PAD + left_w,
        fh - PAD - 20.0,
        TYPE_BODY,
        pal.blue,
        Weight::SemiBold,
        0,
        false,
    );
    let date_text = if english {
        format!("{} {}", month_name(now.month, true), now.day)
    } else {
        format!("{}月{}日", now.month, now.day)
    };
    c.text(
        &date_text,
        PAD + 2.0,
        fh - PAD - 20.0,
        PAD + left_w,
        fh - PAD,
        TYPE_BODY,
        pal.text,
        Weight::Normal,
        0,
        false,
    );
    if size == WidgetSize::Small {
        return;
    }
    let x0 = PAD + left_w + 8.0;
    let row_h = (fh - 2.0 * PAD) / 3.0;
    let cities = tz::widget_cities(WidgetKind::Digital, &content.cities);
    for i in 0..3 {
        let Some(name) = cities.get(i) else { break };
        let ck = clock_for(world, name);
        let y = PAD + row_h * i as f32;
        if i > 0 {
            c.line(x0, y, fw - PAD, y, divider(pal), 1.0);
        }
        c.text(
            &ck.name,
            x0,
            y + 4.0,
            fw - PAD - 70.0,
            y + row_h / 2.0 + 2.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
        c.text(
            &ck.when,
            x0,
            y + row_h / 2.0,
            fw - PAD - 70.0,
            y + row_h - 4.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            0,
            false,
        );
        c.text(
            &hour_minute(&ck.time),
            fw - PAD - 80.0,
            y,
            fw - PAD,
            y + row_h,
            TYPE_TITLE,
            pal.text,
            Weight::SemiBold,
            2,
            false,
        );
    }
}

// --- Calendar ---

fn calendar_large_head(w: &WidgetWorld, english: bool) -> String {
    let now = &w.now;
    let lunar_today = w
        .lunar
        .as_ref()
        .map(|l| l.month_day(now.year, now.month, now.day))
        .unwrap_or_default();
    if english {
        if lunar_today.is_empty() {
            format!("{}", now.year)
        } else {
            format!("{} · {}", now.year, lunar_today)
        }
    } else if lunar_today.is_empty() {
        format!("{}年", now.year)
    } else {
        format!("{}年 · 农历{}", now.year, lunar_today)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_calendar_large_cell(
    c: &mut Canvas,
    w: &WidgetWorld,
    pal: &Pal,
    first: i32,
    lead: i32,
    d: i32,
    gx: f32,
    y: f32,
    cw: f32,
    rh: f32,
) {
    let now = &w.now;
    let cell = lead + d - 1;
    let row = cell / 7;
    let x0 = gx + (cell % 7) as f32 * cw;
    let y0 = y + row as f32 * rh;
    let cx = x0 + cw / 2.0;
    let today = d == now.day;
    let weekend = (first + cell % 7) % 7 >= 5;
    if today {
        c.fill(cx - 18.0, y0 + 1.0, cx + 18.0, y0 + rh - 1.0, RADIUS_S, pal.blue);
    }
    let ink = if today {
        on_accent_ink()
    } else if weekend {
        pal.sub
    } else {
        pal.text
    };
    // Atrium uses BOLD for today; SemiBold and Bold map to the same face here.
    c.text(
        &d.to_string(),
        x0,
        y0,
        x0 + cw,
        y0 + rh * 0.56,
        TYPE_BODY,
        ink,
        Weight::SemiBold,
        1,
        false,
    );
    let (label, festival) = w
        .lunar
        .as_ref()
        .and_then(|l| l.day_label(now.year, now.month, d))
        .map(|l| (l.text, l.festival))
        .unwrap_or_default();
    let lunar_ink = if today {
        alpha(on_accent_ink(), 0.8)
    } else if festival {
        pal.blue
    } else {
        pal.sub
    };
    c.text(
        &label,
        x0,
        y0 + rh * 0.48,
        x0 + cw,
        y0 + rh - 5.0,
        TYPE_CAPTION,
        lunar_ink,
        Weight::Normal,
        1,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_calendar_large(
    c: &mut Canvas,
    w: &WidgetWorld,
    pal: &Pal,
    first: i32,
    lead: i32,
    days: i32,
    fw: f32,
    fh: f32,
) {
    let now = &w.now;
    let english = w.english;
    c.text(
        month_name(now.month, english),
        PAD + 4.0,
        PAD,
        fw / 2.0,
        PAD + 22.0,
        TYPE_HEADLINE,
        pal.blue,
        Weight::SemiBold,
        0,
        false,
    );
    let head = calendar_large_head(w, english);
    c.text(
        &head,
        fw / 2.0 - 40.0,
        PAD,
        fw - PAD - 4.0,
        PAD + 22.0,
        TYPE_FOOTNOTE,
        pal.sub,
        Weight::Normal,
        2,
        false,
    );
    let gx = PAD;
    let gw = fw - 2.0 * PAD;
    let cw = gw / 7.0;
    let mut y = PAD + 28.0;
    for i in 0..7 {
        c.text(
            week_short((first + i) % 7, english),
            gx + i as f32 * cw,
            y,
            gx + (i + 1) as f32 * cw,
            y + 16.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::SemiBold,
            1,
            false,
        );
    }
    y += 20.0;
    let rows = (lead + days + 6) / 7;
    let rh = (fh - PAD - y) / rows.max(5) as f32;
    for d in 1..=days {
        paint_calendar_large_cell(c, w, pal, first, lead, d, gx, y, cw, rh);
    }
}

fn paint_calendar_left(c: &mut Canvas, w: &WidgetWorld, pal: &Pal, left_w: f32, fh: f32) {
    let now = &w.now;
    let english = w.english;
    let wd = weekday(now.year, now.month, now.day);
    c.text(
        week_long(wd, english),
        PAD + 2.0,
        PAD,
        PAD + left_w,
        PAD + 20.0,
        TYPE_BODY,
        pal.blue,
        Weight::SemiBold,
        0,
        false,
    );
    c.text(
        &now.day.to_string(),
        PAD,
        PAD + 16.0,
        PAD + left_w,
        PAD + 80.0,
        TYPE_HERO,
        pal.text,
        Weight::Normal,
        0,
        false,
    );
    let (label, festival) = w
        .lunar
        .as_ref()
        .and_then(|l| l.day_label(now.year, now.month, now.day))
        .map(|l| (l.text, l.festival))
        .unwrap_or_default();
    let lunar = w
        .lunar
        .as_ref()
        .map(|l| l.month_day(now.year, now.month, now.day))
        .unwrap_or_default();
    let lunar_line = if english {
        lunar.clone()
    } else if lunar.is_empty() {
        String::new()
    } else {
        format!("农历{}", lunar)
    };
    let first_line = if lunar.is_empty() {
        month_name(now.month, english).to_string()
    } else {
        lunar_line
    };
    c.text(
        &first_line,
        PAD + 2.0,
        fh - PAD - 40.0,
        PAD + left_w,
        fh - PAD - 20.0,
        TYPE_BODY,
        pal.text,
        Weight::SemiBold,
        0,
        false,
    );
    let year_month = if english {
        format!("{} {}", now.year, month_name(now.month, english))
    } else {
        format!("{}年{}", now.year, month_name(now.month, english))
    };
    if festival {
        c.text(
            &label,
            PAD + 2.0,
            fh - PAD - 20.0,
            PAD + left_w,
            fh - PAD,
            TYPE_FOOTNOTE,
            pal.blue,
            Weight::Normal,
            0,
            false,
        );
    } else {
        c.text(
            &year_month,
            PAD + 2.0,
            fh - PAD - 20.0,
            PAD + left_w,
            fh - PAD,
            TYPE_FOOTNOTE,
            pal.sub,
            Weight::Normal,
            0,
            false,
        );
    }
}

/// The month: weekday initials, the days, today in a blue disc.
#[allow(clippy::too_many_arguments)]
fn paint_calendar_compact_month(
    c: &mut Canvas,
    now: &WTime,
    english: bool,
    pal: &Pal,
    first: i32,
    lead: i32,
    days: i32,
    gx: f32,
    gw: f32,
    fh: f32,
) {
    let cw = gw / 7.0;
    c.text(
        month_name(now.month, english),
        gx + 4.0,
        PAD - 1.0,
        gx + gw,
        PAD + 17.0,
        TYPE_BODY,
        pal.blue,
        Weight::SemiBold,
        0,
        false,
    );
    let mut y = PAD + 20.0;
    for i in 0..7 {
        c.text(
            week_short((first + i) % 7, english),
            gx + i as f32 * cw,
            y,
            gx + (i + 1) as f32 * cw,
            y + 14.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::SemiBold,
            1,
            false,
        );
    }
    y += 16.0;
    let rows = (lead + days + 6) / 7;
    let rh = 17.0f32.min((fh - PAD - y) / rows as f32);
    for d in 1..=days {
        let cell = lead + d - 1;
        let row = cell / 7;
        let x0 = gx + (cell % 7) as f32 * cw;
        let y0 = y + row as f32 * rh;
        let cx = x0 + cw / 2.0;
        let cy = y0 + rh / 2.0;
        let today = d == now.day;
        if today {
            c.circle(cx, cy, rh / 2.0 + 0.5, pal.blue);
        }
        let weekend = (first + cell % 7) % 7 >= 5;
        let ink = if today {
            on_accent_ink()
        } else if weekend {
            pal.sub
        } else {
            pal.text
        };
        // MiSans centres its figures in the line box; the box centred on the
        // disc centres the digits. Bold for today maps to SemiBold here.
        c.text(
            &d.to_string(),
            x0,
            cy - rh / 2.0,
            x0 + cw,
            cy + rh / 2.0,
            TYPE_CAPTION,
            ink,
            Weight::SemiBold,
            1,
            false,
        );
    }
}

/// The day: the weekday in blue, the date large, the lunar date (a festival in
/// blue); the medium one adds the month, the large one is the month with the
/// lunar day under every date.
fn paint_calendar(c: &mut Canvas, size: WidgetSize, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let now = &world.now;
    let first = first_weekday();
    let lead = (weekday(now.year, now.month, 1) - first + 7) % 7;
    let days = days_in(now.year, now.month);
    if size == WidgetSize::Large {
        paint_calendar_large(c, world, pal, first, lead, days, fw, fh);
        return;
    }
    let left_w = if size == WidgetSize::Small { fw - 2.0 * PAD } else { 126.0 };
    paint_calendar_left(c, world, pal, left_w, fh);
    if size == WidgetSize::Small {
        return;
    }
    let gx = PAD + left_w + 6.0;
    let gw = fw - PAD - gx;
    paint_calendar_compact_month(c, now, world.english, pal, first, lead, days, gx, gw, fh);
}

// --- Battery ---

/// Batteries: a ring round the computer, the level under it.
fn paint_battery(c: &mut Canvas, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let st = &world.status;
    let cx = fw / 2.0;
    let cy = fh / 2.0 - 12.0;
    let rad = 44.0;
    if st.battery {
        let pct = st.battery_percent.clamp(0, 100);
        let level = if pct <= 20 && !st.charging { pal.red } else { pal.green };
        c.ring(pal, cx, cy, rad, pct as f32 / 100.0, level);
        icon_in_rect(c, UiIcon::Laptop, cx - 22.0, cy - 22.0, cx + 22.0, cy + 22.0, ICON_LG, pal.text);
        // The level, with a bolt before it while charging.
        let n = format!("{}%", pct);
        let tw = c.text_width(&n, TYPE_TITLE, Weight::SemiBold);
        let bolt = if st.charging { 16.0 } else { 0.0 };
        let x0 = (fw - tw - bolt) / 2.0;
        if st.charging {
            icon_in_rect(
                c,
                UiIcon::Zap,
                x0 - 2.0,
                cy + rad + 10.0,
                x0 + bolt,
                cy + rad + 36.0,
                ICON_SM,
                level,
            );
        }
        c.text(
            &n,
            x0 + bolt,
            cy + rad + 10.0,
            x0 + bolt + tw + 4.0,
            cy + rad + 36.0,
            TYPE_TITLE,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
    } else {
        c.ring(pal, cx, cy, rad, 1.0, pal.green);
        c.battery(cx - 11.0, cy - 6.0, cx + 11.0, cy + 6.0, 100, true, pal.text);
        c.text(
            tr(world.english, "Plugged in", "已接通电源"),
            0.0,
            cy + rad + 12.0,
            fw,
            cy + rad + 34.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
    }
}

// --- System monitor ---

fn gauge_colour(v: f32, pal: &Pal) -> Rgba {
    if v >= 0.9 {
        pal.red
    } else if v >= 0.7 {
        pal.orange
    } else {
        pal.green
    }
}

fn pct_text(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i32)
}

/// The processor, the memory and the system disk: bars (small) or rings
/// (medium), green, orange from 70 %, red from 90 %.
fn paint_system(c: &mut Canvas, size: WidgetSize, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let english = world.english;
    let mem = format!("{:.1} / {:.0} GB", world.memory_gb, world.memory_total_gb);
    let disk = if english {
        format!("{:.0} GB free", world.disk_free_gb)
    } else {
        format!("{:.0} GB 可用", world.disk_free_gb)
    };
    let gauges: [(&str, f32, String); 3] = [
        ("CPU", world.cpu, tr(english, "CPU", "处理器").to_string()),
        (tr(english, "Memory", "内存"), world.memory, mem),
        (tr(english, "Disk", "磁盘"), world.disk, disk),
    ];
    if size == WidgetSize::Small {
        c.text(
            tr(english, "System", "系统"),
            PAD + 2.0,
            PAD - 2.0,
            fw - PAD,
            PAD + 16.0,
            TYPE_BODY,
            pal.sub,
            Weight::SemiBold,
            0,
            false,
        );
        let row_h = (fh - 2.0 * PAD - 18.0) / 3.0;
        for (i, g) in gauges.iter().enumerate() {
            let y = PAD + 18.0 + row_h * i as f32;
            c.text(
                g.0,
                PAD + 2.0,
                y + 2.0,
                fw / 2.0,
                y + 22.0,
                TYPE_BODY,
                pal.text,
                Weight::SemiBold,
                0,
                false,
            );
            c.text(
                &pct_text(g.1),
                fw / 2.0,
                y + 2.0,
                fw - PAD - 2.0,
                y + 22.0,
                TYPE_BODY,
                pal.text,
                Weight::SemiBold,
                2,
                false,
            );
            let (tx0, ty0, tx1, ty1) = (PAD + 2.0, y + 26.0, fw - PAD - 2.0, y + 32.0);
            c.fill(tx0, ty0, tx1, ty1, 3.0, pal.track);
            let v = g.1.clamp(0.0, 1.0);
            if v > 0.01 {
                c.fill(
                    tx0,
                    ty0,
                    tx0 + ((tx1 - tx0) * v).max(6.0),
                    ty1,
                    3.0,
                    gauge_colour(v, pal),
                );
            }
        }
        return;
    }
    let col_w = (fw - 2.0 * PAD) / 3.0;
    let rad = 34.0;
    let cy = PAD + 6.0 + rad;
    for (i, g) in gauges.iter().enumerate() {
        let cx = PAD + col_w * (i as f32 + 0.5);
        let v = g.1.clamp(0.0, 1.0);
        c.ring(pal, cx, cy, rad, v, gauge_colour(v, pal));
        c.text(
            &pct_text(v),
            cx - rad,
            cy - 12.0,
            cx + rad,
            cy + 12.0,
            TYPE_HEADLINE,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
        c.text(
            g.0,
            cx - col_w / 2.0,
            cy + rad + 8.0,
            cx + col_w / 2.0,
            cy + rad + 26.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
        c.text(
            &g.2,
            cx - col_w / 2.0,
            cy + rad + 26.0,
            cx + col_w / 2.0,
            cy + rad + 42.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            1,
            false,
        );
    }
}

// --- Bluetooth ---

fn bluetooth_icon(kind: BluetoothKind) -> UiIcon {
    match kind {
        BluetoothKind::Headset => UiIcon::Headphones,
        BluetoothKind::Gamepad => UiIcon::Gamepad,
        BluetoothKind::Keyboard => UiIcon::Keyboard,
        BluetoothKind::Mouse => UiIcon::Mouse,
        BluetoothKind::Pen => UiIcon::Pen,
        BluetoothKind::Phone => UiIcon::Smartphone,
        BluetoothKind::Other => UiIcon::Bluetooth,
    }
}

/// Bluetooth devices' batteries (macOS's Batteries widget): small, four rings,
/// each the device's symbol over its level; medium, four rows of symbol, name,
/// bar and level. Red at 20 % or less.
fn paint_bluetooth(c: &mut Canvas, size: WidgetSize, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let devices = &world.bluetooth;
    let n = devices.len().min(4);
    let colour = |pct: i32| if pct <= 20 { pal.red } else { pal.green };
    if world.bluetooth_read && n == 0 {
        c.empty_state(
            pal,
            0.0,
            0.0,
            fw,
            fh,
            Some(UiIcon::Bluetooth),
            tr(world.english, "No connected devices", "无已连接设备"),
            "",
        );
        return;
    }
    if size == WidgetSize::Small {
        let cw = (fw - 2.0 * PAD) / 2.0;
        let ch = (fh - 2.0 * PAD) / 2.0;
        let rad = 21.0;
        for i in 0..4 {
            let row = i / 2;
            let cx = PAD + cw * ((i % 2) as f32 + 0.5);
            let cy = PAD + ch * row as f32 + 26.0;
            let Some(dev) = devices.get(i) else {
                c.ring(pal, cx, cy, rad, 0.0, pal.track);
                continue;
            };
            let pct = dev.percent.clamp(0, 100);
            c.ring(pal, cx, cy, rad, pct as f32 / 100.0, colour(pct));
            icon_in_rect(
                c,
                bluetooth_icon(dev.kind),
                cx - rad,
                cy - rad,
                cx + rad,
                cy + rad,
                ICON_SM,
                pal.text,
            );
            c.text(
                &format!("{}%", pct),
                cx - cw / 2.0,
                cy + rad + 4.0,
                cx + cw / 2.0,
                cy + rad + 20.0,
                TYPE_FOOTNOTE,
                pal.text,
                Weight::SemiBold,
                1,
                false,
            );
        }
        return;
    }
    let row_h = (fh - 2.0 * PAD) / 4.0;
    for (i, dev) in devices.iter().take(n).enumerate() {
        let y = PAD + row_h * i as f32;
        let mid = y + row_h / 2.0;
        let pct = dev.percent.clamp(0, 100);
        icon_in_rect(
            c,
            bluetooth_icon(dev.kind),
            PAD,
            mid - 12.0,
            PAD + 26.0,
            mid + 12.0,
            ICON_SM,
            pal.text,
        );
        c.text(
            &dev.name,
            PAD + 34.0,
            mid - 10.0,
            fw - PAD - 112.0,
            mid + 10.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
        let (tx0, ty0, tx1, ty1) = (fw - PAD - 106.0, mid - 3.0, fw - PAD - 50.0, mid + 3.0);
        c.fill(tx0, ty0, tx1, ty1, 3.0, pal.track);
        if pct > 0 {
            c.fill(
                tx0,
                ty0,
                tx0 + ((tx1 - tx0) * pct as f32 / 100.0).max(6.0),
                ty1,
                3.0,
                colour(pct),
            );
        }
        c.text(
            &format!("{}%", pct),
            fw - PAD - 46.0,
            mid - 10.0,
            fw - PAD,
            mid + 10.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            2,
            false,
        );
    }
}

// --- Network ---

/// A rate as a person reads it: "12.4" beside "MB/s". MiSans' figures are
/// tabular, so the digits keep their width and the unit does not jump about.
fn rate_parts(bps: f64) -> (String, &'static str) {
    let v = bps.max(0.0);
    if v < 1024.0 {
        (format!("{}", v.round() as i64), "B/s")
    } else if v < 1024.0 * 1024.0 {
        (format!("{:.1}", v / 1024.0), "KB/s")
    } else if v < 1024.0 * 1024.0 * 1024.0 {
        (format!("{:.1}", v / (1024.0 * 1024.0)), "MB/s")
    } else {
        (format!("{:.1}", v / (1024.0 * 1024.0 * 1024.0)), "GB/s")
    }
}

/// A count of bytes: "1.24 GB", "86.0 MB", "512 KB".
fn bytes_text(bytes: f64) -> String {
    if bytes < 1024.0 {
        format!("{} B", bytes.round() as i64)
    } else if bytes < 1024.0 * 1024.0 {
        format!("{:.0} KB", bytes / 1024.0)
    } else if bytes < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", bytes / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes / (1024.0 * 1024.0 * 1024.0))
    }
}

/// The speed the link negotiated: "1.0 Gbps", "866 Mbps"; nothing where
/// Windows does not say (a VPN).
pub fn format_network_link(mbps: f64) -> String {
    if mbps <= 0.0 {
        return String::new();
    }
    if mbps >= 1000.0 {
        format!("{:.1} Gbps", mbps / 1000.0)
    } else {
        format!("{:.0} Mbps", mbps)
    }
}

/// The top of the graph: the fastest second of the window, rounded up to 1, 2
/// or 5 times a power of ten. An idle link keeps a floor, so its few hundred
/// bytes do not fill the chart.
fn graph_top(h: &[NetworkRate]) -> f32 {
    let mut peak = 0.0f32;
    for r in h {
        peak = peak.max(r.down).max(r.up);
    }
    if peak <= 16384.0 {
        return 16384.0;
    }
    let e = 10.0f32.powf(peak.log10().floor());
    let m = peak / e;
    let mult = if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    };
    mult * e
}

/// One series of the graph: a line of capsules with the newest second on the
/// right edge, so the minute fills in from the right.
#[allow(clippy::too_many_arguments)]
fn graph_line(
    c: &mut Canvas,
    h: &[NetworkRate],
    out: bool,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    top: f32,
    ink: Rgba,
) {
    let n = h.len();
    if n < 2 {
        return;
    }
    let y = |s: &NetworkRate| {
        let v = if out { s.up } else { s.down }.clamp(0.0, top);
        b - (b - t) * v / top
    };
    let step = (r - l) / (NETWORK_POINTS as f32 - 1.0);
    let x0 = r - step * (n - 1) as f32;
    for i in 1..n {
        c.capsule(
            x0 + step * (i - 1) as f32,
            y(&h[i - 1]),
            x0 + step * i as f32,
            y(&h[i]),
            ink,
            1.6,
        );
    }
    c.circle(r, y(&h[n - 1]), 1.8, ink);
}

/// A rate: its arrow (down for what comes in), then the value at `font` with
/// the unit on the same baseline. MiSans' line box is 1.326 em and its
/// baseline 1.044 em down, so the unit is centred that much lower.
#[allow(clippy::too_many_arguments)]
fn paint_rate_line(
    c: &mut Canvas,
    text_ink: Rgba,
    sub_ink: Rgba,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    bps: f64,
    out: bool,
    font: f32,
    unit_size: f32,
    series_ink: Rgba,
) {
    let (value, unit) = rate_parts(bps);
    let aw = font * canvas::FONT_CAP * 0.7;
    c.arrow(left + aw / 2.0, (top + bottom) / 2.0, font, !out, series_ink);
    let x = left + aw + SPACE_XS;
    c.text(&value, x, top, right, bottom, font, text_ink, Weight::SemiBold, 0, false);
    let tw = c.text_width(&value, font, Weight::SemiBold);
    let shift = 0.381 * (font - unit_size);
    c.text(
        unit,
        x + tw + 4.0,
        top + shift,
        x + tw + 4.0 + unit_size * 5.0,
        bottom + shift,
        unit_size,
        sub_ink,
        Weight::SemiBold,
        0,
        false,
    );
}

/// The link's traffic: what comes in and what goes out, each with its arrow,
/// the last minute of both under them, and the adapter with the speed it
/// negotiated. The medium one adds this session's totals.
fn paint_network(c: &mut Canvas, size: WidgetSize, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let n = &world.network;
    let compact = size == WidgetSize::Small;
    let pad = PAD;
    let down = pal.blue;
    let up = pal.orange;
    c.text(
        tr(world.english, "Network", "网络"),
        pad + 1.0,
        pad - 2.0,
        fw - pad - 40.0,
        pad + 16.0,
        if compact { TYPE_FOOTNOTE } else { TYPE_BODY },
        pal.sub,
        Weight::SemiBold,
        0,
        false,
    );
    if !n.linked {
        c.empty_state(
            pal,
            0.0,
            20.0,
            fw,
            fh,
            Some(UiIcon::WifiOff),
            tr(world.english, "No network available", "无网络连接"),
            "",
        );
        return;
    }
    if !compact {
        let speed = format_network_link(n.link_mbps);
        let label = if speed.is_empty() {
            n.name.clone()
        } else {
            format!("{} · {}", n.name, speed)
        };
        c.text(
            &label,
            fw / 2.0 - 60.0,
            pad - 1.0,
            fw - pad - 1.0,
            pad + 16.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            2,
            false,
        );
    }
    if compact {
        let top = graph_top(&n.history);
        paint_rate_line(
            c, pal.text, pal.sub, pad, fw - pad, 32.0, 60.0, n.down_bps, false, TYPE_TITLE, TYPE_CAPTION, down,
        );
        paint_rate_line(
            c, pal.text, pal.sub, pad, fw - pad, 62.0, 84.0, n.up_bps, true, TYPE_HEADLINE, TYPE_CAPTION, up,
        );
        c.line(pad, 126.0, fw - pad, 126.0, pal.track, 1.0);
        graph_line(c, &n.history, false, pad, 90.0, fw - pad, 126.0, top, down);
        graph_line(c, &n.history, true, pad, 90.0, fw - pad, 126.0, top, up);
        c.text(
            &n.name,
            pad + 1.0,
            fh - pad - 14.0,
            fw - pad,
            fh - pad + 1.0,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            0,
            false,
        );
        return;
    }
    paint_network_card_body(
        c,
        n,
        [pad, 34.0, fw - pad, 154.0],
        world.english,
        pal.text,
        pal.sub,
        pal.track,
        down,
        up,
    );
}

/// The medium-card body: both rates, the minute's graph, and the session's totals.
#[allow(clippy::too_many_arguments)]
fn paint_network_card_body(
    c: &mut Canvas,
    net: &NetworkSnapshot,
    box_rect: [f32; 4],
    english: bool,
    text: Rgba,
    sub: Rgba,
    track: Rgba,
    down_ink: Rgba,
    up_ink: Rgba,
) {
    let y0 = box_rect[1];
    let top = graph_top(&net.history);
    paint_rate_line(
        c,
        text,
        sub,
        box_rect[0],
        box_rect[2],
        y0,
        y0 + 38.0,
        net.down_bps,
        false,
        TYPE_LARGE_TITLE,
        TYPE_FOOTNOTE,
        down_ink,
    );
    paint_rate_line(
        c,
        text,
        sub,
        box_rect[0],
        box_rect[2],
        y0 + 40.0,
        y0 + 62.0,
        net.up_bps,
        true,
        TYPE_TITLE,
        TYPE_CAPTION,
        up_ink,
    );
    c.line(box_rect[0], y0 + 102.0, box_rect[2], y0 + 102.0, track, 1.0);
    graph_line(c, &net.history, false, box_rect[0], y0 + 68.0, box_rect[2], y0 + 102.0, top, down_ink);
    graph_line(c, &net.history, true, box_rect[0], y0 + 68.0, box_rect[2], y0 + 102.0, top, up_ink);
    let totals = if english {
        format!(
            "Received {} · sent {}",
            bytes_text(net.down_bytes),
            bytes_text(net.up_bytes)
        )
    } else {
        format!(
            "已接收 {} · 已发送 {}",
            bytes_text(net.down_bytes),
            bytes_text(net.up_bytes)
        )
    };
    c.text(
        &totals,
        box_rect[0],
        y0 + 106.0,
        box_rect[2],
        y0 + 120.0,
        TYPE_CAPTION,
        sub,
        Weight::Normal,
        0,
        false,
    );
}

// --- Notes ---

/// A note: its title, then the text; while editing, the caret and the selection,
/// and the text scrolled up when the caret goes below the card. A pointer's
/// press or drag (`content.place`) becomes the caret here, where the text's
/// layout is.
fn paint_notes(
    c: &mut Canvas,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    fh: f32,
    hits: &mut Vec<WidgetHit>,
) {
    let english = world.english;
    let n = content;
    c.text(
        tr(english, "Notes", "备忘录"),
        PAD + 2.0,
        PAD - 2.0,
        fw - PAD,
        PAD + 18.0,
        TYPE_BODY,
        pal.orange,
        Weight::SemiBold,
        0,
        false,
    );
    let (bx0, by0, bx1, by1) = (PAD + 2.0, PAD + 24.0, fw - PAD - 2.0, fh - PAD);
    hits.push(WidgetHit::new(0.0, 0.0, fw, fh, "text"));
    let size = TYPE_BODY;
    if n.text.is_empty() && !n.editing {
        c.text(
            tr(english, "Tap to write…", "点按以书写…"),
            bx0,
            by0,
            bx1,
            by1,
            size,
            pal.faint,
            Weight::Normal,
            0,
            true,
        );
        return;
    }
    if !n.editing {
        c.text(&n.text, bx0, by0, bx1, by1, size, pal.text, Weight::Normal, 0, true);
        return;
    }
    let mut caret = c.caret(&n.text, bx0, by0, bx1, by1, size, Weight::Normal, n.caret);
    let mut scroll = (caret[3] - by1).max(0.0);
    if let Some((px, py)) = n.place {
        let at = c.text_position(&n.text, bx0, by0, bx1, size, Weight::Normal, px, py + scroll);
        if !n.place_extends {
            n.anchor = Some(at);
        } else if n.anchor.is_none() {
            n.anchor = Some(n.caret);
        }
        n.caret = at;
        n.place = None;
        caret = c.caret(&n.text, bx0, by0, bx1, by1, size, Weight::Normal, n.caret);
        scroll = (caret[3] - by1).max(0.0);
    }
    c.clip(bx0, by0, bx1, by1);
    if let Some(anchor) = n.anchor {
        if anchor != n.caret {
            let rects = c.text_range(
                &n.text,
                bx0,
                by0,
                bx1,
                size,
                Weight::Normal,
                anchor.min(n.caret),
                anchor.max(n.caret),
            );
            for r in rects {
                c.fill(
                    r[0],
                    r[1] - scroll,
                    r[2],
                    r[3] - scroll,
                    2.0,
                    alpha(pal.orange, 0.24),
                );
            }
        }
    }
    c.text(
        &n.text,
        bx0,
        by0 - scroll,
        bx1,
        by1 + scroll + 64.0,
        size,
        pal.text,
        Weight::Normal,
        0,
        true,
    );
    caret[1] -= scroll;
    caret[3] -= scroll;
    if n.caret_on {
        c.fill(caret[0], caret[1], caret[2], caret[3], 0.75, pal.orange);
    }
    c.unclip();
    hits.push(WidgetHit {
        rect: caret,
        id: "caret".to_string(),
    });
}

// --- Reminders ---

/// Clamps a hit rect vertically to the list viewport, keeping it only when visible.
fn clipped_hit(hits: &mut Vec<WidgetHit>, rect: [f32; 4], top: f32, bottom: f32, id: String) {
    let y0 = rect[1].max(top);
    let y1 = rect[3].min(bottom);
    if y1 > y0 {
        hits.push(WidgetHit {
            rect: [rect[0], y0, rect[2], y1],
            id,
        });
    }
}

/// Returns the text up to `caret` (a character index) for single-line measurement.
fn text_prefix(s: &str, caret: usize) -> String {
    s.chars().take(caret).collect()
}

/// Reminders: the title and the count still to do, then the list in their
/// original order, each with its circle; a last row adds one.
fn paint_reminders(
    c: &mut Canvas,
    content: &WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    fh: f32,
    hits: &mut Vec<WidgetHit>,
) {
    let r = content;
    let english = world.english;
    let open = r.items.iter().filter(|i| !i.done).count();
    c.text(
        tr(english, "Reminders", "提醒事项"),
        PAD + 2.0,
        PAD - 2.0,
        fw - PAD - 40.0,
        PAD + 18.0,
        TYPE_BODY,
        pal.orange,
        Weight::SemiBold,
        0,
        false,
    );
    c.text(
        &open.to_string(),
        fw - PAD - 48.0,
        PAD - 6.0,
        fw - PAD - 2.0,
        PAD + 22.0,
        TYPE_TITLE,
        pal.orange,
        Weight::SemiBold,
        2,
        false,
    );
    let bottom = fh - REMINDER_BOTTOM;
    let view = bottom - REMINDER_TOP;
    let limit = ((r.items.len() + 1) as f32 * REMINDER_ROW - view).max(0.0);
    let scroll = r.scroll.clamp(0.0, limit);
    // The checked box uses the orange accent (Atrium's `rt.accent = p.orange`).
    let mut rp = *pal;
    rp.accent = pal.orange;
    c.clip(PAD - 4.0, REMINDER_TOP, fw - PAD, bottom);
    let first = (scroll / REMINDER_ROW) as i32;
    let last = (r.items.len() as i32).min(((scroll + view) / REMINDER_ROW).ceil() as i32);
    for idx in first..last {
        let it = &r.items[idx as usize];
        let y = REMINDER_TOP + REMINDER_ROW * idx as f32 - scroll;
        let cy = y + REMINDER_ROW / 2.0;
        c.checkbox(&rp, PAD, cy - 10.0, it.done, 0.0);
        clipped_hit(
            hits,
            [PAD - 4.0, y, PAD + 22.0, y + REMINDER_ROW],
            REMINDER_TOP,
            bottom,
            format!("toggle:{}", idx),
        );
        let (tx0, ty0, tx1, ty1) = (PAD + 26.0, y, fw - PAD, y + REMINDER_ROW);
        let editing = r.editing && r.item == idx;
        let shown = if it.text.is_empty() && !editing {
            tr(english, "New Reminder", "新建提醒")
        } else {
            &it.text
        };
        let color = if it.done {
            pal.sub
        } else if it.text.is_empty() {
            pal.faint
        } else {
            pal.text
        };
        c.text(shown, tx0, ty0, tx1, ty1, TYPE_BODY, color, Weight::Normal, 0, false);
        if it.done && !it.text.is_empty() {
            let w = c.text_width(&it.text, TYPE_BODY, Weight::Normal);
            c.line(tx0, cy, tx1.min(tx0 + w), cy, pal.sub, 1.0);
        }
        if editing {
            // One line: the caret after the text up to it.
            let prefix = text_prefix(&it.text, r.caret);
            let w = c.text_width(&prefix, TYPE_BODY, Weight::Normal);
            let x = (tx0 + w).min(tx1 - 2.0);
            let caret_rect = [x, cy - 9.0, x + 1.5, cy + 9.0];
            if r.caret_on {
                c.fill(
                    caret_rect[0],
                    caret_rect[1],
                    caret_rect[2],
                    caret_rect[3],
                    0.75,
                    pal.orange,
                );
            }
            clipped_hit(hits, caret_rect, REMINDER_TOP, bottom, "caret".to_string());
        }
        clipped_hit(hits, [tx0, ty0, tx1, ty1], REMINDER_TOP, bottom, format!("item:{}", idx));
    }
    if !r.editing {
        let y = REMINDER_TOP + REMINDER_ROW * r.items.len() as f32 - scroll;
        if y < bottom {
            c.text(
                "+",
                PAD - 1.0,
                y,
                PAD + 19.0,
                y + REMINDER_ROW,
                TYPE_HEADLINE,
                pal.faint,
                Weight::Normal,
                1,
                false,
            );
            let label = if r.items.is_empty() {
                tr(english, "Tap to add a reminder", "点按以添加提醒")
            } else {
                tr(english, "New Reminder", "新建提醒")
            };
            c.text(
                label,
                PAD + 26.0,
                y,
                fw - PAD,
                y + REMINDER_ROW,
                TYPE_BODY,
                pal.faint,
                Weight::Normal,
                0,
                false,
            );
            clipped_hit(
                hits,
                [PAD - 4.0, y, fw - PAD, y + REMINDER_ROW],
                REMINDER_TOP,
                bottom,
                "add".to_string(),
            );
        }
    }
    c.unclip();
    if limit > 0.0 {
        let thumb = (view * view / (view + limit)).max(18.0);
        let y = REMINDER_TOP + (view - thumb) * scroll / limit;
        c.scrollbar(&rp, fw, y, thumb, 1.0, false, 0.0);
    }
}

// --- Photos ---

/// A photo filling the card; without one, how to choose a folder.
fn paint_photos(c: &mut Canvas, content: &WidgetContent, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    if let Some(pix) = &content.image {
        if pix.width() > 0 && pix.height() > 0 {
            c.image(pix, 0.0, 0.0, fw, fh, 1.0);
            return;
        }
    }
    c.empty_state(
        pal,
        0.0,
        0.0,
        fw,
        fh,
        Some(UiIcon::Image),
        tr(world.english, "Photos", "照片"),
        tr(world.english, "Right-click to choose a photo folder", "右键选择照片文件夹"),
    );
}

/// Paints one widget's content over the glass; clears and fills `hits` with
/// the interactive regions (content DIP).
pub fn paint_widget(
    c: &mut Canvas,
    kind: WidgetKind,
    size: WidgetSize,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    hits: &mut Vec<WidgetHit>,
) {
    let (fw, fh) = (size.width(), size.height());
    hits.clear();
    match kind {
        WidgetKind::Clock => paint_clock(c, size, content, world, pal, fw, fh),
        WidgetKind::Digital => paint_digital(c, size, content, world, pal, fw, fh),
        WidgetKind::Calendar => paint_calendar(c, size, world, pal, fw, fh),
        WidgetKind::Battery => paint_battery(c, world, pal, fw, fh),
        WidgetKind::System => paint_system(c, size, world, pal, fw, fh),
        WidgetKind::Notes => paint_notes(c, content, world, pal, fw, fh, hits),
        WidgetKind::Reminders => paint_reminders(c, content, world, pal, fw, fh, hits),
        WidgetKind::Photos => paint_photos(c, content, world, pal, fw, fh),
        WidgetKind::Bluetooth => paint_bluetooth(c, size, world, pal, fw, fh),
        WidgetKind::Network => paint_network(c, size, world, pal, fw, fh),
        WidgetKind::Weather => crate::widgets::weather_face::paint_weather(c, size, world, pal, fw, fh),
        WidgetKind::Music => crate::widgets::faces_extra::paint_music(c, size, content, world, pal, fw, fh, hits),
        WidgetKind::DeskFiles | WidgetKind::DeskApps => {
            crate::widgets::faces_extra::paint_shelf(c, kind, size, content, world, pal, fw, fh, hits)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::text::TextSystem;
    use crate::sys::lunar::ChineseCalendar;
    use crate::sys::sysmon::{BluetoothBattery, NetworkRate, NetworkSnapshot, SystemStatus};
    use tiny_skia::Pixmap;

    const CORE: [WidgetKind; 10] = [
        WidgetKind::Clock,
        WidgetKind::Digital,
        WidgetKind::Calendar,
        WidgetKind::Battery,
        WidgetKind::System,
        WidgetKind::Notes,
        WidgetKind::Reminders,
        WidgetKind::Photos,
        WidgetKind::Bluetooth,
        WidgetKind::Network,
    ];

    fn test_world() -> WidgetWorld {
        let history: Vec<NetworkRate> = (0..40)
            .map(|i| NetworkRate {
                down: 200_000.0 + i as f32 * 40_000.0,
                up: 30_000.0 + i as f32 * 5_000.0,
            })
            .collect();
        WidgetWorld {
            now: WTime::new(2026, 12, 20, 10, 24, 30),
            weekday: 6,
            english: false,
            city: "南京".to_string(),
            lunar: Some(ChineseCalendar::new()),
            status: SystemStatus {
                battery: true,
                battery_percent: 76,
                charging: false,
            },
            cpu: 0.23,
            memory: 0.58,
            disk: 0.71,
            memory_gb: 9.3,
            memory_total_gb: 16.0,
            disk_free_gb: 138.0,
            bluetooth: vec![
                BluetoothBattery {
                    name: "WH-1000XM5".to_string(),
                    kind: BluetoothKind::Headset,
                    percent: 85,
                },
                BluetoothBattery {
                    name: "MX Keys".to_string(),
                    kind: BluetoothKind::Keyboard,
                    percent: 15,
                },
            ],
            bluetooth_read: true,
            network: NetworkSnapshot {
                linked: true,
                name: "WLAN".to_string(),
                link_mbps: 866.0,
                down_bps: 12.4 * 1024.0 * 1024.0,
                up_bps: 2.1 * 1024.0 * 1024.0,
                down_bytes: 1.24e9,
                up_bytes: 8.6e7,
                history,
            },
            ..WidgetWorld::default()
        }
    }

    fn test_content(kind: WidgetKind) -> WidgetContent {
        match kind {
            WidgetKind::Notes => WidgetContent {
                text: "菜单栏试一下透明样式，晚上把截图发给林一。".to_string(),
                ..WidgetContent::default()
            },
            WidgetKind::Reminders => WidgetContent {
                items: vec![
                    crate::widgets::Reminder {
                        text: "给设计稿换背景".to_string(),
                        done: true,
                    },
                    crate::widgets::Reminder {
                        text: "准备周五的分享".to_string(),
                        done: false,
                    },
                    crate::widgets::Reminder {
                        text: "预约体检".to_string(),
                        done: false,
                    },
                    crate::widgets::Reminder {
                        text: "买咖啡豆".to_string(),
                        done: false,
                    },
                ],
                ..WidgetContent::default()
            },
            _ => WidgetContent::default(),
        }
    }

    fn has_pixels(pix: &Pixmap) -> bool {
        pix.data().iter().skip(3).step_by(4).any(|&a| a > 0)
    }

    fn paint_to_pixmap(
        ts: &mut TextSystem,
        kind: WidgetKind,
        size: WidgetSize,
        content: &mut WidgetContent,
        world: &WidgetWorld,
        pal: &Pal,
        hits: &mut Vec<WidgetHit>,
    ) -> Pixmap {
        let (fw, fh) = (size.width(), size.height());
        let pix = Pixmap::new((fw * 2.0) as u32, (fh * 2.0) as u32).expect("pixmap");
        let mut c = Canvas::new(pix, ts, 2.0);
        paint_widget(&mut c, kind, size, content, world, pal, hits);
        c.finish()
    }

    #[test]
    fn paints_every_face_at_every_supported_size() {
        let mut ts = TextSystem::new();
        for kind in CORE {
            for size in WidgetSize::ALL {
                if !kind.supports(size) {
                    continue;
                }
                for english in [false, true] {
                    let mut world = test_world();
                    world.english = english;
                    let mut content = test_content(kind);
                    // Both ink polarities: white ink on dark glass and dark ink on bright glass.
                    let pal = Pal::for_ink(if english { 0.0 } else { 1.0 });
                    let mut hits = Vec::new();
                    let out = paint_to_pixmap(&mut ts, kind, size, &mut content, &world, &pal, &mut hits);
                    assert!(
                        has_pixels(&out),
                        "{} at {:?} (english={}) painted nothing",
                        kind.id(),
                        size,
                        english
                    );
                }
            }
        }
    }

    #[test]
    fn notes_and_reminders_push_atrium_hits() {
        let mut ts = TextSystem::new();
        let world = test_world();
        let pal = Pal::for_ink(1.0);
        let size = WidgetSize::Small;

        // Notes not editing: only the whole-widget "text" hit.
        let mut content = test_content(WidgetKind::Notes);
        let mut hits = vec![WidgetHit::new(0.0, 0.0, 1.0, 1.0, "stale")];
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Notes, size, &mut content, &world, &pal, &mut hits);
        assert_eq!(hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["text"]);

        // Notes editing: the pointer's place resolves to a caret and a selection
        // during paint, consumed, and the caret rect is pushed as a hit.
        content.editing = true;
        content.caret = 0;
        content.anchor = None;
        content.place = Some((80.0, 70.0));
        content.place_extends = false;
        content.caret_on = true;
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Notes, size, &mut content, &world, &pal, &mut hits);
        assert!(content.place.is_none(), "place is consumed during paint");
        assert!(content.caret > 0, "place resolves to a caret index inside the text");
        assert_eq!(content.anchor, Some(content.caret));
        assert_eq!(hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["text", "caret"]);
        assert!(hits[1].rect[2] > hits[1].rect[0]);

        // Shift-extended placement keeps the previous anchor.
        content.place = Some((10.0, 40.0));
        content.place_extends = true;
        let old_anchor = content.anchor;
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Notes, size, &mut content, &world, &pal, &mut hits);
        assert_eq!(content.anchor, old_anchor);

        // Reminders with three items: toggle/item pairs plus the add row.
        let mut content = WidgetContent {
            items: vec![
                crate::widgets::Reminder {
                    text: "一".to_string(),
                    done: true,
                },
                crate::widgets::Reminder {
                    text: "二".to_string(),
                    done: false,
                },
                crate::widgets::Reminder {
                    text: "三".to_string(),
                    done: false,
                },
            ],
            ..WidgetContent::default()
        };
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Reminders, size, &mut content, &world, &pal, &mut hits);
        let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["toggle:0", "item:0", "toggle:1", "item:1", "toggle:2", "item:2", "add"]);

        // Editing a reminder hides the add row and pushes the caret hit after "toggle".
        content.editing = true;
        content.item = 1;
        content.caret = 1;
        content.caret_on = false;
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Reminders, size, &mut content, &world, &pal, &mut hits);
        let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        assert!(!ids.contains(&"add"), "add tile hidden while editing");
        let toggle = ids.iter().position(|&id| id == "toggle:1").expect("toggle:1");
        let caret = ids.iter().position(|&id| id == "caret").expect("caret");
        let item = ids.iter().position(|&id| id == "item:1").expect("item:1");
        assert!(toggle < caret && caret < item, "ids={ids:?}");

        // ReminderScrollMax matches the list extent.
        let max = reminder_scroll_max(&content, size);
        assert!((max - ((4.0 * REMINDER_ROW) - (160.0 - REMINDER_TOP - REMINDER_BOTTOM))).abs() < 0.001);

        // Empty bluetooth list (read) shows the empty state and no hits.
        let mut world = test_world();
        world.bluetooth.clear();
        let mut content = WidgetContent::default();
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Bluetooth, size, &mut content, &world, &pal, &mut hits);
        assert!(hits.is_empty());

        // Unlinked network shows the empty state and no hits.
        let mut world = test_world();
        world.network.linked = false;
        let _ = paint_to_pixmap(&mut ts, WidgetKind::Network, size, &mut content, &world, &pal, &mut hits);
        assert!(hits.is_empty());
    }

    #[test]
    fn formats_rates_and_bytes() {
        assert_eq!(bytes_text(512.0), "512 B");
        assert_eq!(bytes_text(86.0 * 1024.0), "86 KB");
        assert_eq!(bytes_text(512.0 * 1024.0), "512 KB");
        assert_eq!(bytes_text(86.0 * 1024.0 * 1024.0), "86.0 MB");
        assert_eq!(bytes_text(1.24 * 1024.0 * 1024.0 * 1024.0), "1.24 GB");

        assert_eq!(rate_parts(500.0), ("500".to_string(), "B/s"));
        assert_eq!(rate_parts(1024.0), ("1.0".to_string(), "KB/s"));
        assert_eq!(rate_parts(12.4 * 1024.0 * 1024.0), ("12.4".to_string(), "MB/s"));
        assert_eq!(
            rate_parts(2.0 * 1024.0 * 1024.0 * 1024.0),
            ("2.0".to_string(), "GB/s")
        );
        assert_eq!(rate_parts(-5.0), ("0".to_string(), "B/s"));

        assert_eq!(format_network_link(1000.0), "1.0 Gbps");
        assert_eq!(format_network_link(2500.0), "2.5 Gbps");
        assert_eq!(format_network_link(866.0), "866 Mbps");
        assert_eq!(format_network_link(0.0), "");
        assert_eq!(format_network_link(-1.0), "");
    }

    #[test]
    fn weekday_month_and_clock_text() {
        assert_eq!(week_long(0, false), "星期一");
        assert_eq!(week_long(6, false), "星期日");
        assert_eq!(week_long(0, true), "Monday");
        assert_eq!(week_long(6, true), "Sunday");
        assert_eq!(week_long(-1, false), "星期日"); // wraps like rem_euclid
        assert_eq!(week_short(0, false), "一");
        assert_eq!(week_short(6, false), "日");
        assert_eq!(week_short(0, true), "M");
        assert_eq!(week_short(6, true), "S");
        assert_eq!(month_name(1, false), "一月");
        assert_eq!(month_name(12, false), "十二月");
        assert_eq!(month_name(12, true), "December");
        assert_eq!(month_name(0, true), "January");
        assert_eq!(hour_minute(&WTime::new(2026, 12, 20, 9, 5, 0)), "9:05");
        assert_eq!(hour_minute(&WTime::new(2026, 12, 20, 14, 30, 0)), "14:30");
        assert_eq!(pct_text(0.234), "23%");
        assert_eq!(pct_text(0.999), "100%");
        assert_eq!(tr(false, "Today", "今天"), "今天");
        assert_eq!(tr(true, "Today", "今天"), "Today");
        let f = first_weekday();
        assert!((0..7).contains(&f), "first weekday {f} out of range");
    }

    #[test]
    fn graph_top_rounds_to_1_2_5_powers() {
        let rates = |down: f32, up: f32| vec![NetworkRate { down, up }];
        let near = |a: f32, b: f32| (a - b).abs() < 0.5;
        assert!(near(graph_top(&[]), 16384.0));
        assert!(near(graph_top(&rates(1000.0, 2000.0)), 16384.0));
        assert!(near(graph_top(&rates(20_000.0, 0.0)), 20_000.0));
        assert!(near(graph_top(&rates(0.0, 150_000.0)), 200_000.0));
        assert!(near(graph_top(&rates(400_000.0, 0.0)), 500_000.0));
        assert!(near(graph_top(&rates(700_000.0, 0.0)), 1_000_000.0));
    }

    #[test]
    fn calendar_head_handles_missing_lunar_data() {
        let mut w = test_world();
        w.lunar = None;
        assert_eq!(calendar_large_head(&w, false), "2026年");
        assert_eq!(calendar_large_head(&w, true), "2026");
        // The current ChineseCalendar stub returns no data; either way the year stays.
        w.lunar = Some(ChineseCalendar::new());
        let zh = calendar_large_head(&w, false);
        let en = calendar_large_head(&w, true);
        assert!(zh.starts_with("2026"), "{zh}");
        assert!(en.starts_with("2026"), "{en}");
    }
}
