//! The design system. Pages and extensions should take colors and sizes from
//! [`Theme`] and build with [`widgets`], so a theme change restyles everything.

pub mod brand;
pub mod icons;
pub mod native;
pub mod native_style;
pub mod steam_text;
pub mod theme;
pub mod widgets;

#[cfg(test)]
#[path = "../../../apps/desktop/src/test_textures.rs"]
pub(crate) mod test_textures;

pub use theme::{CustomFonts, Theme, WeightPreset, WidgetStyle, install_fonts, install_fonts_for_theme, install_fonts_with};

use i18n::{Lang, t};

/// Format a display value to one decimal place in the current interface language.
pub fn decimal_one(value: f64) -> String {
    decimal_one_for_language(value, i18n::language())
}

fn decimal_one_for_language(value: f64, lang: Lang) -> String {
    let text = format!("{value:.1}");
    match lang {
        Lang::French | Lang::Spanish | Lang::Russian => text.replace('.', ","),
        Lang::English | Lang::SimplifiedChinese => text,
    }
}

/// Format minutes as "12.5 hrs" / "45 min".
pub fn playtime(minutes: u64) -> String {
    playtime_for_language(minutes, i18n::language())
}

fn playtime_for_language(minutes: u64, lang: Lang) -> String {
    if minutes < 60 {
        i18n::trf_for_language(lang, "{n} min", &[("n", minutes.to_string())])
    } else {
        let hours = decimal_one_for_language(minutes as f64 / 60.0, lang);
        i18n::trf_for_language(lang, "{n} hrs", &[("n", hours)])
    }
}

/// Format bytes as "12.3 GB".
pub fn bytes(n: u64) -> String {
    bytes_for_language(n, i18n::language())
}

fn bytes_for_language(n: u64, lang: Lang) -> String {
    let units = [t!("B", @lang lang), t!("KB", @lang lang), t!("MB", @lang lang), t!("GB", @lang lang), t!("TB", @lang lang)];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let unit = units[i];
    if i == 0 {
        format!("{n} {unit}")
    } else {
        format!("{} {unit}", decimal_one_for_language(v, lang))
    }
}

/// "3 days ago" style relative time from a unix timestamp.
pub fn ago(unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ago_elapsed(i18n::language(), now.saturating_sub(unix))
}

fn ago_elapsed(lang: i18n::Lang, s: u64) -> String {
    use i18n::counts;
    match s {
        0..60 => t!("just now", @lang lang).to_string(),
        60..3600 => t!("{n} min ago", @lang lang, n = s / 60),
        3600..86400 => t!("{n} hr ago", @lang lang, n = s / 3600),
        86400..2_592_000 => counts::DAYS_AGO.format_for_language(lang, s / 86400),
        2_592_000..31_536_000 => counts::MONTHS_AGO.format_for_language(lang, s / 2_592_000),
        _ => counts::YEARS_AGO.format_for_language(lang, s / 31_536_000),
    }
}

/// A date and time interpreted as UTC, using the language's default hour cycle.
pub fn date_time(unix: u64) -> String {
    let lang = i18n::language();
    date_time_for_language(unix, lang, lang != Lang::English, false)
}

/// A date and time interpreted as UTC, honoring the caller's clock preference.
pub fn date_time_with_clock(unix: u64, use_24h: bool) -> String {
    date_time_for_language(unix, i18n::language(), use_24h, false)
}

/// A compared version's UTC timestamp. Retain seconds and the explicit UTC label.
pub fn utc_timestamp(unix: u64, lang: Lang, use_24h: bool) -> String {
    format!("{} UTC", date_time_for_language(unix, lang, use_24h, true))
}

fn date_time_for_language(unix: u64, lang: Lang, use_24h: bool, include_seconds: bool) -> String {
    let s = unix % 86_400;
    let hour = s / 3600;
    let minute = (s / 60) % 60;
    let seconds = if include_seconds { format!(":{:02}", s % 60) } else { String::new() };
    let time = if use_24h {
        format!("{hour:02}:{minute:02}{seconds}")
    } else {
        let marker = if hour < 12 { t!("AM", @lang lang) } else { t!("PM", @lang lang) };
        let hour = (hour + 11) % 12 + 1;
        if lang == Lang::SimplifiedChinese {
            format!("{marker}{hour}:{minute:02}{seconds}")
        } else {
            format!("{hour}:{minute:02}{seconds} {marker}")
        }
    };
    let date = date_for_language(unix, lang);
    if lang == Lang::SimplifiedChinese {
        format!("{date} {time}")
    } else {
        format!("{date}, {time}")
    }
}

/// A Unix timestamp as a Gregorian (year, month, day) in UTC.
pub fn calendar_date(unix: u64) -> (i64, u32, u32) {
    let days = (unix / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// A unix time as a short date, e.g. "7 Oct 2026" (UTC, month names translated).
pub fn date(unix: u64) -> String {
    date_for_language(unix, i18n::language())
}

fn date_for_language(unix: u64, lang: Lang) -> String {
    let (y, m, d) = calendar_date(unix);
    if lang == Lang::SimplifiedChinese {
        return format!("{y}年{m}月{d}日");
    }
    let months = [
        t!("Jan", @lang lang), t!("Feb", @lang lang), t!("Mar", @lang lang),
        t!("Apr", @lang lang), t!("May", @lang lang), t!("Jun", @lang lang),
        t!("Jul", @lang lang), t!("Aug", @lang lang), t!("Sep", @lang lang),
        t!("Oct", @lang lang), t!("Nov", @lang lang), t!("Dec", @lang lang),
    ];
    format!("{d} {} {y}", months[(m - 1) as usize])
}

#[cfg(test)]
mod calendar_tests {
    use super::*;

    #[test]
    fn m29l_locale_clock_and_decimal_units_cover_all_supported_languages() {
        let unix = 1_791_400_643; // 2026-10-07 19:17:23 UTC
        let expected = [
            (Lang::English, "7 Oct 2026, 7:17 PM", "7 Oct 2026, 19:17",
                "7 Oct 2026, 7:17:23 PM UTC", "7 Oct 2026, 19:17:23 UTC", "1.5 hrs", "1.5 KB"),
            (Lang::French, "7 oct. 2026, 7:17 PM", "7 oct. 2026, 19:17",
                "7 oct. 2026, 7:17:23 PM UTC", "7 oct. 2026, 19:17:23 UTC", "1,5 h", "1,5 Ko"),
            (Lang::Spanish, "7 oct 2026, 7:17 p. m.", "7 oct 2026, 19:17",
                "7 oct 2026, 7:17:23 p. m. UTC", "7 oct 2026, 19:17:23 UTC", "1,5 h", "1,5 KB"),
            (Lang::Russian, "7 окт. 2026, 7:17 ПП", "7 окт. 2026, 19:17",
                "7 окт. 2026, 7:17:23 ПП UTC", "7 окт. 2026, 19:17:23 UTC", "1,5 ч", "1,5 КБ"),
            (Lang::SimplifiedChinese, "2026年10月7日 下午7:17", "2026年10月7日 19:17",
                "2026年10月7日 下午7:17:23 UTC", "2026年10月7日 19:17:23 UTC", "1.5 小时", "1.5 KB"),
        ];
        assert_eq!(expected.map(|row| row.0), Lang::ALL);
        for (lang, date_12, date_24, stamp_12, stamp_24, playtime, bytes) in expected {
            for (use_24h, date, stamp) in [(false, date_12, stamp_12), (true, date_24, stamp_24)] {
                assert_eq!(date_time_for_language(unix, lang, use_24h, false), date);
                assert_eq!(utc_timestamp(unix, lang, use_24h), stamp);
                assert_eq!(playtime_for_language(90, lang), playtime);
                assert_eq!(bytes_for_language(1536, lang), bytes);
            }
        }
        assert_eq!(utc_timestamp(0, Lang::English, false), "1 Jan 1970, 12:00:00 AM UTC");
        assert_eq!(utc_timestamp(43_200, Lang::English, false), "1 Jan 1970, 12:00:00 PM UTC");
        assert_eq!(playtime_for_language(45, Lang::SimplifiedChinese), "45 分钟");
        assert_eq!(bytes_for_language(1023, Lang::French), "1023 o");
    }
    #[test]
    fn m29d_age_uses_the_same_thresholds_and_localized_count_messages() {
        use i18n::{counts, Lang};
        for lang in Lang::ALL {
            let ago = |elapsed| super::ago_elapsed(lang, elapsed);
            assert_eq!(ago(0), i18n::tr_for_language(lang, "just now"));
            assert_eq!(ago(59), ago(0));
            for (s, unit, n) in [(60, "{n} min ago", 1), (3599, "{n} min ago", 59),
                                 (3600, "{n} hr ago", 1), (86399, "{n} hr ago", 23)] {
                assert_eq!(ago(s), i18n::trf_for_language(lang, unit, &[("n", n.to_string())]));
            }
            for (s, label, n) in [
                (86_400, counts::DAYS_AGO, 1), (2_591_999, counts::DAYS_AGO, 29),
                (2_592_000, counts::MONTHS_AGO, 1), (31_535_999, counts::MONTHS_AGO, 12),
                (31_536_000, counts::YEARS_AGO, 1),
            ] {
                assert_eq!(ago(s), label.format_for_language(lang, n));
            }
            for n in [1, 2, 3, 4, 5, 11, 21, 22, 25] {
                assert_eq!(ago(n * 86_400), counts::DAYS_AGO.format_for_language(lang, n));
                assert_eq!(ago(n * 31_536_000), counts::YEARS_AGO.format_for_language(lang, n));
            }
        }
    }

    #[test]
    fn calendar_handles_epoch_leap_day_and_year_boundary() {
        assert_eq!(super::calendar_date(0), (1970, 1, 1));
        assert_eq!(super::calendar_date(1_582_934_400), (2020, 2, 29));
        assert_eq!(super::calendar_date(1_767_225_599), (2025, 12, 31));
        assert_eq!(super::calendar_date(1_767_225_600), (2026, 1, 1));
    }
}
