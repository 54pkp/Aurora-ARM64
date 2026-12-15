//! Game content, installation and launch use the same metadata. Never use
//! Aurora's menu locale to rewrite a title's chosen or mounted language.
use model::OwnedApp;

#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    pub current: String,
    pub available: Vec<String>,
}

fn token(value: &str) -> Option<String> {
    let s = value.trim();
    // A name is one Steam language key, never a display label, CSV or C string.
    if s.len() > 63
        || !s.starts_with(|c: char| c.is_ascii_alphabetic())
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

fn insert(out: &mut Vec<String>, language: &str) {
    if let Some(name) = token(language)
        && !out.contains(&name)
    {
        out.push(name);
    }
}

pub(crate) fn declared(common: &vdf::Obj) -> Vec<String> {
    let mut result = Vec::new();
    // Prefer current support flags. Do not union stale legacy languages
    // into an authoritative set, or turn a subtitle-only flag into a UI.
    for key in ["supported_languages", "languages"] {
        let Some(items) = common.obj(key) else { continue };
        for (name, value) in items.iter() {
            let supported = value.as_obj().and_then(|v| v.str("supported")).or_else(|| value.as_str());
            if supported.is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true")) {
                insert(&mut result, name);
            }
        }
        if !result.is_empty() {
            break;
        }
    }
    result
}

/// Options for the game, including titles that share a single content depot.
pub fn choices(app: &OwnedApp) -> Vec<String> {
    let mut list = Vec::new();
    for lang in &app.supported_languages {
        insert(&mut list, lang);
    }
    if list.is_empty() {
        for d in &app.depots {
            if d.dlc_app.is_none() && !d.shared_install && d.is_global_realm() && !d.low_violence && !d.manifests.is_empty() {
                insert(&mut list, &d.language);
            }
        }
    }
    list
}

fn related(lang: &str) -> Option<&'static str> {
    match lang {
        "brazilian" => Some("portuguese"),
        "portuguese" => Some("brazilian"),
        "spanish" => Some("latam"),
        "latam" => Some("spanish"),
        "schinese" => Some("tchinese"),
        "tchinese" => Some("schinese"),
        _ => None,
    }
}

/// Preserve an actual game selection even when newer online metadata has
/// changed since that build was installed. Keep it visible in the response.
/// Unknown caches can have no language list at all.
pub fn resolve(app: Option<&OwnedApp>, explicit: &str, installed: Option<&str>, steam_ui: Option<&str>) -> Selection {
    let mut available = app.map(choices).unwrap_or_default();
    let chosen = token(explicit).or_else(|| installed.and_then(token));
    let current = chosen.unwrap_or_else(|| {
        let ui = steam_ui.and_then(token).unwrap_or_else(|| "english".to_owned());
        if available.is_empty() || available.contains(&ui) {
            return ui;
        }
        related(&ui)
            .filter(|name| available.iter().any(|v| v == name))
            .or_else(|| available.iter().any(|v| v == "english").then_some("english"))
            .unwrap_or(&available[0])
            .to_owned()
    });
    insert(&mut available, &current);
    Selection { current, available }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::DepotInfo;

    fn title(languages: &[&str]) -> OwnedApp {
        OwnedApp {
            supported_languages: languages.iter().copied().map(String::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn game_language_order_does_not_depend_on_aurora_locale() {
        let app = title(&["japanese", "english", "latam", "tchinese"]);
        for (explicit, installed, ui, expected) in [
            ("english", Some("japanese"), "spanish", "english"),
            ("", Some("japanese"), "spanish", "japanese"),
            ("", None, "spanish", "latam"),
            ("", None, "SCHINESE", "tchinese"),
            ("", None, "japanese", "japanese"),
            ("", None, "polish", "english"),
            ("", Some(" german "), "english", "german"),
            ("", Some("bad\0value"), "english", "english"),
        ] {
            let answer = resolve(Some(&app), explicit, installed, Some(ui));
            assert_eq!(answer.current, expected);
            assert!(answer.available.contains(&answer.current));
        }
        let strict = title(&["koreana", "japanese"]);
        assert_eq!(resolve(Some(&strict), "", None, None).current, "koreana");
        assert_eq!(resolve(None, "", None, None).available, ["english"]);
        assert_eq!(resolve(None, "", None, Some("french")).current, "french");
    }

    #[test]
    fn game_language_prefers_modern_flags_and_deduplicates() {
        let info = vdf::parse(
            r#"
          "common" {
            "languages" { "stale" "1" }
            "supported_languages" {
               "japanese" { "supported" "true" }
               "french" { "supported" "0" "full_audio" "true" }
               "schinese" { "supported" "1" }
               "JAPANESE" { "supported" "true" }
               "comma,code" { "supported" "true" }
               "german" { "subtitles" "true" }
            }
          }"#,
        )
        .unwrap();
        assert_eq!(declared(info.obj("common").unwrap()), ["japanese", "schinese"]);
        let legacy = vdf::parse(r#""common" { "languages" { "danish" "1" "dutch" "0" } }"#).unwrap();
        assert_eq!(declared(legacy.obj("common").unwrap()), ["danish"]);
    }

    #[test]
    fn game_language_depot_fallback_excludes_other_products() {
        let d = |language: &str| DepotInfo {
            language: language.into(),
            manifests: vec![("public".into(), 1, 1)],
            ..Default::default()
        };
        let mut app = title(&[]);
        app.depots = vec![
            d("german"),
            d("german"),
            d(""),
            DepotInfo {
                dlc_app: Some(100),
                ..d("italian")
            },
            DepotInfo {
                shared_install: true,
                ..d("french")
            },
            DepotInfo {
                realm: "steamchina".into(),
                ..d("schinese")
            },
        ];
        assert_eq!(choices(&app), ["german"]);
        app.supported_languages = vec!["japanese".into(), "english".into()];
        assert_eq!(choices(&app), ["japanese", "english"]);
    }
}
