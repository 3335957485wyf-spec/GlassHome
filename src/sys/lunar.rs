//! Dates for the calendar widgets: month lengths, weekdays and the Chinese
//! lunar calendar (GB/T 33661-2017 table, lunar years 1901–2100), plus the
//! festivals the calendar marks.
//!
//! Unlike Atrium, which falls back to Windows ICU outside the table range,
//! the table-backed conversion here returns `None` for dates outside the
//! table (before 1901-02-19 and after the last day of lunar year 2100,
//! 2101-01-28). The Gregorian fixed festivals still label those days.

/// Days in a Gregorian month (leap years handled).
pub fn days_in(y: i32, m: i32) -> i32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// 0 = Monday .. 6 = Sunday.
pub fn weekday(y: i32, m: i32, d: i32) -> i32 {
    (crate::sys::tz::days_from_civil(y, m, d) + 3).rem_euclid(7) as i32
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LunarDate {
    /// Lunar month 1..12.
    pub month: i32,
    /// Lunar day 1..30.
    pub day: i32,
    pub leap: bool,
    /// Year of the sexagenary cycle, 1..=60 (1 = 甲子 = 1984, 43 = 丙午 = 2026).
    pub cycle_year: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DayLabel {
    pub text: String,
    pub festival: bool,
}

const LUNAR_MIN_YEAR: i32 = 1901;
const LUNAR_MAX_YEAR: i32 = 2100;

/// Packed 1901–2100 Chinese lunar calendar table (GB/T 33661-2017 / Purple
/// Mountain Observatory): bits 0..3 leap month (0 = none, 1..12); bits 4..16
/// 13-bit 30-day slot mask; bits 17..22 days from Jan 1 to Chinese New Year.
const LUNAR_YEARS: [u32; 200] = [
    0x627520, 0x4CEA50, 0x3964A5, 0x5C64B0, 0x44A9B0, 0x315564, 0x5656A0, 0x40B590, 0x2B7522, 0x507520,
    0x3BB256, 0x60B250, 0x48A4B0, 0x334AB5, 0x582AD0, 0x4256B0, 0x2CB692, 0x52DA90, 0x3FD927, 0x64E920,
    0x4CD250, 0x37A4D5, 0x5CA560, 0x462B60, 0x2F5B54, 0x566D40, 0x40EA90, 0x2DE922, 0x50E920, 0x3AD266,
    0x5E52B0, 0x48A570, 0x332B65, 0x58B5A0, 0x446D40, 0x2EEC93, 0x527490, 0x3D6937, 0x62A930, 0x4C52B0,
    0x34A5B6, 0x5AAAD0, 0x4656A0, 0x31B554, 0x56BA40, 0x40B490, 0x2BA932, 0x50A950, 0x3952D7, 0x5E5360,
    0x48AAD0, 0x355AA5, 0x585B20, 0x42DA50, 0x2FD4A3, 0x54D4A0, 0x3CA958, 0x60A970, 0x4C5560, 0x36AB56,
    0x5AAD50, 0x466D20, 0x30EA54, 0x56EA50, 0x4064A0, 0x28C973, 0x4EA9B0, 0x3B55A7, 0x5E56A0, 0x48B690,
    0x357525, 0x5AB520, 0x42B250, 0x2D64B4, 0x52A4B0, 0x3D4AB8, 0x602AD0, 0x4A56D0, 0x36B696, 0x5CDA90,
    0x46D920, 0x31D254, 0x56D250, 0x41A4DA, 0x64A560, 0x4E2B60, 0x385B56, 0x5E6D50, 0x48EA90, 0x35E925,
    0x5AE920, 0x44D260, 0x2CA563, 0x50A570, 0x3D4D68, 0x6235A0, 0x4A6D50, 0x376C95, 0x5C7490, 0x466930,
    0x2F52B4, 0x5452B0, 0x3EA5B0, 0x2B55A2, 0x4E56A0, 0x39B557, 0x60BA40, 0x4AB490, 0x33A935, 0x58A950,
    0x4252D0, 0x2CAAD4, 0x50AB50, 0x3D5AA9, 0x625D20, 0x4CDA50, 0x37D4A6, 0x5CD4A0, 0x46C950, 0x3152E4,
    0x545560, 0x3EAB50, 0x2B5B22, 0x506D20, 0x38EA56, 0x5E7250, 0x4864B0, 0x32C975, 0x56CAB0, 0x4255A0,
    0x2CAD63, 0x52B690, 0x3D752B, 0x62B520, 0x4CB250, 0x37A4B6, 0x5AA4B0, 0x444AB0, 0x2E55B5, 0x545AD0,
    0x3EB6A0, 0x2BB522, 0x50D920, 0x3BD257, 0x5ED250, 0x48A550, 0x334AD5, 0x584B60, 0x405B50, 0x2CDAA3,
    0x52EC90, 0x3FE928, 0x62E920, 0x4CD260, 0x36A566, 0x5AA570, 0x444D60, 0x2E6D54, 0x547550, 0x407490,
    0x28E933, 0x4E6930, 0x3952B7, 0x5E52B0, 0x46A5B0, 0x3355A5, 0x5856A0, 0x42B650, 0x2D74A4, 0x52B4A0,
    0x3DA958, 0x62A950, 0x4A52D0, 0x34AAD6, 0x5AAB50, 0x465AA0, 0x2EBA54, 0x54DA50, 0x40D4A0, 0x2BC953,
    0x4EC960, 0x3994E7, 0x5E5560, 0x48AB50, 0x335B25, 0x586D20, 0x42EA50, 0x2EE4A4, 0x5068B0, 0x3AC978,
    0x604AB0, 0x4A55B0, 0x34AD66, 0x5AB6A0, 0x467520, 0x317254, 0x54B450, 0x3EA8B0, 0x2949B2, 0x4E4AB0,
];

fn table_entry(ly: i32) -> u32 {
    LUNAR_YEARS[(ly - LUNAR_MIN_YEAR) as usize]
}

/// Day serial (days since 1970-01-01) of Chinese New Year in lunar year `ly`.
fn cny_serial(ly: i32) -> i64 {
    crate::sys::tz::days_from_civil(ly, 1, 1) + ((table_entry(ly) >> 17) & 0x3F) as i64
}

/// Total days in lunar year `ly` (12 or 13 months of 29/30 days).
fn year_total_days(ly: i32) -> i64 {
    let entry = table_entry(ly);
    let leap_month = (entry & 0xF) as i32;
    let mask = (entry >> 4) & 0x1FFF;
    let slots = if leap_month > 0 { 13 } else { 12 };
    let mut total = 0i64;
    for s in 0..slots {
        total += if (mask & (1 << s)) != 0 { 30 } else { 29 };
    }
    total
}

fn table_lunar(y: i32, m: i32, d: i32) -> Option<LunarDate> {
    let day = crate::sys::tz::days_from_civil(y, m, d);
    let min_day = cny_serial(LUNAR_MIN_YEAR);
    let max_day = cny_serial(LUNAR_MAX_YEAR) + year_total_days(LUNAR_MAX_YEAR) - 1;
    if day < min_day || day > max_day {
        return None;
    }
    let mut ly = y.clamp(LUNAR_MIN_YEAR, LUNAR_MAX_YEAR);
    if day < cny_serial(ly) {
        ly -= 1;
    }
    let mut off = day - cny_serial(ly);
    let entry = table_entry(ly);
    let leap_month = (entry & 0xF) as i32;
    let mask = (entry >> 4) & 0x1FFF;
    let slots = if leap_month > 0 { 13 } else { 12 };
    for s in 0..slots {
        let len = if (mask & (1 << s)) != 0 { 30 } else { 29 };
        if off < len {
            return Some(LunarDate {
                month: if leap_month > 0 && s >= leap_month { s } else { s + 1 },
                day: (off + 1) as i32,
                leap: leap_month > 0 && s == leap_month,
                cycle_year: (ly - 1984).rem_euclid(60) + 1,
            });
        }
        off -= len;
    }
    None
}

/// Chinese lunar calendar, lunar years 1901–2100 from the standard table.
#[derive(Clone, Debug, Default)]
pub struct ChineseCalendar;

impl ChineseCalendar {
    pub fn new() -> Self {
        Self
    }

    /// The lunar date of a day; `None` out of range.
    pub fn lunar(&self, y: i32, m: i32, d: i32) -> Option<LunarDate> {
        if !(1..=12).contains(&m) || d < 1 || d > days_in(y, m) {
            return None;
        }
        table_lunar(y, m, d)
    }

    /// "农历丙午年 九月廿三".
    #[cfg(test)]
    pub fn line(&self, y: i32, m: i32, d: i32) -> String {
        self.lunar(y, m, d)
            .map(|l| format!("农历{}年 {}", ganzhi(l.cycle_year), lunar_month_day(l.month, l.day, l.leap)))
            .unwrap_or_default()
    }

    /// "九月廿三".
    pub fn month_day(&self, y: i32, m: i32, d: i32) -> String {
        self.lunar(y, m, d)
            .map(|l| lunar_month_day(l.month, l.day, l.leap))
            .unwrap_or_default()
    }

    /// What a day's cell shows: a festival (marked `festival`) else the
    /// lunar day (the month's name on its first day). `None` when the date is
    /// outside the lunar table and is not a Gregorian fixed festival.
    pub fn day_label(&self, y: i32, m: i32, d: i32) -> Option<DayLabel> {
        let fixed = match (m, d) {
            (1, 1) => "元旦",
            (5, 1) => "劳动节",
            (10, 1) => "国庆节",
            _ => "",
        };
        if !fixed.is_empty() {
            return Some(DayLabel { text: fixed.to_string(), festival: true });
        }
        let l = self.lunar(y, m, d)?;
        const FESTIVALS: [(i32, i32, &str); 7] = [
            (1, 1, "春节"),
            (1, 15, "元宵节"),
            (5, 5, "端午节"),
            (7, 7, "七夕"),
            (8, 15, "中秋节"),
            (9, 9, "重阳节"),
            (12, 8, "腊八节"),
        ];
        if !l.leap {
            for &(fm, fd, name) in &FESTIVALS {
                if fm == l.month && fd == l.day {
                    return Some(DayLabel { text: name.to_string(), festival: true });
                }
            }
        }
        if l.month == 12 && !l.leap {
            // New Year's Eve: the day before the first of the first month.
            let (mut ny, mut nm, mut nd) = (y, m, d + 1);
            if nd > days_in(ny, nm) {
                nd = 1;
                nm += 1;
                if nm > 12 {
                    nm = 1;
                    ny += 1;
                }
            }
            if let Some(next) = self.lunar(ny, nm, nd) {
                if next.month == 1 && next.day == 1 {
                    return Some(DayLabel { text: "除夕".to_string(), festival: true });
                }
            }
        }
        Some(DayLabel {
            text: if l.day == 1 {
                lunar_month_name(l.month, l.leap)
            } else {
                lunar_day_name(l.day)
            },
            festival: false,
        })
    }
}

#[cfg(test)]
fn ganzhi(cycle_year: i32) -> String {
    const STEMS: [&str; 10] = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"];
    const BRANCHES: [&str; 12] = ["子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥"];
    // cycle_year is 1-based: 1 = 甲子 (1984), 43 = 丙午 (2026).
    let k = (cycle_year - 1).rem_euclid(60) as usize;
    format!("{}{}", STEMS[k % 10], BRANCHES[k % 12])
}

fn lunar_day_name(d: i32) -> String {
    const NAMES: [&str; 30] = [
        "初一", "初二", "初三", "初四", "初五", "初六", "初七", "初八", "初九", "初十", "十一", "十二", "十三", "十四",
        "十五", "十六", "十七", "十八", "十九", "二十", "廿一", "廿二", "廿三", "廿四", "廿五", "廿六", "廿七", "廿八",
        "廿九", "三十",
    ];
    NAMES.get((d - 1).clamp(0, 29) as usize).unwrap_or(&"").to_string()
}

fn lunar_month_name(month: i32, leap: bool) -> String {
    const MONTHS: [&str; 12] = ["正", "二", "三", "四", "五", "六", "七", "八", "九", "十", "冬", "腊"];
    let m = MONTHS.get((month - 1).clamp(0, 11) as usize).unwrap_or(&"");
    format!("{}月", if leap { format!("闰{m}") } else { m.to_string() })
}

fn lunar_month_day(month: i32, day: i32, leap: bool) -> String {
    format!("{}{}", lunar_month_name(month, leap), lunar_day_name(day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cal() -> ChineseCalendar {
        ChineseCalendar::new()
    }

    fn label(text: &str, festival: bool) -> Option<DayLabel> {
        Some(DayLabel { text: text.to_string(), festival })
    }

    #[test]
    fn weekdays_and_month_lengths() {
        assert_eq!(weekday(2026, 12, 6), 6); // Sunday
        assert_eq!(weekday(2026, 12, 7), 0); // Monday
        assert_eq!(days_in(2024, 2), 29);
        assert_eq!(days_in(2026, 2), 28);
        assert_eq!(days_in(2026, 12), 31);
    }

    #[test]
    fn cny_2026_and_cycle_years() {
        let c = cal();
        let l = c.lunar(2026, 2, 17).unwrap();
        assert_eq!(l, LunarDate { month: 1, day: 1, leap: false, cycle_year: 43 });
        assert_eq!(c.line(2026, 2, 17), "农历丙午年 正月初一");
        assert_eq!(c.month_day(2026, 2, 17), "正月初一");
        // 春节 wins over the plain "正月初一" month label.
        assert_eq!(c.day_label(2026, 2, 17), label("春节", true));
        // The day before is New Year's Eve (2025 腊月廿九).
        assert_eq!(c.day_label(2026, 2, 16), label("除夕", true));
        assert_eq!(c.day_label(2026, 2, 15), label("廿八", false));

        // 1984 is the first year of the current cycle (甲子).
        let l = c.lunar(1984, 2, 2).unwrap();
        assert_eq!(l.cycle_year, 1);
        assert_eq!(l.month, 1);
        assert_eq!(l.day, 1);
        assert_eq!(c.line(1984, 2, 2), "农历甲子年 正月初一");
    }

    #[test]
    fn known_dates() {
        let c = cal();
        let l = c.lunar(2026, 12, 6).unwrap();
        assert_eq!(l, LunarDate { month: 10, day: 28, leap: false, cycle_year: 43 });
        assert_eq!(c.line(2026, 12, 6), "农历丙午年 十月廿八");
        assert_eq!(c.month_day(2026, 12, 6), "十月廿八");
        assert_eq!(c.day_label(2026, 12, 6), label("廿八", false));

        // A month's first day shows its name; a regular fifteenth shows the day.
        let l = c.lunar(2026, 3, 19).unwrap();
        assert_eq!((l.month, l.day, l.leap), (2, 1, false));
        assert_eq!(c.day_label(2026, 3, 19), label("二月", false));
        assert_eq!(c.month_day(2026, 3, 20), "二月初二");
        assert_eq!(c.day_label(2026, 3, 20), label("初二", false));

        // 冬月 and 腊月 names.
        let l = c.lunar(2026, 12, 9).unwrap();
        assert_eq!((l.month, l.day, l.leap), (11, 1, false));
        assert_eq!(c.month_day(2026, 12, 9), "冬月初一");
        assert_eq!(c.day_label(2026, 12, 9), label("冬月", false));
        assert_eq!(c.month_day(2026, 1, 19), "腊月初一");
    }

    #[test]
    fn leap_month_2025() {
        let c = cal();
        let l = c.lunar(2025, 7, 25).unwrap();
        assert_eq!(l, LunarDate { month: 6, day: 1, leap: true, cycle_year: 42 });
        assert_eq!(c.line(2025, 7, 25), "农历乙巳年 闰六月初一");
        assert_eq!(c.month_day(2025, 7, 25), "闰六月初一");
        assert_eq!(c.day_label(2025, 7, 25), label("闰六月", false));
        // The regular sixth month is a month earlier and not leap.
        let l = c.lunar(2025, 6, 25).unwrap();
        assert_eq!((l.month, l.day, l.leap), (6, 1, false));
        // Festivals never fall in a leap month.
        assert_eq!(c.day_label(2025, 7, 30), label("初六", false));
    }

    #[test]
    fn festivals() {
        let c = cal();
        for ((y, m, d), name) in [
            ((2026, 1, 1), "元旦"),
            ((2026, 5, 1), "劳动节"),
            ((2026, 10, 1), "国庆节"),
            ((2026, 2, 17), "春节"),
            ((2026, 3, 3), "元宵节"),
            ((2026, 6, 19), "端午节"),
            ((2026, 8, 19), "七夕"),
            ((2026, 9, 25), "中秋节"),
            ((2026, 10, 18), "重阳节"),
            ((2026, 1, 26), "腊八节"),
            ((2026, 2, 16), "除夕"),
        ] {
            let lab = c.day_label(y, m, d).unwrap();
            assert_eq!((lab.text.as_str(), lab.festival), (name, true), "{y}-{m}-{d}");
            // The next day is a plain lunar label, not a festival (except the
            // day after New Year's Eve, which is Spring Festival itself).
            if name != "除夕" {
                let (ny, nm, nd) = if d < days_in(y, m) {
                    (y, m, d + 1)
                } else {
                    (y, m + 1, 1)
                };
                assert!(!c.day_label(ny, nm, nd).unwrap().festival, "{ny}-{nm}-{nd}");
            }
        }
    }

    #[test]
    fn range_and_edges() {
        let c = cal();
        // Before the table (lunar year 1901 starts on 1901-02-19).
        assert_eq!(c.lunar(1900, 12, 31), None);
        assert_eq!(c.lunar(1901, 1, 1), None);
        assert_eq!(c.line(1900, 12, 31), "");
        assert_eq!(c.month_day(1900, 12, 31), "");
        assert_eq!(c.day_label(1900, 12, 31), None);
        let l = c.lunar(1901, 2, 19).unwrap();
        assert_eq!((l.month, l.day, l.leap), (1, 1, false));

        // Invalid Gregorian dates.
        assert_eq!(c.lunar(2026, 2, 30), None);
        assert_eq!(c.lunar(2026, 13, 1), None);
        assert_eq!(c.lunar(2026, 0, 1), None);

        // The table ends on 2101-01-28 (lunar 2100 十二月廿九, 庚申 year).
        let l = c.lunar(2101, 1, 28).unwrap();
        assert_eq!((l.month, l.day, l.leap, l.cycle_year), (12, 29, false, 57));
        assert_eq!(c.day_label(2101, 1, 28), label("廿九", false));
        assert_eq!(c.lunar(2101, 1, 29), None);
        assert_eq!(c.lunar(2101, 12, 31), None);
        assert_eq!(c.line(2101, 12, 31), "");
        assert_eq!(c.day_label(2101, 12, 31), None);

        // Gregorian fixed festivals still label days outside the table.
        assert_eq!(c.day_label(2101, 1, 1), label("元旦", true));
        assert_eq!(c.day_label(1900, 1, 1), label("元旦", true));
    }
}
