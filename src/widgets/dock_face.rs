//! Dock-attached ("pinned") forms of the desktop widgets.
//!
//! When a desktop widget is snapped onto the dock it turns into a small glass
//! bubble floating above the dock bar: a circle for most kinds and a slightly
//! elongated capsule for the music widget. Only the content is painted here;
//! the glass body is the app's own glass with a fully rounded corner radius.

use crate::color::Rgba;
use crate::gfx::ui_icons::UiIcon;
use crate::widgets::canvas::{alpha, Canvas, Weight, TEXT_SCALE};
use crate::widgets::weather_icons::paint_weather_icon;
use crate::widgets::{Pal, WidgetContent, WidgetKind, WidgetWorld};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockShape {
    Circle,
    Capsule,
}

/// Shape of a dock-attached widget: music is a little elongated, the rest
/// are round.
pub fn shape(kind: WidgetKind) -> DockShape {
    match kind {
        WidgetKind::Music => DockShape::Capsule,
        _ => DockShape::Circle,
    }
}

/// Logical size (DIP) of a dock-attached widget bubble for a dock icon size.
pub fn dock_size(kind: WidgetKind, icon: f32) -> (f32, f32) {
    let d = (icon * 1.44).clamp(28.0, 96.0);
    match shape(kind) {
        DockShape::Circle => (d, d),
        DockShape::Capsule => (d * 1.62, d),
    }
}

/// Content stays about this far (DIP) inside the bubble's rim.
const PAD: f32 = 10.0;

const WEEK_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEK_ZH: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
const MONTH_EN: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTH_ZH: [&str; 12] = [
    "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
];

fn tr<'a>(english: bool, en: &'a str, zh: &'a str) -> &'a str {
    if english {
        en
    } else {
        zh
    }
}

/// Shrinks `size` until a single line of `s` really fits in `max_w`. Glyph
/// advances are quantised to whole pixels, so one proportional step can land
/// a hair over the box and make `Canvas::text` ellipsise; iterate instead.
fn fit(c: &mut Canvas, s: &str, size: f32, weight: Weight, max_w: f32) -> f32 {
    let mut size = size.max(1.0);
    if max_w <= 0.0 || s.is_empty() {
        return size;
    }
    for _ in 0..12 {
        let w = c.text_width(s, size, weight);
        if w <= max_w || w <= 0.0 {
            break;
        }
        let nxt = size * (max_w / w) * 0.98;
        size = if nxt >= size - 0.02 {
            size - 0.5
        } else {
            nxt
        }
        .max(1.0);
    }
    size
}

/// Centred single-line text, shrunk to fit both the width and the height of
/// its rect (keeps lines from overlapping in the small circular bubbles).
#[allow(clippy::too_many_arguments)]
fn centered(c: &mut Canvas, s: &str, x0: f32, y0: f32, x1: f32, y1: f32, size: f32, color: Rgba, weight: Weight) {
    let rect_h = (y1 - y0).max(1.0);
    let max_h_size = rect_h / (TEXT_SCALE * 0.78);
    let size = size.min(max_h_size);
    let size = fit(c, s, size, weight, x1 - x0);
    c.text(s, x0, y0, x1, y1, size, color, weight, 1, false);
}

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

/// Drops a trailing ".0" so "3.0" reads "3" but "1.2" stays "1.2".
fn compact(n: f64) -> String {
    let s = if n < 100.0 {
        format!("{:.1}", n)
    } else {
        format!("{:.0}", n)
    };
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// A transfer rate as a compact label: "512B", "3K", "1.2M", "12M".
fn compact_rate(bps: f64) -> String {
    const K: f64 = 1024.0;
    let v = bps.max(0.0);
    if v < K {
        format!("{}B", v.round() as i64)
    } else if v < K * K {
        format!("{}K", compact(v / K))
    } else if v < K * K * K {
        format!("{}M", compact(v / (K * K)))
    } else {
        format!("{}G", compact(v / (K * K * K)))
    }
}

/// A small up or down arrow centred on `(cx, cy)`, `s` DIP across.
fn arrow(c: &mut Canvas, cx: f32, cy: f32, s: f32, up: bool, color: Rgba) {
    let dir = if up { -1.0 } else { 1.0 };
    let w = (s * 0.17).max(1.2);
    let tip = cy + dir * s * 0.46;
    let tail = cy - dir * s * 0.46;
    let back = tip - dir * s * 0.36;
    let side = s * 0.34;
    c.capsule(cx, tail, cx, tip, color, w);
    c.capsule(cx, tip, cx - side, back, color, w);
    c.capsule(cx, tip, cx + side, back, color, w);
}

/// Collapses whitespace/newlines for a one-block preview.
fn snippet(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// --- Per-kind mini faces (all centred on the bubble) ---

fn paint_clock(c: &mut Canvas, cx: f32, cy: f32, h: f32, world: &WidgetWorld, pal: &Pal) {
    let rad = (h * 0.5 - PAD).max(4.0);
    let deg = std::f32::consts::PI / 180.0;
    c.circle(cx, cy, rad, pal.face);
    c.arc(cx, cy, rad, 0.0, 360.0, alpha(pal.sub, 0.35), (h * 0.025).max(1.0));
    for i in 0..12 {
        let a = (i as f32 * 30.0 - 90.0) * deg;
        let major = i % 3 == 0;
        let r0 = rad * if major { 0.74 } else { 0.80 };
        let r1 = rad * 0.90;
        let col = if major { alpha(pal.text, 0.9) } else { alpha(pal.sub, 0.55) };
        let wd = (rad * if major { 0.085 } else { 0.055 }).max(1.0);
        c.capsule(
            cx + r0 * a.cos(),
            cy + r0 * a.sin(),
            cx + r1 * a.cos(),
            cy + r1 * a.sin(),
            col,
            wd,
        );
    }
    let t = &world.now;
    let sec = t.second as f32;
    let min = t.minute as f32 + sec / 60.0;
    let hour = t.hour.rem_euclid(12) as f32 + min / 60.0;
    let hand = |c: &mut Canvas, angle: f32, len: f32, width: f32| {
        let a = (angle - 90.0) * deg;
        let (dx, dy) = (a.cos(), a.sin());
        let back = rad * 0.12;
        c.capsule(cx - dx * back, cy - dy * back, cx + dx * len, cy + dy * len, pal.text, width);
    };
    hand(c, hour * 30.0, rad * 0.50, (rad * 0.13).max(2.0));
    hand(c, min * 6.0, rad * 0.74, (rad * 0.10).max(1.6));
    let a = (sec * 6.0 - 90.0) * deg;
    c.capsule(
        cx - a.cos() * rad * 0.18,
        cy - a.sin() * rad * 0.18,
        cx + a.cos() * rad * 0.82,
        cy + a.sin() * rad * 0.82,
        pal.accent,
        (rad * 0.055).max(1.0),
    );
    c.circle(cx, cy, (rad * 0.10).max(2.0), pal.text);
}

fn paint_digital(c: &mut Canvas, w: f32, h: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let t = &world.now;
    let hm = format!("{:02}:{:02}", t.hour, t.minute);
    centered(
        c,
        &hm,
        PAD,
        cy - h * 0.34,
        w - PAD,
        cy + h * 0.06,
        h * 0.36,
        pal.text,
        Weight::Bold,
    );
    let sec = format!(":{:02}", t.second);
    centered(
        c,
        &sec,
        PAD,
        cy + h * 0.10,
        w - PAD,
        cy + h * 0.26,
        h * 0.145,
        pal.sub,
        Weight::SemiBold,
    );
}

fn paint_calendar(c: &mut Canvas, w: f32, h: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let now = &world.now;
    let english = world.english;
    let wd = world.weekday.rem_euclid(7) as usize;
    let week = if english { WEEK_EN[wd] } else { WEEK_ZH[wd] };
    centered(
        c,
        week,
        PAD,
        cy - h * 0.36,
        w - PAD,
        cy - h * 0.21,
        h * 0.135,
        pal.blue,
        Weight::SemiBold,
    );
    let day = now.day.to_string();
    centered(
        c,
        &day,
        PAD,
        cy - h * 0.22,
        w - PAD,
        cy + h * 0.18,
        h * 0.44,
        pal.text,
        Weight::Bold,
    );
    let mi = (now.month.clamp(1, 12) - 1) as usize;
    let month = if english { MONTH_EN[mi] } else { MONTH_ZH[mi] };
    centered(
        c,
        month,
        PAD,
        cy + h * 0.21,
        w - PAD,
        cy + h * 0.34,
        h * 0.125,
        pal.sub,
        Weight::Normal,
    );
}

fn paint_battery(c: &mut Canvas, cx: f32, cy: f32, h: f32, world: &WidgetWorld, pal: &Pal) {
    let st = &world.status;
    let rad = ((h * 0.5 - PAD) / 1.12).max(4.0);
    if st.battery {
        let pct = st.battery_percent.clamp(0, 100);
        let level = if pct <= 20 && !st.charging {
            pal.red
        } else {
            pal.green
        };
        c.ring(pal, cx, cy, rad, pct as f32 / 100.0, level);
        let s = format!("{}%", pct);
        let size = fit(c, &s, rad * 0.68, Weight::SemiBold, rad * 1.45);
        c.text(
            &s,
            cx - rad,
            cy - h * 0.22,
            cx + rad,
            cy + h * 0.22,
            size,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
    } else {
        c.ring(pal, cx, cy, rad, 1.0, pal.green);
        let bw = rad * 1.0;
        let bh = rad * 0.62;
        c.battery(
            cx - bw * 0.5,
            cy - bh * 0.5,
            cx + bw * 0.5,
            cy + bh * 0.5,
            100,
            true,
            pal.text,
        );
    }
}

fn paint_system(c: &mut Canvas, w: f32, h: f32, cx: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let cpu = world.cpu.clamp(0.0, 1.0);
    let mem = world.memory.clamp(0.0, 1.0);
    centered(c, "CPU", PAD, cy - h * 0.37, w - PAD, cy - h * 0.21, h * 0.13, pal.sub, Weight::SemiBold);
    let cpu_s = pct_text(cpu);
    centered(c, &cpu_s, PAD, cy - h * 0.23, w - PAD, cy + h * 0.11, h * 0.36, pal.text, Weight::Bold);
    let bw = h * 0.46;
    let (bx0, bx1) = (cx - bw * 0.5, cx + bw * 0.5);
    let (by0, by1) = (cy + h * 0.15, cy + h * 0.15 + (h * 0.055).max(2.5));
    c.fill(bx0, by0, bx1, by1, (by1 - by0) * 0.5, pal.track);
    if cpu > 0.001 {
        let x = (bx0 + (bx1 - bx0) * cpu).max(bx0 + (by1 - by0));
        c.fill(bx0, by0, x, by1, (by1 - by0) * 0.5, gauge_colour(cpu, pal));
    }
    let mem_s = format!("RAM {}", pct_text(mem));
    centered(c, &mem_s, PAD, cy + h * 0.22, w - PAD, cy + h * 0.35, h * 0.115, pal.sub, Weight::Normal);
}

#[allow(clippy::too_many_arguments)]
fn paint_notes(
    c: &mut Canvas,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
    content: &WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
) {
    let isz = h * 0.24;
    c.icon(
        UiIcon::StickyNote,
        cx - isz * 0.5,
        cy - h * 0.34,
        cx + isz * 0.5,
        cy - h * 0.34 + isz,
        pal.orange,
    );
    let body = snippet(&content.text);
    if body.is_empty() {
        centered(
            c,
            tr(world.english, "Notes", "备忘录"),
            PAD,
            cy - h * 0.06,
            w - PAD,
            cy + h * 0.34,
            h * 0.155,
            pal.sub,
            Weight::SemiBold,
        );
        return;
    }
    c.text(
        &body,
        PAD,
        cy - h * 0.045,
        w - PAD,
        cy + h * 0.33,
        h * 0.135,
        pal.text,
        Weight::Normal,
        1,
        true,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_reminders(
    c: &mut Canvas,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
    content: &WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
) {
    let open = content.items.iter().filter(|i| !i.done).count();
    let box_s = h * 0.20;
    let bx0 = cx - box_s * 0.5;
    let by0 = cy - h * 0.35;
    c.fill(bx0, by0, bx0 + box_s, by0 + box_s, box_s * 0.28, pal.accent);
    let g = box_s * 0.34;
    c.icon(UiIcon::Check, cx - g, by0 + box_s * 0.5 - g, cx + g, by0 + box_s * 0.5 + g, pal.on_accent);
    let n = open.to_string();
    centered(c, &n, PAD, cy - h * 0.15, w - PAD, cy + h * 0.20, h * 0.40, pal.text, Weight::Bold);
    centered(
        c,
        tr(world.english, "to do", "待办"),
        PAD,
        cy + h * 0.22,
        w - PAD,
        cy + h * 0.36,
        h * 0.115,
        pal.sub,
        Weight::Normal,
    );
}

fn paint_photos(c: &mut Canvas, h: f32, cx: f32, cy: f32, content: &WidgetContent, pal: &Pal) {
    let d = (h - 2.0 * PAD).max(4.0);
    let (x0, y0) = (cx - d * 0.5, cy - d * 0.5);
    if let Some(pix) = &content.image {
        if pix.width() > 0 && pix.height() > 0 {
            c.image_circle(pix, x0, y0, x0 + d, y0 + d);
            return;
        }
    }
    c.gradient(
        x0,
        y0,
        x0 + d,
        y0 + d,
        d * 0.5,
        &[(0.0, pal.accent.with_a(0.42)), (1.0, pal.accent.with_a(0.16))],
        true,
    );
    let g = d * 0.24;
    c.icon(UiIcon::Image, cx - g, cy - g, cx + g, cy + g, pal.text);
}

fn paint_weather(c: &mut Canvas, w: f32, h: f32, cx: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let wx = &world.weather;
    if wx.ok {
        paint_weather_icon(c, wx.code, wx.day, cx, cy - h * 0.20, h * 0.30, 0, !pal.icon_light);
        let t = format!("{}°", wx.temp.round() as i32);
        centered(c, &t, PAD, cy - h * 0.05, w - PAD, cy + h * 0.31, h * 0.34, pal.text, Weight::SemiBold);
    } else {
        let g = h * 0.13;
        c.icon(
            UiIcon::SunMoon,
            cx - g,
            cy - h * 0.31,
            cx + g,
            cy - h * 0.31 + 2.0 * g,
            pal.faint,
        );
        centered(c, "--°", PAD, cy - h * 0.05, w - PAD, cy + h * 0.31, h * 0.32, pal.sub, Weight::SemiBold);
    }
}

fn paint_bluetooth(c: &mut Canvas, w: f32, h: f32, cx: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let isz = h * 0.30;
    c.icon(
        UiIcon::Bluetooth,
        cx - isz * 0.5,
        cy - h * 0.36,
        cx + isz * 0.5,
        cy - h * 0.36 + isz,
        pal.blue,
    );
    let devices = &world.bluetooth;
    if world.bluetooth_read && !devices.is_empty() {
        if devices.len() == 1 {
            let pct = devices[0].percent.clamp(0, 100);
            let s = format!("{}%", pct);
            let color = if pct <= 20 { pal.red } else { pal.text };
            centered(c, &s, PAD, cy - h * 0.04, w - PAD, cy + h * 0.30, h * 0.28, color, Weight::SemiBold);
        } else {
            let n = devices.len().to_string();
            centered(c, &n, PAD, cy - h * 0.07, w - PAD, cy + h * 0.19, h * 0.34, pal.text, Weight::Bold);
            centered(
                c,
                tr(world.english, "devices", "设备"),
                PAD,
                cy + h * 0.20,
                w - PAD,
                cy + h * 0.35,
                h * 0.11,
                pal.sub,
                Weight::Normal,
            );
        }
    } else {
        centered(c, "—", PAD, cy - h * 0.04, w - PAD, cy + h * 0.30, h * 0.28, pal.sub, Weight::SemiBold);
    }
}

fn paint_network(c: &mut Canvas, w: f32, h: f32, cx: f32, cy: f32, world: &WidgetWorld, pal: &Pal) {
    let net = &world.network;
    if !net.linked {
        let isz = h * 0.30;
        c.icon(
            UiIcon::WifiOff,
            cx - isz * 0.5,
            cy - h * 0.34,
            cx + isz * 0.5,
            cy - h * 0.34 + isz,
            pal.faint,
        );
        centered(c, "--", PAD, cy - h * 0.02, w - PAD, cy + h * 0.30, h * 0.28, pal.sub, Weight::SemiBold);
        return;
    }
    let row = |c: &mut Canvas, y: f32, up: bool, bps: f64, color: Rgba| {
        arrow(c, cx - h * 0.20, y, h * 0.15, up, color);
        let s = compact_rate(bps);
        let (tx0, tx1) = (cx - h * 0.09, cx + h * 0.34);
        let size = fit(c, &s, h * 0.17, Weight::SemiBold, tx1 - tx0);
        c.text(&s, tx0, y - h * 0.09, tx1, y + h * 0.09, size, pal.text, Weight::SemiBold, 0, false);
    };
    row(c, cy - h * 0.15, false, net.down_bps, pal.blue);
    row(c, cy + h * 0.15, true, net.up_bps, pal.orange);
}

fn paint_music(c: &mut Canvas, w: f32, h: f32, world: &WidgetWorld, pal: &Pal) {
    // Compact dock bubble: a rounded album cover on the left and one large
    // play / pause button centred in the right half (no title / artist text).
    // Clicking the bubble toggles playback via `pin_click`.
    let cy = h * 0.5;
    // Balanced compact rhythm: a small rounded cover on the left and a
    // modest circular play/pause button centred in the right half. Both
    // stay well inside the capsule rim (no protruding icons).
    let pad = (h * 0.16).max(8.0);
    let cover = (h - 2.0 * pad).max(8.0);
    let cx0 = pad;
    let cy0 = cy - cover * 0.5;
    let media = world.media.as_ref().filter(|m| m.active);
    let art = world
        .media_art
        .as_ref()
        .filter(|a| a.width() > 0 && a.height() > 0);
    let cover_r = cover * 0.24;
    match (media, art) {
        (Some(_), Some(pix)) => {
            c.image_rounded(pix, cx0, cy0, cx0 + cover, cy0 + cover, cover_r);
        }
        _ => {
            c.gradient(
                cx0,
                cy0,
                cx0 + cover,
                cy0 + cover,
                cover_r,
                &[
                    (0.0, pal.accent.with_a(0.58)),
                    (1.0, pal.accent.with_a(0.30)),
                ],
                true,
            );
            let ncx = cx0 + cover * 0.5;
            let g = cover * 0.16;
            c.icon(
                UiIcon::Music,
                ncx - g,
                cy - g,
                ncx + g,
                cy + g,
                pal.on_accent,
            );
        }
    }
    let right_mid = (cx0 + cover + (w - pad)) * 0.5;
    let playing = world
        .media
        .as_ref()
        .is_some_and(|m| m.active && m.playing);
    let r = (h * 0.17).max(7.0);
    c.gradient(
        right_mid - r,
        cy - r,
        right_mid + r,
        cy + r,
        r,
        &[
            (0.0, pal.accent.with_a(0.62)),
            (1.0, pal.accent.with_a(0.34)),
        ],
        true,
    );
    let g = (h * 0.085).max(4.0);
    let icon = if playing { UiIcon::Pause } else { UiIcon::Play };
    c.icon(icon, right_mid - g, cy - g, right_mid + g, cy + g, pal.on_accent);
}

#[allow(clippy::too_many_arguments)]
fn paint_shelf_dock(
    c: &mut Canvas,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
    kind: WidgetKind,
    content: &WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
) {
    let (icon, color, label_en, label_zh) = match kind {
        WidgetKind::DeskApps => (UiIcon::LayoutGrid, pal.blue, "Apps", "应用"),
        _ => (UiIcon::Folder, pal.orange, "Files", "文件"),
    };
    let isz = h * 0.30;
    c.icon(
        icon,
        cx - isz * 0.5,
        cy - h * 0.35,
        cx + isz * 0.5,
        cy - h * 0.35 + isz,
        color,
    );
    let n = content.pins.len();
    if n > 0 {
        centered(c, &n.to_string(), PAD, cy - h * 0.05, w - PAD, cy + h * 0.19, h * 0.34, pal.text, Weight::Bold);
        centered(
            c,
            tr(world.english, "items", "项"),
            PAD,
            cy + h * 0.21,
            w - PAD,
            cy + h * 0.35,
            h * 0.115,
            pal.sub,
            Weight::Normal,
        );
    } else {
        centered(
            c,
            tr(world.english, label_en, label_zh),
            PAD,
            cy - h * 0.04,
            w - PAD,
            cy + h * 0.30,
            h * 0.17,
            pal.sub,
            Weight::SemiBold,
        );
    }
}

/// Paints the mini content of a dock-attached widget inside its bubble.
/// `w`/`h` are the logical bubble size; the content must stay clear of the
/// rounded rim (about 10 DIP inset).
pub fn paint_docked(
    c: &mut Canvas,
    kind: WidgetKind,
    w: f32,
    h: f32,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
) {
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let (cx, cy) = (w * 0.5, h * 0.5);
    match kind {
        WidgetKind::Clock => paint_clock(c, cx, cy, h, world, pal),
        WidgetKind::Digital => paint_digital(c, w, h, cy, world, pal),
        WidgetKind::Calendar => paint_calendar(c, w, h, cy, world, pal),
        WidgetKind::Battery => paint_battery(c, cx, cy, h, world, pal),
        WidgetKind::System => paint_system(c, w, h, cx, cy, world, pal),
        WidgetKind::Notes => paint_notes(c, w, h, cx, cy, content, world, pal),
        WidgetKind::Reminders => paint_reminders(c, w, h, cx, cy, content, world, pal),
        WidgetKind::Photos => paint_photos(c, h, cx, cy, content, pal),
        WidgetKind::Weather => paint_weather(c, w, h, cx, cy, world, pal),
        WidgetKind::Bluetooth => paint_bluetooth(c, w, h, cx, cy, world, pal),
        WidgetKind::Network => paint_network(c, w, h, cx, cy, world, pal),
        WidgetKind::Music => paint_music(c, w, h, world, pal),
        WidgetKind::DeskFiles | WidgetKind::DeskApps => {
            paint_shelf_dock(c, w, h, cx, cy, kind, content, world, pal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::text::TextSystem;
    use crate::sys::lunar::ChineseCalendar;
    use crate::sys::shelf::ShelfPin;
    use crate::sys::sysmon::{BluetoothBattery, BluetoothKind, NetworkSnapshot, SystemStatus};
    use crate::sys::tz::WTime;
    use crate::sys::weather::Weather;
    use crate::widgets::{MediaInfo, Reminder};
    use std::sync::Arc;
    use tiny_skia::Pixmap;

    /// `mode`: 0 = sparse (no weather / bluetooth read / link / media),
    /// 1 = full sample with media playing, 2 = full sample with media paused.
    fn sample_world(mode: u8) -> WidgetWorld {
        let mut w = WidgetWorld {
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
            ..WidgetWorld::default()
        };
        if mode > 0 {
            w.weather = Weather {
                ok: true,
                city: "南京".to_string(),
                temp: 23.0,
                hi: 26.0,
                lo: 14.0,
                code: 2,
                day: true,
                ..Weather::default()
            };
            w.bluetooth = vec![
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
            ];
            w.bluetooth_read = true;
            w.network = NetworkSnapshot {
                linked: true,
                name: "WLAN".to_string(),
                link_mbps: 866.0,
                down_bps: 12.4 * 1024.0 * 1024.0,
                up_bps: 2.1 * 1024.0 * 1024.0,
                down_bytes: 1.24e9,
                up_bytes: 8.6e7,
                history: Vec::new(),
            };
            w.media = Some(MediaInfo {
                active: true,
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                app_name: "Music".to_string(),
                playing: mode == 1,
                position: 42.0,
                duration: 240.0,
                can_prev: true,
                can_play: true,
                can_next: true,
            });
            w.media_bars = [0.4, 0.8, 0.6, 0.9, 0.3];
        }
        w
    }

    fn tiny_art() -> Arc<Pixmap> {
        let mut pix = Pixmap::new(8, 8).expect("pixmap");
        pix.fill(tiny_skia::Color::from_rgba8(200, 120, 80, 255));
        Arc::new(pix)
    }

    fn sample_content(kind: WidgetKind, rich: bool) -> WidgetContent {
        let mut content = WidgetContent::default();
        match kind {
            WidgetKind::Notes if rich => {
                content.text = "菜单栏试一下透明样式，晚上把截图发给林一。".to_string();
            }
            WidgetKind::Reminders if rich => {
                content.items = vec![
                    Reminder {
                        text: "给设计稿换背景".to_string(),
                        done: true,
                    },
                    Reminder {
                        text: "准备周五的分享".to_string(),
                        done: false,
                    },
                    Reminder {
                        text: "买咖啡豆".to_string(),
                        done: false,
                    },
                ];
            }
            WidgetKind::DeskFiles | WidgetKind::DeskApps if rich => {
                content.pins = vec![
                    ShelfPin {
                        path: "C:\\a.txt".to_string(),
                        name: "a.txt".to_string(),
                    },
                    ShelfPin {
                        path: "C:\\b.txt".to_string(),
                        name: "b.txt".to_string(),
                    },
                    ShelfPin {
                        path: "C:\\c.txt".to_string(),
                        name: "c.txt".to_string(),
                    },
                ];
            }
            _ => {}
        }
        if rich && kind == WidgetKind::Photos {
            content.image = Some(tiny_art());
        }
        content
    }

    fn center_pixels(pix: &Pixmap) -> usize {
        let (w, h) = (pix.width(), pix.height());
        let (x0, x1) = (w / 4, w - w / 4);
        let (y0, y1) = (h / 4, h - h / 4);
        let data = pix.data();
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if data[((y * w + x) * 4 + 3) as usize] > 0 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn shape_is_capsule_only_for_music() {
        for kind in WidgetKind::ALL {
            let expected = if kind == WidgetKind::Music {
                DockShape::Capsule
            } else {
                DockShape::Circle
            };
            assert_eq!(shape(kind), expected, "{kind:?}");
        }
    }

    #[test]
    fn dock_size_scales_with_icon_and_keeps_shape() {
        for kind in WidgetKind::ALL {
            for icon in [1.0f32, 8.0, 32.0, 40.0, 50.0, 80.0, 1000.0] {
                let (w, h) = dock_size(kind, icon);
                let d = (icon * 1.44).clamp(28.0, 96.0);
                assert!((h - d).abs() < 1e-4, "{kind:?}: h={h} d={d}");
                assert!((28.0..=96.0).contains(&h), "{kind:?}: h={h}");
                if shape(kind) == DockShape::Circle {
                    assert!((w - h).abs() < 1e-4, "{kind:?}: w={w} h={h}");
                } else {
                    assert!(w > h, "{kind:?}: w={w} h={h}");
                    assert!((w / h - 1.62).abs() < 1e-4, "{kind:?}: ratio={}", w / h);
                }
            }
        }
        assert_eq!(dock_size(WidgetKind::Clock, 1.0), (28.0, 28.0));
        assert_eq!(dock_size(WidgetKind::Clock, 1000.0), (96.0, 96.0));
        let (w, h) = dock_size(WidgetKind::Music, 50.0);
        assert!((w - 72.0 * 1.62).abs() < 1e-3 && (h - 72.0).abs() < 1e-3);
    }

    #[test]
    fn paints_every_kind_in_both_polarities() {
        let mut ts = TextSystem::new();
        for kind in WidgetKind::ALL {
            let (lw, lh) = dock_size(kind, 50.0);
            let (pw, ph) = ((lw * 2.0).ceil() as u32, (lh * 2.0).ceil() as u32);
            for pal in [Pal::glass(false), Pal::glass(true)] {
                for mode in 0..=2u8 {
                    for english in [false, true] {
                        let mut world = sample_world(mode);
                        world.english = english;
                        if mode > 0 && kind == WidgetKind::Music {
                            world.media_art = Some(tiny_art());
                        }
                        let mut content = sample_content(kind, mode > 0);
                        let pix = Pixmap::new(pw, ph).expect("pixmap");
                        let mut c = Canvas::new(pix, &mut ts, 2.0);
                        paint_docked(&mut c, kind, lw, lh, &mut content, &world, &pal);
                        let out = c.finish();
                        let n = center_pixels(&out);
                        assert!(
                            n > 0,
                            "{} painted nothing in the centre (mode={mode}, english={english}, light={})",
                            kind.id(),
                            pal.light
                        );
                    }
                }
            }
        }
    }
}
