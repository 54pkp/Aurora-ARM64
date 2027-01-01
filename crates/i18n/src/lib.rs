//! Interface translations.
//!
//! The English text *is* the key, so code stays readable:
//!
//! ```ignore
//! ui.label(t!("Sign in"));
//! ui.label(t!("Playing {game}", game = name));
//! ```
//!
//! Other languages live in `locales/<code>.toml` as `"English" = "Translation"`.
//! Missing entries fall back to English. To add a language, add a file and a
//! [`Lang`] variant. Tests check that every `t!` string in the app has an
//! entry in every language, with the same `{placeholders}`.

mod steam_loc;
mod language_names;
pub use language_names::{
    canonical_library_language, library_language_key, library_language_name,
    library_languages_match,
};
pub use steam_loc::{steam_loc, steam_loc_or, steam_loc_upper, steam_loc_args, steam_loc_for_lang};

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    English,
    Russian,
    French,
    Spanish,
    SimplifiedChinese,
}

impl Lang {
    pub const ALL: [Lang; 5] = [Lang::English, Lang::French, Lang::Spanish, Lang::Russian, Lang::SimplifiedChinese];

    pub fn code(self) -> &'static str {
        match self {
            Lang::English => "en",
            Lang::Russian => "ru",
            Lang::French => "fr",
            Lang::Spanish => "es",
            Lang::SimplifiedChinese => "zh-CN",
        }
    }
    /// The language's own name.
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::English => "English",
            Lang::Russian => "Русский",
            Lang::French => "Français",
            Lang::Spanish => "Español",
            Lang::SimplifiedChinese => "简体中文",
        }
    }
    /// Name Steam's store API expects (`l=` parameter).
    pub fn steam_name(self) -> &'static str {
        match self {
            Lang::English => "english",
            Lang::Russian => "russian",
            Lang::French => "french",
            Lang::Spanish => "spanish",
            Lang::SimplifiedChinese => "schinese",
        }
    }
    pub fn from_code(code: &str) -> Option<Lang> {
        // Accept both BCP 47 tags and Linux locales such as zh_CN.UTF-8.
        // Respect an explicit script before the region, e.g. zh-Hant-CN.
        let normalized = code.trim().to_ascii_lowercase();
        let base = normalized.split(['.', '@']).next()?;
        if matches!(base, "sc_schinese" | "sc-schinese") {
            return Some(Lang::SimplifiedChinese);
        }
        let mut parts = base.split(['-', '_']);
        match parts.next()? {
            "zh" => match parts.next() {
                None | Some("hans" | "chs" | "cn" | "sg" | "my") => Some(Lang::SimplifiedChinese),
                _ => None,
            },
            "简体" | "简体中文" => Some(Lang::SimplifiedChinese),
            tag => Lang::ALL.into_iter().find(|l| tag == l.code() || tag == l.steam_name()),
        }
    }
    /// Resolve a locale tag, falling back to English for unknown or unsupported locales.
    pub fn from_code_or_default(code: &str) -> Lang {
        Self::from_code(code).unwrap_or(Lang::English)
    }
    /// The system language if we have it, otherwise English.
    pub fn detect() -> Lang {
        sys_locale::get_locale().map_or(Lang::English, |l| Lang::from_code_or_default(&l))
    }

    fn from_raw(raw: u8) -> Lang {
        match raw {
            1 => Lang::Russian,
            2 => Lang::French,
            3 => Lang::Spanish,
            4 => Lang::SimplifiedChinese,
            _ => Lang::English,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_language(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

pub fn language() -> Lang {
    Lang::from_raw(CURRENT.load(Ordering::Relaxed))
}

fn table(lang: Lang) -> Option<&'static HashMap<String, &'static str>> {
    static RU: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    static FR: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    static ES: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    static ZH_CN: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    match lang {
        Lang::English => None,
        Lang::Russian => Some(RU.get_or_init(|| load(include_str!("../locales/ru.toml")))),
        Lang::French => Some(FR.get_or_init(|| load(include_str!("../locales/fr.toml")))),
        Lang::Spanish => Some(ES.get_or_init(|| load(include_str!("../locales/es.toml")))),
        Lang::SimplifiedChinese => Some(ZH_CN.get_or_init(|| load(include_str!("../locales/zh-CN.toml")))),
    }
}

fn parse_catalog_entries(src: &str) -> Result<HashMap<String, String>, toml::de::Error> {
    let parsed: toml::Table = toml::from_str(src)?;
    Ok(parsed
        .into_iter()
        .filter_map(|(k, v)| {
            let s = v.as_str()?;
            // Never let an empty or whitespace-only translation blank out a non-empty UI label.
            if !strip_context(&k).trim().is_empty() && s.trim().is_empty() {
                return None;
            }
            Some((k, rebrand_owned(s)))
        })
        .collect())
}

#[cfg(test)]
fn load_catalog_resilient(src: &str) -> HashMap<String, String> {
    parse_catalog_entries(src).unwrap_or_default()
}

fn load(src: &str) -> HashMap<String, &'static str> {
    parse_catalog_entries(src)
        .expect("valid locale file")
        .into_iter()
        .map(|(k, owned)| (k, &*Box::leak(owned.into_boxed_str())))
        .collect()
}

/// The name the interface shows for the app.
pub const BRAND: &str = "Aurora";

/// "SteamInRust" in interface text becomes [`BRAND`]. Each changed string is
/// built once and kept (there are only so many labels).
fn rebrand(s: &'static str) -> &'static str {
    if !s.contains("SteamInRust") {
        return s;
    }
    static CACHE: OnceLock<std::sync::Mutex<HashMap<&'static str, &'static str>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.entry(s).or_insert_with(|| Box::leak(s.replace("SteamInRust", BRAND).into_boxed_str()))
}

fn rebrand_owned(s: &str) -> String {
    if s.contains("SteamInRust") {
        s.replace("SteamInRust", BRAND)
    } else {
        s.to_string()
    }
}

fn strip_context(s: &str) -> &str {
    s.split_once('|').map_or(s, |(text, _)| text)
}

fn is_usable_translation(english: &str, candidate: &str) -> bool {
    !candidate.trim().is_empty() || strip_context(english).trim().is_empty()
}

fn lookup(lang: Lang, english: &str) -> Option<&'static str> {
    table(lang)
        .and_then(|t| t.get(english).copied())
        .filter(|hit| is_usable_translation(english, hit))
}

fn extract_placeholders(s: &str) -> Option<Vec<&str>> {
    let mut names = Vec::new();
    let mut rest = s;
    while let Some(pos) = rest.find(['{', '}']) {
        if rest.as_bytes()[pos] == b'}' {
            return None;
        }
        let after = &rest[pos + 1..];
        let close = after.find('}')?;
        let name = &after[..close];
        if name.is_empty() || name.contains('{') {
            return None;
        }
        names.push(name);
        rest = &after[close + 1..];
    }
    names.sort_unstable();
    Some(names)
}

fn placeholders_compatible(base: &str, candidate: &str) -> bool {
    match (extract_placeholders(base), extract_placeholders(candidate)) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    }
}

fn format_placeholders(tmpl: &str, args: &[(&str, String)]) -> String {
    let extra: usize = args.iter().map(|(_, v)| v.len()).sum();
    let mut out = String::with_capacity(tmpl.len() + extra);
    let mut rest = tmpl;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            let name = &after[..close];
            if let Some((_, val)) = args.iter().find(|(k, _)| *k == name) {
                out.push_str(val);
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
fn resolve_from_catalog(catalog: &HashMap<String, String>, english: &str) -> String {
    if let Some(hit) = catalog
        .get(english)
        .map(String::as_str)
        .filter(|hit| is_usable_translation(english, hit))
    {
        return hit.to_string();
    }
    rebrand_owned(strip_context(english))
}

#[cfg(test)]
fn format_with_catalog(catalog: &HashMap<String, String>, english: &str, args: &[(&str, String)]) -> String {
    let base = rebrand_owned(strip_context(english));
    let tmpl = catalog
        .get(english)
        .map(String::as_str)
        .filter(|hit| is_usable_translation(english, hit) && placeholders_compatible(&base, hit))
        .unwrap_or(base.as_str());
    format_placeholders(tmpl, args)
}

/// Translate a fixed English string. A trailing `|context` lets homographs
/// keep distinct translation keys and is stripped when falling back to English.
pub fn tr(english: &'static str) -> &'static str {
    tr_for_language(language(), english)
}

/// Translate using an explicit locale without changing the current application language.
pub fn tr_for_language(lang: Lang, english: &'static str) -> &'static str {
    if let Some(hit) = lookup(lang, english) {
        // Locale entries are already rebranded at load time.
        return hit;
    }
    rebrand(strip_context(english))
}

/// Translate using a locale code string, falling back cleanly to English if unknown.
pub fn tr_for_code(code: &str, english: &'static str) -> &'static str {
    tr_for_language(Lang::from_code_or_default(code), english)
}

/// Translate a string only known at runtime (e.g. an error from the engine).
pub fn tr_dyn(english: &str) -> String {
    tr_dyn_for_language(language(), english)
}

/// Translate a runtime string using an explicit locale without changing global language state.
pub fn tr_dyn_for_language(lang: Lang, english: &str) -> String {
    if let Some(hit) = lookup(lang, english) {
        return hit.to_string();
    }
    rebrand_owned(strip_context(english))
}

/// Translate and fill `{name}` placeholders in a single scan without temporary format strings.
pub fn trf(english: &'static str, args: &[(&str, String)]) -> String {
    trf_for_language(language(), english, args)
}

/// Translate and fill `{name}` placeholders using an explicit locale.
/// Falls back to the English base template if a translation drops or corrupts placeholders.
pub fn trf_for_language(lang: Lang, english: &'static str, args: &[(&str, String)]) -> String {
    let base = rebrand(strip_context(english));
    let tmpl = match lookup(lang, english) {
        Some(hit) if placeholders_compatible(base, hit) => hit,
        _ => base,
    };
    format_placeholders(tmpl, args)
}

/// Translate and fill `{name}` placeholders using a locale code string, falling back to English if unknown.
pub fn trf_for_code(code: &str, english: &'static str, args: &[(&str, String)]) -> String {
    trf_for_language(Lang::from_code_or_default(code), english, args)
}

/// Cardinal forms for the non-negative integer counts displayed by this UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluralCategory {
    One,
    Few,
    Many,
    Other,
}

/// Integer cardinal rules for the supported locales. This is not a decimal or ordinal API.
pub const fn plural_category(lang: Lang, n: u64) -> PluralCategory {
    use PluralCategory::*;
    match lang {
        Lang::English | Lang::Spanish => if n == 1 { One } else { Other },
        Lang::French => if n <= 1 { One } else { Other },
        Lang::SimplifiedChinese => Other,
        Lang::Russian => match (n % 10, n % 100) {
            (1, tail) if tail != 11 => One,
            (2..=4, 12..=14) => Many,
            (2..=4, _) => Few,
            _ => Many,
        },
    }
}

/// A count-bearing family of catalog keys. Each template has the same `{n}` slot.
/// English fallback always agrees with the *English* count, even for a Russian 21.
#[derive(Clone, Copy)]
pub struct PluralForms {
    pub one: &'static str,
    pub few: &'static str,
    pub many: &'static str,
    pub other: &'static str,
}

impl PluralForms {
    pub fn format(self, n: u64) -> String {
        self.format_for_language(language(), n)
    }

    pub fn format_for_language(self, lang: Lang, n: u64) -> String {
        let key = match plural_category(lang, n) {
            PluralCategory::One => self.one,
            PluralCategory::Few => self.few,
            PluralCategory::Many => self.many,
            PluralCategory::Other => self.other,
        };
        let english = if n == 1 { self.one } else { self.other };
        let base = rebrand(strip_context(english));
        let template = lookup(lang, key).filter(|s| placeholders_compatible(base, s)).unwrap_or(base);
        format_placeholders(template, &[("n", n.to_string())])
    }
}

/// Count messages shared by the relative clock and cloud-file views. Keep the usual
/// English-text-as-key convention; `|few` distinguishes the additional Russian form.
pub mod counts {
    use super::PluralForms;
    macro_rules! forms {
        ($one:literal, $plural:literal) => {
            PluralForms { one: $one, few: concat!($plural, "|few"), many: $plural, other: $plural }
        };
    }
    pub const DAYS_AGO: PluralForms = forms!("{n} day ago", "{n} days ago");
    pub const MONTHS_AGO: PluralForms = forms!("{n} month ago", "{n} months ago");
    pub const YEARS_AGO: PluralForms = forms!("{n} year ago", "{n} years ago");
    pub const FILES: PluralForms = forms!("{n} file", "{n} files");
    pub const MORE_FILES: PluralForms = forms!("and {n} more file", "and {n} more files");
    pub const CONFLICT_REVIEW: PluralForms = forms!("{n} conflicting file · Review before syncing", "{n} conflicting files · Review before syncing");
}

#[macro_export]
macro_rules! t {
    ($s:literal) => {
        $crate::tr($s)
    };
    // Keep the literal first so the same application-string extraction
    // covers explicit-language renderers without a duplicate dead lookup.
    ($s:literal, @lang $lang:expr $(,)?) => {
        $crate::tr_for_language($lang, $s)
    };
    ($s:literal, @lang $lang:expr, $($k:ident = $v:expr),+ $(,)?) => {
        $crate::trf_for_language($lang, $s, &[$((stringify!($k), ($v).to_string())),+])
    };
    ($s:literal, $($k:ident = $v:expr),+ $(,)?) => {
        $crate::trf($s, &[$((stringify!($k), ($v).to_string())),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m35i_trackpad_and_update_reasons_have_distinct_localized_readouts() {
        let keys = [
            "No trackpads",
            "Trackpads unverified",
            "Trackpad input unavailable",
            "Global fallback while playing: allow background downloads",
            "Global fallback while playing: pause background downloads",
            "Global fallback while playing: unknown",
            "Follows the schedule; does not start a download.",
            "Prioritizes eligible updates; does not start a download.",
        ];
        for lang in Lang::ALL {
            let mut seen = std::collections::HashSet::new();
            for key in keys {
                let text = tr_for_language(lang, key);
                assert!(!text.trim().is_empty(), "{lang:?}: {key}");
                assert!(seen.insert(text), "{lang:?}: duplicate reason for {key}");
                if lang == Lang::English {
                    assert_eq!(text, key);
                } else {
                    assert_ne!(text, key, "{lang:?}: missing translation for {key}");
                }
            }
        }
    }

    #[test]
    fn m29d_count_messages_use_integer_cardinals_in_all_five_languages() {
        use counts::*;
        use PluralCategory::{Few, Many, One, Other};
        let messages = [DAYS_AGO, MONTHS_AGO, YEARS_AGO, FILES, MORE_FILES, CONFLICT_REVIEW];
        // Index 0: one; 1: few; 2: many/other. Independent fixture, including all teens.
        const N: [u64; 18] = [0, 1, 2, 3, 4, 5, 11, 12, 13, 14, 21, 22, 25, 101, 111, 112, 114, u64::MAX];
        const EN_ES: [usize; 18] = [2, 0, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2];
        const FR: [usize; 18] = [0, 0, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2];
        const RU: [usize; 18] = [2, 0, 1, 1, 1, 2, 2, 2, 2, 2, 0, 1, 2, 0, 2, 2, 2, 2];
        const ZH: [usize; 18] = [2; 18];
        for (lang, forms, texts) in [
            (Lang::English, EN_ES, [
                ["{n} day ago", "", "{n} days ago"],
                ["{n} month ago", "", "{n} months ago"],
                ["{n} year ago", "", "{n} years ago"],
                ["{n} file", "", "{n} files"],
                ["and {n} more file", "", "and {n} more files"],
                ["{n} conflicting file · Review before syncing", "", "{n} conflicting files · Review before syncing"],
            ]),
            (Lang::French, FR, [
                ["il y a {n} jour", "", "il y a {n} jours"],
                ["il y a {n} mois", "", "il y a {n} mois"],
                ["il y a {n} an", "", "il y a {n} ans"],
                ["{n} fichier", "", "{n} fichiers"],
                ["et {n} autre fichier", "", "et {n} autres fichiers"],
                ["{n} fichier en conflit · Examiner avant de synchroniser", "", "{n} fichiers en conflit · Examiner avant de synchroniser"],
            ]),
            (Lang::Spanish, EN_ES, [
                ["hace {n} día", "", "hace {n} días"],
                ["hace {n} mes", "", "hace {n} meses"],
                ["hace {n} año", "", "hace {n} años"],
                ["{n} archivo", "", "{n} archivos"],
                ["y {n} archivo más", "", "y {n} archivos más"],
                ["{n} archivo en conflicto · Revisar antes de sincronizar", "", "{n} archivos en conflicto · Revisar antes de sincronizar"],
            ]),
            (Lang::Russian, RU, [
                ["{n} день назад", "{n} дня назад", "{n} дней назад"],
                ["{n} месяц назад", "{n} месяца назад", "{n} месяцев назад"],
                ["{n} год назад", "{n} года назад", "{n} лет назад"],
                ["{n} файл", "{n} файла", "{n} файлов"],
                ["и ещё {n} файл", "и ещё {n} файла", "и ещё {n} файлов"],
                ["{n} файл с конфликтом · Проверьте перед синхронизацией", "{n} файла с конфликтом · Проверьте перед синхронизацией", "{n} файлов с конфликтом · Проверьте перед синхронизацией"],
            ]),
            (Lang::SimplifiedChinese, ZH, [
                ["", "", "{n} 天前"],
                ["", "", "{n} 个月前"],
                ["", "", "{n} 年前"],
                ["", "", "{n} 个文件"],
                ["", "", "另有 {n} 个文件"],
                ["", "", "{n} 个冲突文件 · 同步前请先查看"],
            ]),
        ] {
            for (n, slot) in N.into_iter().zip(forms) {
                let category = match slot { 0 => One, 1 => Few, _ if lang == Lang::Russian => Many, _ => Other };
                assert_eq!(plural_category(lang, n), category, "{lang:?} / {n}");
                for (message, variants) in messages.iter().zip(&texts) {
                    assert_eq!(message.format_for_language(lang, n), variants[slot].replace("{n}", &n.to_string()),
                        "{lang:?} / {n} / {}", message.other);
                }
            }
        }
    }

    #[test]
    fn m29d_missing_forms_fall_back_using_english_cardinals() {
        let missing = PluralForms {
            one: "{n} apple|absent one", few: "{n} apples|absent few",
            many: "{n} apples|absent many", other: "{n} apples|absent other",
        };
        assert_eq!(missing.format_for_language(Lang::French, 0), "0 apples");
        assert_eq!(missing.format_for_language(Lang::Russian, 1), "1 apple");
        assert_eq!(missing.format_for_language(Lang::Russian, 21), "21 apples");
        assert_eq!(missing.format_for_language(Lang::Russian, 22), "22 apples");
        assert_eq!(missing.format_for_language(Lang::SimplifiedChinese, 1), "1 apple");
    }

    #[test]
    fn falls_back_and_formats() {
        // Keep the only test that switches the process locale in one runner.
        struct RestoreLanguage(Lang);
        impl Drop for RestoreLanguage {
            fn drop(&mut self) {
                set_language(self.0);
            }
        }
        let _restore = RestoreLanguage(language());
        set_language(Lang::English);
        assert_eq!(t!("Sign in"), "Sign in");
        assert_eq!(t!("Playing {game}", game = "Dota 2"), "Playing Dota 2");
        assert_eq!(t!("Recommended|review"), "Recommended");
        set_language(Lang::Russian);
        assert_eq!(t!("Sign in"), "Войти");
        assert_eq!(t!("Playing {game}", game = "Dota 2"), "Играет в Dota 2");
        set_language(Lang::SimplifiedChinese);
        assert_eq!(language(), Lang::SimplifiedChinese);
        assert!(t!("Sign in").contains("登录"));
        assert!(t!("Playing {game}", game = "测试游戏").contains("测试游戏"));
        assert_eq!(tr_dyn("Sign in"), t!("Sign in"));
        set_language(Lang::English);
        // The display-language switch can interleave with text explicitly rendered for an
        // earlier locale. Exercise the normal t! and plural entry points on already-warm tables.
        // Long caller-supplied text must survive every switch, including braces that are content.
        let game = "\u{6f22}\u{5b57}\u{1f3ae}".repeat(1024) + " {n} {game} \u{5c3e}";
        let absent = PluralForms {
            one: "{n} device|m48z fixture one",
            few: "{n} devices|m48z fixture few",
            many: "{n} devices|m48z fixture many",
            other: "{n} devices|m48z fixture other",
        };
        let cases = [
            ("ru_RU.UTF-8", Lang::Russian, "Играет в ", 21, "21 файл", "21 devices"),
            (" zh_Hans-SG.UTF-8 ", Lang::SimplifiedChinese, "正在玩 ",
                u64::MAX, "18446744073709551615 个文件", "18446744073709551615 devices"),
            ("fr_FR.UTF-8", Lang::French, "Joue à ", 0, "0 fichier", "0 devices"),
            ("es-MX", Lang::Spanish, "Jugando a ", 2, "2 archivos", "2 devices"),
            ("zh-Hant-CN", Lang::English, "Playing ", 1, "1 file", "1 device"),
            ("zh_CN.UTF-8", Lang::SimplifiedChinese, "正在玩 ", 1, "1 个文件", "1 device"),
        ];
        let mut previous = Lang::English;
        for (code, expected_lang, prefix, n, files, fallback) in cases {
            set_language(Lang::from_code_or_default(code));
            assert_eq!(language(), expected_lang, "{code}");
            let explicit = t!("Playing {game}", @lang previous, game = game.as_str());
            assert_eq!(explicit, trf_for_language(previous, "Playing {game}", &[("game", game.clone())]));
            assert_eq!(language(), expected_lang, "explicit previous locale changed {code}");
            assert_eq!(t!("Playing {game}", game = game.as_str()), format!("{prefix}{game}"), "{code}");
            assert_eq!(counts::FILES.format(n), files, "{code}");
            assert_eq!(absent.format(n), fallback, "{code}");
            assert_eq!(
                t!("SteamInRust m48z missing {game} / {game}|m48z test", game = game.as_str()),
                format!("Aurora m48z missing {game} / {game}"),
                "{code}"
            );
            previous = expected_lang;
        }
    }

    #[test]
    fn w202_remote_play_disclosure_is_localized_in_every_catalog() {
        let labels = [
            ("Enable Remote Play", "启用远程畅玩"),
            ("Learn more", "了解更多"),
            ("Learn more about Remote Play", "了解更多有关远程畅玩的信息"),
            ("View details", "查看支持说明"),
            ("Hide details", "收起支持说明"),
        ];
        for lang in [Lang::SimplifiedChinese, Lang::Spanish, Lang::French, Lang::Russian] {
            let catalog = table(lang).unwrap();
            for (key, original_zh) in labels {
                let label = catalog.get(key).copied().unwrap_or("");
                assert!(!label.trim().is_empty() && label != key, "{lang:?}: {key}");
                if lang == Lang::SimplifiedChinese {
                    assert_eq!(label, original_zh);
                }
            }
            assert_ne!(catalog["View details"], catalog["Hide details"], "{lang:?}");
        }
    }

    #[test]
    fn locale_codes_round_trip() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
            assert_eq!(Lang::from_code(lang.steam_name()), Some(lang));
        }
        assert_eq!(Lang::from_code("en_US.UTF-8"), Some(Lang::English));
        assert_eq!(Lang::from_code("fr-CA"), Some(Lang::French));
        assert_eq!(Lang::from_code("es-419"), Some(Lang::Spanish));
        assert_eq!(Lang::from_code("ru_RU"), Some(Lang::Russian));
    }

    #[test]
    fn w203_gap2_system_headings_have_four_locale_labels() {
        let labels = [
            ("Updates", "更新", "Updates"),
            ("Client update package", "客户端更新包", "ClientPackage"),
            ("Beta Participation", "参与测试", "BetaParticipation"),
            ("System Settings", "系统设置", "Clock"),
            ("Aurora maintenance", "Aurora 维护", "Maintenance"),
            ("Device and build information", "设备与构建信息", "Device"),
        ];
        let used = app_strings();
        // The actual renderer's title_for match must use each literal
        // through the same extractable macro as its visible translation.
        // Merely retaining an obsolete catalog entry, test-only t! or an
        // unrelated call site does not prove that title is used here.
        let source = include_str!("../../../apps/desktop/src/bigpicture/settings/system.rs");
        let (_, body) = source.split_once("impl SystemGroup {").expect("system group provider");
        let (body, _) = body.split_once("// Compatibility projection for tests").expect("provider boundary");
        for (key, _, variant) in labels {
            assert!(used.iter().any(|s| s == key), "unused system heading: {key}");
            let origin = format!("Self::{variant} => t!(\"{key}\", @lang lang)");
            assert!(body.contains(&origin), "missing actual SystemGroup title origin: {key}");
        }
        for lang in Lang::ALL.into_iter().filter(|lang| *lang != Lang::English) {
            let catalog = table(lang).unwrap();
            let mut unique = std::collections::HashSet::new();
            for (key, original_zh, _) in labels {
                let value = catalog.get(key).copied().unwrap_or_default();
                assert!(!value.trim().is_empty() && value != key, "{lang:?}: {key}");
                assert_eq!(tr_for_language(lang,key),value,"{lang:?}: actual lookup {key}");
                assert!(unique.insert(value), "{lang:?}: duplicate title {key}");
                if lang == Lang::SimplifiedChinese {
                    assert_eq!(value, original_zh);
                }
            }
        }
        // Explicit locale uses the exact same implementation and never
        // mutates the app's global current-language state.
        assert_eq!(t!("Updates", @lang Lang::SimplifiedChinese), "更新");
        assert_eq!(t!("System Settings", @lang Lang::English), "System Settings");
    }

    #[test]
    fn simplified_chinese_locales_respect_script_and_region() {
        let zh = Lang::SimplifiedChinese;
        assert_eq!(zh.code(), "zh-CN");
        assert_eq!(zh.native_name(), "简体中文");
        assert_eq!(zh.steam_name(), "schinese");
        for code in ["zh", "zh_CN.UTF-8", "zh-Hans", "zh-Hans-HK", "ZH_hans_CN", "zh-CHS", "zh-SG", "zh_MY", "简体", "简体中文", " SChinese "] {
            assert_eq!(Lang::from_code(code), Some(zh), "{code}");
        }
        for code in ["zh-Hant", "zh-Hant-CN", "zh_TW.UTF-8", "zh-HK", "zh-MO", "zh-CHT", "tchinese", "zho", ""] {
            assert_eq!(Lang::from_code(code), None, "{code}");
        }
    }

    #[test]
    fn w203_gap18_controller_navigation_has_localized_labels() {
        let labels = [
            ("Advanced settings", "高级设置"),
            ("Add a controller", "添加新控制器"),
            ("Add Controller", "添加控制器"),
            ("Confirm Bluetooth pairing", "确认蓝牙配对"),
            ("Show advanced settings", "显示高级设置"),
            ("Back to Controller", "返回控制器"),
        ];
        // The two official fields have distinct tokens and localized Aurora
        // fallbacks. Check the owning production functions, not an obsolete
        // catalog entry or an arbitrary occurrence in the module/tests.
        fn production_between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
            let (_, suffix) = source.split_once(start).unwrap_or_else(|| panic!("missing production origin: {start}"));
            let (body, _) = suffix.split_once(end).unwrap_or_else(|| panic!("missing production boundary: {end}"));
            body
        }

        let source = include_str!("../../../apps/desktop/src/bigpicture/settings/gap3.rs");
        let inventory = production_between(source, "pub(super) mod inventory {", "#[cfg(test)]");
        let title = production_between(inventory, "fn add_title() -> String {", "fn add_button_label()");
        assert!(
            title.contains(r##"i18n::steam_loc_or("#Settings_Controller_AddANewController", t!("Add a controller"))"##),
            "the inventory field title must resolve the exact title token and its localized fallback"
        );
        let short = production_between(inventory, "fn add_button_label() -> String {", "fn root_actions()");
        assert!(
            short.contains(r##"i18n::steam_loc_or("#Settings_Controller_AddANewController_Button", t!("Add Controller"))"##),
            "the separate short action must resolve its own official token and localized fallback"
        );

        // The same actual semantic Add row supplies the field title and its
        // action, then enters the normal scoped Bluetooth page, not a label
        // detached from navigation. The advanced projection must not retain
        // an extra root Add action.
        let root_actions = production_between(inventory, "fn root_actions() -> [Row; 2] {", "fn project(");
        assert!(
            root_actions.contains(r#"action_row(ADD, "", &add_title(), act(|bp, f, ctx| {"#)
                && root_actions.contains("open_add(bp, AddControllerScope::current(bp, f, ctx));")
                && root_actions.contains(r#"action_row(ADVANCED, "", title(), act(|bp, _, _| enter(bp)))"#),
            "the real root actions must join their localized labels to the Add/Advanced navigation"
        );
        let open_add = production_between(inventory, "fn open_add(", "fn add_focus_target(");
        assert!(
            open_add.contains("!scope.same_page(bp)")
                && open_add.contains("bp.focus.current != Some(controller_calibration_row_id(ADD))")
                && open_add.contains("bp.settings.open_at(BLUETOOTH);")
                && open_add.contains("bp.settings.add_controller_visit = Some(AddControllerVisit { scope, parent, focus_pending: true });"),
            "the Add action must still route through the scoped Bluetooth visit"
        );
        let project = production_between(inventory, "fn project(rows: Vec<Row>, advanced: bool)", "fn action<'a>(");
        assert!(
            project.contains("key == ADD || key == ADVANCED")
                && project.contains("if !entry && device != advanced")
                && project.contains("if !advanced {")
                && project.contains("visible.extend(root_actions());")
                && project.contains(r#"action_row(BACK, icons::CARET_LEFT, t!("Back to Controller"),"#),
            "the actual root/advanced projection must retain one localized navigation path"
        );
        let (_, action) = inventory.split_once("fn action<'a>(").expect("inventory action presentation");
        assert!(
            action.contains(r#"ADD => Some((label, t!("Add Controller"))),"#)
                && action.contains(r#"ADVANCED => Some((label, t!("Show advanced settings"))),"#),
            "the auxiliary action projection must retain the row title and short localized caption"
        );

        // Prove that the controller root provider and reference projection
        // both consume this row, then that the real native renderer uses
        // the short token resolver on its existing one action/hit target.
        // Each search is bounded to the relevant production function.
        let controller = include_str!("../../../apps/desktop/src/bigpicture/settings/controller.rs");
        let root_provider = production_between(controller, "fn controller_root_rows(", "const ALIAS_EDIT:");
        assert!(
            root_provider.contains(".chain(gap18_inventory::root_actions());")
                && root_provider.contains("out.splice(2..2, cards);"),
            "the real controller root provider must consume the localized inventory actions"
        );
        let pages = include_str!("../../../apps/desktop/src/bigpicture/steam_ui/settings_pages.rs");
        let columns = production_between(pages, "fn draw_columns(", "mod page_session {");
        assert!(
            columns.contains("let list_rows = if gap18_inventory { gap18_inventory::project(list_rows, gap18_advanced) } else { list_rows };")
                && columns.contains("}.render(bp, ui, f, list_rows, &body_input);"),
            "the native columns route must feed projected inventory rows into the body renderer"
        );
        let renderer = production_between(pages, "impl SettingsRowPass {", "mod categories {");
        let add_field = production_between(renderer, "let add_controller_field=gap18_inventory && key==gap18_inventory::ADD;", "if internet_scan_empty && key ==");
        assert!(
            add_field.contains("let add_button=add_controller_field.then(gap18_inventory::add_button_label);")
                && add_field.contains("gap18_inventory::action(&key, &label)")
                && add_field.contains(".map(|(title,button)|(title,add_button.as_deref().unwrap_or(button)))")
                && add_field.contains("let primary = field.as_ref().map(|(field, _)| field.button);")
                && add_field.contains("SettingsPageLayout::paint_add_controller_field(&q,field,&label_g,title_col,button,hit.focused,control_scale);")
                && add_field.contains("dispatch_body(&child, &mut picked, f.actions, id, &hit, r, primary, true, None, act);"),
            "the actual painted title and official short button must retain the existing single Add action"
        );
        let add_painter = production_between(pages, "fn paint_add_controller_field(", "fn paint_settings_action_title(");
        assert!(
            add_painter.contains("Self::paint_settings_action_title(p,field,SettingsActionLead::Text(\"\"),title,title_color,s);")
                && add_painter.contains("Self::layout_wrapped(&p,button,")
                && add_painter.contains("p.galley(pos,galley,ink);"),
            "both labels must reach the actual Add field painter"
        );

        // They are different English fallback keys; some languages
        // legitimately translate them the same, so do not require all
        // localized text pairs to be artificially different.
        assert_eq!(tr_for_language(Lang::English, "Add a controller"), "Add a controller");
        assert_eq!(tr_for_language(Lang::English, "Add Controller"), "Add Controller");

        let source = include_str!("../../../apps/desktop/src/bigpicture/settings/system.rs");
        let (_, review) = source.split_once("fn show_bt_pair_modal(").expect("Bluetooth review");
        let (review, _) = review.split_once("fn show_bt_pair_entry(").expect("Bluetooth review boundary");
        assert!(
            review.contains(r#"ConfirmPasskey(key) => (t!("Confirm Bluetooth pairing"),"#)
                && review.contains(r#"AuthorizeJustWorks => (t!("Confirm Bluetooth pairing"),"#),
            "the actual Bluetooth review must use the localized title"
        );

        let used = app_strings();
        for (key, original_zh) in labels {
            assert!(used.iter().any(|s| s == key), "unused controller label: {key}");
            for lang in [Lang::SimplifiedChinese, Lang::Spanish, Lang::French, Lang::Russian] {
                let value = table(lang).unwrap().get(key).copied().expect("missing controller label");
                assert!(!value.trim().is_empty() && value != key, "{lang:?}: {key}");
                assert_eq!(tr_for_language(lang, key), value, "{lang:?}: controller lookup {key}");
                if lang == Lang::SimplifiedChinese {
                    assert_eq!(value, original_zh);
                }
            }
        }
    }

    #[test]
    fn review_recommended_is_disambiguated() {
        assert_eq!(strip_context("Recommended|review"), "Recommended");
        let zh = table(Lang::SimplifiedChinese).unwrap();
        assert_eq!(zh.get("Recommended").copied(), Some("推荐配置"));
        assert_eq!(zh.get("Recommended|review").copied(), Some("推荐"));
        for lang in [Lang::French, Lang::Spanish, Lang::Russian, Lang::SimplifiedChinese] {
            let tbl = table(lang).unwrap();
            assert!(
                tbl.get("Recommended|review").is_some_and(|s| !s.trim().is_empty()),
                "missing Recommended|review for {lang:?}"
            );
        }
    }

    #[test]
    fn w52_qam_local_leave_receipt_is_translated_and_distinct_from_waiting() {
        const LOCAL: &str = "Leave request processed locally. Remote departure not confirmed.";
        for lang in Lang::ALL {
            let text = tr_for_language(lang, LOCAL);
            if lang != Lang::English {
                assert!(!text.trim().is_empty() && text != LOCAL, "missing local receipt in {lang:?}");
            } else {
                assert_eq!(text, LOCAL);
            }
            assert_ne!(text, tr_for_language(lang, "Waiting for confirmation"), "{lang:?}");
            assert_ne!(text, tr_for_language(lang, "Not confirmed"), "{lang:?}");
        }
    }

    #[test]
    fn w08_voice_terminal_toasts_are_localized() {
        // J5 maps real call outcomes to these fixed application strings.
        for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::English) {
            for key in ["Call declined", "No answer", "Voice chat ended"] {
                let text = tr_for_language(lang, key);
                assert!(!text.trim().is_empty(), "empty {key:?} in {lang:?}");
                assert_ne!(text, key, "untranslated {key:?} in {lang:?}");
            }
        }
    }

    #[test]
    fn simplified_chinese_includes_dynamic_strings() {
        // The t! scanner below cannot see keys passed to tr_dyn at runtime.
        let zh = table(Lang::SimplifiedChinese).unwrap();
        for key in table(Lang::French).unwrap().keys() {
            assert!(zh.get(key).is_some_and(|s| !s.trim().is_empty()), "missing Chinese text for {key:?}");
        }
    }

    /// Decode the cooked Rust string literal after the opening quote. The
    /// catalog key is the runtime value, not the source spelling.
    fn cooked_key(source: &str) -> Option<(String, usize)> {
        let mut chars = source.char_indices().peekable();
        let mut key = String::new();
        while let Some((offset, ch)) = chars.next() {
            match ch {
                '"' => return Some((key, offset + 1)),
                '\\' => match chars.next()?.1 {
                    '"' => key.push('"'),
                    '\'' => key.push('\''),
                    '\\' => key.push('\\'),
                    'n' => key.push('\n'),
                    'r' => key.push('\r'),
                    't' => key.push('\t'),
                    '0' => key.push('\0'),
                    'x' => {
                        let high = chars.next()?.1.to_digit(16)?;
                        let low = chars.next()?.1.to_digit(16)?;
                        let value = high * 16 + low;
                        if value > 0x7f { return None; }
                        key.push(char::from_u32(value)?);
                    }
                    'u' => {
                        if chars.next()?.1 != '{' { return None; }
                        let mut value = 0;
                        let mut digits = 0;
                        loop {
                            match chars.next()?.1 {
                                '}' if digits > 0 => break,
                                '_' if digits > 0 => continue,
                                ch => {
                                    if digits == 6 { return None; }
                                    value = value * 16 + ch.to_digit(16)?;
                                    digits += 1;
                                }
                            }
                        }
                        key.push(char::from_u32(value)?);
                    }
                    '\n' => {
                        while chars.peek().is_some_and(|(_, c)| matches!(*c, ' ' | '\t' | '\n' | '\r')) {
                            chars.next();
                        }
                    }
                    '\r' if chars.peek().is_some_and(|(_, c)| *c == '\n') => {
                        chars.next();
                        while chars.peek().is_some_and(|(_, c)| matches!(*c, ' ' | '\t' | '\n' | '\r')) {
                            chars.next();
                        }
                    }
                    _ => return None,
                },
                '\r' if chars.peek().is_some_and(|(_, c)| *c == '\n') => {
                    chars.next();
                    key.push('\n');
                }
                '\r' => return None,
                _ => key.push(ch),
            }
        }
        None // Never accept a partial/truncated literal as a catalog key.
    }

    /// Keep the existing t!("...") discovery scope, decoding each literal
    /// only once and ignoring the suffix of other macro names.
    fn scan_app_strings(source: &str, keys: &mut Vec<String>) {
        let mut consumed = 0;
        for (start, marker) in source.match_indices("t!(\"") {
            if start < consumed || source[..start].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let value_start = start + marker.len();
            if let Some((key, bytes)) = cooked_key(&source[value_start..]) {
                consumed = value_start + bytes;
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
    }

    #[test]
    fn m27q_app_strings_scanner_uses_complete_runtime_literals() {
        let source = r###"
t!("Steam needs a remembered sign-in to start offline. Sign in to Steam online with \"Remember me\" first.");
t!("Backslash \\ before a quote \" and after \\");t!("Next");
t!("中文 café 🎮");t!("Unicode \u{4e2d}\u{1_f3ae} \x41");t!("Line\nTab\tReturn\rNul\0Apostrophe\'");
t!("Continued\
    string");
format!("Not translatable"); print!("Not a key"); unrelated_t!("Wrong macro");
t!("Next");t!("Escaped \" then unfinished
"###;
        let mut keys = Vec::new();
        scan_app_strings(source, &mut keys);
        assert_eq!(keys, [
            "Steam needs a remembered sign-in to start offline. Sign in to Steam online with \"Remember me\" first.",
            "Backslash \\ before a quote \" and after \\",
            "Next",
            "中文 café 🎮",
            "Unicode 中🎮 A",
            "Line\nTab\tReturn\rNul\0Apostrophe'",
            "Continuedstring",
        ]);
        assert_eq!(cooked_key("a\\\r\n \tb\""), Some(("ab".into(), 8)));
        assert_eq!(cooked_key("a\r\nb\""), Some(("a\nb".into(), 5)));
        for truncated in ["unfinished", "trail\\", "escaped\\\"", "\\u{12", "\\x4", "\\bad\""] {
            assert_eq!(cooked_key(truncated), None);
        }

        // Check the real caller in the actual project, not just a fixture.
        let used = app_strings();
        assert!(used.contains(&keys[0]));
        assert!(!used.iter().any(|key| key == r#"Steam needs a remembered sign-in to start offline. Sign in to Steam online with \"#));
    }

    /// Every cooked `t!("...")` in the app, as evaluated at runtime.
    fn app_strings() -> Vec<String> {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut keys: Vec<String> = Vec::new();
        let mut stack = vec![base.join("../../apps/desktop/src"), base.join("../../apps/installer/src"), base.join("../ui/src"), base.join("../video/src")];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if !p.extension().is_some_and(|ext| ext == "rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).unwrap();
                scan_app_strings(&src, &mut keys);
            }
        }
        keys
    }

    /// Every `t!("...")` in the app must have a translation in every language.
    #[test]
    fn every_language_covers_all_strings() {
        let keys = app_strings();
        for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::English) {
            let table = table(lang).unwrap();
            let missing: Vec<&String> = keys.iter().filter(|k| !table.contains_key(k.as_str())).collect();
            assert!(missing.is_empty(), "missing {lang:?} strings:\n{}", missing.iter().map(|m| format!("{m:?} = \"\"")).collect::<Vec<_>>().join("\n"));
        }
    }

    /// A translation keeps the English text's `{placeholders}`, or the value
    /// would never be filled in (or the raw name would show).
    #[test]
    fn translations_keep_placeholders() {
        fn names(s: &str) -> Vec<&str> {
            let mut v: Vec<&str> = s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n)).collect();
            v.sort();
            v
        }
        let mut wrong = Vec::new();
        for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::English) {
            for (key, value) in table(lang).unwrap() {
                if names(key) != names(value) {
                    wrong.push(format!("{lang:?}: \"{key}\" = \"{value}\""));
                }
            }
        }
        wrong.sort();
        assert!(wrong.is_empty(), "placeholders differ:\n{}", wrong.join("\n"));
    }

    #[test]
    fn w202_gap19_security_card_uses_translated_labels_in_every_locale() {
        let labels = [
            ("Security|gap19-title", "安全性"),
            ("Lock screen", "锁屏界面"),
            ("Choose when to show the lock screen.", "选择您希望何时看到锁屏界面出现。"),
            ("Local PIN settings", "本机 PIN 设置"),
        ];
        let used = app_strings();
        let zh = table(Lang::SimplifiedChinese).unwrap();
        assert_eq!(strip_context(labels[0].0), "Security");
        for (key, original_zh) in labels {
            assert!(used.iter().any(|s| s == key), "unused gap19 key: {key}");
            assert_eq!(zh.get(key).copied(), Some(original_zh));
            for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::English) {
                let value = table(lang).unwrap().get(key).expect("missing gap19 label");
                assert!(!value.trim().is_empty(), "empty {key} for {lang:?}");
                assert_ne!(*value, strip_context(key), "English {key} for {lang:?}");
            }
        }
    }

    #[test]
    fn zh_cn_localizes_shortcut_plugin_timeout_and_download_issue_strings() {
        let zh = table(Lang::SimplifiedChinese).unwrap();
        for key in [
            "Download failed",
            "Download failed (paused)",
            "Confirmation timed out",
            "Plugin timed out. Check the result before retrying.",
            "Plugin call failed",
            "Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library.",
            "Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library.",
        ] {
            let value = zh.get(key).copied().unwrap_or_else(|| panic!("missing zh-CN key: {key}"));
            assert_ne!(value, key, "zh-CN value must not stay raw English for {key}");
            assert!(!value.trim().is_empty());
        }
    }

    #[test]
    fn w91_every_catalog_entry_is_non_empty_and_balanced() {
        let raw_files = [
            (Lang::Russian, include_str!("../locales/ru.toml")),
            (Lang::French, include_str!("../locales/fr.toml")),
            (Lang::Spanish, include_str!("../locales/es.toml")),
            (Lang::SimplifiedChinese, include_str!("../locales/zh-CN.toml")),
        ];
        let mut empty_or_invalid = Vec::new();
        for (lang, src) in raw_files {
            let parsed: toml::Table = toml::from_str(src).expect("locale file must parse");
            for (key, value) in parsed {
                let Some(text) = value.as_str() else {
                    empty_or_invalid.push(format!("{lang:?}: non-string value for \"{key}\""));
                    continue;
                };
                if !strip_context(&key).trim().is_empty() && text.trim().is_empty() {
                    empty_or_invalid.push(format!("{lang:?}: empty translation for \"{key}\""));
                }
                if !placeholders_compatible(strip_context(&key), text) {
                    empty_or_invalid.push(format!("{lang:?}: incompatible placeholders for \"{key}\" = \"{text}\""));
                }
            }
            // Every app_strings() key must also be non-empty in the loaded table.
            let loaded = table(lang).unwrap();
            for key in app_strings() {
                if !loaded.get(key.as_str()).is_some_and(|v| !v.trim().is_empty()) {
                    empty_or_invalid.push(format!("{lang:?}: missing/empty app key \"{key}\""));
                }
            }
        }
        assert!(empty_or_invalid.is_empty(), "catalog issues:\n{}", empty_or_invalid.join("\n"));
    }

    #[test]
    fn w91_missing_and_empty_translations_fall_back_to_english_base() {
        for lang in Lang::ALL {
            assert_eq!(tr_for_language(lang, "__w91_missing_key__"), "__w91_missing_key__");
            assert_eq!(tr_for_language(lang, "__w91_missing_key__|ctx"), "__w91_missing_key__");
            assert_eq!(
                tr_for_language(lang, "SteamInRust __w91_missing_brand__|modal"),
                "Aurora __w91_missing_brand__"
            );
            assert_eq!(tr_dyn_for_language(lang, "__w91_dyn_missing__|ctx"), "__w91_dyn_missing__");
            assert_eq!(
                tr_dyn_for_language(lang, "SteamInRust dynamic fallback"),
                "Aurora dynamic fallback"
            );
        }

        // Synthetic catalog: empty, whitespace-only, and non-string entries are rejected at load time
        // and fall back cleanly to English base text (with |context stripped and brand applied).
        let synthetic = r#"
"Empty Key" = ""
"Spaces Key" = "   \t\n  "
"Number Key" = 42
"Valid Key" = "有效翻译"
"Branded Key" = "欢迎使用 SteamInRust"
"Context Empty|review" = "   "
"#;
        let catalog = load_catalog_resilient(synthetic);
        assert!(!catalog.contains_key("Empty Key"));
        assert!(!catalog.contains_key("Spaces Key"));
        assert!(!catalog.contains_key("Number Key"));
        assert!(!catalog.contains_key("Context Empty|review"));
        assert_eq!(resolve_from_catalog(&catalog, "Empty Key"), "Empty Key");
        assert_eq!(resolve_from_catalog(&catalog, "Spaces Key"), "Spaces Key");
        assert_eq!(resolve_from_catalog(&catalog, "Number Key"), "Number Key");
        assert_eq!(resolve_from_catalog(&catalog, "Context Empty|review"), "Context Empty");
        assert_eq!(resolve_from_catalog(&catalog, "Valid Key"), "有效翻译");
        assert_eq!(resolve_from_catalog(&catalog, "Branded Key"), "欢迎使用 Aurora");

        // Defense in depth: even if a map directly holds an empty/whitespace entry, lookup falls back.
        let mut raw_map = HashMap::new();
        raw_map.insert("Play".to_string(), "   ".to_string());
        raw_map.insert("Play|card".to_string(), String::new());
        assert_eq!(resolve_from_catalog(&raw_map, "Play"), "Play");
        assert_eq!(resolve_from_catalog(&raw_map, "Play|card"), "Play");

        // Corrupt TOML yields an empty catalog instead of panicking.
        let broken = load_catalog_resilient("\"Unclosed = [invalid");
        assert!(broken.is_empty());
        assert_eq!(resolve_from_catalog(&broken, "Sign in"), "Sign in");
    }

    #[test]
    fn w91_unknown_locale_falls_back_to_english() {
        assert_eq!(Lang::from_code("sc_schinese"), Some(Lang::SimplifiedChinese));
        assert_eq!(Lang::from_code("sc-schinese"), Some(Lang::SimplifiedChinese));
        for unknown in [
            "", "   ", "C", "POSIX", "C.UTF-8", "de-DE", "ja-JP", "ko-KR",
            "zh-Hant-TW", "tchinese", "xx-YY", "../etc/passwd",
        ] {
            assert_eq!(Lang::from_code(unknown), None, "{unknown}");
            assert_eq!(Lang::from_code_or_default(unknown), Lang::English, "{unknown}");
            assert_eq!(tr_for_code(unknown, "Sign in"), "Sign in", "{unknown}");
            assert_eq!(tr_for_code(unknown, "Recommended|review"), "Recommended", "{unknown}");
            assert_eq!(
                trf_for_code(unknown, "Playing {game}", &[("game", "Hades".into())]),
                "Playing Hades",
                "{unknown}"
            );
        }
        assert!(tr_for_code("zh-CN", "Sign in").contains("登录"));
        assert_eq!(tr_for_code("ru_RU.UTF-8", "Sign in"), "Войти");
        assert!(trf_for_code("zh_CN.UTF-8", "Playing {game}", &[("game", "Hades".into())]).contains("Hades"));

        // Out-of-range raw language indices fall back safely to English.
        assert_eq!(Lang::from_raw(0), Lang::English);
        assert_eq!(Lang::from_raw(4), Lang::SimplifiedChinese);
        assert_eq!(Lang::from_raw(5), Lang::English);
        assert_eq!(Lang::from_raw(u8::MAX), Lang::English);
    }

    #[test]
    fn w91_placeholder_formatting_resilience_and_corrupt_template_fallback() {
        // Explicit-locale formatting works across every locale without mutating global state.
        for lang in Lang::ALL {
            let formatted = trf_for_language(lang, "Playing {game}", &[("game", "Celeste".into())]);
            assert!(formatted.contains("Celeste"), "{lang:?}: {formatted}");
            assert!(!formatted.contains("{game}"), "{lang:?}: {formatted}");
        }

        // Corrupted catalog entries (dropped, renamed, extra, unclosed, stray close, empty)
        // must safely fall back to the English base template so arguments are never lost.
        let mut catalog = HashMap::new();
        catalog.insert("Playing {game}".to_string(), "正在玩".to_string()); // dropped {game}
        catalog.insert("Copied {a} of {b}".to_string(), "已复制 {b} 中的 {a}".to_string()); // valid reordered
        catalog.insert("Download {name}".to_string(), "下载 {wrong}".to_string()); // renamed
        catalog.insert("Install {name}".to_string(), "安装 {name} {extra}".to_string()); // extra placeholder
        catalog.insert("Launch {name}".to_string(), "启动 {name".to_string()); // unclosed {
        catalog.insert("Remove {name}".to_string(), "移除 {name}}".to_string()); // stray }
        catalog.insert("Update {name}".to_string(), "更新 {}".to_string()); // empty {}

        assert_eq!(
            format_with_catalog(&catalog, "Playing {game}", &[("game", "Dota 2".into())]),
            "Playing Dota 2"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Copied {a} of {b}", &[("a", "3".into()), ("b", "5".into())]),
            "已复制 5 中的 3"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Download {name}", &[("name", "Portal".into())]),
            "Download Portal"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Install {name}", &[("name", "Portal".into())]),
            "Install Portal"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Launch {name}", &[("name", "Portal".into())]),
            "Launch Portal"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Remove {name}", &[("name", "Portal".into())]),
            "Remove Portal"
        );
        assert_eq!(
            format_with_catalog(&catalog, "Update {name}", &[("name", "Portal".into())]),
            "Update Portal"
        );

        // Single-pass anti-injection, duplicate placeholders, missing/extra args, unbalanced braces, UTF-8.
        assert_eq!(
            format_placeholders("Playing {game} on {host}", &[("game", "{host}".into()), ("host", "Odin 3".into())]),
            "Playing {host} on Odin 3"
        );
        assert_eq!(format_placeholders("{n} / {n}", &[("n", "7".into())]), "7 / 7");
        assert_eq!(format_placeholders("Hello {name}", &[]), "Hello {name}");
        assert_eq!(
            format_placeholders("Hello {name}", &[("name", "Aurora".into()), ("unused", "x".into())]),
            "Hello Aurora"
        );
        assert_eq!(format_placeholders("Unclosed {name", &[("name", "x".into())]), "Unclosed {name");
        assert_eq!(format_placeholders("Stray } and {name}", &[("name", "ok".into())]), "Stray } and ok");
        assert_eq!(format_placeholders("Empty {} and {x}", &[("x", "ok".into())]), "Empty {} and ok");
        assert_eq!(
            format_placeholders("中文 {game} — Русский {count}", &[("game", "黑神话".into()), ("count", "10".into())]),
            "中文 黑神话 — Русский 10"
        );
    }
}
