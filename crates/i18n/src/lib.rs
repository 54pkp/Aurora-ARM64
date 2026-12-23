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
        let mut parts = normalized.split(['.', '@']).next()?.split(['-', '_']);
        match parts.next()? {
            "zh" => match parts.next() {
                None | Some("hans" | "chs" | "cn" | "sg" | "my") => Some(Lang::SimplifiedChinese),
                _ => None,
            },
            "简体" | "简体中文" => Some(Lang::SimplifiedChinese),
            tag => Lang::ALL.into_iter().find(|l| tag == l.code() || tag == l.steam_name()),
        }
    }
    /// The system language if we have it, otherwise English.
    pub fn detect() -> Lang {
        sys_locale::get_locale().and_then(|l| Lang::from_code(&l)).unwrap_or(Lang::English)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_language(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

pub fn language() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::Russian,
        2 => Lang::French,
        3 => Lang::Spanish,
        4 => Lang::SimplifiedChinese,
        _ => Lang::English,
    }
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

fn load(src: &str) -> HashMap<String, &'static str> {
    let parsed: toml::Table = toml::from_str(src).expect("valid locale file");
    parsed
        .into_iter()
        .filter_map(|(k, v)| {
            let s = v.as_str()?;
            let owned = if s.contains("SteamInRust") {
                s.replace("SteamInRust", BRAND)
            } else {
                s.to_string()
            };
            Some((k, &*Box::leak(owned.into_boxed_str())))
        })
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
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    cache.entry(s).or_insert_with(|| Box::leak(s.replace("SteamInRust", BRAND).into_boxed_str()))
}

fn strip_context(s: &str) -> &str {
    s.split_once('|').map_or(s, |(text, _)| text)
}

/// Translate a fixed English string. A trailing `|context` lets homographs
/// keep distinct translation keys and is stripped when falling back to English.
pub fn tr(english: &'static str) -> &'static str {
    tr_for_language(language(), english)
}

/// Translate using an explicit locale without changing the current application language.
pub fn tr_for_language(lang: Lang, english: &'static str) -> &'static str {
    if let Some(hit) = table(lang).and_then(|t| t.get(english).copied()) {
        // Locale entries are already rebranded at load time.
        return hit;
    }
    rebrand(strip_context(english))
}

/// Translate a string only known at runtime (e.g. an error from the engine).
pub fn tr_dyn(english: &str) -> String {
    if let Some(hit) = table(language()).and_then(|t| t.get(english).copied()) {
        return hit.to_string();
    }
    let raw = strip_context(english);
    if raw.contains("SteamInRust") {
        raw.replace("SteamInRust", BRAND)
    } else {
        raw.to_string()
    }
}

/// Translate and fill `{name}` placeholders in a single scan without temporary format strings.
pub fn trf(english: &'static str, args: &[(&str, String)]) -> String {
    let tmpl = tr(english);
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

#[macro_export]
macro_rules! t {
    ($s:literal) => {
        $crate::tr($s)
    };
    ($s:literal, $($k:ident = $v:expr),+ $(,)?) => {
        $crate::trf($s, &[$((stringify!($k), ($v).to_string())),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_and_formats() {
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
            ("Software Updates", "软件更新"),
            ("Client update package", "客户端更新包"),
            ("Launcher clock", "启动器时钟"),
            ("Device and build information", "设备与构建信息"),
        ];
        let used = app_strings();
        for (key, _) in labels {
            assert!(used.iter().any(|s| s == key), "unused system heading: {key}");
        }
        for lang in Lang::ALL.into_iter().filter(|lang| *lang != Lang::English) {
            let catalog = table(lang).unwrap();
            for (key, original_zh) in labels {
                let value = catalog.get(key).copied().unwrap_or_default();
                assert!(!value.trim().is_empty() && value != key, "{lang:?}: {key}");
                if lang == Lang::SimplifiedChinese {
                    assert_eq!(value, original_zh);
                }
            }
        }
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
            ("Bluetooth settings", "蓝牙设置"),
            ("Show advanced settings", "显示高级设置"),
            ("Back to Controller", "返回控制器"),
        ];
        let used = app_strings();
        for (key, original_zh) in labels {
            assert!(used.iter().any(|s| s == key), "unused controller label: {key}");
            for lang in [Lang::SimplifiedChinese, Lang::Spanish, Lang::French, Lang::Russian] {
                let value = table(lang).unwrap().get(key).copied().expect("missing controller label");
                assert!(!value.trim().is_empty() && value != key, "{lang:?}: {key}");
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
    fn simplified_chinese_includes_dynamic_strings() {
        // The t! scanner below cannot see keys passed to tr_dyn at runtime.
        let zh = table(Lang::SimplifiedChinese).unwrap();
        for key in table(Lang::French).unwrap().keys() {
            assert!(zh.get(key).is_some_and(|s| !s.trim().is_empty()), "missing Chinese text for {key:?}");
        }
    }

    /// Every `t!("...")` in the app, as written in the code.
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
                let parts: Vec<&str> = src.split("t!(\"").collect();
                for (i, part) in parts.iter().enumerate().skip(1) {
                    // Skip `format!(`, `print!(` and similar.
                    if parts[i - 1].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let Some(end) = part.find('"') else { continue };
                    let key = &part[..end];
                    if !keys.iter().any(|k| k == key) {
                        keys.push(key.to_string());
                    }
                }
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
            assert!(missing.is_empty(), "missing {lang:?} strings:\n{}", missing.iter().map(|m| format!("\"{m}\" = \"\"")).collect::<Vec<_>>().join("\n"));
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
}
