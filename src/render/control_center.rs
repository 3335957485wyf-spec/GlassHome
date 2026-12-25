//! Top-bar global Control Center panel: pure layout, hit-testing and painting.
//!
//! Modeled on a modern translucent control center (grouped quick-action tiles
//! and two sliders) but rendered entirely with RecycleGlass' own glass,
//! palette and accent gradients. Like [`super::status_bar`] and
//! [`super::top_panels`], one [`plan`] computes every rectangle once and all
//! public entry points consume it, so what is drawn is exactly what is hit.
//!
//! Layout (logical, preferred 420 x 468, responsive to `max_width` /
//! `max_height`):
//! - top-left tall tile: Wi-Fi + Bluetooth rows (each separately hit-testable);
//! - top-right column: Battery + Cast tiles (the small close X sits in the
//!   top-right corner of the Battery tile, whose content leaves room for it);
//! - Stage Manager wide tile + Dark mode / Notifications circular buttons;
//! - Settings / Snipping circular buttons + desktop-icons wide tile;
//! - Brightness and Volume slider cards.
//!
//! `ControlHit` has no `Close` variant, so [`hit_test`] returns
//! [`ControlHit::None`] over the close button; the host is expected to test
//! [`ControlLayout::close`] itself (and [`ControlLayout::visible`] for clicks
//! outside the panel).

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, solid_paint, stroke_circle, stroke_rrect,
};
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::{self, UiIcon};
use crate::theme::Theme;

/// Preferred logical width of the panel: matches Atrium's floating tile column.
pub const PREF_W: f32 = 360.0;
/// Preferred logical height of the panel.
pub const PREF_H: f32 = 458.0;

const PAD: f32 = 12.0;
const GAP: f32 = 10.0;
const RADIUS: f32 = 26.0;
const TILE_RADIUS: f32 = 22.0;
const ROW1_H: f32 = 150.0;
const ROW2_H: f32 = 68.0;
const ROW3_H: f32 = 68.0;
const SLIDER_H: f32 = 54.0;
const CIRCLE_D: f32 = 56.0;
const BADGE_D: f32 = 36.0;
const VOL_MORE_D: f32 = 24.0;
/// Inset of the slider track from the card edge; matches the header text pad
/// (`pad_x = 18`) so the track aligns with the title / percentage text and
/// leaves equal margins on both sides.
const SLIDER_INSET: f32 = 18.0;
/// Vertical offset of the slider track hit strip from the card top.
const TRACK_Y: f32 = 29.0;
/// Height of the slider track hit strip (also makes the slider easy to grab).
const TRACK_H: f32 = 20.0;
/// Visual thickness of the slider track.
const TRACK_VIS: f32 = 14.0;
/// Content width below which gaps and circles start shrinking proportionally.
const COMPACT_IW: f32 = 300.0;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// What a logical point inside the Control Center panel hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlHit {
    None,
    Wifi,
    Bluetooth,
    Battery,
    Cast,
    StageManager,
    DarkMode,
    Notifications,
    Settings,
    Snipping,
    DesktopIcons,
    Brightness,
    Volume,
    VolumeMore,
}

/// Everything the Control Center needs to draw one frame.
#[derive(Clone, Debug, Default)]
pub struct ControlCenterData {
    pub english: bool,
    pub battery_present: bool,
    pub battery_pct: i32,
    pub charging: bool,
    pub stage_manager: bool,
    pub dark_mode: bool,
    pub notifications_on: bool,
    pub desktop_icons_hidden: bool,
    /// 0..1
    pub brightness: f32,
    /// 0..1
    pub volume: f32,
    pub muted: bool,
    /// Global material 0..1: higher values frost the panel denser / more opaque.
    pub material: f32,
    pub wifi_connected: bool,
    pub wifi_ssid: String,
    pub bluetooth_present: bool,
    pub bluetooth_on: bool,
}

/// Logical rectangles `[x, y, w, h]` of the panel. Every rect is clamped
/// inside [`ControlLayout::visible`]; a rect that does not apply is all zeros.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct ControlLayout {
    pub visible: [f32; 4],
    pub wifi: [f32; 4],
    pub bluetooth: [f32; 4],
    pub battery: [f32; 4],
    pub cast: [f32; 4],
    pub stage_manager: [f32; 4],
    pub dark_mode: [f32; 4],
    pub notifications: [f32; 4],
    pub settings: [f32; 4],
    pub snip: [f32; 4],
    pub desktop_icons: [f32; 4],
    pub brightness: [f32; 4],
    pub brightness_track: [f32; 4],
    pub volume: [f32; 4],
    pub volume_track: [f32; 4],
    pub volume_more: [f32; 4],
    /// Small close button top-right (optional visual X; also closes panel).
    pub close: [f32; 4],
}

/// Logical layout of the panel for `data`, capped at `max_width` x
/// `max_height`. Non-finite or negative caps are treated as zero.
pub fn layout(
    data: &ControlCenterData,
    text: &mut TextSystem,
    max_width: f32,
    max_height: f32,
) -> ControlLayout {
    plan(data, text, max_width, max_height).lay
}

/// Maps a logical point `(lx, ly)` in panel space to the control under it.
/// Points outside the panel, on the close button or in the gutters return
/// [`ControlHit::None`].
pub fn hit_test(
    data: &ControlCenterData,
    text: &mut TextSystem,
    max_width: f32,
    max_height: f32,
    lx: f32,
    ly: f32,
) -> ControlHit {
    if !lx.is_finite() || !ly.is_finite() {
        return ControlHit::None;
    }
    let p = plan(data, text, max_width, max_height);
    hit_in_layout(&p.lay, lx, ly)
}

/// Value 0..1 for a slider hit at logical x, using the track rect from layout.
/// Returns `None` for non-slider hits, non-finite x or a degenerate track.
pub fn slider_value(layout: &ControlLayout, hit: ControlHit, lx: f32) -> Option<f32> {
    let track = match hit {
        ControlHit::Brightness => layout.brightness_track,
        ControlHit::Volume => layout.volume_track,
        _ => return None,
    };
    if !lx.is_finite() || !track[2].is_finite() || track[2] <= 0.0 {
        return None;
    }
    Some(((lx - track[0]) / track[2]).clamp(0.0, 1.0))
}

/// Paints the whole panel into `pix` (physical size = logical size × `scale`),
/// clearing it to transparent first. `material` (0..1 in `data`) frosts the
/// body; `hover` highlights one control; `active` shows the pressed state.
#[cfg(test)]
pub fn paint_control_center(
    pix: &mut Pixmap,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    paint_control_center_impl(pix, data, theme, text, scale, hover, active, true);
}

/// Paints only the Control Center controls over a glass background rendered
/// by the host with the shared glass shader (same material as the Dock and
/// desktop widgets).
#[allow(clippy::too_many_arguments)]
pub fn paint_control_center_over_glass(
    pix: &mut Pixmap,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    paint_control_center_impl(pix, data, theme, text, scale, hover, active, false);
}

#[allow(clippy::too_many_arguments)]
fn paint_control_center_impl(
    pix: &mut Pixmap,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    scale: f32,
    hover: ControlHit,
    active: Option<ControlHit>,
    background: bool,
) {
    if pix.width() == 0 || pix.height() == 0 {
        return;
    }
    if background {
        pix.data_mut().fill(0);
    }
    let s = if scale.is_finite() && scale > 0.01 {
        scale
    } else {
        1.0
    };
    let mut p = plan(data, text, pix.width() as f32 / s, pix.height() as f32 / s);
    p.over_glass = !background;
    if p.pw <= 0.5 || p.ph <= 0.5 {
        return;
    }
    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
    if background {
        paint_panel_bg(pix, p.pw, p.ph, theme, xf, unit(data.material));
    }
    // Degenerate panels keep only the glass background.
    if p.pw < 150.0 || p.ph < 150.0 {
        return;
    }
    let en = p.en;
    paint_connection_tile(pix, &p, data, theme, text, s, xf, hover, active);
    paint_battery_tile(pix, &p, data, theme, text, s, xf, hover, active);
    paint_cast_tile(pix, &p, theme, text, s, xf, hover, active);
    paint_stage_tile(pix, &p, data, theme, text, s, xf, hover, active);
    paint_circle_button(
        pix,
        p.lay.dark_mode,
        UiIcon::Moon,
        if en { "Dark" } else { "深色" },
        data.dark_mode,
        hover == ControlHit::DarkMode,
        active == Some(ControlHit::DarkMode),
        p.cs,
        p.over_glass,
        theme,
        text,
        s,
        xf,
    );
    paint_circle_button(
        pix,
        p.lay.notifications,
        if data.notifications_on {
            UiIcon::Bell
        } else {
            UiIcon::BellOff
        },
        if en { "Alerts" } else { "通知" },
        data.notifications_on,
        hover == ControlHit::Notifications,
        active == Some(ControlHit::Notifications),
        p.cs,
        p.over_glass,
        theme,
        text,
        s,
        xf,
    );
    paint_circle_button(
        pix,
        p.lay.settings,
        UiIcon::Settings,
        if en { "Settings" } else { "设置" },
        false,
        hover == ControlHit::Settings,
        active == Some(ControlHit::Settings),
        p.cs,
        p.over_glass,
        theme,
        text,
        s,
        xf,
    );
    paint_circle_button(
        pix,
        p.lay.snip,
        UiIcon::Scissors,
        if en { "Snip" } else { "截图" },
        false,
        hover == ControlHit::Snipping,
        active == Some(ControlHit::Snipping),
        p.cs,
        p.over_glass,
        theme,
        text,
        s,
        xf,
    );
    paint_desktop_tile(pix, &p, data, theme, text, s, xf, hover, active);

    let bright = SliderSpec {
        title: if en { "Display" } else { "显示器" },
        value: data.brightness,
        muted: false,
        show_more: false,
        hot_card: hover == ControlHit::Brightness,
        hot_more: false,
        pressed_card: active == Some(ControlHit::Brightness),
        pressed_more: false,
        dark_fill: true,
    };
    paint_slider_card(
        pix,
        &p,
        p.lay.brightness,
        p.lay.brightness_track,
        [0.0; 4],
        &bright,
        theme,
        text,
        s,
        xf,
    );
    let vol = SliderSpec {
        title: if en { "Sound" } else { "声音" },
        value: data.volume,
        muted: data.muted,
        show_more: true,
        hot_card: hover == ControlHit::Volume,
        hot_more: hover == ControlHit::VolumeMore,
        pressed_card: active == Some(ControlHit::Volume),
        pressed_more: active == Some(ControlHit::VolumeMore),
        dark_fill: false,
    };
    paint_slider_card(
        pix,
        &p,
        p.lay.volume,
        p.lay.volume_track,
        p.lay.volume_more,
        &vol,
        theme,
        text,
        s,
        xf,
    );
}

// ---------------------------------------------------------------------------
// Geometry: sanitising, fitting and the shared plan
// ---------------------------------------------------------------------------

/// Non-finite / negative values collapse to zero.
fn num(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// Clamps to 0..1; non-finite values become 0.
fn unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Clamps a logical rect inside `[0, 0, pw, ph]`, normalising bad values.
fn fit_rect(x: f32, y: f32, w: f32, h: f32, pw: f32, ph: f32) -> [f32; 4] {
    let pw = num(pw);
    let ph = num(ph);
    let w = num(w).min(pw);
    let h = num(h).min(ph);
    let x = if x.is_finite() {
        x.clamp(0.0, pw - w)
    } else {
        0.0
    };
    let y = if y.is_finite() {
        y.clamp(0.0, ph - h)
    } else {
        0.0
    };
    [x, y, w, h]
}

/// Clamps `r` inside `outer` (both finite, non-negative).
fn clamp_in(r: [f32; 4], outer: [f32; 4]) -> [f32; 4] {
    let ox1 = outer[0] + outer[2];
    let oy1 = outer[1] + outer[3];
    let x = r[0].clamp(outer[0], ox1);
    let y = r[1].clamp(outer[1], oy1);
    let w = (ox1 - x).min(r[2]).max(0.0);
    let h = (oy1 - y).min(r[3]).max(0.0);
    [x, y, w, h]
}

struct Plan {
    pw: f32,
    ph: f32,
    /// Horizontal compact scale: 1 at >= 300 px of content width, then shrinks.
    hs: f32,
    /// Scale for circles, badges and captions (min of `k` and `hs`).
    cs: f32,
    en: bool,
    lay: ControlLayout,
    /// The host already painted the shared glass bodies; skip solid tile
    /// fills and only draw tints, highlights, borders and content.
    over_glass: bool,
}

/// Physical-pixel-independent glass shapes for every floating tile/circle.
/// Returned as `(logical rect, logical corner radius)` in panel coordinates.
pub fn glass_shapes(lay: &ControlLayout) -> Vec<([f32; 4], f32)> {
    let mut out = Vec::new();
    let mut push = |r: [f32; 4], radius: f32| {
        if r[2] > 0.5 && r[3] > 0.5 {
            out.push((r, radius.min(r[2] * 0.5).min(r[3] * 0.5).max(0.0)));
        }
    };
    // Wi-Fi + Bluetooth share one tall tile.
    if lay.wifi[2] > 0.5 && lay.bluetooth[3] > 0.5 {
        push(
            [lay.wifi[0], lay.wifi[1], lay.wifi[2], lay.wifi[3] + lay.bluetooth[3]],
            TILE_RADIUS,
        );
    }
    for r in [
        lay.battery,
        lay.cast,
        lay.stage_manager,
        lay.desktop_icons,
        lay.brightness,
        lay.volume,
    ] {
        push(r, TILE_RADIUS);
    }
    for r in [lay.dark_mode, lay.notifications, lay.settings, lay.snip] {
        push(r, r[2] * 0.5);
    }
    out
}

fn plan(data: &ControlCenterData, _text: &mut TextSystem, max_width: f32, max_height: f32) -> Plan {
    let mw = num(max_width);
    let mh = num(max_height);
    let pw = PREF_W.min(mw).floor().max(0.0);
    let ph = PREF_H.min(mh).max(0.0);
    if pw <= 0.0 || ph <= 0.0 {
        return Plan {
            pw,
            ph,
            hs: 0.0,
            cs: 0.0,
            en: data.english,
            lay: ControlLayout {
                visible: [0.0, 0.0, pw, ph],
                ..Default::default()
            },
            over_glass: false,
        };
    }
    let k = (ph / PREF_H).clamp(0.0, 1.0);
    let pad = PAD.min(pw * 0.08);
    let iw = (pw - 2.0 * pad).max(0.0);
    let hs = (iw / COMPACT_IW).clamp(0.0, 1.0);
    let cs = k.min(hs);
    let gap = GAP * hs;
    let px = pad;

    let y0 = PAD * k;
    let gy = GAP * k;
    let row1_h = ROW1_H * k;
    let row2_h = ROW2_H * k;
    let row3_h = ROW3_H * k;
    let slider_h = SLIDER_H * k;
    let circle_d = CIRCLE_D * cs;

    // Row 1: tall Wi-Fi / Bluetooth tile on the left, Battery + Cast on the right.
    let left_w = ((iw - gap) * 0.5).max(0.0);
    let right_w = (iw - gap - left_w).max(0.0);
    let half_h = row1_h * 0.5;
    let wifi = [px, y0, left_w, half_h];
    let bluetooth = [px, y0 + half_h, left_w, half_h];
    let side_h = ((row1_h - gy) * 0.5).max(0.0);
    let rx = px + left_w + gap;
    let battery = [rx, y0, right_w, side_h];
    let cast = [rx, y0 + side_h + gy, right_w, side_h];

    // Row 2: Stage Manager tile on the left, Dark mode / Notifications circles
    // filling the right column at quarter centres (Atrium's floating layout).
    let y2 = y0 + row1_h + gy;
    let stage_manager = [px, y2, left_w, row2_h];
    let circ_y2 = y2 + (row2_h - circle_d).max(0.0) * 0.5;
    let dark_mode = [rx + right_w * 0.25 - circle_d * 0.5, circ_y2, circle_d, circle_d];
    let notifications = [rx + right_w * 0.75 - circle_d * 0.5, circ_y2, circle_d, circle_d];

    // Row 3: Settings / Snipping circles on the left column + desktop-icons tile.
    let y3 = y2 + row2_h + gy;
    let circ_y3 = y3 + (row3_h - circle_d).max(0.0) * 0.5;
    let settings = [px + left_w * 0.25 - circle_d * 0.5, circ_y3, circle_d, circle_d];
    let snip = [px + left_w * 0.75 - circle_d * 0.5, circ_y3, circle_d, circle_d];
    let desktop_icons = [rx, y3, right_w, row3_h];

    // Sliders: full-width cards with a header row and a pill track below.
    let y4 = y3 + row3_h + gy;
    let brightness = [px, y4, iw, slider_h];
    let track_x = px + SLIDER_INSET * hs;
    let track_w = (iw - 2.0 * SLIDER_INSET * hs).max(0.0);
    let brightness_track = [track_x, y4 + TRACK_Y * k, track_w, TRACK_H * k];
    let y5 = y4 + slider_h + gy;
    let volume = [px, y5, iw, slider_h];
    let volume_track = [track_x, y5 + TRACK_Y * k, track_w, TRACK_H * k];
    let vm = VOL_MORE_D * cs;
    let volume_more = [px + iw - 12.0 * hs - vm, y5 + 17.0 * k - vm * 0.5, vm, vm];

    // No close button: the panel is dismissed like Atrium (outside click,
    // top-bar toggle or Esc); keep the rect degenerate for the host check.
    let close = [0.0, 0.0, 0.0, 0.0];

    // Clamp everything inside the panel so no degenerate size can leak a rect.
    let fit = |r: [f32; 4]| fit_rect(r[0], r[1], r[2], r[3], pw, ph);
    let wifi = fit(wifi);
    let bluetooth = fit(bluetooth);
    let battery = fit(battery);
    let cast = fit(cast);
    let stage_manager = fit(stage_manager);
    let dark_mode = fit(dark_mode);
    let notifications = fit(notifications);
    let settings = fit(settings);
    let snip = fit(snip);
    let desktop_icons = fit(desktop_icons);
    let brightness = fit(brightness);
    let brightness_track = clamp_in(fit(brightness_track), brightness);
    let volume = fit(volume);
    let volume_track = clamp_in(fit(volume_track), volume);
    let volume_more = clamp_in(fit(volume_more), volume);
    let close = clamp_in(fit(close), battery);

    Plan {
        pw,
        ph,
        hs,
        cs,
        en: data.english,
        over_glass: false,
        lay: ControlLayout {
            visible: [0.0, 0.0, pw, ph],
            wifi,
            bluetooth,
            battery,
            cast,
            stage_manager,
            dark_mode,
            notifications,
            settings,
            snip,
            desktop_icons,
            brightness,
            brightness_track,
            volume,
            volume_track,
            volume_more,
            close,
        },
    }
}

fn hit_in_layout(lay: &ControlLayout, lx: f32, ly: f32) -> ControlHit {
    let inside = |r: [f32; 4]| {
        r[2] > 0.0 && r[3] > 0.0 && lx >= r[0] && lx < r[0] + r[2] && ly >= r[1] && ly < r[1] + r[3]
    };
    if !inside(lay.visible) {
        return ControlHit::None;
    }
    // The close X sits on the battery tile; it never triggers a tile action.
    if inside(lay.close) {
        return ControlHit::None;
    }
    if inside(lay.volume_more) {
        return ControlHit::VolumeMore;
    }
    if inside(lay.brightness) {
        return ControlHit::Brightness;
    }
    if inside(lay.volume) {
        return ControlHit::Volume;
    }
    for (r, hit) in [
        (lay.wifi, ControlHit::Wifi),
        (lay.bluetooth, ControlHit::Bluetooth),
        (lay.battery, ControlHit::Battery),
        (lay.cast, ControlHit::Cast),
        (lay.stage_manager, ControlHit::StageManager),
        (lay.dark_mode, ControlHit::DarkMode),
        (lay.notifications, ControlHit::Notifications),
        (lay.settings, ControlHit::Settings),
        (lay.snip, ControlHit::Snipping),
        (lay.desktop_icons, ControlHit::DesktopIcons),
    ] {
        if inside(r) {
            return hit;
        }
    }
    ControlHit::None
}

// ---------------------------------------------------------------------------
// Text content helpers
// ---------------------------------------------------------------------------

/// Both connectivity tiles are shortcuts to the Windows Settings pages; the
/// Control Center does not probe radios, scan networks or toggle them itself.
fn wifi_sub(data: &ControlCenterData) -> String {
    if data.wifi_connected {
        if data.wifi_ssid.is_empty() {
            if data.english {
                "Connected".to_string()
            } else {
                "已连接".to_string()
            }
        } else {
            data.wifi_ssid.clone()
        }
    } else if data.english {
        "Not connected".to_string()
    } else {
        "未连接".to_string()
    }
}

fn bluetooth_sub(data: &ControlCenterData) -> String {
    if !data.bluetooth_present {
        return if data.english {
            "Open Windows Settings".to_string()
        } else {
            "打开系统设置".to_string()
        };
    }
    match (data.bluetooth_on, data.english) {
        (true, true) => "On".to_string(),
        (true, false) => "已打开".to_string(),
        (false, true) => "Off".to_string(),
        (false, false) => "已关闭".to_string(),
    }
}

fn pct_text(v: f32) -> String {
    format!("{}%", (unit(v) * 100.0).round() as i32)
}

/// `(icon, title, subtitle, active)` for battery state-label tests.
#[cfg(test)]
fn battery_texts(data: &ControlCenterData) -> (UiIcon, String, &'static str, bool) {
    let en = data.english;
    if !data.battery_present {
        return (
            UiIcon::BatteryLow,
            "--".to_string(),
            if en { "No battery" } else { "未检测到" },
            false,
        );
    }
    let pct = data.battery_pct.clamp(0, 100);
    let icon = if data.charging {
        UiIcon::BatteryCharging
    } else if pct <= 20 {
        UiIcon::BatteryLow
    } else {
        UiIcon::BatteryFull
    };
    let sub = if data.charging {
        if en { "Charging" } else { "充电中" }
    } else if pct >= 100 {
        if en { "Full" } else { "已充满" }
    } else if en {
        "Battery"
    } else {
        "电量"
    };
    (icon, format!("{pct}%"), sub, data.charging)
}

// ---------------------------------------------------------------------------
// Text measurement / drawing helpers
// ---------------------------------------------------------------------------

/// Truncates `s` with an ellipsis so it fits `max_w`; returns an empty string
/// when not even the ellipsis fits. `px` and `max_w` are in the same units.
fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    if s.is_empty() || !max_w.is_finite() || max_w <= 0.0 || !px.is_finite() || px <= 0.0 {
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

/// Fits `s` into `max_w` logical pixels; returns the fitted string and its
/// logical width.
fn fit_text(
    text: &mut TextSystem,
    s: &str,
    font: FontId,
    px: f32,
    scale: f32,
    max_w: f32,
) -> (String, f32) {
    if s.is_empty() || !max_w.is_finite() || max_w <= 0.0 || !px.is_finite() || px <= 0.0 {
        return (String::new(), 0.0);
    }
    let phys_px = px * scale;
    let fitted = ellipsize(text, s, font, phys_px, max_w * scale);
    let w = if fitted.is_empty() {
        0.0
    } else {
        text.width(&fitted, font, phys_px) / scale
    };
    (fitted, w)
}

/// Draws already-fitted text with its vertical centre at logical `cy`.
#[allow(clippy::too_many_arguments)]
fn draw_fitted(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    fitted: &str,
    lx: f32,
    cy: f32,
    font: FontId,
    px: f32,
    color: Rgba,
    scale: f32,
) {
    if fitted.is_empty() || color.a <= 0.003 {
        return;
    }
    let phys_px = px * scale;
    let baseline = text.baseline_center(font, phys_px, cy * scale);
    text.draw_fade(pix, fitted, lx * scale, baseline, font, phys_px, color, 1.0);
}

/// Left-aligned, ellipsized single-line text; returns the logical width drawn.
#[allow(clippy::too_many_arguments)]
fn draw_text(
    pix: &mut Pixmap,
    text: &mut TextSystem,
    s: &str,
    lx: f32,
    cy: f32,
    font: FontId,
    px: f32,
    color: Rgba,
    scale: f32,
    max_w: f32,
) -> f32 {
    let (fitted, w) = fit_text(text, s, font, px, scale, max_w);
    draw_fitted(pix, text, &fitted, lx, cy, font, px, color, scale);
    w
}

// ---------------------------------------------------------------------------
// Painting: panel glass background
// ---------------------------------------------------------------------------

fn paint_panel_bg(pix: &mut Pixmap, w: f32, h: f32, theme: &Theme, xf: Transform, material: f32) {
    if !w.is_finite() || w <= 0.0 || !h.is_finite() || h <= 0.0 {
        return;
    }
    let dark = theme.is_dark();
    let mat = material;
    let r = RADIUS.min(w * 0.5).min(h * 0.5);

    // Base tinted glass gradient. Material blends every stop toward a fuller,
    // denser body: more opaque and more frosted as the slider rises.
    let base_a = |a: f32| (a + (0.985 - a) * mat).clamp(0.0, 1.0);
    let stops = if dark {
        [
            (0.0, Rgba::hex(0x2B3652, 1.0).with_a(base_a(0.90))),
            (0.50, Rgba::hex(0x182032, 1.0).with_a(base_a(0.92))),
            (1.0, Rgba::hex(0x0B101B, 1.0).with_a(base_a(0.95))),
        ]
    } else {
        [
            (0.0, Rgba::new(1.0, 1.0, 1.0, base_a(0.92))),
            (0.50, Rgba::hex(0xF4F7FC, 1.0).with_a(base_a(0.89))),
            (1.0, Rgba::hex(0xDEE5F2, 1.0).with_a(base_a(0.88))),
        ]
    };
    if let Some(p) = gradient_paint(0.0, 0.0, 0.0, h, &stops) {
        fill_rrect(pix, 0.0, 0.0, w, h, r, &p, xf);
    }

    // Soft accent wash from the top-left.
    let wash = (if dark { 0.18 } else { 0.09 }) * (1.0 - 0.35 * mat);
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
    let wash2 = (if dark { 0.12 } else { 0.06 }) * (1.0 - 0.35 * mat);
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

    // Frost layer driven by the material slider.
    if mat > 0.01 {
        let frost = if dark {
            Rgba::hex(0x34415C, 0.32 * mat)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.36 * mat)
        };
        fill_rrect(pix, 0.0, 0.0, w, h, r, &solid_paint(frost), xf);
    }

    // Gloss, volume shade and bottom rim, inset by the 1 px border.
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
        if let Some(p) = gradient_paint(
            0.0,
            h - 1.0,
            0.0,
            (h - 8.0).max(1.0),
            &[
                (
                    0.0,
                    Rgba::new(1.0, 1.0, 1.0, if dark { 0.12 } else { 0.55 }),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, 1.0, 1.0, iw, ih, ir, &p, xf);
        }
    }

    // Hairline border + inner top rim highlight.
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

// ---------------------------------------------------------------------------
// Painting: tiles, badges and circle buttons
// ---------------------------------------------------------------------------

/// Luminous accent tint for active controls: a translucent, light-filled
/// gradient that lets the glass body shine through instead of an opaque slab.
fn accent_fill(theme: &Theme) -> (Rgba, Rgba) {
    let from = theme.accent.from.lerp(Rgba::WHITE, 0.30);
    let to = theme.accent.solid.lerp(Rgba::WHITE, 0.04);
    (from.with_a(0.58), to.with_a(0.44))
}

/// True when the adaptive ink for this frame is light (dark wallpaper), so
/// neutral glass tiles pick a dark translucent body instead of a white one.
fn ink_is_light(theme: &Theme) -> bool {
    theme.pal.ink.r > 0.5
}

fn tile_ink(theme: &Theme, active: bool) -> (Rgba, Rgba) {
    if active {
        (
            Rgba::new(1.0, 1.0, 1.0, 0.98),
            Rgba::new(1.0, 1.0, 1.0, 0.86),
        )
    } else {
        (theme.pal.ink, theme.pal.ink2)
    }
}

fn badge_icon_color(theme: &Theme, active: bool) -> Rgba {
    if active {
        Rgba::new(1.0, 1.0, 1.0, 0.98)
    } else {
        theme.pal.ink
    }
}

fn tile_radius(r: [f32; 4]) -> f32 {
    TILE_RADIUS
        .min(r[2] * 0.5)
        .min(r[3] * 0.5)
        .max(0.0)
}

/// Rounded tile surface: neutral translucent glass or an accent gradient when
/// active, with top gloss, hairline border and hover / pressed overlays.
#[allow(clippy::too_many_arguments)]
fn paint_tile_surface(
    pix: &mut Pixmap,
    r: [f32; 4],
    radius: f32,
    active: bool,
    hot: bool,
    pressed: bool,
    theme: &Theme,
    xf: Transform,
    over_glass: bool,
) {
    if r[2] <= 0.5 || r[3] <= 0.5 {
        return;
    }
    let dark = theme.is_dark();
    let light_ink = ink_is_light(theme);
    let (x, y, w, h) = (r[0], r[1], r[2], r[3]);
    let rad = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    let border_r = (rad - 0.5).max(0.0);
    let stroke_w = (w - 1.0).max(0.0);
    let stroke_h = (h - 1.0).max(0.0);
    if active {
        // Active "on" state: translucent accent gradient with a soft top
        // light, no outer halo.
        let (from, to) = accent_fill(theme);
        let (from, to) = if over_glass {
            (from.with_a(0.64), to.with_a(0.48))
        } else {
            (from.with_a(0.78), to.with_a(0.60))
        };
        if let Some(p) = gradient_paint(x, y, x + w, y + h, &[(0.0, from), (1.0, to)]) {
            fill_rrect(pix, x, y, w, h, rad, &p, xf);
        }
        // Soft internal light from above.
        if let Some(p) = gradient_paint(
            0.0,
            y,
            0.0,
            y + h * 0.72,
            &[
                (0.0, Rgba::new(1.0, 1.0, 1.0, 0.26)),
                (0.55, Rgba::new(1.0, 1.0, 1.0, 0.06)),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, x, y, w, h, rad, &p, xf);
        }
        if hot {
            fill_rrect(
                pix,
                x,
                y,
                w,
                h,
                rad,
                &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.10)),
                xf,
            );
        }
        if pressed {
            fill_rrect(
                pix,
                x,
                y,
                w,
                h,
                rad,
                &solid_paint(Rgba::new(0.0, 0.0, 0.0, 0.10)),
                xf,
            );
        }
    } else {
        if !over_glass {
            let bg = if light_ink {
                Rgba::new(0.07, 0.09, 0.15, 0.46)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.50)
            };
            fill_rrect(pix, x, y, w, h, rad, &solid_paint(bg), xf);
        }
        if let Some(p) = gradient_paint(
            0.0,
            y,
            0.0,
            y + h * 0.55,
            &[
                (
                    0.0,
                    Rgba::new(1.0, 1.0, 1.0, if light_ink { 0.06 } else { 0.22 }),
                ),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_rrect(pix, x, y, w, h, rad, &p, xf);
        }
        if hot || pressed {
            let a = if light_ink {
                if pressed { 0.24 } else { 0.14 }
            } else if pressed {
                0.14
            } else {
                0.08
            };
            fill_rrect(
                pix,
                x,
                y,
                w,
                h,
                rad,
                &solid_paint(theme.accent.solid.with_a(a)),
                xf,
            );
        }
        // Hover / press is shown by the fill tint only — no selection frame.
        let line = if over_glass {
            Rgba::new(1.0, 1.0, 1.0, if light_ink { 0.22 } else { 0.16 })
        } else if light_ink || dark {
            Rgba::new(1.0, 1.0, 1.0, if light_ink { 0.14 } else { 0.10 })
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.60)
        };
        stroke_rrect(
            pix,
            x + 0.5,
            y + 0.5,
            stroke_w,
            stroke_h,
            border_r,
            1.0,
            &solid_paint(line),
            xf,
        );
    }
}

/// Circular icon badge on a tile: vivid accent circle when active, neutral
/// translucent glass circle when off. Atrium uses circles for Wi-Fi, Bluetooth
/// and Cast (never rounded squares).
#[allow(clippy::too_many_arguments)]
fn paint_badge(
    pix: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    _radius: f32,
    active: bool,
    theme: &Theme,
    xf: Transform,
) {
    if size <= 1.0 {
        return;
    }
    let rad = size * 0.5;
    if active {
        // Luminous badge: translucent bright gradient + gloss, no halo.
        let (from, to) = accent_fill(theme);
        if let Some(p) = gradient_paint(
            cx - rad,
            cy - rad,
            cx + rad,
            cy + rad,
            &[
                (0.0, from.lerp(Rgba::WHITE, 0.18).with_a(0.80)),
                (1.0, to.lerp(Rgba::WHITE, 0.05).with_a(0.66)),
            ],
        ) {
            fill_circle(pix, cx, cy, rad, &p, xf);
        }
        if let Some(p) = gradient_paint(
            0.0,
            cy - rad,
            0.0,
            cy,
            &[
                (0.0, Rgba::new(1.0, 1.0, 1.0, 0.30)),
                (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            ],
        ) {
            fill_circle(pix, cx, cy, rad, &p, xf);
        }
    } else {
        let light_ink = ink_is_light(theme);
        let fill = if light_ink {
            Rgba::new(1.0, 1.0, 1.0, 0.14)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.44)
        };
        fill_circle(pix, cx, cy, rad, &solid_paint(fill), xf);
    }
}

/// Row state overlay inside the tall connectivity tile: an inset accent pill
/// when the row is on, or an accent-tinted highlight on hover / press.
#[allow(clippy::too_many_arguments)]
fn paint_row_state(
    pix: &mut Pixmap,
    r: [f32; 4],
    hot: bool,
    pressed: bool,
    inset: f32,
    radius: f32,
    theme: &Theme,
    xf: Transform,
) {
    if r[2] <= 0.5 || r[3] <= 0.5 || inset < 0.0 || inset * 2.0 >= r[2] || inset * 2.0 >= r[3] {
        return;
    }
    if !hot && !pressed {
        return;
    }
    let dark = theme.is_dark();
    let x = r[0] + inset;
    let y = r[1] + inset;
    let w = r[2] - 2.0 * inset;
    let h = r[3] - 2.0 * inset;
    let rad = radius.clamp(0.0, w * 0.5).min(h * 0.5);
    // Fill-only hover feedback (no selection outline).
    let a = if dark {
        if pressed { 0.22 } else { 0.12 }
    } else if pressed {
        0.14
    } else {
        0.08
    };
    fill_rrect(
        pix,
        x,
        y,
        w,
        h,
        rad,
        &solid_paint(theme.accent.solid.with_a(a)),
        xf,
    );
}

/// One row of the tall connectivity tile (icon badge, title and subtitle).
#[allow(clippy::too_many_arguments)]
fn draw_conn_row(
    pix: &mut Pixmap,
    r: [f32; 4],
    icon: UiIcon,
    title: &str,
    sub: &str,
    active: bool,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hs: f32,
    cs: f32,
) {
    if r[2] <= 0.5 || r[3] <= 0.5 {
        return;
    }
    let cy = r[1] + r[3] * 0.5;
    let pad_l = 16.0 * hs;
    let badge = BADGE_D * cs;
    if badge > 6.0 {
        let cx = r[0] + pad_l + badge * 0.5;
        paint_badge(pix, cx, cy, badge, badge * 0.30, active, theme, xf);
        ui_icons::draw(
            pix,
            icon,
            cx,
            cy,
            badge * 0.56,
            badge_icon_color(theme, active),
            xf,
        );
    }
    if r[3] < 46.0 {
        return;
    }
    let tx = r[0] + pad_l + badge + 12.0 * hs;
    let max_w = r[0] + r[2] - tx - 12.0 * hs;
    if max_w <= 8.0 {
        return;
    }
    let (ink, ink2) = tile_ink(theme, false);
    draw_text(
        pix,
        text,
        title,
        tx,
        cy - 9.5,
        FontId::Bold,
        14.5,
        ink,
        s,
        max_w,
    );
    draw_text(
        pix,
        text,
        sub,
        tx,
        cy + 10.0,
        FontId::Regular,
        11.0,
        ink2,
        s,
        max_w,
    );
}

/// Tall top-left tile: one translucent glass container holding Wi-Fi and
/// Bluetooth rows, each with its own vivid accent circle badge (Atrium).
#[allow(clippy::too_many_arguments)]
fn paint_connection_tile(
    pix: &mut Pixmap,
    p: &Plan,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    let lay = &p.lay;
    let wifi = lay.wifi;
    let bt = lay.bluetooth;
    if wifi[2] <= 0.5 || wifi[3] <= 0.5 || bt[3] <= 0.5 {
        return;
    }
    let whole = [wifi[0], wifi[1], wifi[2], wifi[3] + bt[3]];
    paint_tile_surface(
        pix,
        whole,
        tile_radius(whole),
        false,
        false,
        false,
        theme,
        xf,
        p.over_glass,
    );

    let inset = 5.0 * p.hs;
    let rad = 14.0 * p.hs;
    paint_row_state(
        pix,
        wifi,
        hover == ControlHit::Wifi,
        active == Some(ControlHit::Wifi),
        inset,
        rad,
        theme,
        xf,
    );
    paint_row_state(
        pix,
        bt,
        hover == ControlHit::Bluetooth,
        active == Some(ControlHit::Bluetooth),
        inset,
        rad,
        theme,
        xf,
    );

    let bt_title = if p.en { "Bluetooth" } else { "蓝牙" };
    let bt_sub = bluetooth_sub(data);
    let wifi_label = wifi_sub(data);
    draw_conn_row(
        pix,
        wifi,
        UiIcon::Wifi,
        "Wi-Fi",
        &wifi_label,
        data.wifi_connected,
        theme,
        text,
        s,
        xf,
        p.hs,
        p.cs,
    );
    draw_conn_row(
        pix,
        bt,
        UiIcon::Bluetooth,
        bt_title,
        &bt_sub,
        data.bluetooth_present && data.bluetooth_on,
        theme,
        text,
        s,
        xf,
        p.hs,
        p.cs,
    );
}

struct FeatureContent<'a> {
    icon: UiIcon,
    title: &'a str,
    sub: &'a str,
    active: bool,
    title_px: f32,
    right_reserve: f32,
    /// Stage Manager / Desktop icons draw the glyph directly on the blue tile
    /// (no badge), matching Atrium's visual hierarchy.
    plain_icon: bool,
}

/// Wide / column tile: tile surface, icon (badge or plain), two-line text.
#[allow(clippy::too_many_arguments)]
fn paint_feature_tile(
    pix: &mut Pixmap,
    r: [f32; 4],
    body: &FeatureContent<'_>,
    hot: bool,
    pressed: bool,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hs: f32,
    cs: f32,
    over_glass: bool,
) {
    if r[2] <= 0.5 || r[3] <= 0.5 {
        return;
    }
    paint_tile_surface(
        pix,
        r,
        tile_radius(r),
        body.active,
        hot,
        pressed,
        theme,
        xf,
        over_glass,
    );
    let cy = r[1] + r[3] * 0.5;
    let pad_l = 16.0 * hs;
    let (icon_w, tx) = if body.plain_icon {
        let isz = 30.0 * cs;
        let icx = r[0] + pad_l + isz * 0.5;
        ui_icons::draw(
            pix,
            body.icon,
            icx,
            cy,
            isz * 0.95,
            if body.active {
                Rgba::new(1.0, 1.0, 1.0, 0.98)
            } else {
                theme.pal.ink
            },
            xf,
        );
        (isz, r[0] + pad_l + isz + 12.0 * hs)
    } else {
        let badge = BADGE_D * cs;
        if badge > 6.0 {
            let cx = r[0] + pad_l + badge * 0.5;
            paint_badge(
                pix,
                cx,
                cy,
                badge,
                badge * 0.5,
                body.active,
                theme,
                xf,
            );
            ui_icons::draw(
                pix,
                body.icon,
                cx,
                cy,
                badge * 0.56,
                badge_icon_color(theme, body.active),
                xf,
            );
        }
        (badge, r[0] + pad_l + badge + 12.0 * hs)
    };
    let _ = icon_w;
    if r[3] < 44.0 {
        return;
    }
    let max_w = r[0] + r[2] - tx - body.right_reserve - pad_l;
    if max_w <= 8.0 {
        return;
    }
    let (ink, ink2) = tile_ink(theme, body.active);
    draw_text(
        pix,
        text,
        body.title,
        tx,
        cy - 9.5,
        FontId::Bold,
        body.title_px,
        ink,
        s,
        max_w,
    );
    draw_text(
        pix,
        text,
        body.sub,
        tx,
        cy + 10.0,
        FontId::Regular,
        11.0,
        ink2,
        s,
        max_w,
    );
}

/// Battery tile: neutral glass with a bright green progress ring and bolt
/// (Atrium never turns the whole battery tile blue just because it is charging).
#[allow(clippy::too_many_arguments)]
fn paint_battery_tile(
    pix: &mut Pixmap,
    p: &Plan,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    let r = p.lay.battery;
    if r[2] <= 0.5 || r[3] <= 0.5 {
        return;
    }
    paint_tile_surface(
        pix,
        r,
        tile_radius(r),
        false,
        hover == ControlHit::Battery,
        active == Some(ControlHit::Battery),
        theme,
        xf,
        p.over_glass,
    );
    let cy = r[1] + r[3] * 0.5;
    let pad_l = 16.0 * p.hs;
    let badge = BADGE_D * p.cs;
    let (title, sub) = if !data.battery_present {
        ("--".to_string(), if p.en { "No battery" } else { "未检测到" })
    } else {
        let pct = data.battery_pct.clamp(0, 100);
        let sub = if data.charging {
            if p.en { "Charging" } else { "充电中" }
        } else if pct >= 100 {
            if p.en { "Full" } else { "已充满" }
        } else if p.en {
            "Battery"
        } else {
            "电量"
        };
        (format!("{pct}%"), sub)
    };
    if badge > 6.0 {
        let cx = r[0] + pad_l + badge * 0.5;
        let rad = badge * 0.5 - 1.5;
        let pct = data.battery_pct.clamp(0, 100);
        let color = if !data.battery_present {
            theme.pal.ink2
        } else if pct <= 20 && !data.charging {
            Rgba::hex(0xFF5A5F, 1.0)
        } else {
            Rgba::hex(0x30E36D, 1.0)
        };
        fill_circle(
            pix,
            cx,
            cy,
            rad,
            &solid_paint(Rgba::new(1.0, 1.0, 1.0, if ink_is_light(theme) { 0.10 } else { 0.22 })),
            xf,
        );
        stroke_circle(pix, cx, cy, rad, 2.8 * p.cs, color, xf);
        ui_icons::draw(
            pix,
            if data.battery_present { UiIcon::Zap } else { UiIcon::BatteryLow },
            cx,
            cy,
            badge * 0.50,
            color,
            xf,
        );
    }
    let tx = r[0] + pad_l + badge + 12.0 * p.hs;
    let max_w = r[0] + r[2] - tx - 14.0 * p.hs;
    if r[3] >= 44.0 && max_w > 8.0 {
        let (ink, ink2) = tile_ink(theme, false);
        draw_text(
            pix,
            text,
            &title,
            tx,
            cy - 9.5,
            FontId::Bold,
            15.0,
            ink,
            s,
            max_w,
        );
        draw_text(
            pix,
            text,
            sub,
            tx,
            cy + 10.0,
            FontId::Regular,
            11.0,
            ink2,
            s,
            max_w,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_cast_tile(
    pix: &mut Pixmap,
    p: &Plan,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    let body = FeatureContent {
        icon: UiIcon::Cast,
        title: if p.en { "Cast" } else { "投屏" },
        sub: if p.en { "Wireless display" } else { "无线显示器" },
        active: false,
        title_px: 14.5,
        right_reserve: 6.0 * p.hs,
        plain_icon: false,
    };
    paint_feature_tile(
        pix,
        p.lay.cast,
        &body,
        hover == ControlHit::Cast,
        active == Some(ControlHit::Cast),
        theme,
        text,
        s,
        xf,
        p.hs,
        p.cs,
        p.over_glass,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_stage_tile(
    pix: &mut Pixmap,
    p: &Plan,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    let en = p.en;
    let sub = if data.stage_manager {
        if en {
            "On"
        } else {
            "已打开"
        }
    } else if en {
        "Off"
    } else {
        "已关闭"
    };
    let body = FeatureContent {
        icon: UiIcon::Copy,
        title: if en { "Stage Manager" } else { "台前调度" },
        sub,
        active: data.stage_manager,
        title_px: 14.5,
        right_reserve: 6.0 * p.hs,
        plain_icon: true,
    };
    paint_feature_tile(
        pix,
        p.lay.stage_manager,
        &body,
        hover == ControlHit::StageManager,
        active == Some(ControlHit::StageManager),
        theme,
        text,
        s,
        xf,
        p.hs,
        p.cs,
        p.over_glass,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_desktop_tile(
    pix: &mut Pixmap,
    p: &Plan,
    data: &ControlCenterData,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
    hover: ControlHit,
    active: Option<ControlHit>,
) {
    let en = p.en;
    let hidden = data.desktop_icons_hidden;
    let sub = if hidden {
        if en {
            "Hidden"
        } else {
            "已隐藏"
        }
    } else if en {
        "Shown"
    } else {
        "已显示"
    };
    let body = FeatureContent {
        icon: if hidden { UiIcon::EyeOff } else { UiIcon::Eye },
        title: if en {
            "Desktop icons"
        } else {
            "隐藏桌面图标"
        },
        sub,
        active: hidden,
        title_px: 14.5,
        right_reserve: 6.0 * p.hs,
        plain_icon: true,
    };
    paint_feature_tile(
        pix,
        p.lay.desktop_icons,
        &body,
        hover == ControlHit::DesktopIcons,
        active == Some(ControlHit::DesktopIcons),
        theme,
        text,
        s,
        xf,
        p.hs,
        p.cs,
        p.over_glass,
    );
}

/// Circular icon-only button with a small caption underneath.
#[allow(clippy::too_many_arguments)]
fn paint_circle_button(
    pix: &mut Pixmap,
    r: [f32; 4],
    icon: UiIcon,
    _caption: &str,
    active: bool,
    hot: bool,
    pressed: bool,
        _caption_scale: f32,
        over_glass: bool,
        theme: &Theme,
        _text: &mut TextSystem,
        _s: f32,
        xf: Transform,
    ) {
    if r[2] <= 1.0 || r[3] <= 1.0 {
        return;
    }
    let light_ink = ink_is_light(theme);
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    let rad = (r[2].min(r[3]) * 0.5 - 0.5).max(0.0);
    if rad > 0.5 {
        if active {
            let (from, to) = accent_fill(theme);
            let (from, to) = if over_glass {
                (from.with_a(0.72), to.with_a(0.54))
            } else {
                (from.with_a(0.84), to.with_a(0.66))
            };
            if let Some(p) = gradient_paint(
                cx - rad,
                cy - rad,
                cx + rad,
                cy + rad,
                &[(0.0, from), (1.0, to)],
            ) {
                fill_circle(pix, cx, cy, rad, &p, xf);
            }
            if let Some(p) = gradient_paint(
                0.0,
                cy - rad,
                0.0,
                cy,
                &[
                    (0.0, Rgba::new(1.0, 1.0, 1.0, 0.28)),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_circle(pix, cx, cy, rad, &p, xf);
            }
            if hot {
                fill_circle(pix, cx, cy, rad, &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.10)), xf);
            }
            if pressed {
                fill_circle(pix, cx, cy, rad, &solid_paint(Rgba::new(0.0, 0.0, 0.0, 0.10)), xf);
            }
        } else {
            if !over_glass {
                let bg = if light_ink {
                    Rgba::new(0.07, 0.09, 0.15, 0.46)
                } else {
                    Rgba::new(1.0, 1.0, 1.0, 0.50)
                };
                fill_circle(pix, cx, cy, rad, &solid_paint(bg), xf);
            }
            if let Some(p) = gradient_paint(
                0.0,
                cy - rad,
                0.0,
                cy,
                &[
                    (0.0, Rgba::new(1.0, 1.0, 1.0, if light_ink { 0.05 } else { 0.18 })),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_circle(pix, cx, cy, rad, &p, xf);
            }
            if hot || pressed {
                let a = if light_ink {
                    if pressed { 0.24 } else { 0.14 }
                } else if pressed {
                    0.14
                } else {
                    0.08
                };
                fill_circle(pix, cx, cy, rad, &solid_paint(theme.accent.solid.with_a(a)), xf);
            }
        }
        let icol = if active {
            Rgba::new(1.0, 1.0, 1.0, 0.98)
        } else {
            theme.pal.ink
        };
        ui_icons::draw(pix, icon, cx, cy, rad * 0.94, icol, xf);
    }
    // Atrium's circular buttons carry no captions underneath.
}

// ---------------------------------------------------------------------------
// Painting: slider cards
// ---------------------------------------------------------------------------

struct SliderSpec<'a> {
    title: &'a str,
    value: f32,
    muted: bool,
    show_more: bool,
    hot_card: bool,
    hot_more: bool,
    pressed_card: bool,
    pressed_more: bool,
    /// Dark navy pill fill (brightness) instead of a white pill (sound).
    dark_fill: bool,
}

/// Slider card matching Atrium: header title + value, and a full-width pill
/// track holding a small leading icon. The brightness fill is dark navy and
/// the volume fill is white; there is no persistent knob.
#[allow(clippy::too_many_arguments)]
fn paint_slider_card(
    pix: &mut Pixmap,
    p: &Plan,
    card: [f32; 4],
    track: [f32; 4],
    more: [f32; 4],
    spec: &SliderSpec<'_>,
    theme: &Theme,
    text: &mut TextSystem,
    s: f32,
    xf: Transform,
) {
    if card[2] <= 0.5 || card[3] <= 0.5 {
        return;
    }
    let hs = p.hs;
    let cs = p.cs;
    let k = (card[3] / SLIDER_H).clamp(0.0, 1.0);
    let light_ink = ink_is_light(theme);
    paint_tile_surface(
        pix,
        card,
        tile_radius(card),
        false,
        spec.hot_card,
        spec.pressed_card,
        theme,
        xf,
        p.over_glass,
    );

    // Header row: title on the left, percentage on the right.
    let head_cy = card[1] + 17.0 * k;
    let pad_x = 18.0 * hs;
    if card[3] >= 40.0 && card[2] > 40.0 {
        let tx = card[0] + pad_x;
        let value_rx = if spec.show_more && more[2] > 1.0 {
            more[0] - 4.0 * hs
        } else {
            card[0] + card[2] - pad_x
        };
        let (value_str, value_col, value_px) = if spec.muted {
            (
                if p.en {
                    "Muted".to_string()
                } else {
                    "已静音".to_string()
                },
                theme.pal.ink2.fade(0.85),
                12.0,
            )
        } else {
            (
                pct_text(spec.value),
                theme.pal.ink.with_a(0.74),
                12.5,
            )
        };
        let (vf, vw) = fit_text(
            text,
            &value_str,
            FontId::Bold,
            value_px,
            s,
            (card[2] * 0.6).max(10.0),
        );
        let title_max = (value_rx - vw - 8.0 * hs) - tx;
        let title_col = if spec.muted {
            theme.pal.ink3
        } else {
            theme.pal.ink
        };
        draw_text(
            pix,
            text,
            spec.title,
            tx,
            head_cy,
            FontId::Bold,
            13.0,
            title_col,
            s,
            title_max,
        );
        draw_fitted(
            pix,
            text,
            &vf,
            value_rx - vw,
            head_cy,
            FontId::Bold,
            value_px,
            value_col,
            s,
        );
    }

    // Pill track + fill + leading icon.
    if track[2] > 0.5 && track[3] > 0.5 {
        let ty = track[1] + track[3] * 0.5;
        let v = unit(spec.value);
        let tv = (TRACK_VIS * k).max(1.0).min(track[3]);
        let t_rad = tv * 0.5;
        let tbg = if spec.muted {
            if light_ink {
                Rgba::new(1.0, 1.0, 1.0, 0.08)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.15)
            }
        } else if light_ink {
            Rgba::new(1.0, 1.0, 1.0, 0.13)
        } else {
            Rgba::new(1.0, 1.0, 1.0, 0.24)
        };
        fill_rrect(
            pix,
            track[0],
            ty - tv * 0.5,
            track[2],
            tv,
            t_rad,
            &solid_paint(tbg),
            xf,
        );
        let cx = track[0] + v * track[2];
        let fill_x = track[0] + if spec.pressed_card { 2.0 * hs } else { 0.0 };
        let fill_w = (cx - fill_x).max(0.0);
        if fill_w > 0.5 && tv > 1.0 {
            let (from, to) = if spec.dark_fill {
                (
                    theme.accent.from.lerp(Rgba::WHITE, 0.32).with_a(0.94),
                    theme.accent.solid.lerp(Rgba::WHITE, 0.12).with_a(0.88),
                )
            } else if spec.muted {
                (Rgba::new(1.0, 1.0, 1.0, 0.42), Rgba::new(1.0, 1.0, 1.0, 0.34))
            } else {
                (Rgba::new(1.0, 1.0, 1.0, 0.97), Rgba::new(0.93, 0.95, 1.0, 0.95))
            };
            if let Some(gp) = gradient_paint(fill_x, 0.0, fill_x + fill_w, 0.0, &[(0.0, from), (1.0, to)]) {
                fill_rrect(
                    pix,
                    fill_x,
                    ty - tv * 0.5,
                    fill_w,
                    tv,
                    t_rad.min(fill_w * 0.5),
                    &gp,
                    xf,
                );
            }
            // Glossy highlight along the top of the luminous fill.
            if tv > 6.0 {
                if let Some(gp) = gradient_paint(
                    0.0,
                    ty - tv * 0.5,
                    0.0,
                    ty,
                    &[
                        (0.0, Rgba::new(1.0, 1.0, 1.0, 0.35)),
                        (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                    ],
                ) {
                    fill_rrect(
                        pix,
                        fill_x,
                        ty - tv * 0.5,
                        fill_w,
                        tv * 0.5,
                        t_rad.min(fill_w * 0.5),
                        &gp,
                        xf,
                    );
                }
            }
        }

        // Interaction feedback only: a subtle knob appears while dragging,
        // clamped to the pill so it never pokes outside the card.
        if spec.pressed_card && tv > 4.0 {
            let kr = 8.0 * cs;
            let kx = cx.clamp(track[0] + kr, (track[0] + track[2] - kr).max(track[0] + kr));
            fill_circle(
                pix,
                kx,
                ty,
                kr,
                &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.96)),
                xf,
            );
            stroke_circle(
                pix,
                kx,
                ty,
                kr,
                1.5 * cs,
                theme.accent.solid.with_a(0.65),
                xf,
            );
        }
    }

    // Volume detail button (faint circle + chevron, Atrium style).
    if spec.show_more && more[2] > 2.0 && more[3] > 2.0 {
        let mcx = more[0] + more[2] * 0.5;
        let mcy = more[1] + more[3] * 0.5;
        let mr = (more[2].min(more[3]) * 0.5 - 0.5).max(0.0);
        if mr > 0.5 {
            let hot = spec.hot_more || spec.pressed_more;
            let rest = if light_ink {
                Rgba::new(1.0, 1.0, 1.0, 0.10)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.16)
            };
            fill_circle(pix, mcx, mcy, mr, &solid_paint(rest), xf);
            if hot {
                let a = if spec.pressed_more { 0.24 } else { 0.14 };
                fill_circle(pix, mcx, mcy, mr, &solid_paint(theme.accent.solid.with_a(a)), xf);
            }
            let icol = if hot {
                theme.accent.solid
            } else {
                theme.pal.ink.with_a(0.70)
            };
            ui_icons::draw(
                pix,
                UiIcon::ChevronRight,
                mcx,
                mcy,
                (mr * 1.05).max(6.0),
                icol,
                xf,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::theme::ThemeAnim;

    fn theme(dark: bool) -> Theme {
        let s = Settings::default();
        ThemeAnim::new(&s, dark).theme.clone()
    }

    fn zh() -> ControlCenterData {
        ControlCenterData {
            english: false,
            battery_present: true,
            battery_pct: 100,
            charging: false,
            stage_manager: true,
            dark_mode: true,
            notifications_on: true,
            desktop_icons_hidden: false,
            brightness: 0.62,
            volume: 0.80,
            muted: false,
            material: 0.35,
            wifi_connected: true,
            wifi_ssid: "Atrium-5G".into(),
            bluetooth_present: true,
            bluetooth_on: true,
        }
    }

    fn en() -> ControlCenterData {
        ControlCenterData {
            english: true,
            battery_present: true,
            battery_pct: 37,
            charging: true,
            stage_manager: false,
            dark_mode: false,
            notifications_on: false,
            desktop_icons_hidden: true,
            brightness: 0.2,
            volume: 0.5,
            muted: true,
            material: 0.0,
            wifi_connected: false,
            wifi_ssid: String::new(),
            bluetooth_present: true,
            bluetooth_on: false,
        }
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tile_rects(l: &ControlLayout) -> [(&'static str, [f32; 4], ControlHit); 12] {
        [
            ("wifi", l.wifi, ControlHit::Wifi),
            ("bluetooth", l.bluetooth, ControlHit::Bluetooth),
            ("battery", l.battery, ControlHit::Battery),
            ("cast", l.cast, ControlHit::Cast),
            ("stage_manager", l.stage_manager, ControlHit::StageManager),
            ("dark_mode", l.dark_mode, ControlHit::DarkMode),
            ("notifications", l.notifications, ControlHit::Notifications),
            ("settings", l.settings, ControlHit::Settings),
            ("snip", l.snip, ControlHit::Snipping),
            ("desktop_icons", l.desktop_icons, ControlHit::DesktopIcons),
            ("brightness", l.brightness, ControlHit::Brightness),
            ("volume", l.volume, ControlHit::Volume),
        ]
    }

    fn all_rects(l: &ControlLayout) -> [(&'static str, [f32; 4]); 17] {
        [
            ("visible", l.visible),
            ("wifi", l.wifi),
            ("bluetooth", l.bluetooth),
            ("battery", l.battery),
            ("cast", l.cast),
            ("stage_manager", l.stage_manager),
            ("dark_mode", l.dark_mode),
            ("notifications", l.notifications),
            ("settings", l.settings),
            ("snip", l.snip),
            ("desktop_icons", l.desktop_icons),
            ("brightness", l.brightness),
            ("brightness_track", l.brightness_track),
            ("volume", l.volume),
            ("volume_track", l.volume_track),
            ("volume_more", l.volume_more),
            ("close", l.close),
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

    fn contains(outer: [f32; 4], inner: [f32; 4]) -> bool {
        let e = 0.011;
        inner[0] >= outer[0] - e
            && inner[1] >= outer[1] - e
            && inner[0] + inner[2] <= outer[0] + outer[2] + e
            && inner[1] + inner[3] <= outer[1] + outer[3] + e
    }

    fn assert_inside(name: &str, r: [f32; 4], vis: [f32; 4], ctx: &str) {
        assert!(
            r.iter().all(|v| v.is_finite()),
            "{ctx}: {name} has non-finite rect {r:?}"
        );
        assert!(
            r[2] >= 0.0 && r[3] >= 0.0,
            "{ctx}: {name} negative size {r:?}"
        );
        assert!(
            r[0] >= -0.01
                && r[1] >= -0.01
                && r[0] + r[2] <= vis[2] + 0.01
                && r[1] + r[3] <= vis[3] + 0.01,
            "{ctx}: {name} {r:?} leaks outside visible {vis:?}"
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_at(
        data: &ControlCenterData,
        th: &Theme,
        w: f32,
        h: f32,
        scale: f32,
        hover: ControlHit,
        active: Option<ControlHit>,
        ts: &mut TextSystem,
    ) -> Pixmap {
        let pw = (w * scale).round().max(1.0) as u32;
        let ph = (h * scale).round().max(1.0) as u32;
        let mut pix = Pixmap::new(pw, ph).unwrap();
        paint_control_center(&mut pix, data, th, ts, scale, hover, active);
        pix
    }

    fn render(
        data: &ControlCenterData,
        th: &Theme,
        hover: ControlHit,
        active: Option<ControlHit>,
        ts: &mut TextSystem,
    ) -> Pixmap {
        render_at(data, th, PREF_W, PREF_H, 1.0, hover, active, ts)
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
        assert_eq!(a.width(), b.width());
        assert_eq!(a.height(), b.height());
        a.data()
            .iter()
            .zip(b.data().iter())
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum()
    }

    /// Asserts that every pixel changed between `a` and `b` lies inside `r`
    /// (with a small anti-aliasing tolerance).
    fn assert_diff_inside(a: &Pixmap, b: &Pixmap, r: [f32; 4], tol: f32, label: &str) {
        assert_eq!(a.width(), b.width());
        assert_eq!(a.height(), b.height());
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for y in 0..a.height() {
            for x in 0..a.width() {
                if px(a, x, y) != px(b, x, y) {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        assert!(max_x >= min_x, "{label}: no changed pixels");
        assert!(
            min_x as f32 >= r[0] - tol
                && max_x as f32 <= r[0] + r[2] + tol
                && min_y as f32 >= r[1] - tol
                && max_y as f32 <= r[1] + r[3] + tol,
            "{label}: changed pixels outside {r:?}: x {min_x}..{max_x}, y {min_y}..{max_y}"
        );
    }

    #[test]
    fn layout_fits_panel_at_420_and_360() {
        let _g = lock();
        let mut ts = TextSystem::new();
        for (mw, mh) in [
            (420.0f32, 470.0f32),
            (420.0, 468.0),
            (420.0, 600.0),
            (360.0, 470.0),
            (360.0, 520.0),
        ] {
            let l = layout(&zh(), &mut ts, mw, mh);
            let ctx = format!("{mw}x{mh}");
            assert!(l.visible[0].abs() < 1e-4 && l.visible[1].abs() < 1e-4);
            let expected_w = PREF_W.min(mw);
            assert!(
                (l.visible[2] - expected_w).abs() < 0.01,
                "{ctx}: visible width {:?}",
                l.visible
            );
            assert!(
                l.visible[3] <= mh + 0.01 && (l.visible[3] - PREF_H).abs() < 0.01,
                "{ctx}: visible height {:?}",
                l.visible
            );
            for (name, r) in all_rects(&l) {
                assert_inside(name, r, l.visible, &ctx);
            }
        }
        // At the preferred size the tiles match the Atrium proportions:
        // 336 content width, 163/163 columns, 150 tall left tile, 70 side tiles,
        // 68 rows, 60 circles, 54 sliders.
        let l = layout(&zh(), &mut ts, 420.0, 470.0);
        assert!((l.wifi[2] - 163.0).abs() <= 1.0, "left tile width {}", l.wifi[2]);
        assert!(
            (l.wifi[3] + l.bluetooth[3] - 150.0).abs() < 0.01,
            "tall tile height {}",
            l.wifi[3] + l.bluetooth[3]
        );
        assert!(
            (l.battery[2] - 163.0).abs() <= 1.0,
            "battery width {}",
            l.battery[2]
        );
        assert!(
            (l.battery[3] - 70.0).abs() <= 0.5,
            "battery height {}",
            l.battery[3]
        );
        assert!(
            (l.stage_manager[2] - 163.0).abs() <= 1.0,
            "stage width {}",
            l.stage_manager[2]
        );
        assert!(
            (l.stage_manager[3] - 68.0).abs() < 0.01,
            "stage height {}",
            l.stage_manager[3]
        );
        assert!((l.dark_mode[2] - CIRCLE_D).abs() < 0.01);
        assert!((l.dark_mode[3] - CIRCLE_D).abs() < 0.01);
        assert!(
            (l.desktop_icons[2] - 163.0).abs() <= 1.0,
            "desktop width {}",
            l.desktop_icons[2]
        );
        assert!((l.brightness[3] - 54.0).abs() < 0.01);
        assert!((l.volume[3] - 54.0).abs() < 0.01);
        assert!((l.brightness[2] - 336.0).abs() < 0.01);
        // Atrium has no close X inside the panel.
        assert_eq!((l.close[2], l.close[3]), (0.0, 0.0));
    }

    #[test]
    fn tile_rects_never_overlap_and_contained_parts_stay_put() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let cases = [zh(), en(), ControlCenterData::default()];
        let sizes = [
            (420.0f32, 468.0f32),
            (420.0, 470.0),
            (400.0, 520.0),
            (390.0, 500.0),
            (360.0, 470.0),
            (360.0, 380.0),
            (330.0, 300.0),
            (280.0, 468.0),
            (240.0, 468.0),
            (200.0, 200.0),
        ];
        for data in &cases {
            for (mw, mh) in sizes {
                let ctx = format!("{mw}x{mh}");
                let l = layout(data, &mut ts, mw, mh);
                let rs = tile_rects(&l);
                for (name, r, _) in rs {
                    assert!(
                        r[2] > 0.0 && r[3] > 0.0,
                        "{ctx}: {name} collapsed: {r:?}"
                    );
                    assert_inside(name, r, l.visible, &ctx);
                }
                for i in 0..rs.len() {
                    for j in i + 1..rs.len() {
                        let (na, ra, _) = rs[i];
                        let (nb, rb, _) = rs[j];
                        assert!(
                            !overlaps(ra, rb),
                            "{ctx}: {na} {ra:?} overlaps {nb} {rb:?}"
                        );
                    }
                }
                // Tracks and the chevron live inside their card, and the
                // chevron never overlaps the volume track.
                assert!(contains(l.brightness, l.brightness_track), "{ctx}: brightness track");
                assert!(contains(l.volume, l.volume_track), "{ctx}: volume track");
                assert!(contains(l.volume, l.volume_more), "{ctx}: volume more");
                assert!(
                    !overlaps(l.volume_track, l.volume_more),
                    "{ctx}: volume track/more overlap: {:?} {:?}",
                    l.volume_track,
                    l.volume_more
                );
                assert!(
                    l.brightness_track[2] > 0.0 && l.volume_track[2] > 0.0,
                    "{ctx}: collapsed tracks"
                );
                // Close sits inside the battery tile and never overlaps its content area.
                assert!(contains(l.visible, l.close), "{ctx}: close inside visible");
                assert!(contains(l.battery, l.close), "{ctx}: close inside battery");
            }
        }
    }

    #[test]
    fn layout_adapts_to_360_and_height_cap() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let l300 = layout(&zh(), &mut ts, 300.0, 470.0);
        let l360 = layout(&zh(), &mut ts, 360.0, 470.0);
        assert!((l360.visible[2] - 360.0).abs() < 0.01);
        assert!(l300.wifi[2] < l360.wifi[2]);
        assert!(l300.battery[2] < l360.battery[2]);
        assert!(l300.stage_manager[2] < l360.stage_manager[2]);
        assert!(l300.desktop_icons[2] < l360.desktop_icons[2]);
        // Circular buttons keep their touch size; everything spans the content box.
        assert!((l360.dark_mode[2] - CIRCLE_D).abs() < 0.01);
        let right360 = 360.0 - 12.0;
        for (name, r) in [
            ("battery", l360.battery),
            ("cast", l360.cast),
            ("desktop_icons", l360.desktop_icons),
            ("brightness", l360.brightness),
            ("volume", l360.volume),
        ] {
            assert!(
                (r[0] + r[2] - right360).abs() < 0.01,
                "{name} right edge {} != {right360}",
                r[0] + r[2]
            );
        }
        // The two circular buttons are centred at quarter points of the right
        // column instead of being flush with its right edge.
        let notif_cx = l360.notifications[0] + l360.notifications[2] * 0.5;
        let col_x = l360.battery[0];
        let col_w = l360.battery[2];
        assert!((notif_cx - (col_x + col_w * 0.75)).abs() < 0.01);
        assert!(l360.stage_manager[2] >= 160.0, "stage {}", l360.stage_manager[2]);
        assert!(
            l360.desktop_icons[2] >= 160.0,
            "desktop {}",
            l360.desktop_icons[2]
        );
        // Height capping compresses every row proportionally.
        let short = layout(&zh(), &mut ts, 420.0, 300.0);
        assert!((short.visible[3] - 300.0).abs() < 0.01);
        assert!(short.volume[1] + short.volume[3] <= 300.0 + 0.01);
        assert!(short.brightness[3] < l360.brightness[3]);
        assert!(short.volume[3] < l360.volume[3]);
        // Wider than the preferred width never grows past the Atrium column.
        let wide = layout(&zh(), &mut ts, 900.0, 900.0);
        assert!((wide.visible[2] - PREF_W).abs() < 0.01);
        assert!((wide.visible[3] - PREF_H).abs() < 0.01);
    }

    #[test]
    fn hit_test_matches_every_tile_and_slider_track() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let data = zh();
        for (mw, mh, scale) in [
            (420.0f32, 470.0f32, 1.0f32),
            (420.0, 468.0, 1.0),
            (360.0, 470.0, 1.0),
            (420.0, 300.0, 1.0),
            (280.0, 468.0, 1.0),
        ] {
            let ctx = format!("{mw}x{mh}");
            let l = layout(&data, &mut ts, mw, mh);
            for (name, r, hit) in tile_rects(&l) {
                let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
                assert_eq!(
                    hit_test(&data, &mut ts, mw, mh, cx, cy),
                    hit,
                    "{ctx}: {name} centre"
                );
                let ix = (r[2] * 0.12).min(3.0);
                let iy = (r[3] * 0.12).min(3.0);
                for (px_, py_) in [
                    (r[0] + ix, r[1] + iy),
                    (r[0] + r[2] - ix, r[1] + iy),
                    (r[0] + ix, r[1] + r[3] - iy),
                    (r[0] + r[2] - ix, r[1] + r[3] - iy),
                ] {
                    assert_eq!(
                        hit_test(&data, &mut ts, mw, mh, px_, py_),
                        hit,
                        "{ctx}: {name} inset point ({px_}, {py_})"
                    );
                }
                let _ = scale;
            }
            for (track, hit) in [
                (l.brightness_track, ControlHit::Brightness),
                (l.volume_track, ControlHit::Volume),
            ] {
                let cy = track[1] + track[3] * 0.5;
                for f in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
                    let lx = track[0] + track[2] * f;
                    assert_eq!(
                        hit_test(&data, &mut ts, mw, mh, lx, cy),
                        hit,
                        "{ctx}: {hit:?} track at {f}"
                    );
                }
            }
            let mc = (l.volume_more[0] + l.volume_more[2] * 0.5, l.volume_more[1] + l.volume_more[3] * 0.5);
            assert_eq!(
                hit_test(&data, &mut ts, mw, mh, mc.0, mc.1),
                ControlHit::VolumeMore,
                "{ctx}: volume chevron"
            );
            // There is no close X inside the Atrium-style panel.
            assert_eq!((l.close[2], l.close[3]), (0.0, 0.0), "{ctx}: close rect");
            // Padding, gutters and outside points hit nothing.
            let seam = l.bluetooth[1];
            let bx = l.battery[0] + l.battery[2] * 0.5;
            let gy = (l.battery[1] + l.battery[3] + l.cast[1]) * 0.5;
            let sx = (l.stage_manager[0] + l.stage_manager[2] + l.dark_mode[0]) * 0.5;
            // Wi-Fi and Bluetooth are adjacent (the seam belongs to Bluetooth),
            // so probe the left gutter at the seam height instead.
            let probes = [
                (1.0, 1.0),
                (l.visible[2] * 0.5, 1.0),
                (l.wifi[0] - 4.0, seam),
                (bx, gy),
                (sx, l.dark_mode[1] + 10.0),
                (l.visible[2] - 1.0, l.visible[3] * 0.5),
                (-1.0, 10.0),
                (10.0, -1.0),
                (l.visible[2] + 5.0, l.visible[3] * 0.5),
                (l.visible[2] * 0.5, l.visible[3] + 5.0),
                (f32::NAN, 10.0),
                (10.0, f32::NAN),
                (10.0, f32::INFINITY),
                (f32::NEG_INFINITY, 10.0),
            ];
            for (lx, ly) in probes {
                assert_eq!(
                    hit_test(&data, &mut ts, mw, mh, lx, ly),
                    ControlHit::None,
                    "{ctx}: probe ({lx}, {ly}) should miss"
                );
            }
        }
        // Degenerate caps never panic and never hit.
        for (mw, mh) in [(0.0f32, 0.0f32), (1.0, 1.0), (f32::NAN, 100.0), (100.0, f32::INFINITY)] {
            assert_eq!(hit_test(&data, &mut ts, mw, mh, 0.5, 0.5), ControlHit::None);
        }
    }

    #[test]
    fn slider_value_maps_endpoints_midpoint_and_clamps() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let l = layout(&zh(), &mut ts, 420.0, 470.0);
        for (hit, track) in [
            (ControlHit::Brightness, l.brightness_track),
            (ControlHit::Volume, l.volume_track),
        ] {
            let at = |x: f32| slider_value(&l, hit, x).unwrap();
            assert!(at(track[0] - 1000.0).abs() < 1e-6, "{hit:?} left clamp");
            assert!(at(track[0]).abs() < 1e-6, "{hit:?} left endpoint");
            assert!((at(track[0] + track[2] * 0.25) - 0.25).abs() < 1e-5, "{hit:?} quarter");
            assert!((at(track[0] + track[2] * 0.5) - 0.5).abs() < 1e-5, "{hit:?} midpoint");
            assert!((at(track[0] + track[2] * 0.75) - 0.75).abs() < 1e-5, "{hit:?} 3/4");
            assert!((at(track[0] + track[2]) - 1.0).abs() < 1e-6, "{hit:?} right endpoint");
            assert!((at(track[0] + track[2] + 1000.0) - 1.0).abs() < 1e-6, "{hit:?} right clamp");
            assert_eq!(slider_value(&l, hit, f32::NAN), None);
            assert_eq!(slider_value(&l, hit, f32::INFINITY), None);
            // Round trip: the knob centre maps back to the same value.
            for v in [0.0f32, 0.2, 0.62, 0.8, 1.0] {
                let x = track[0] + track[2] * v;
                let back = slider_value(&l, hit, x).unwrap();
                assert!((back - v).abs() < 1e-5, "{hit:?} round trip {v} -> {back}");
            }
        }
        for hit in [
            ControlHit::None,
            ControlHit::Wifi,
            ControlHit::Battery,
            ControlHit::VolumeMore,
            ControlHit::DarkMode,
            ControlHit::DesktopIcons,
        ] {
            assert_eq!(slider_value(&l, hit, 100.0), None, "{hit:?} is not a slider");
        }
        // Degenerate layouts have no slider value.
        let zero = ControlLayout::default();
        assert_eq!(slider_value(&zero, ControlHit::Brightness, 10.0), None);
        assert_eq!(slider_value(&zero, ControlHit::Volume, 10.0), None);
        // Tiny panels still map their tiny tracks from 0 to 1.
        let tiny = layout(&zh(), &mut ts, 200.0, 200.0);
        assert!(tiny.brightness_track[2] > 0.0);
        let t = tiny.brightness_track;
        assert!(slider_value(&tiny, ControlHit::Brightness, t[0]).unwrap().abs() < 1e-6);
        assert!((slider_value(&tiny, ControlHit::Brightness, t[0] + t[2]).unwrap() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn paints_non_empty_with_transparent_rounded_corners_dark_and_light() {
        let _g = lock();
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            for data in [zh(), en(), ControlCenterData::default()] {
                for scale in [1.0f32, 1.25, 1.5] {
                    let pix = render_at(
                        &data,
                        &th,
                        PREF_W,
                        PREF_H,
                        scale,
                        ControlHit::None,
                        None,
                        &mut ts,
                    );
                    let w = (PREF_W * scale).round() as u32;
                    let h = (PREF_H * scale).round() as u32;
                    assert_eq!((pix.width(), pix.height()), (w, h));
                    let lit = lit_count(&pix);
                    assert!(
                        lit > 40_000,
                        "panel painted too few pixels: {lit} (dark={dark}, scale={scale})"
                    );
                    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                        assert_eq!(
                            px(&pix, x, y)[3],
                            0,
                            "corner ({x},{y}) should be transparent at scale {scale} (dark={dark})"
                        );
                    }
                    // Body pixel between rows (left padding) is nearly opaque.
                    let body = px(&pix, (8.0 * scale) as u32, (234.0 * scale) as u32)[3];
                    assert!(
                        body > 190,
                        "glass body alpha {body} too low (dark={dark}, scale={scale})"
                    );
                }
            }
        }
    }

    #[test]
    fn material_controls_frost_density() {
        let _g = lock();
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            let mut a = zh();
            let mut b = zh();
            a.material = 0.0;
            b.material = 1.0;
            let pa = render(&a, &th, ControlHit::None, None, &mut ts);
            let pb = render(&b, &th, ControlHit::None, None, &mut ts);
            let diff = pixel_diff(&pa, &pb);
            assert!(
                diff > 100_000,
                "material 0 vs 1 barely changes pixels ({diff}, dark={dark})"
            );
            // The glass body gets more opaque as material rises.
            let aa = px(&pa, 8, 234)[3];
            let ab = px(&pb, 8, 234)[3];
            assert!(
                ab > aa,
                "material 1 should be denser: {ab} vs {aa} (dark={dark})"
            );
            assert!(ab >= 250, "material 1 body alpha {ab} (dark={dark})");
            // Out-of-range and NaN material clamp to the endpoints.
            let mut c = zh();
            c.material = 5.0;
            let mut d = zh();
            d.material = -2.0;
            let mut n = zh();
            n.material = f32::NAN;
            let pc = render(&c, &th, ControlHit::None, None, &mut ts);
            let pd = render(&d, &th, ControlHit::None, None, &mut ts);
            let pn = render(&n, &th, ControlHit::None, None, &mut ts);
            assert_eq!(pixel_diff(&pb, &pc), 0, "material > 1 should clamp");
            assert_eq!(pixel_diff(&pa, &pd), 0, "material < 0 should clamp");
            assert_eq!(pixel_diff(&pa, &pn), 0, "NaN material should be 0");
        }
    }

    #[test]
    fn on_and_off_states_change_their_own_tiles() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let base = ControlCenterData {
            english: false,
            battery_present: true,
            battery_pct: 80,
            charging: false,
            stage_manager: false,
            dark_mode: false,
            notifications_on: false,
            desktop_icons_hidden: false,
            brightness: 0.62,
            volume: 0.80,
            muted: false,
            material: 0.35,
            wifi_connected: false,
            wifi_ssid: String::new(),
            bluetooth_present: false,
            bluetooth_on: false,
        };
        type ToggleMut = fn(&mut ControlCenterData);
        let toggles: [(ToggleMut, &'static str); 5] = [
            (|d| d.charging = true, "battery"),
            (|d| d.stage_manager = true, "stage_manager"),
            (|d| d.dark_mode = true, "dark_mode"),
            (|d| d.notifications_on = true, "notifications"),
            (|d| d.desktop_icons_hidden = true, "desktop_icons"),
        ];
        for dark in [true, false] {
            let th = theme(dark);
            let l = layout(&base, &mut ts, 420.0, 470.0);
            let off = render(&base, &th, ControlHit::None, None, &mut ts);
            for (f, name) in toggles {
                let mut on_data = base.clone();
                f(&mut on_data);
                let on = render(&on_data, &th, ControlHit::None, None, &mut ts);
                let r = tile_rects(&l)
                    .into_iter()
                    .find(|(n, _, _)| *n == name)
                    .unwrap()
                    .1;
                let diff = pixel_diff(&off, &on);
                assert!(
                    diff > 2_000,
                    "{name} on/off barely changes pixels ({diff}, dark={dark})"
                );
                assert_diff_inside(&off, &on, r, 2.0, name);
            }
        }
        // Battery absent renders differently from a present battery.
        let mut no_b = base.clone();
        no_b.battery_present = false;
        let th = theme(true);
        let with = render(&base, &th, ControlHit::None, None, &mut ts);
        let without = render(&no_b, &th, ControlHit::None, None, &mut ts);
        let l = layout(&base, &mut ts, 420.0, 470.0);
        assert!(pixel_diff(&with, &without) > 1_000);
        assert_diff_inside(&with, &without, l.battery, 2.0, "battery absent");
    }

    #[test]
    fn muted_volume_and_slider_values_change_pixels_inside_cards() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let base = zh();
        for dark in [true, false] {
            let th = theme(dark);
            let l = layout(&base, &mut ts, 420.0, 470.0);
            let normal = render(&base, &th, ControlHit::None, None, &mut ts);

            let mut muted = base.clone();
            muted.muted = true;
            let pm = render(&muted, &th, ControlHit::None, None, &mut ts);
            assert!(
                pixel_diff(&normal, &pm) > 2_000,
                "mute state barely changed pixels (dark={dark})"
            );
            // The filled track carries a soft glow that spills a few px past
            // the slider card edge.
            assert_diff_inside(&normal, &pm, l.volume, 18.0, "muted volume");

            // Changing one slider only repaints that slider's card.
            for (name, r, set) in [
                ("brightness", l.brightness, 0.05f32),
                ("volume", l.volume, 0.04f32),
            ] {
                let mut d = base.clone();
                if name == "brightness" {
                    d.brightness = set;
                } else {
                    d.volume = set;
                }
                let p = render(&d, &th, ControlHit::None, None, &mut ts);
                assert!(
                    pixel_diff(&normal, &p) > 500,
                    "{name} value change barely changed pixels"
                );
                assert_diff_inside(&normal, &p, r, 18.0, name);
            }

            // Percent display clamps out-of-range and sanitises NaN values.
            let mut x = base.clone();
            x.brightness = 9.0;
            x.volume = -3.0;
            let px_ = render(&x, &th, ControlHit::None, None, &mut ts);
            let mut y = base.clone();
            y.brightness = 1.0;
            y.volume = 0.0;
            let py = render(&y, &th, ControlHit::None, None, &mut ts);
            assert_eq!(pixel_diff(&px_, &py), 0, "slider values should clamp");

            let mut z = base.clone();
            z.brightness = f32::NAN;
            z.volume = f32::NAN;
            let pz = render(&z, &th, ControlHit::None, None, &mut ts);
            let mut z0 = base.clone();
            z0.brightness = 0.0;
            z0.volume = 0.0;
            let pz0 = render(&z0, &th, ControlHit::None, None, &mut ts);
            assert_eq!(pixel_diff(&pz, &pz0), 0, "NaN slider values should be 0");
        }
    }

    #[test]
    fn hover_highlights_only_the_hovered_control() {
        let _g = lock();
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            let data = zh();
            let l = layout(&data, &mut ts, 420.0, 470.0);
            let base = render(&data, &th, ControlHit::None, None, &mut ts);
            let mut controls: Vec<(&'static str, [f32; 4], ControlHit)> = tile_rects(&l).to_vec();
            controls.push(("volume_more", l.volume_more, ControlHit::VolumeMore));
            for (name, r, hit) in controls {
                let hov = render(&data, &th, hit, None, &mut ts);
                let diff = pixel_diff(&base, &hov);
                assert!(
                    diff > 300,
                    "{name} hover did not change pixels ({diff}, dark={dark})"
                );
                assert_diff_inside(&base, &hov, r, 2.0, name);
            }
            // Alternate states (charging, muted, disconnected) stay confined too.
            let alt = en();
            let la = layout(&alt, &mut ts, 420.0, 470.0);
            let base_a = render(&alt, &th, ControlHit::None, None, &mut ts);
            for (name, r, hit) in [
                ("wifi", la.wifi, ControlHit::Wifi),
                ("battery", la.battery, ControlHit::Battery),
                ("stage_manager", la.stage_manager, ControlHit::StageManager),
                ("volume", la.volume, ControlHit::Volume),
                ("volume_more", la.volume_more, ControlHit::VolumeMore),
            ] {
                let hov = render(&alt, &th, hit, None, &mut ts);
                assert!(
                    pixel_diff(&base_a, &hov) > 300,
                    "{name} hover did not change pixels on alternate state (dark={dark})"
                );
                assert_diff_inside(&base_a, &hov, r, 2.0, name);
            }
        }
    }

    #[test]
    fn pressed_state_and_dragging_knob_render_inside_their_rects() {
        let _g = lock();
        let mut ts = TextSystem::new();
        for dark in [true, false] {
            let th = theme(dark);
            let data = zh();
            let l = layout(&data, &mut ts, 420.0, 470.0);
            let base = render(&data, &th, ControlHit::None, None, &mut ts);
            let mut controls: Vec<(&'static str, [f32; 4], ControlHit)> = tile_rects(&l).to_vec();
            controls.push(("volume_more", l.volume_more, ControlHit::VolumeMore));
            for (name, r, hit) in controls {
                let pressed = render(&data, &th, ControlHit::None, Some(hit), &mut ts);
                let diff = pixel_diff(&base, &pressed);
                assert!(
                    diff > 300,
                    "{name} pressed state did not change pixels ({diff}, dark={dark})"
                );
                assert_diff_inside(&base, &pressed, r, 22.0, name);
            }
            // Some(ControlHit::None) is the same as no pressed control.
            let none = render(&data, &th, ControlHit::None, Some(ControlHit::None), &mut ts);
            assert_eq!(pixel_diff(&base, &none), 0);
        }
        // The dragged knob stays inside its card at both extremes.
        let th = theme(true);
        let l = layout(&zh(), &mut ts, 420.0, 470.0);
        for v in [0.0f32, 0.5, 1.0] {
            let mut d = zh();
            d.brightness = v;
            d.volume = v;
            let base = render(&d, &th, ControlHit::None, None, &mut ts);
            for (hit, r, name) in [
                (ControlHit::Brightness, l.brightness, "brightness knob"),
                (ControlHit::Volume, l.volume, "volume knob"),
            ] {
                let dragging = render(&d, &th, ControlHit::None, Some(hit), &mut ts);
                assert!(
                    pixel_diff(&base, &dragging) > 300,
                    "{name} at {v} did not render"
                );
                assert_diff_inside(&base, &dragging, r, 22.0, name);
            }
        }
    }

    #[test]
    fn long_wifi_name_is_ellipsized_and_empty_names_fall_back() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let max_w = 72.0;
        let long = "超长超长超长超长超长超长超长超长_Home_Network_5GHz";
        let fitted = ellipsize(&mut ts, long, FontId::Regular, 10.5, max_w);
        assert!(fitted.ends_with('…'), "expected ellipsis, got {fitted:?}");
        assert!(
            ts.width(&fitted, FontId::Regular, 10.5) <= max_w + 0.01,
            "ellipsized text still overflows: {fitted:?}"
        );
        assert_eq!(ellipsize(&mut ts, "short", FontId::Regular, 10.5, max_w), "short");
        assert_eq!(ellipsize(&mut ts, "anything", FontId::Regular, 10.5, 0.0), "");
        assert_eq!(ellipsize(&mut ts, "anything", FontId::Regular, 10.5, -5.0), "");
        assert_eq!(ellipsize(&mut ts, "", FontId::Regular, 10.5, max_w), "");
        // Even the ellipsis alone does not fit.
        assert_eq!(ellipsize(&mut ts, long, FontId::Regular, 10.5, 2.0), "");

        // Connectivity rows paint safely at the narrowest standard width.
        for english in [false, true] {
            let mut data = zh();
            data.english = english;
            for dark in [true, false] {
                let pix = render_at(
                    &data,
                    &theme(dark),
                    360.0,
                    PREF_H,
                    1.0,
                    ControlHit::Wifi,
                    Some(ControlHit::Wifi),
                    &mut ts,
                );
                assert!(lit_count(&pix) > 30_000);
            }
        }
        let pix = render(&zh(), &theme(false), ControlHit::None, None, &mut ts);
        assert!(lit_count(&pix) > 30_000);
    }

    #[test]
    fn state_labels_follow_both_languages() {
        // Wi-Fi / Bluetooth tiles show live adapter state; without a detected
        // radio they fall back to a Windows Settings shortcut.
        let mut d = ControlCenterData::default();
        assert_eq!(wifi_sub(&d), "未连接");
        assert_eq!(bluetooth_sub(&d), "打开系统设置");
        d.english = true;
        assert_eq!(wifi_sub(&d), "Not connected");
        assert_eq!(bluetooth_sub(&d), "Open Windows Settings");
        d.wifi_connected = true;
        d.wifi_ssid = "1703-5G".into();
        d.bluetooth_present = true;
        d.bluetooth_on = true;
        assert_eq!(wifi_sub(&d), "1703-5G");
        assert_eq!(bluetooth_sub(&d), "On");
        d.bluetooth_on = false;
        assert_eq!(bluetooth_sub(&d), "Off");
        d.english = false;
        assert_eq!(bluetooth_sub(&d), "已关闭");
        d.bluetooth_on = true;
        assert_eq!(bluetooth_sub(&d), "已打开");

        // Battery states.
        let mut b = ControlCenterData::default();
        let (icon, title, sub, on) = battery_texts(&b);
        assert_eq!(
            (icon, title.as_str(), sub, on),
            (UiIcon::BatteryLow, "--", "未检测到", false)
        );
        b.english = true;
        let (_, _, sub, _) = battery_texts(&b);
        assert_eq!(sub, "No battery");
        b.english = false;
        b.battery_present = true;
        b.battery_pct = 100;
        let (icon, title, sub, on) = battery_texts(&b);
        assert_eq!(
            (icon, title.as_str(), sub, on),
            (UiIcon::BatteryFull, "100%", "已充满", false)
        );
        b.battery_pct = 15;
        let (icon, title, sub, on) = battery_texts(&b);
        assert_eq!(
            (icon, title.as_str(), sub, on),
            (UiIcon::BatteryLow, "15%", "电量", false)
        );
        b.charging = true;
        b.english = true;
        let (icon, title, sub, on) = battery_texts(&b);
        assert_eq!(
            (icon, title.as_str(), sub, on),
            (UiIcon::BatteryCharging, "15%", "Charging", true)
        );
        b.charging = false;
        b.battery_pct = 100;
        let (_, _, sub, _) = battery_texts(&b);
        assert_eq!(sub, "Full");
        // Out-of-range percentages clamp for display and icon choice.
        b.battery_pct = 250;
        let (icon, title, _, _) = battery_texts(&b);
        assert_eq!((icon, title.as_str()), (UiIcon::BatteryFull, "100%"));
        b.battery_pct = -7;
        let (icon, title, _, _) = battery_texts(&b);
        assert_eq!((icon, title.as_str()), (UiIcon::BatteryLow, "0%"));

        // Percent formatting for the sliders.
        assert_eq!(pct_text(0.62), "62%");
        assert_eq!(pct_text(0.8), "80%");
        assert_eq!(pct_text(0.0), "0%");
        assert_eq!(pct_text(1.0), "100%");
        assert_eq!(pct_text(f32::NAN), "0%");
        assert_eq!(pct_text(7.0), "100%");
        assert_eq!(pct_text(-1.0), "0%");
    }

    #[test]
    fn compact_and_tiny_sizes_never_panic_or_leak_rects() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let data = zh();
        let sizes = [
            (0.0f32, 0.0f32),
            (0.0, 468.0),
            (420.0, 0.0),
            (1.0, 1.0),
            (20.0, 20.0),
            (80.0, 120.0),
            (150.0, 150.0),
            (240.0, 468.0),
            (300.0, 300.0),
            (360.0, 250.0),
            (420.0, 470.0),
            (420.0, 900.0),
            (f32::NAN, 500.0),
            (400.0, f32::INFINITY),
            (-10.0, -10.0),
        ];
        for (mw, mh) in sizes {
            let ctx = format!("{mw}x{mh}");
            let l = layout(&data, &mut ts, mw, mh);
            assert!(
                l.visible.iter().all(|v| v.is_finite() && *v >= 0.0),
                "{ctx}: visible {:?}",
                l.visible
            );
            for (name, r) in all_rects(&l) {
                assert_inside(name, r, l.visible, &ctx);
            }
            for (lx, ly) in [
                (0.0, 0.0),
                (mw * 0.5, mh * 0.5),
                (l.visible[2] * 0.5, l.visible[3] * 0.5),
                (mw, mh),
                (-5.0, 3.0),
                (f32::NAN, 0.0),
            ] {
                let _ = hit_test(&data, &mut ts, mw, mh, lx, ly);
            }
            let _ = slider_value(&l, ControlHit::Brightness, l.brightness_track[0]);
            let _ = slider_value(&l, ControlHit::Volume, l.volume_track[0] + 1.0);
            // Painting at the resulting logical size must not panic.
            let pw = l.visible[2].clamp(1.0, 420.0).round() as u32;
            let ph = l.visible[3].clamp(1.0, 468.0).round() as u32;
            for dark in [true, false] {
                let mut pix = Pixmap::new(pw, ph).unwrap();
                paint_control_center(
                    &mut pix,
                    &data,
                    &theme(dark),
                    &mut ts,
                    1.0,
                    ControlHit::StageManager,
                    Some(ControlHit::Volume),
                );
            }
        }
        // Degenerate scales fall back to 1.0 and never panic.
        let th = theme(true);
        for s in [0.0f32, -2.0, f32::NAN, 0.01, 2.0] {
            let mut pix = Pixmap::new(16, 16).unwrap();
            paint_control_center(&mut pix, &data, &th, &mut ts, s, ControlHit::Wifi, Some(ControlHit::Wifi));
        }
        let mut one = Pixmap::new(1, 1).unwrap();
        paint_control_center(&mut one, &data, &th, &mut ts, 1.0, ControlHit::None, None);
        if let Some(mut empty) = Pixmap::new(0, 0) {
            paint_control_center(&mut empty, &data, &th, &mut ts, 1.0, ControlHit::None, None);
        }
        // Layout itself never panics on NaN / infinite caps.
        for (mw, mh) in [
            (f32::NAN, f32::NAN),
            (f32::INFINITY, f32::INFINITY),
            (f32::NEG_INFINITY, 400.0),
            (400.0, f32::NAN),
        ] {
            let l = layout(&data, &mut ts, mw, mh);
            assert!(l.visible.iter().all(|v| v.is_finite()));
            for (_, r) in all_rects(&l) {
                assert!(r.iter().all(|v| v.is_finite()));
            }
        }
    }

    #[test]
    fn paint_clears_previous_content_and_keeps_rounded_corners() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let mut pix = Pixmap::new(420, 468).unwrap();
        for c in pix.data_mut().as_chunks_mut::<4>().0 {
            *c = [255, 0, 255, 255];
        }
        paint_control_center(
            &mut pix,
            &zh(),
            &theme(true),
            &mut ts,
            1.0,
            ControlHit::None,
            None,
        );
        for (x, y) in [(0, 0), (419, 0), (0, 467), (419, 467), (1, 1), (418, 1)] {
            assert_eq!(
                px(&pix, x, y)[3],
                0,
                "corner ({x},{y}) should be cleared/transparent"
            );
        }
        // The content was actually replaced by the panel glass, not magenta.
        let c = px(&pix, 210, 234);
        assert!(c[3] > 190, "body not painted: {c:?}");
        assert!(!(c[0] == 255 && c[1] == 0 && c[2] == 255), "old content leaked");

        // A pixmap smaller than the preferred size is fully covered (no leak)
        // and content is clipped to it.
        let mut small = Pixmap::new(300, 220).unwrap();
        paint_control_center(
            &mut small,
            &zh(),
            &theme(false),
            &mut ts,
            1.0,
            ControlHit::Wifi,
            Some(ControlHit::Brightness),
        );
        assert!(lit_count(&small) > 20_000);
        assert_eq!(px(&small, 0, 0)[3], 0);
        assert_eq!(px(&small, 299, 0)[3], 0);
        assert_eq!(px(&small, 0, 219)[3], 0);
        assert_eq!(px(&small, 299, 219)[3], 0);
    }

    #[test]
    fn hover_and_active_combined_render_every_combination_safely() {
        let _g = lock();
        let mut ts = TextSystem::new();
        let hits = [
            ControlHit::None,
            ControlHit::Wifi,
            ControlHit::Bluetooth,
            ControlHit::Battery,
            ControlHit::Cast,
            ControlHit::StageManager,
            ControlHit::DarkMode,
            ControlHit::Notifications,
            ControlHit::Settings,
            ControlHit::Snipping,
            ControlHit::DesktopIcons,
            ControlHit::Brightness,
            ControlHit::Volume,
            ControlHit::VolumeMore,
        ];
        // Every control pressed+hovered at 1.0, for both themes and locales.
        for dark in [true, false] {
            let th = theme(dark);
            for data in [zh(), en()] {
                for hover in hits {
                    let pix = render_at(
                        &data,
                        &th,
                        PREF_W,
                        PREF_H,
                        1.0,
                        hover,
                        Some(hover),
                        &mut ts,
                    );
                    assert!(lit_count(&pix) > 40_000);
                }
            }
        }
        // Combined hover / active on different controls, plus the larger scales.
        let samples = [
            (ControlHit::Wifi, Some(ControlHit::Brightness)),
            (ControlHit::VolumeMore, Some(ControlHit::Volume)),
            (ControlHit::DarkMode, Some(ControlHit::Notifications)),
            (ControlHit::DesktopIcons, Some(ControlHit::StageManager)),
        ];
        for dark in [true, false] {
            let th = theme(dark);
            for scale in [1.25f32, 1.5] {
                for (hover, active) in samples {
                    let pix = render_at(
                        &zh(),
                        &th,
                        PREF_W,
                        PREF_H,
                        scale,
                        hover,
                        active,
                        &mut ts,
                    );
                    let min_lit = (40_000.0 * scale * scale) as usize;
                    assert!(
                        lit_count(&pix) > min_lit,
                        "too few lit pixels at scale {scale} (dark={dark})"
                    );
                }
            }
        }
    }
}
