//! Wall-clock time and the world-clock cities of the desktop widgets.
//!
//! A small civil-date `WTime` (months 1..12, hours 0..23) is the time type
//! every widget face works with; cities are converted through Windows'
//! dynamic time-zone database so DST rules stay current.

use std::collections::HashMap;
use std::sync::OnceLock;

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Time::{
    EnumDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx, DYNAMIC_TIME_ZONE_INFORMATION,
};

/// A civil date and time (local wall clock).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WTime {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
}

impl WTime {
    #[cfg(test)]
    pub fn new(year: i32, month: i32, day: i32, hour: i32, minute: i32, second: i32) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    pub fn from_st(st: SYSTEMTIME) -> Self {
        Self {
            year: st.wYear as i32,
            month: st.wMonth as i32,
            day: st.wDay as i32,
            hour: st.wHour as i32,
            minute: st.wMinute as i32,
            second: st.wSecond as i32,
        }
    }

    /// 0 = Monday .. 6 = Sunday.
    pub fn weekday(self) -> i32 {
        (days_from_civil(self.year, self.month, self.day) + 3).rem_euclid(7) as i32
    }

    /// Days since 1970-01-01.
    pub fn ordinal(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// Whole minutes since 1970-01-01 00:00, as far as the date can be
    /// converted (used for relative clock offsets, where a few seconds of
    /// slack do not matter).
    pub fn minutes(self) -> i64 {
        self.ordinal() * 1440 + self.hour as i64 * 60 + self.minute as i64
    }

    /// Days after this date (negative: before).
    #[cfg(test)]
    pub fn add_days(self, days: i64) -> WTime {
        let (y, m, d) = civil_from_days(self.ordinal() + days);
        WTime {
            year: y,
            month: m,
            day: d,
            ..self
        }
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i32, m: i32, d: i32) -> i64 {
    let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Civil date of days since 1970-01-01.
#[cfg(test)]
pub fn civil_from_days(z: i64) -> (i32, i32, i32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as i32, m as i32, d as i32)
}

pub fn now_local() -> WTime {
    WTime::from_st(unsafe { GetLocalTime() })
}

/// A city a world clock can show, with its Windows time zone.
pub struct WorldCity {
    pub name: &'static str,
    pub zone: &'static str,
}

pub const WORLD_CITIES: [WorldCity; 29] = [
    WorldCity { name: "Beijing", zone: "China Standard Time" },
    WorldCity { name: "Shanghai", zone: "China Standard Time" },
    WorldCity { name: "Hong Kong", zone: "China Standard Time" },
    WorldCity { name: "Taipei", zone: "Taipei Standard Time" },
    WorldCity { name: "Tokyo", zone: "Tokyo Standard Time" },
    WorldCity { name: "Seoul", zone: "Korea Standard Time" },
    WorldCity { name: "Singapore", zone: "Singapore Standard Time" },
    WorldCity { name: "Bangkok", zone: "SE Asia Standard Time" },
    WorldCity { name: "New Delhi", zone: "India Standard Time" },
    WorldCity { name: "Dubai", zone: "Arabian Standard Time" },
    WorldCity { name: "Moscow", zone: "Russian Standard Time" },
    WorldCity { name: "Istanbul", zone: "Turkey Standard Time" },
    WorldCity { name: "Cairo", zone: "Egypt Standard Time" },
    WorldCity { name: "Johannesburg", zone: "South Africa Standard Time" },
    WorldCity { name: "Berlin", zone: "W. Europe Standard Time" },
    WorldCity { name: "Paris", zone: "Romance Standard Time" },
    WorldCity { name: "London", zone: "GMT Standard Time" },
    WorldCity { name: "São Paulo", zone: "E. South America Standard Time" },
    WorldCity { name: "New York", zone: "Eastern Standard Time" },
    WorldCity { name: "Toronto", zone: "Eastern Standard Time" },
    WorldCity { name: "Chicago", zone: "Central Standard Time" },
    WorldCity { name: "Denver", zone: "Mountain Standard Time" },
    WorldCity { name: "Los Angeles", zone: "Pacific Standard Time" },
    WorldCity { name: "Vancouver", zone: "Pacific Standard Time" },
    WorldCity { name: "Anchorage", zone: "Alaskan Standard Time" },
    WorldCity { name: "Honolulu", zone: "Hawaiian Standard Time" },
    WorldCity { name: "Sydney", zone: "AUS Eastern Standard Time" },
    WorldCity { name: "Melbourne", zone: "AUS Eastern Standard Time" },
    WorldCity { name: "Auckland", zone: "New Zealand Standard Time" },
];

/// Maps older Chinese city names to the canonical ones.
pub fn canonical_city(name: &str) -> String {
    const LEGACY: [(&str, &str); 29] = [
        ("北京", "Beijing"),
        ("上海", "Shanghai"),
        ("香港", "Hong Kong"),
        ("台北", "Taipei"),
        ("东京", "Tokyo"),
        ("首尔", "Seoul"),
        ("新加坡", "Singapore"),
        ("曼谷", "Bangkok"),
        ("新德里", "New Delhi"),
        ("迪拜", "Dubai"),
        ("莫斯科", "Moscow"),
        ("伊斯坦布尔", "Istanbul"),
        ("开罗", "Cairo"),
        ("约翰内斯堡", "Johannesburg"),
        ("柏林", "Berlin"),
        ("巴黎", "Paris"),
        ("伦敦", "London"),
        ("圣保罗", "São Paulo"),
        ("纽约", "New York"),
        ("多伦多", "Toronto"),
        ("芝加哥", "Chicago"),
        ("丹佛", "Denver"),
        ("洛杉矶", "Los Angeles"),
        ("温哥华", "Vancouver"),
        ("安克雷奇", "Anchorage"),
        ("檀香山", "Honolulu"),
        ("悉尼", "Sydney"),
        ("墨尔本", "Melbourne"),
        ("奥克兰", "Auckland"),
    ];
    LEGACY
        .iter()
        .find(|(zh, _)| *zh == name)
        .map(|(_, en)| (*en).to_string())
        .unwrap_or_else(|| name.to_string())
}

fn zones() -> &'static HashMap<String, DYNAMIC_TIME_ZONE_INFORMATION> {
    static ZONES: OnceLock<HashMap<String, DYNAMIC_TIME_ZONE_INFORMATION>> = OnceLock::new();
    ZONES.get_or_init(|| {
        let mut map = HashMap::new();
        let mut i = 0u32;
        loop {
            let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // ERROR_SUCCESS = 0; ERROR_NO_MORE_ITEMS ends the list.
            if unsafe { EnumDynamicTimeZoneInformation(i, &mut z) } != 0 {
                break;
            }
            let len = z
                .TimeZoneKeyName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(z.TimeZoneKeyName.len());
            let key = String::from_utf16_lossy(&z.TimeZoneKeyName[..len]);
            map.insert(key, z);
            i += 1;
        }
        map
    })
}

/// The current time in a world city (canonical name), or `None` when the
/// city or its time zone is unknown.
pub fn city_time(name: &str) -> Option<WTime> {
    let canon = canonical_city(name);
    let city = WORLD_CITIES.iter().find(|c| c.name == canon)?;
    let z = zones().get(city.zone)?;
    let utc = unsafe { GetSystemTime() };
    let mut out = SYSTEMTIME::default();
    unsafe {
        if SystemTimeToTzSpecificLocalTimeEx(Some(z as *const _), &utc, &mut out).is_err() {
            return None;
        }
    }
    Some(WTime::from_st(out))
}

/// The local time zone's key name ("China Standard Time").
pub fn local_zone_key() -> String {
    use windows::Win32::System::Time::GetTimeZoneInformation;
    // The first world city whose zone agrees with the local clock is the
    // label the clock widgets show under the local time.
    let now = now_local();
    for c in &WORLD_CITIES {
        if let Some(t) = city_time(c.name) {
            if t.hour == now.hour && t.minute == now.minute && (t.day == now.day) {
                return c.zone.to_string();
            }
        }
    }
    let _ = unsafe { GetTimeZoneInformation(&mut Default::default()) };
    String::new()
}

/// The cities a world clock shows (the medium Clock lists four, the medium
/// Digital three): its own choice where made, else the defaults.
pub fn widget_cities(kind: super::super::widgets::WidgetKind, chosen: &[String]) -> Vec<String> {
    use crate::widgets::WidgetKind;
    let mut cities: Vec<String> = if kind == WidgetKind::Digital {
        vec!["Tokyo".into(), "London".into(), "New York".into()]
    } else {
        vec![
            "Beijing".into(),
            "Tokyo".into(),
            "London".into(),
            "New York".into(),
        ]
    };
    for (i, name) in chosen.iter().enumerate() {
        if i >= cities.len() {
            break;
        }
        let c = canonical_city(name);
        if WORLD_CITIES.iter().any(|w| w.name == c) {
            cities[i] = c;
        }
    }
    cities
}

/// How far a city's clock is from local time: "今天 +1 小时" (half hours as
/// "+5.5 小时"), as the world clock lists them.
pub fn city_when(city: &WTime, local: &WTime, english: bool) -> String {
    let minutes = city.minutes() - local.minutes();
    // Minutes() floors the seconds: a quarter-hour zone may come out a minute short.
    let quarters = (minutes + if minutes >= 0 { 7 } else { -7 }) / 15;
    let day_diff = city.minutes().div_euclid(1440) - local.minutes().div_euclid(1440);
    let hours = if quarters % 4 == 0 {
        (quarters / 4).to_string()
    } else {
        format!("{}", quarters as f64 / 4.0)
    };
    let offset = format!("{}{}", if quarters >= 0 { "+" } else { "" }, hours);
    if english {
        let day = if day_diff > 0 {
            "Tomorrow"
        } else if day_diff < 0 {
            "Yesterday"
        } else {
            "Today"
        };
        format!("{day} {offset} h")
    } else {
        let day = if day_diff > 0 {
            "明天"
        } else if day_diff < 0 {
            "昨天"
        } else {
            "今天"
        };
        format!("{day} {offset}小时")
    }
}

/// The local time and its zone label for the clock widgets: the first city
/// in `WORLD_CITIES` sharing the local zone.
pub fn local_city_name(english: bool) -> String {
    let zone = local_zone_key();
    let Some(city) = WORLD_CITIES.iter().find(|c| c.zone == zone) else {
        return String::new();
    };
    if english {
        city.name.to_string()
    } else {
        match city.name {
            "Beijing" => "北京",
            "Shanghai" => "上海",
            "Hong Kong" => "香港",
            "Taipei" => "台北",
            "Tokyo" => "东京",
            "Seoul" => "首尔",
            "Singapore" => "新加坡",
            "Bangkok" => "曼谷",
            "New Delhi" => "新德里",
            "Dubai" => "迪拜",
            "Moscow" => "莫斯科",
            "Istanbul" => "伊斯坦布尔",
            "Cairo" => "开罗",
            "Johannesburg" => "约翰内斯堡",
            "Berlin" => "柏林",
            "Paris" => "巴黎",
            "London" => "伦敦",
            "São Paulo" => "圣保罗",
            "New York" => "纽约",
            "Toronto" => "多伦多",
            "Chicago" => "芝加哥",
            "Denver" => "丹佛",
            "Los Angeles" => "洛杉矶",
            "Vancouver" => "温哥华",
            "Anchorage" => "安克雷奇",
            "Honolulu" => "檀香山",
            "Sydney" => "悉尼",
            "Melbourne" => "墨尔本",
            "Auckland" => "奥克兰",
            other => other,
        }
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_round_trip() {
        for z in [-1000i64, 0, 20_000, 30_000, 45_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(WTime::new(1970, 1, 1, 0, 0, 0).weekday(), 3); // Thursday
        assert_eq!(WTime::new(2026, 12, 20, 0, 0, 0).add_days(12).day, 1);
        assert_eq!(WTime::new(2026, 1, 31, 0, 0, 0).add_days(3).month, 2);
    }

    #[test]
    fn cities_convert_and_label() {
        let bj = city_time("Beijing").expect("Beijing");
        let ny = city_time("纽约").expect("legacy name");
        assert!(WORLD_CITIES.len() == 29);
        assert_eq!(canonical_city("东京"), "Tokyo");
        let _ = (bj, ny);
        let local = now_local();
        let when = city_when(&local, &local, false);
        assert!(when.starts_with("今天 +0"), "{when}");
        assert_eq!(city_when(&local, &local, true), "Today +0 h");
    }
}
