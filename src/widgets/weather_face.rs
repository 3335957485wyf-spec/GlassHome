//! The weather widget face (small, medium and large).

use crate::color::Rgba;
use crate::sys::weather::{condition, Weather};
use crate::widgets::canvas::{Canvas, Weight};
use crate::widgets::weather_icons::{paint_weather_icon, temp_color};
use crate::widgets::{
    Pal, WidgetSize, WidgetWorld, PAD, TYPE_BODY, TYPE_FOOTNOTE, TYPE_HEADLINE, TYPE_HERO,
};

fn degrees(t: f32) -> String {
    format!("{}°", t.round() as i32)
}

#[allow(clippy::too_many_arguments)]
fn paint_weather_hourly(
    c: &mut Canvas,
    w: &Weather,
    pal: &Pal,
    english: bool,
    fw: f32,
    pad: f32,
    hy: f32,
    dark_ink: bool,
) {
    let col_w = (fw - 2.0 * pad) / 6.0;
    for (i, h) in w.hours.iter().take(6).enumerate() {
        let x0 = pad + col_w * i as f32;
        let cx = x0 + col_w / 2.0;
        c.text(
            &h.label,
            x0 - 4.0,
            hy,
            x0 + col_w + 4.0,
            hy + 16.0,
            TYPE_FOOTNOTE,
            pal.sub,
            Weight::SemiBold,
            1,
            false,
        );
        paint_weather_icon(c, h.code, h.day, cx, hy + 31.0, 22.0, h.event, dark_ink);
        let val = if h.event != 0 {
            if h.event == 1 {
                if english {
                    "Sunrise".to_string()
                } else {
                    "日出".to_string()
                }
            } else if english {
                "Sunset".to_string()
            } else {
                "日落".to_string()
            }
        } else {
            degrees(h.temp)
        };
        let size = if h.event != 0 { TYPE_FOOTNOTE } else { TYPE_BODY };
        c.text(
            &val,
            x0 - 4.0,
            hy + 46.0,
            x0 + col_w + 4.0,
            hy + 64.0,
            size,
            pal.text,
            Weight::SemiBold,
            1,
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_weather_daily(
    c: &mut Canvas,
    w: &Weather,
    pal: &Pal,
    fw: f32,
    fh: f32,
    pad: f32,
    top: f32,
    dark_ink: bool,
) {
    let n = w.days.len().min(5);
    let mut week_lo = 1e9_f32;
    let mut week_hi = -1e9_f32;
    for d in w.days.iter().take(n) {
        week_lo = week_lo.min(d.lo);
        week_hi = week_hi.max(d.hi);
    }
    let row_h = (fh - 12.0 - top) / (n.max(1)) as f32;
    let bar_l = 170.0;
    let bar_r = fw - pad - 44.0;
    let span = (week_hi - week_lo).max(1.0);
    for (i, d) in w.days.iter().take(n).enumerate() {
        let y = top + row_h * i as f32;
        let cy = y + row_h / 2.0;
        c.text(
            &d.label,
            pad,
            y,
            pad + 60.0,
            y + row_h,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
        paint_weather_icon(c, d.code, true, pad + 84.0, cy, 22.0, 0, dark_ink);
        c.text(
            &degrees(d.lo),
            bar_l - 46.0,
            y,
            bar_l - 8.0,
            y + row_h,
            TYPE_BODY,
            pal.sub,
            Weight::SemiBold,
            2,
            false,
        );
        c.fill(bar_l, cy - 2.5, bar_r, cy + 2.5, 2.5, pal.track);
        let x0 = bar_l + (bar_r - bar_l) * (d.lo - week_lo) / span;
        let x1 = (bar_l + (bar_r - bar_l) * (d.hi - week_lo) / span).max(x0 + 5.0);
        c.gradient(
            x0,
            cy - 2.5,
            x1,
            cy + 2.5,
            2.5,
            &[(0.0, temp_color(d.lo)), (1.0, temp_color(d.hi))],
            false,
        );
        if i == 0 {
            // Today: where it is now on the span.
            let now_t = w.temp.clamp(d.lo, d.hi.max(d.lo));
            let x = bar_l + (bar_r - bar_l) * (now_t - week_lo) / span;
            let (outer, inner) = if dark_ink {
                (Rgba::hex(0x1C2333, 0.55), Rgba::WHITE)
            } else {
                (Rgba::WHITE, Rgba::hex(0x1C2333, 0.9))
            };
            c.circle(x, cy, 4.5, outer);
            c.circle(x, cy, 3.2, inner);
        }
        c.text(
            &degrees(d.hi),
            bar_r + 6.0,
            y,
            fw - pad,
            y + row_h,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            2,
            false,
        );
    }
}

pub fn paint_weather(c: &mut Canvas, size: WidgetSize, world: &WidgetWorld, pal: &Pal, fw: f32, fh: f32) {
    let w = &world.weather;
    let english = world.english;
    let dark_ink = !pal.icon_light;
    let pad = PAD;
    let city = if !w.city.is_empty() {
        w.city.as_str()
    } else if !world.city.is_empty() {
        world.city.as_str()
    } else if english {
        "Weather"
    } else {
        "天气"
    };
    c.text(
        city,
        pad,
        12.0,
        fw - pad - if size == WidgetSize::Small { 0.0 } else { 120.0 },
        32.0,
        TYPE_HEADLINE,
        pal.text,
        Weight::SemiBold,
        0,
        false,
    );
    if !w.ok {
        let msg = if w.error.is_empty() {
            if english {
                "Fetching weather…"
            } else {
                "正在获取天气…"
            }
        } else {
            w.error.as_str()
        };
        c.text(
            msg,
            pad,
            fh / 2.0 - 10.0,
            fw - pad,
            fh / 2.0 + 10.0,
            TYPE_BODY,
            pal.sub,
            Weight::SemiBold,
            if size == WidgetSize::Small { 0 } else { 1 },
            false,
        );
        return;
    }
    c.text(
        &degrees(w.temp),
        pad - 2.0,
        30.0,
        fw / 2.0 + 40.0,
        82.0,
        TYPE_HERO,
        pal.text,
        Weight::Normal,
        0,
        false,
    );
    let range = if english {
        format!("H {}  L {}", degrees(w.hi), degrees(w.lo))
    } else {
        format!("高 {}  低 {}", degrees(w.hi), degrees(w.lo))
    };
    if size == WidgetSize::Small {
        paint_weather_icon(c, w.code, w.day, pad + 11.0, fh - 62.0, 22.0, 0, dark_ink);
        c.text(
            condition(w.code, english),
            pad,
            fh - 48.0,
            fw - pad,
            fh - 30.0,
            TYPE_BODY,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
        c.text(
            &range,
            pad,
            fh - 30.0,
            fw - pad,
            fh - 12.0,
            TYPE_FOOTNOTE,
            pal.text,
            Weight::SemiBold,
            0,
            false,
        );
        return;
    }
    // The sky and the day's span at the top right.
    paint_weather_icon(c, w.code, w.day, fw - pad - 10.0, 24.0, 20.0, 0, dark_ink);
    c.text(
        condition(w.code, english),
        fw / 2.0,
        40.0,
        fw - pad,
        58.0,
        TYPE_BODY,
        pal.text,
        Weight::SemiBold,
        2,
        false,
    );
    c.text(
        &range,
        fw / 2.0 - 20.0,
        58.0,
        fw - pad,
        76.0,
        TYPE_BODY,
        pal.text,
        Weight::SemiBold,
        2,
        false,
    );
    // The next hours.
    let hy = if size == WidgetSize::Large { 92.0 } else { 90.0 };
    if size == WidgetSize::Large {
        c.line(pad, hy - 6.0, fw - pad, hy - 6.0, pal.track, 1.0);
    }
    paint_weather_hourly(c, w, pal, english, fw, pad, hy, dark_ink);
    if size != WidgetSize::Large {
        return;
    }
    // The next days: each one's low, its span on the week's scale, its high.
    let top = hy + 76.0;
    c.line(pad, top - 6.0, fw - pad, top - 6.0, pal.track, 1.0);
    paint_weather_daily(c, w, pal, fw, fh, pad, top, dark_ink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::text::TextSystem;
    use crate::sys::weather::{WeatherDay, WeatherHour};
    use crate::widgets::Pal;
    use tiny_skia::Pixmap;

    fn sample_world(ok: bool) -> WidgetWorld {
        WidgetWorld {
            weather: Weather {
                ok,
                city: "南京".to_string(),
                temp: 17.4,
                hi: 21.0,
                lo: 12.0,
                code: 2,
                day: true,
                hours: vec![
                    WeatherHour { label: "现在".into(), code: 2, day: true, temp: 17.4, event: 0 },
                    WeatherHour { label: "15时".into(), code: 3, day: true, temp: 18.0, event: 0 },
                    WeatherHour { label: "16时".into(), code: 61, day: true, temp: 16.0, event: 0 },
                    WeatherHour { label: "6:30".into(), code: 0, day: true, temp: 0.0, event: 1 },
                    WeatherHour { label: "17:45".into(), code: 0, day: true, temp: 0.0, event: 2 },
                    WeatherHour { label: "18时".into(), code: 71, day: false, temp: 1.0, event: 0 },
                ],
                days: vec![
                    WeatherDay { label: "今天".into(), code: 2, lo: 12.0, hi: 21.0 },
                    WeatherDay { label: "周二".into(), code: 61, lo: 10.0, hi: 19.0 },
                    WeatherDay { label: "周三".into(), code: 0, lo: 11.5, hi: 23.0 },
                ],
                error: String::new(),
                ..Default::default()
            },
            english: false,
            ..Default::default()
        }
    }

    fn render(size: WidgetSize, world: &WidgetWorld, pal: &Pal) -> usize {
        let s = 2.0_f32;
        let fw = size.width();
        let fh = size.height();
        let pix = Pixmap::new((fw * s) as u32, (fh * s) as u32).unwrap();
        let mut ts = TextSystem::new();
        let mut c = Canvas::new(pix, &mut ts, s);
        paint_weather(&mut c, size, world, pal, fw, fh);
        let out = c.finish();
        out.pixels().iter().filter(|p| p.alpha() > 0).count()
    }

    #[test]
    fn paints_medium_small_and_large() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let world = sample_world(true);
        for ink in [1.0_f32, 0.0] {
            let pal = Pal::for_ink(ink);
            for size in [WidgetSize::Small, WidgetSize::Medium, WidgetSize::Large] {
                let drawn = render(size, &world, &pal);
                assert!(drawn > 200, "{size:?} ink={ink} drawn={drawn}");
            }
        }
    }

    #[test]
    fn paints_fetching_and_error_states() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pal = Pal::for_ink(1.0);
        let world = sample_world(false);
        for size in [WidgetSize::Small, WidgetSize::Medium] {
            let drawn = render(size, &world, &pal);
            assert!(drawn > 100, "{size:?} drawn={drawn}");
        }
        let mut world = sample_world(false);
        world.english = true;
        world.weather.error = "Location unavailable".to_string();
        let drawn = render(WidgetSize::Medium, &world, &pal);
        assert!(drawn > 100, "error drawn={drawn}");
    }
}
