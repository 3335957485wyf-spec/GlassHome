//! Weather for the weather widget: Open-Meteo's forecast (no account) for
//! the computer's place (ip-api.com's city and coordinates, asked directly
//! over HTTP, else the cached place), fetched on a worker thread and cached
//! in `%LOCALAPPDATA%\RecycleGlass\widget_weather.json` so the next start
//! shows at once.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

const EVERY: Duration = Duration::from_secs(30 * 60);
const RETRY: Duration = Duration::from_secs(3 * 60);
const IDLE_SLICE: Duration = Duration::from_millis(200);

const IP_API_URL: &str = "/json/?fields=status,city,regionName,country,lat,lon";
const IP_API_HOST: &str = "ip-api.com";
const FORECAST_HOST: &str = "api.open-meteo.com";

/// One of the next hours (or a sunrise / sunset marker).
#[derive(Clone, Debug, PartialEq)]
pub struct WeatherHour {
    /// "现在", "14时", or the time of a sunrise / sunset.
    pub label: String,
    /// WMO weather code.
    pub code: i32,
    pub day: bool,
    pub temp: f32,
    /// 1 sunrise, 2 sunset (code and temp unused).
    pub event: i32,
}

impl Default for WeatherHour {
    fn default() -> Self {
        Self { label: String::new(), code: 0, day: true, temp: 0.0, event: 0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WeatherDay {
    pub label: String,
    pub code: i32,
    pub lo: f32,
    pub hi: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Weather {
    pub ok: bool,
    pub city: String,
    pub temp: f32,
    pub hi: f32,
    pub lo: f32,
    pub code: i32,
    pub day: bool,
    /// The next six hours (sunrise and sunset among them).
    pub hours: Vec<WeatherHour>,
    /// Today and the next days.
    pub days: Vec<WeatherDay>,
    /// Why there is none (shown while `!ok`).
    pub error: String,
    pub lat: f64,
    pub lon: f64,
    pub placed: bool,
    pub utc_offset_seconds: i32,
    pub has_utc_offset: bool,
}

impl Default for Weather {
    fn default() -> Self {
        Self {
            ok: false,
            city: String::new(),
            temp: 0.0,
            hi: 0.0,
            lo: 0.0,
            code: 0,
            day: true,
            hours: Vec::new(),
            days: Vec::new(),
            error: String::new(),
            lat: 0.0,
            lon: 0.0,
            placed: false,
            utc_offset_seconds: 0,
            has_utc_offset: false,
        }
    }
}

/// "晴", "Clear"…
pub fn condition(code: i32, english: bool) -> &'static str {
    if english {
        match code {
            0 => "Clear",
            1 => "Mostly clear",
            2 => "Partly cloudy",
            3 => "Overcast",
            45 | 48 => "Fog",
            51 | 53 | 55 => "Drizzle",
            56 | 57 | 66 | 67 => "Freezing rain",
            61 => "Light rain",
            63 => "Moderate rain",
            65 => "Heavy rain",
            71 => "Light snow",
            73 => "Moderate snow",
            75 => "Heavy snow",
            77 => "Snow grains",
            80 | 81 => "Rain showers",
            82 => "Violent rain showers",
            85 | 86 => "Snow showers",
            95 => "Thunderstorm",
            96 | 99 => "Thunderstorm with hail",
            _ => "Cloudy",
        }
    } else {
        match code {
            0 => "晴",
            1 => "晴间多云",
            2 => "局部多云",
            3 => "阴",
            45 | 48 => "雾",
            51 | 53 | 55 => "毛毛雨",
            56 | 57 | 66 | 67 => "冻雨",
            61 => "小雨",
            63 => "中雨",
            65 => "大雨",
            71 => "小雪",
            73 => "中雪",
            75 => "大雪",
            77 => "米雪",
            80 | 81 => "阵雨",
            82 => "强阵雨",
            85 | 86 => "阵雪",
            95 => "雷暴",
            96 | 99 => "雷暴伴冰雹",
            _ => "多云",
        }
    }
}

/// "Location unavailable" / "无法获取位置".
pub fn location_unavailable(english: bool) -> &'static str {
    if english {
        "Location unavailable"
    } else {
        "无法获取位置"
    }
}

/// "Weather unavailable" / "无法获取天气".
pub fn weather_unavailable(english: bool) -> &'static str {
    if english {
        "Weather unavailable"
    } else {
        "无法获取天气"
    }
}

/// No place could be found (and none was cached): keep an old forecast only
/// if it has hours, and show the localized reason.
pub fn set_location_failure(latest: &mut Weather, english: bool) {
    latest.ok = latest.ok && !latest.hours.is_empty();
    latest.error = location_unavailable(english).to_string();
}

/// The forecast answer was not a forecast: keep the last one, show why there
/// is no new one (only visible while `!ok`).
pub fn set_weather_failure(latest: &mut Weather, english: bool) {
    latest.error = weather_unavailable(english).to_string();
}

/// Where the cache lives: `%LOCALAPPDATA%\RecycleGlass\widget_weather.json`.
pub fn cache_path() -> PathBuf {
    crate::config::data_dir().join("widget_weather.json")
}

// --- Pure parsing and cache helpers ---

fn json_str<'a>(o: &'a Value, key: &str) -> &'a str {
    o.get(key).and_then(Value::as_str).unwrap_or("")
}

fn json_num(o: &Value, key: &str, fallback: f64) -> f64 {
    o.get(key).and_then(Value::as_f64).unwrap_or(fallback)
}

fn json_bool(o: &Value, key: &str, fallback: bool) -> bool {
    o.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

fn json_arr<'a>(o: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    o.get(key).and_then(Value::as_array)
}

/// A place on the globe: what a service or the cache says is only used if it
/// is one.
pub fn is_valid_coords(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0
}

fn parse_coord(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    v.as_str().and_then(|s| s.trim().parse::<f64>().ok())
}

/// ip-api.com's place answer (`status` must be `"success"`): lat, lon, city.
/// ipwho.is's answer (`success` true): `latitude`, `longitude`, `city`.
pub fn parse_location_whois(body: &str) -> Option<(f64, f64, String)> {
    let o: Value = serde_json::from_str(body).ok()?;
    if o.get("success").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let lat = o.get("latitude").and_then(Value::as_f64)?;
    let lon = o.get("longitude").and_then(Value::as_f64)?;
    let city = o.get("city").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    if !is_valid_coords(lat, lon) {
        return None;
    }
    Some((lat, lon, city))
}

/// ipinfo.io's answer: `loc` is "lat,lon", `city` the place's name.
pub fn parse_location_ipinfo(body: &str) -> Option<(f64, f64, String)> {
    let o: Value = serde_json::from_str(body).ok()?;
    let loc = o.get("loc").and_then(Value::as_str)?;
    let (la, lo) = loc.split_once(',')?;
    let lat: f64 = la.trim().parse().ok()?;
    let lon: f64 = lo.trim().parse().ok()?;
    let city = o.get("city").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    if !is_valid_coords(lat, lon) {
        return None;
    }
    Some((lat, lon, city))
}

pub fn parse_location_json(body: &str) -> Option<(f64, f64, String)> {
    let o: Value = serde_json::from_str(body).ok()?;
    if o.get("status").and_then(Value::as_str)? != "success" {
        return None;
    }
    let lat = parse_coord(o.get("lat")?)?;
    let lon = parse_coord(o.get("lon")?)?;
    if !is_valid_coords(lat, lon) {
        return None;
    }
    let city = o.get("city").and_then(Value::as_str).unwrap_or("").to_string();
    Some((lat, lon, city))
}

/// Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parses "YYYY-MM-DDTHH:MM" (or "YYYY-MM-DD") into (minutes, hour, minute,
/// weekday 0 = Sunday). Minutes are only ever compared with each other.
/// Unparseable text gives (0, 0, 0, 0), like Atrium's `Minutes`.
fn minutes_of(t: &str) -> (i64, i32, i32, i32) {
    let mut nums = [0i64; 5];
    let mut n = 0usize;
    let mut cur: Option<i64> = None;
    for ch in t.chars() {
        if let Some(d) = ch.to_digit(10) {
            cur = Some(cur.unwrap_or(0) * 10 + i64::from(d));
        } else if let Some(v) = cur.take() {
            if n < nums.len() {
                nums[n] = v;
                n += 1;
            }
        }
    }
    if let Some(v) = cur {
        if n < nums.len() {
            nums[n] = v;
            n += 1;
        }
    }
    if n < 3 {
        return (0, 0, 0, 0);
    }
    let (y, mo, d) = (nums[0], nums[1], nums[2]);
    let (h, mi) = (nums[3], nums[4]);
    let days = days_from_civil(y, mo, d);
    let weekday = ((days + 4) % 7 + 7) % 7; // 1970-01-01 was a Thursday
    (
        days * 1440 + h * 60 + mi,
        h as i32,
        mi as i32,
        weekday as i32,
    )
}

fn week_name(wd: i32, english: bool) -> &'static str {
    const ZH: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    const EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let idx = wd.rem_euclid(7) as usize;
    if english {
        EN[idx]
    } else {
        ZH[idx]
    }
}

fn add_sun_events(daily: &Value, now: i64, items: &mut Vec<(i64, WeatherHour)>) {
    let Some(last) = items.last().map(|x| x.0) else {
        return;
    };
    for (key, event) in [("sunrise", 1), ("sunset", 2)] {
        let Some(list) = json_arr(daily, key) else {
            continue;
        };
        for v in list {
            let Some(s) = v.as_str() else {
                continue;
            };
            let (at, h, m, _) = minutes_of(s);
            if at <= now || at >= last {
                continue;
            }
            items.push((
                at,
                WeatherHour {
                    label: format!("{h}:{m:02}"),
                    code: 0,
                    day: true,
                    temp: 0.0,
                    event,
                },
            ));
        }
    }
    items.sort_by_key(|x| x.0);
    items.truncate(6);
}

/// Port of Atrium's `ParseWeatherForecastJson`: Open-Meteo's forecast into
/// `out`; returns false and resets `out` when the answer is not a forecast.
pub fn parse_weather_forecast_json(
    body: &str,
    lat: f64,
    lon: f64,
    city: &str,
    english: bool,
    out: &mut Weather,
) -> bool {
    *out = Weather::default();
    let Ok(o) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let (Some(cur), Some(hr), Some(dy)) = (
        o.get("current").filter(|v| v.is_object()),
        o.get("hourly").filter(|v| v.is_object()),
        o.get("daily").filter(|v| v.is_object()),
    ) else {
        return false;
    };
    let (Some(tm), Some(tp), Some(cd), Some(ds)) = (
        json_arr(hr, "time"),
        json_arr(hr, "temperature_2m"),
        json_arr(hr, "weather_code"),
        json_arr(hr, "is_day"),
    ) else {
        return false;
    };
    let (Some(dt), Some(dc), Some(hi), Some(lo)) = (
        json_arr(dy, "time"),
        json_arr(dy, "weather_code"),
        json_arr(dy, "temperature_2m_max"),
        json_arr(dy, "temperature_2m_min"),
    ) else {
        return false;
    };
    let mut w = Weather {
        city: city.to_string(),
        lat,
        lon,
        placed: is_valid_coords(lat, lon),
        temp: json_num(cur, "temperature_2m", 0.0) as f32,
        code: json_num(cur, "weather_code", 0.0) as i32,
        day: json_num(cur, "is_day", 1.0) != 0.0,
        ..Default::default()
    };
    if let Some(v) = o.get("utc_offset_seconds").and_then(Value::as_f64) {
        w.utc_offset_seconds = v as i32;
        w.has_utc_offset = true;
    }
    let (now, _, _, _) = minutes_of(json_str(cur, "time"));
    let mut items: Vec<(i64, WeatherHour)> = Vec::new();
    let nh = tm.len().min(tp.len()).min(cd.len()).min(ds.len());
    for i in 0..nh {
        if items.len() >= 6 {
            break;
        }
        let Some(tstr) = tm[i].as_str() else {
            continue;
        };
        if !tp[i].is_number() || !cd[i].is_number() || !ds[i].is_number() {
            continue;
        }
        let (at, h, _, _) = minutes_of(tstr);
        if at + 60 > now {
            let label = if items.is_empty() {
                if english {
                    "Now".to_string()
                } else {
                    "现在".to_string()
                }
            } else if english {
                format!("{h}:00")
            } else {
                format!("{h}时")
            };
            items.push((
                at,
                WeatherHour {
                    label,
                    code: cd[i].as_f64().unwrap_or(0.0) as i32,
                    day: ds[i].as_f64().unwrap_or(0.0) != 0.0,
                    temp: tp[i].as_f64().unwrap_or(0.0) as f32,
                    event: 0,
                },
            ));
        }
    }
    add_sun_events(dy, now, &mut items);
    for (_, hour) in items {
        w.hours.push(hour);
    }
    let nd = dt.len().min(dc.len()).min(hi.len()).min(lo.len());
    for i in 0..nd {
        let Some(dstr) = dt[i].as_str() else {
            continue;
        };
        if !dc[i].is_number() || !hi[i].is_number() || !lo[i].is_number() {
            continue;
        }
        let (_, _, _, wd) = minutes_of(dstr);
        let label = if i == 0 {
            if english {
                "Today".to_string()
            } else {
                "今天".to_string()
            }
        } else {
            week_name(wd, english).to_string()
        };
        w.days.push(WeatherDay {
            label,
            code: dc[i].as_f64().unwrap_or(0.0) as i32,
            lo: lo[i].as_f64().unwrap_or(0.0) as f32,
            hi: hi[i].as_f64().unwrap_or(0.0) as f32,
        });
    }
    if w.hours.is_empty() || w.days.is_empty() {
        *out = Weather::default();
        return false;
    }
    w.hi = w.days[0].hi;
    w.lo = w.days[0].lo;
    w.ok = true;
    *out = w;
    true
}

fn map_insert(o: &mut Map<String, Value>, key: &str, v: Value) {
    o.insert(key.to_string(), v);
}

/// The cache's JSON (the same fields Atrium writes to weather.json).
pub fn weather_to_json(w: &Weather) -> String {
    let mut o = Map::new();
    map_insert(&mut o, "city", json!(w.city));
    map_insert(&mut o, "temp", json!(w.temp));
    map_insert(&mut o, "hi", json!(w.hi));
    map_insert(&mut o, "lo", json!(w.lo));
    map_insert(&mut o, "code", json!(w.code));
    map_insert(&mut o, "day", json!(w.day));
    if w.placed {
        map_insert(&mut o, "lat", json!(w.lat));
        map_insert(&mut o, "lon", json!(w.lon));
    }
    if w.has_utc_offset {
        map_insert(&mut o, "utcOffsetSeconds", json!(w.utc_offset_seconds));
    }
    let hours: Vec<Value> = w
        .hours
        .iter()
        .map(|h| {
            json!({
                "label": h.label,
                "code": h.code,
                "day": h.day,
                "temp": h.temp,
                "event": h.event,
            })
        })
        .collect();
    let days: Vec<Value> = w
        .days
        .iter()
        .map(|d| json!({ "label": d.label, "code": d.code, "lo": d.lo, "hi": d.hi }))
        .collect();
    map_insert(&mut o, "hours", Value::Array(hours));
    map_insert(&mut o, "days", Value::Array(days));
    Value::Object(o).to_string()
}

/// Reads the cache JSON back; `None` when it is not a usable forecast.
pub fn weather_from_json(text: &str) -> Option<Weather> {
    let o: Value = serde_json::from_str(text).ok()?;
    if !o.is_object() {
        return None;
    }
    let lat = json_num(&o, "lat", 0.0);
    let lon = json_num(&o, "lon", 0.0);
    let placed = matches!(
        (o.get("lat"), o.get("lon")),
        (Some(Value::Number(_)), Some(Value::Number(_)))
    ) && is_valid_coords(lat, lon);
    let (utc_offset_seconds, has_utc_offset) = match o.get("utcOffsetSeconds").and_then(Value::as_f64) {
        Some(v) => (v as i32, true),
        None => (0, false),
    };
    let mut w = Weather {
        ok: true,
        city: json_str(&o, "city").to_string(),
        temp: json_num(&o, "temp", 0.0) as f32,
        hi: json_num(&o, "hi", 0.0) as f32,
        lo: json_num(&o, "lo", 0.0) as f32,
        code: json_num(&o, "code", 0.0) as i32,
        day: json_bool(&o, "day", true),
        lat,
        lon,
        placed,
        utc_offset_seconds,
        has_utc_offset,
        ..Default::default()
    };
    if let Some(arr) = json_arr(&o, "hours") {
        for v in arr {
            let x = v.as_object()?;
            let num = |k: &str, fallback: f64| {
                x.get(k).and_then(Value::as_f64).unwrap_or(fallback)
            };
            w.hours.push(WeatherHour {
                label: x.get("label").and_then(Value::as_str).unwrap_or("").to_string(),
                code: num("code", 0.0) as i32,
                day: x.get("day").and_then(Value::as_bool).unwrap_or(true),
                temp: num("temp", 0.0) as f32,
                event: num("event", 0.0) as i32,
            });
        }
    }
    if let Some(arr) = json_arr(&o, "days") {
        for v in arr {
            let x = v.as_object()?;
            let num = |k: &str, fallback: f64| {
                x.get(k).and_then(Value::as_f64).unwrap_or(fallback)
            };
            w.days.push(WeatherDay {
                label: x.get("label").and_then(Value::as_str).unwrap_or("").to_string(),
                code: num("code", 0.0) as i32,
                lo: num("lo", 0.0) as f32,
                hi: num("hi", 0.0) as f32,
            });
        }
    }
    if w.hours.is_empty() || w.days.is_empty() {
        return None;
    }
    Some(w)
}

// --- HTTP (WinHTTP, direct: never through the system proxy) ---

type Handle = *mut std::ffi::c_void;

struct HttpSession(Handle);

impl HttpSession {
    fn open() -> Option<Self> {
        let agent = crate::sys::to_wide("RecycleGlass");
        let h = unsafe {
            WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if h.is_null() {
            return None;
        }
        unsafe {
            let _ = WinHttpSetTimeouts(h, 5_000, 5_000, 5_000, 8_000);
        }
        Some(Self(h))
    }

    fn get(&self, host: &str, port: u16, path: &str, https: bool) -> Option<String> {
        let host_w = crate::sys::to_wide(host);
        let path_w = crate::sys::to_wide(path);
        let verb_w = crate::sys::to_wide("GET");
        unsafe {
            let connect = WinHttpConnect(self.0, PCWSTR(host_w.as_ptr()), port, 0);
            if connect.is_null() {
                return None;
            }
            let flags = if https {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };
            let request = WinHttpOpenRequest(
                connect,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            if request.is_null() {
                let _ = WinHttpCloseHandle(connect);
                return None;
            }
            let result = read_response(request);
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            result
        }
    }
}

impl Drop for HttpSession {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

unsafe fn read_response(request: Handle) -> Option<String> {
    WinHttpSendRequest(request, None, None, 0, 0, 0).ok()?;
    WinHttpReceiveResponse(request, std::ptr::null_mut()).ok()?;
    let mut status: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut status as *mut u32 as *mut std::ffi::c_void),
        &mut size,
        std::ptr::null_mut(),
    )
    .ok()?;
    if status != 200 {
        return None;
    }
    let mut body: Vec<u8> = Vec::new();
    loop {
        let mut avail: u32 = 0;
        WinHttpQueryDataAvailable(request, &mut avail).ok()?;
        if avail == 0 {
            break;
        }
        let mut buf = vec![0u8; avail as usize];
        let mut got: u32 = 0;
        WinHttpReadData(
            request,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            avail,
            &mut got,
        )
        .ok()?;
        if got == 0 {
            break;
        }
        body.extend_from_slice(&buf[..got as usize]);
        if body.len() > 4 * 1024 * 1024 {
            break;
        }
    }
    Some(match String::from_utf8(body) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

// --- The background source ---

struct Shared {
    active: bool,
    english: bool,
    /// Labels are language-specific and `refresh` asks for a new fetch.
    dirty: bool,
    latest: Weather,
}

struct Inner {
    state: Mutex<Shared>,
    wake: Condvar,
    stop: AtomicBool,
    cache_path: PathBuf,
}

fn write_cache(path: &Path, body: &str) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, body) {
        crate::log_info!("weather: could not write cache {} ({e})", path.display());
        return false;
    }
    if let Err(e) = crate::sys::replace_file(&tmp, path) {
        crate::log_info!("weather: could not replace cache {} ({e})", path.display());
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn fetch_once(inner: &Inner, english: bool) -> bool {
    let stopping = || inner.stop.load(Ordering::Acquire);
    let Some(session) = HttpSession::open() else {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        set_weather_failure(&mut st.latest, english);
        return false;
    };

    // Where the computer is: the network's place, directly (the system's
    // proxy would answer for the proxy's place).
    let mut lat = 0.0;
    let mut lon = 0.0;
    let mut city = String::new();
    let mut located = false;
    if !stopping() {
        if let Some(body) = session.get(IP_API_HOST, 80, IP_API_URL, false) {
            if let Some((la, lo, c)) = parse_location_json(&body) {
                lat = la;
                lon = lo;
                city = c;
                located = true;
                crate::log_info!("weather: placed by ip-api.com ({city})");
            }
        }
    }
    // ip-api.com is plain HTTP and unreachable on some networks: two HTTPS
    // fallbacks answer with the same place (city + coordinates).
    if !located && !stopping() {
        if let Some(body) = session.get("ipwho.is", 443, "/", true) {
            if let Some((la, lo, c)) = parse_location_whois(&body) {
                lat = la;
                lon = lo;
                city = c;
                located = true;
                crate::log_info!("weather: placed by ipwho.is ({city})");
            }
        }
    }
    if !located && !stopping() {
        if let Some(body) = session.get("ipinfo.io", 443, "/json", true) {
            if let Some((la, lo, c)) = parse_location_ipinfo(&body) {
                lat = la;
                lon = lo;
                city = c;
                located = true;
                crate::log_info!("weather: placed by ipinfo.io ({city})");
            }
        }
    }
    if stopping() {
        return false;
    }
    if !located {
        let cached = inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest
            .clone();
        if cached.placed && is_valid_coords(cached.lat, cached.lon) {
            // No service could say where: the last place (a computer seldom
            // moves far).
            lat = cached.lat;
            lon = cached.lon;
            city = cached.city;
            crate::log_info!("weather: no location now; the last place ({city})");
        } else {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if stopping() {
                return false;
            }
            set_location_failure(&mut st.latest, english);
            crate::log_info!("weather: no location");
            return false;
        }
    }
    if stopping() {
        return false;
    }

    let path = format!(
        "/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&timezone=auto&forecast_days=7\
         &current=temperature_2m,weather_code,is_day&hourly=temperature_2m,weather_code,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset"
    );
    let body = session.get(FORECAST_HOST, 443, &path, true);
    if stopping() {
        return false;
    }
    let mut w = Weather::default();
    let parsed = body
        .as_deref()
        .map(|b| parse_weather_forecast_json(b, lat, lon, &city, english, &mut w))
        .unwrap_or(false);
    if !parsed {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if stopping() {
            return false;
        }
        set_weather_failure(&mut st.latest, english);
        crate::log_info!("weather: no forecast for {city}");
        return false;
    }
    // The labels are language-specific: do not publish or cache the answer
    // when the language changed while the fetch ran.
    {
        let st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if stopping() || st.english != english {
            return false;
        }
    }
    let body_json = weather_to_json(&w);
    write_cache(&inner.cache_path, &body_json);
    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    if stopping() || st.english != english {
        return false;
    }
    crate::log_info!("weather: {} {:.0}° {}", w.city, w.temp, condition(w.code, english));
    st.latest = w;
    true
}

fn run(inner: Arc<Inner>) {
    let mut next_due: Option<Instant> = None;
    'outer: loop {
        let english;
        {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            // Nothing to do while no weather widget shows.
            while !st.active && !inner.stop.load(Ordering::Acquire) {
                st = inner.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if inner.stop.load(Ordering::Acquire) {
                break;
            }
            loop {
                if inner.stop.load(Ordering::Acquire) {
                    break 'outer;
                }
                if !st.active {
                    continue 'outer;
                }
                let now = Instant::now();
                let due = st.dirty
                    || match next_due {
                        None => true,
                        Some(t) => now >= t,
                    };
                if due {
                    break;
                }
                let wait = next_due
                    .map(|t| t.saturating_duration_since(now))
                    .unwrap_or(IDLE_SLICE)
                    .min(IDLE_SLICE);
                let (g, _) = inner
                    .wake
                    .wait_timeout(st, wait.max(Duration::from_millis(1)))
                    .unwrap_or_else(|e| e.into_inner());
                st = g;
            }
            st.dirty = false;
            english = st.english;
        }
        if inner.stop.load(Ordering::Acquire) {
            break;
        }
        let ok = fetch_once(&inner, english);
        if inner.stop.load(Ordering::Acquire) {
            break;
        }
        next_due = Some(Instant::now() + if ok { EVERY } else { RETRY });
    }
}

/// The weather on a worker thread: fetched every half hour while active,
/// cached to disk, and readable at any time without waiting for the network.
pub struct WeatherSource {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<()>>,
}

impl WeatherSource {
    /// Loads the cached forecast and starts the worker (idle until
    /// `set_active(true)`).
    pub fn new() -> Self {
        let path = cache_path();
        let latest = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| weather_from_json(&text))
            .unwrap_or_default();
        let inner = Arc::new(Inner {
            state: Mutex::new(Shared { active: false, english: false, dirty: true, latest }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            cache_path: path,
        });
        let worker = Arc::clone(&inner);
        let thread = std::thread::Builder::new()
            .name("weather".to_string())
            .spawn(move || run(worker))
            .ok();
        Self { inner, thread }
    }

    /// Fetches only while a weather widget shows.
    pub fn set_active(&self, on: bool) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.active == on {
            return;
        }
        st.active = on;
        drop(st);
        self.inner.wake.notify_all();
    }

    /// The labels (and city name) are language-specific: fetch again, when
    /// active.
    pub fn set_english(&self, english: bool) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.english == english {
            return;
        }
        st.english = english;
        st.dirty = true;
        drop(st);
        self.inner.wake.notify_all();
    }

    /// Asks for a fetch now (test helper).
    #[cfg(test)]
    pub fn refresh(&self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.dirty = true;
        drop(st);
        self.inner.wake.notify_all();
    }

    /// The newest forecast (the cache at startup); never waits for a fetch.
    pub fn latest(&self) -> Weather {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest
            .clone()
    }
}

impl Default for WeatherSource {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WeatherSource {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Release);
        {
            // Take the lock so the worker cannot miss the wake-up between its
            // stop check and its wait.
            let _guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        }
        self.inner.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "latitude": 32.06, "longitude": 118.8, "utc_offset_seconds": 28800,
      "current": { "time": "2024-01-01T14:30", "temperature_2m": 17.4, "weather_code": 2, "is_day": 1 },
      "hourly": {
        "time": ["2024-01-01T12:00","2024-01-01T13:00","2024-01-01T14:00","2024-01-01T15:00","2024-01-01T16:00","2024-01-01T17:00","2024-01-01T18:00","2024-01-01T19:00"],
        "temperature_2m": [15.0,15.5,16.0,16.5,17.0,17.5,18.0,18.5],
        "weather_code": [1,1,2,2,3,3,61,61],
        "is_day": [1,1,1,1,1,1,0,0]
      },
      "daily": {
        "time": ["2024-01-01","2024-01-02","2024-01-03"],
        "weather_code": [2,61,0],
        "temperature_2m_max": [21.0,19.0,23.0],
        "temperature_2m_min": [12.0,10.0,11.5],
        "sunrise": ["2024-01-01T06:30","2024-01-02T06:31","2024-01-03T06:32"],
        "sunset": ["2024-01-01T17:45","2024-01-02T17:46","2024-01-03T17:47"]
      }
    }"#;

    #[test]
    fn parses_forecast_with_sunset_among_hours() {
        let mut w = Weather::default();
        assert!(parse_weather_forecast_json(SAMPLE, 32.0603, 118.7969, "南京", false, &mut w));
        assert!(w.ok);
        assert_eq!(w.city, "南京");
        assert!(w.placed && w.has_utc_offset && w.utc_offset_seconds == 28800);
        assert!((w.temp - 17.4).abs() < 1e-4);
        assert_eq!(w.code, 2);
        assert!(w.day);
        assert!((w.hi - 21.0).abs() < 1e-4);
        assert!((w.lo - 12.0).abs() < 1e-4);
        assert_eq!(w.days.len(), 3);
        assert_eq!(w.days[0].label, "今天");
        assert_eq!(w.days[1].label, "周二");
        assert_eq!(w.days[2].label, "周三");
        assert_eq!(w.days[1].code, 61);
        assert!((w.days[1].lo - 10.0).abs() < 1e-4 && (w.days[1].hi - 19.0).abs() < 1e-4);
        // 14:00..19:00 hourly, then sunset 17:45 inserted and the last hour
        // dropped, keeping six entries.
        assert_eq!(w.hours.len(), 6);
        assert_eq!(w.hours[0].label, "现在");
        assert_eq!(w.hours[0].code, 2);
        assert!((w.hours[0].temp - 16.0).abs() < 1e-4);
        assert_eq!(w.hours[1].label, "15时");
        assert_eq!(w.hours[4].event, 2);
        assert_eq!(w.hours[4].label, "17:45");
        assert_eq!(w.hours[5].label, "18时");
        assert!(!w.hours[5].day);
        assert!(w.hours.iter().all(|h| h.event != 1));
    }

    #[test]
    fn english_labels_and_sunrise() {
        let body = r#"{
          "current": { "time": "2024-01-01T02:00", "temperature_2m": 3.0, "weather_code": 0, "is_day": 0 },
          "hourly": {
            "time": ["2024-01-01T02:00","2024-01-01T03:00","2024-01-01T04:00","2024-01-01T05:00","2024-01-01T06:00","2024-01-01T07:00"],
            "temperature_2m": [3,2,2,1,1,2],
            "weather_code": [0,0,0,0,0,0],
            "is_day": [0,0,0,0,0,1]
          },
          "daily": {
            "time": ["2024-01-01","2024-01-02"],
            "weather_code": [0,0],
            "temperature_2m_max": [8,9],
            "temperature_2m_min": [0,1],
            "sunrise": ["2024-01-01T06:30","2024-01-02T06:31"],
            "sunset": ["2024-01-01T17:45","2024-01-02T17:46"]
          }
        }"#;
        let mut w = Weather::default();
        assert!(parse_weather_forecast_json(body, 1.0, 2.0, "Somewhere", true, &mut w));
        assert!(w.ok);
        assert_eq!(w.hours[0].label, "Now");
        assert_eq!(w.hours[1].label, "3:00");
        // sunrise 06:30 sits before the last hourly entry (07:00) and is
        // inserted among the six hours.
        assert!(w.hours.iter().any(|h| h.event == 1 && h.label == "6:30"));
        assert_eq!(w.days[0].label, "Today");
        assert_eq!(w.days[1].label, "Tue");
        assert_eq!(condition(0, true), "Clear");
        assert_eq!(condition(61, true), "Light rain");
    }

    #[test]
    fn error_and_incomplete_answers_fail() {
        let mut w = Weather::default();
        assert!(!parse_weather_forecast_json(
            r#"{"error":true,"reason":"bad request"}"#,
            0.0,
            0.0,
            "x",
            false,
            &mut w
        ));
        assert!(!w.ok);
        assert_eq!(w, Weather::default());
        set_weather_failure(&mut w, false);
        assert!(!w.ok);
        assert_eq!(w.error, "无法获取天气");
        set_weather_failure(&mut w, true);
        assert_eq!(w.error, "Weather unavailable");
        let mut w = Weather::default();
        set_location_failure(&mut w, false);
        assert!(!w.ok);
        assert_eq!(w.error, "无法获取位置");
        let mut w = Weather::default();
        assert!(!parse_weather_forecast_json("not json", 0.0, 0.0, "x", true, &mut w));
        assert!(!w.ok);
    }

    #[test]
    fn conditions_are_localized() {
        assert_eq!(condition(0, false), "晴");
        assert_eq!(condition(0, true), "Clear");
        assert_eq!(condition(61, false), "小雨");
        assert_eq!(condition(61, true), "Light rain");
        assert_eq!(condition(95, true), "Thunderstorm");
        assert_eq!(condition(999, false), "多云");
    }

    #[test]
    fn parses_ip_api_location() {
        let body = r#"{"status":"success","country":"China","regionName":"Jiangsu","city":"Nanjing","lat":32.0603,"lon":118.7969}"#;
        let (lat, lon, city) = parse_location_json(body).unwrap();
        assert!((lat - 32.0603).abs() < 1e-9 && (lon - 118.7969).abs() < 1e-9);
        assert_eq!(city, "Nanjing");
        assert!(parse_location_json(r#"{"status":"fail","message":"private range"}"#).is_none());
        assert!(parse_location_json(r#"{"status":"success","city":"X","lat":200,"lon":0}"#).is_none());
        assert!(parse_location_json("not json").is_none());
    }

    #[test]
    fn cache_json_round_trips() {
        let w = Weather {
            ok: true,
            city: "南京".to_string(),
            temp: 17.5,
            hi: 21.0,
            lo: 12.25,
            code: 2,
            day: false,
            lat: 32.0603,
            lon: 118.7969,
            placed: true,
            utc_offset_seconds: 28800,
            has_utc_offset: true,
            error: String::new(),
            hours: vec![
                WeatherHour { label: "现在".into(), code: 2, day: true, temp: 17.5, event: 0 },
                WeatherHour { label: "6:30".into(), code: 0, day: true, temp: 0.0, event: 1 },
            ],
            days: vec![WeatherDay { label: "今天".into(), code: 2, lo: 12.25, hi: 21.0 }],
        };
        let text = weather_to_json(&w);
        let back = weather_from_json(&text).expect("cache round trip");
        assert_eq!(back, w);
        // The cache holds a forecast, not an error state.
        assert!(weather_from_json("{}").is_none());
        assert!(weather_from_json("not json").is_none());
        let empty = Weather::default();
        let text = weather_to_json(&empty);
        assert!(weather_from_json(&text).is_none());
    }

    #[test]
    fn source_is_ready_without_network() {
        let t0 = Instant::now();
        let src = WeatherSource::new();
        let w = src.latest();
        assert!(t0.elapsed() < Duration::from_secs(1), "new+latest took {:?}", t0.elapsed());
        let _ = (w.ok, w.hours.len(), w.days.len(), w.city);
        // Changing language / asking for a refresh while inactive must not
        // fetch or block either.
        src.set_english(true);
        src.refresh();
        src.set_active(false);
        let _ = src.latest();
        let t1 = Instant::now();
        drop(src);
        assert!(t1.elapsed() < Duration::from_millis(500), "drop took {:?}", t1.elapsed());
    }
}


#[cfg(test)]
mod location_fallback_tests {
    use super::*;

    #[test]
    fn whois_and_ipinfo_answers_parse() {
        let who = r#"{"ip":"1.2.3.4","success":true,"city":"Shijiazhuang","latitude":38.0413855,"longitude":114.4786067}"#;
        let (lat, lon, city) = parse_location_whois(who).expect("whois");
        assert!((lat - 38.0413855).abs() < 1e-6 && (lon - 114.4786).abs() < 1e-3);
        assert_eq!(city, "Shijiazhuang");
        assert!(parse_location_whois(r#"{"success":false,"message":"reserved range"}"#).is_none());
        let ip = r#"{"ip":"1.2.3.4","city":"Songying","region":"Hebei","loc":"38.0258,114.6263"}"#;
        let (lat, lon, city) = parse_location_ipinfo(ip).expect("ipinfo");
        assert!((lat - 38.0258).abs() < 1e-6 && (lon - 114.6263).abs() < 1e-6);
        assert_eq!(city, "Songying");
        assert!(parse_location_ipinfo(r#"{"bogon":true}"#).is_none());
    }
}
