//! Procedural weather symbols in macOS's colours (sun, clouds, rain, snow,
//! fog, thunder), drawn from Canvas primitives.

use crate::color::Rgba;
use crate::widgets::canvas::Canvas;

// What the sky does, for the icon and the widget's tint.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sky {
    Clear,
    Partly,
    Cloudy,
    Fog,
    Rain,
    Snow,
    Storm,
}

fn sky_of(code: i32) -> Sky {
    if code <= 1 {
        Sky::Clear
    } else if code == 2 {
        Sky::Partly
    } else if code == 3 {
        Sky::Cloudy
    } else if code == 45 || code == 48 {
        Sky::Fog
    } else if (71..=77).contains(&code) || code == 85 || code == 86 {
        Sky::Snow
    } else if code >= 95 {
        Sky::Storm
    } else {
        Sky::Rain
    }
}

// The symbols' colours over each ink. White that is not the glass's ink stays
// white over bright glass (only the theme's own ink flips).
struct WeatherColors {
    sun: Rgba,
    moon: Rgba,
    cloud: Rgba,
    grey: Rgba,
    rain: Rgba,
    arrow: Rgba,
}

fn icon_colors(dark_ink: bool) -> WeatherColors {
    if dark_ink {
        WeatherColors {
            sun: Rgba::hex(0xFFD60A, 1.0),
            moon: Rgba::hex(0xF5C451, 1.0),
            cloud: Rgba::hex(0xA4ADB8, 1.0),
            grey: Rgba::hex(0x7D8794, 1.0),
            rain: Rgba::hex(0x64D2FF, 1.0),
            arrow: Rgba::hex(0x6E7681, 1.0),
        }
    } else {
        WeatherColors {
            sun: Rgba::hex(0xFFD60A, 1.0),
            moon: Rgba::hex(0xF2F2F7, 1.0),
            cloud: Rgba::hex(0xF7F8FA, 1.0),
            grey: Rgba::hex(0xD1D5DB, 1.0),
            rain: Rgba::hex(0x64D2FF, 1.0),
            arrow: Rgba::hex(0xF2F5F9, 1.0),
        }
    }
}

// A cloud filling (about) a box s wide, its middle at (cx, cy).
fn cloud(c: &mut Canvas, cx: f32, cy: f32, s: f32, ink: Rgba) {
    c.fill(
        cx - 0.42 * s,
        cy - 0.02 * s,
        cx + 0.42 * s,
        cy + 0.26 * s,
        0.14 * s,
        ink,
    );
    c.circle(cx - 0.17 * s, cy + 0.02 * s, 0.19 * s, ink);
    c.circle(cx + 0.08 * s, cy - 0.06 * s, 0.25 * s, ink);
    c.circle(cx + 0.29 * s, cy + 0.09 * s, 0.15 * s, ink);
}

fn sun(c: &mut Canvas, cx: f32, cy: f32, s: f32, gold: Rgba) {
    c.circle(cx, cy, 0.2 * s, gold);
    for i in 0..8 {
        let a = i as f32 * 45.0_f32.to_radians();
        c.capsule(
            cx + a.cos() * 0.31 * s,
            cy + a.sin() * 0.31 * s,
            cx + a.cos() * 0.43 * s,
            cy + a.sin() * 0.43 * s,
            gold,
            (0.075 * s).max(1.0),
        );
    }
}

fn moon(c: &mut Canvas, cx: f32, cy: f32, s: f32, ink: Rgba) {
    c.crescent(cx, cy, 0.3 * s, 0.17 * s, -0.12 * s, 0.25 * s, ink);
}

fn paint_sun_event(c: &mut Canvas, cx: f32, cy: f32, s: f32, event: i32, k: &WeatherColors) {
    c.clip(cx - s, cy - s, cx + s, cy + 0.12 * s);
    sun(c, cx, cy + 0.12 * s, s * 0.9, k.sun);
    c.unclip();
    c.capsule(
        cx - 0.42 * s,
        cy + 0.2 * s,
        cx + 0.42 * s,
        cy + 0.2 * s,
        k.sun,
        (0.07 * s).max(1.0),
    );
    let y0 = cy - 0.46 * s;
    let y1 = cy - 0.2 * s;
    let w = (0.07 * s).max(1.0);
    c.capsule(cx, y0, cx, y1, k.arrow, w);
    let (tip, back) = if event == 1 {
        (y0, y0 + 0.1 * s)
    } else {
        (y1, y1 - 0.1 * s)
    };
    c.capsule(cx - 0.1 * s, back, cx, tip, k.arrow, w);
    c.capsule(cx + 0.1 * s, back, cx, tip, k.arrow, w);
}

fn paint_precipitation(
    c: &mut Canvas,
    sky: Sky,
    cx: f32,
    cy: f32,
    s: f32,
    mono: bool,
    k: &WeatherColors,
) {
    let snow = sky == Sky::Snow;
    let storm = sky == Sky::Storm;
    cloud(c, cx, cy - 0.16 * s, s, if storm { k.grey } else { k.cloud });
    for i in 0..3 {
        let x = cx - 0.2 * s + i as f32 * 0.2 * s;
        let y = cy + 0.24 * s;
        if snow {
            c.circle(
                x,
                y + if i % 2 == 1 { 0.08 * s } else { 0.0 },
                0.055 * s,
                k.cloud,
            );
        } else if !storm || i != 1 {
            c.capsule(
                x + 0.03 * s,
                y - 0.04 * s,
                x - 0.04 * s,
                y + 0.12 * s,
                k.rain,
                (0.07 * s).max(1.0),
            );
        }
    }
    if storm {
        let bolt = if mono { k.arrow } else { k.sun };
        let w = (0.08 * s).max(1.0);
        c.capsule(cx + 0.04 * s, cy + 0.08 * s, cx - 0.06 * s, cy + 0.26 * s, bolt, w);
        c.capsule(cx - 0.06 * s, cy + 0.26 * s, cx + 0.05 * s, cy + 0.26 * s, bolt, w);
        c.capsule(cx + 0.05 * s, cy + 0.26 * s, cx - 0.05 * s, cy + 0.44 * s, bolt, w);
    }
}

// macOS's weather symbols in their colours: a yellow sun, a pale moon, white
// clouds, blue rain. event: 1 a sunrise, 2 a sunset (a half sun on the
// horizon, an arrow up or down). `colors`: other colours than the ink's.
#[allow(clippy::too_many_arguments)]
fn weather_icon(
    c: &mut Canvas,
    code: i32,
    day: bool,
    cx: f32,
    cy: f32,
    s: f32,
    event: i32,
    dark_ink: bool,
    mono: bool,
    colors: Option<&WeatherColors>,
) {
    let k = match colors {
        Some(col) => WeatherColors {
            sun: col.sun,
            moon: col.moon,
            cloud: col.cloud,
            grey: col.grey,
            rain: col.rain,
            arrow: col.arrow,
        },
        None => icon_colors(dark_ink),
    };
    if event != 0 {
        paint_sun_event(c, cx, cy, s, event, &k);
        return;
    }
    let sky = sky_of(code);
    match sky {
        Sky::Clear => {
            if day {
                sun(c, cx, cy, s, k.sun);
            } else {
                moon(c, cx, cy, s, k.moon);
            }
        }
        Sky::Partly => {
            if day {
                sun(c, cx - 0.16 * s, cy - 0.14 * s, s * 0.78, k.sun);
            } else {
                moon(c, cx - 0.14 * s, cy - 0.14 * s, s * 0.8, k.moon);
            }
            cloud(c, cx + 0.08 * s, cy + 0.06 * s, s * 0.82, k.cloud);
        }
        Sky::Cloudy => cloud(c, cx, cy - 0.04 * s, s, k.cloud),
        Sky::Fog => {
            for i in 0..3 {
                let y = cy - 0.2 * s + i as f32 * 0.2 * s;
                let inset = if i == 1 { 0.0 } else { 0.08 * s };
                c.capsule(
                    cx - 0.4 * s + inset,
                    y,
                    cx + 0.4 * s - inset,
                    y,
                    k.cloud,
                    (0.09 * s).max(1.0),
                );
            }
        }
        Sky::Rain | Sky::Snow | Sky::Storm => {
            paint_precipitation(c, sky, cx, cy, s, mono, &k);
        }
    }
}

/// A weather symbol for WMO `code` of `size` DIP centred on (cx, cy) in the
/// widget's ink-aware palette. `event`: 1 sunrise, 2 sunset, else 0.
#[allow(clippy::too_many_arguments)]
pub fn paint_weather_icon(
    c: &mut Canvas,
    code: i32,
    day: bool,
    cx: f32,
    cy: f32,
    size: f32,
    event: i32,
    dark_ink: bool,
) {
    weather_icon(c, code, day, cx, cy, size, event, dark_ink, false, None);
}

/// A weather symbol in one ink colour (e.g. a menu-bar / tray glyph), its
/// square fitted to the symbol's visible extent.
#[cfg(test)]
pub fn paint_weather_symbol(c: &mut Canvas, code: i32, day: bool, cx: f32, cy: f32, size: f32, ink: Rgba) {
    let sky = sky_of(code);
    let k = WeatherColors {
        sun: if sky == Sky::Clear { ink } else { crate::widgets::canvas::alpha(ink, 0.72) },
        moon: crate::widgets::canvas::alpha(ink, 0.9),
        cloud: ink,
        grey: crate::widgets::canvas::alpha(ink, 0.8),
        rain: crate::widgets::canvas::alpha(ink, 0.85),
        arrow: ink,
    };
    let mut s = size;
    let mut cx = cx;
    let mut cy = cy;
    match sky {
        Sky::Clear => s /= if day { 0.935 } else { 0.60 },
        Sky::Rain | Sky::Snow => {
            s /= 0.865;
            cy += 0.0375 * s;
            cx -= 0.01 * s;
        }
        Sky::Storm => s /= 0.95,
        Sky::Partly => {
            s /= 0.88;
            cy += 0.11 * s;
        }
        Sky::Cloudy => {
            s /= 0.86;
            cy += 0.065 * s;
        }
        Sky::Fog => s /= 0.89,
    }
    weather_icon(c, code, day, cx, cy, s, 0, false, true, Some(&k));
}

/// A temperature's colour on a day's span: blue when cold, through green
/// and yellow, to red.
pub fn temp_color(celsius: f32) -> Rgba {
    const STOPS: [(f32, u32); 5] = [
        (-5.0, 0x5AC8FA),
        (8.0, 0x63E6BE),
        (18.0, 0xFFD60A),
        (28.0, 0xFF9F0A),
        (36.0, 0xFF453A),
    ];
    if celsius <= STOPS[0].0 {
        return Rgba::hex(STOPS[0].1, 1.0);
    }
    for i in 1..STOPS.len() {
        if celsius <= STOPS[i].0 {
            let k = (celsius - STOPS[i - 1].0) / (STOPS[i].0 - STOPS[i - 1].0);
            let a = Rgba::hex(STOPS[i - 1].1, 1.0);
            let b = Rgba::hex(STOPS[i].1, 1.0);
            return Rgba::new(
                a.r + (b.r - a.r) * k,
                a.g + (b.g - a.g) * k,
                a.b + (b.b - a.b) * k,
                1.0,
            );
        }
    }
    Rgba::hex(STOPS[STOPS.len() - 1].1, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::text::TextSystem;
    use tiny_skia::Pixmap;

    #[test]
    fn temp_colors_follow_the_stops() {
        let cold = temp_color(-10.0);
        assert!((cold.r - 0x5A as f32 / 255.0).abs() < 1e-5);
        assert!((cold.g - 0xC8 as f32 / 255.0).abs() < 1e-5);
        assert!((cold.b - 0xFA as f32 / 255.0).abs() < 1e-5);
        let exact = temp_color(18.0);
        assert!((exact.r - 1.0).abs() < 1e-5 && (exact.g - 0xD6 as f32 / 255.0).abs() < 1e-5);
        let hot = temp_color(100.0);
        assert!((hot.r - 1.0).abs() < 1e-5 && (hot.g - 0x45 as f32 / 255.0).abs() < 1e-5);
        let mid = temp_color(13.0); // halfway between 8 (green) and 18 (yellow)
        assert!((mid.r - (0x63 as f32 / 255.0 + (1.0 - 0x63 as f32 / 255.0) * 0.5)).abs() < 1e-4);
        assert!((mid.g - (0xE6 as f32 / 255.0 + (0xD6 as f32 / 255.0 - 0xE6 as f32 / 255.0) * 0.5)).abs() < 1e-4);
    }

    #[test]
    fn paints_every_symbol() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ts = TextSystem::new();
        let pix = Pixmap::new(420, 120).unwrap();
        let mut c = Canvas::new(pix, &mut ts, 2.0);
        let codes = [0, 1, 2, 3, 45, 51, 61, 71, 80, 85, 95];
        for (i, code) in codes.iter().enumerate() {
            let x = 20.0 + i as f32 * 34.0;
            paint_weather_icon(&mut c, *code, true, x, 30.0, 22.0, 0, false);
            paint_weather_icon(&mut c, *code, false, x, 60.0, 22.0, 0, true);
        }
        paint_weather_icon(&mut c, 0, true, 60.0, 92.0, 22.0, 1, false);
        paint_weather_icon(&mut c, 0, true, 100.0, 92.0, 22.0, 2, true);
        paint_weather_symbol(&mut c, 61, true, 140.0, 92.0, 22.0, Rgba::WHITE);
        let out = c.finish();
        let drawn = out.pixels().iter().filter(|p| p.alpha() > 0).count();
        assert!(drawn > 500, "drawn={drawn}");
    }
}
