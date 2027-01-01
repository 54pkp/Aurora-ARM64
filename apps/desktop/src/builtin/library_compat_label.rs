//! Explicit separation between official Steam Deck compatibility ratings and
//! Odin 3 ARM64 local runtime notes (L02.08).

use i18n::t;

/// Separate display strings for official Steam Deck verification vs Odin 3 ARM64
/// runtime notes so the two compatibility sources are never conflated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompatibilityLabels {
    pub official_deck_badge: String,
    pub odin3_runtime_note: String,
}

/// Heading / chip prefix for official Steam Deck compatibility ratings.
pub(crate) fn steam_deck_filter_heading() -> &'static str {
    t!("Steam Deck official rating")
}

/// Human-readable rating label for a Steam Deck compatibility filter value.
pub(crate) fn steam_deck_rating_label(rating: Option<u8>) -> &'static str {
    match rating {
        None => t!("All"),
        Some(3) => t!("Verified"),
        Some(2) => t!("Playable"),
        Some(1) => t!("Unsupported"),
        Some(_) => t!("Unknown"),
    }
}

/// Filter chip label combining the official Steam Deck heading with the active rating.
pub(crate) fn steam_deck_filter_chip(rating: Option<u8>) -> String {
    format!("{} · {}", steam_deck_filter_heading(), steam_deck_rating_label(rating))
}

/// Disclaimer clarifying that official Steam Deck ratings do not confirm Odin 3 ARM64 compatibility.
pub(crate) fn odin3_compatibility_disclaimer() -> &'static str {
    t!("Steam Deck official ratings do not confirm compatibility on Odin 3 ARM64.")
}

/// Prefix label for Odin 3 ARM64 local runtime notes.
pub(crate) fn odin3_runtime_note_label() -> &'static str {
    t!("Odin 3 ARM64 runtime note")
}

/// Build cleanly separated official Steam Deck rating and Odin 3 ARM64 runtime note labels.
pub(crate) fn compatibility_summary(deck_rating: u8, runtime_hint: Option<&str>) -> CompatibilityLabels {
    let official_deck_badge = format!(
        "{} · {}",
        steam_deck_filter_heading(),
        steam_deck_rating_label(Some(deck_rating))
    );
    let odin3_runtime_note = match runtime_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(hint) => format!("{}: {hint}", odin3_runtime_note_label()),
        None => odin3_compatibility_disclaimer().to_owned(),
    };
    CompatibilityLabels {
        official_deck_badge,
        odin3_runtime_note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_deck_filter_chip_covers_all_ratings_in_zh_cn() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(steam_deck_filter_heading(), "Steam Deck 官方认证");
            assert_eq!(steam_deck_filter_chip(None), "Steam Deck 官方认证 · 全部");
            assert_eq!(steam_deck_filter_chip(Some(3)), "Steam Deck 官方认证 · 已通过验证");
            assert_eq!(steam_deck_filter_chip(Some(2)), "Steam Deck 官方认证 · 可玩");
            assert_eq!(steam_deck_filter_chip(Some(1)), "Steam Deck 官方认证 · 不支持");
            assert_eq!(steam_deck_filter_chip(Some(0)), "Steam Deck 官方认证 · 未知");
        });
    }

    #[test]
    fn compatibility_summary_separates_steam_deck_official_from_odin3_arm64() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let without_hint = compatibility_summary(3, None);
            assert!(without_hint.official_deck_badge.contains("Steam Deck 官方认证"));
            assert!(!without_hint.official_deck_badge.contains("Odin 3 ARM64"));
            assert!(without_hint.odin3_runtime_note.contains("Odin 3 ARM64"));
            assert!(without_hint.odin3_runtime_note.contains("Steam Deck 官方认证"));

            let with_hint = compatibility_summary(2, Some("Proton ARM64"));
            assert!(with_hint.official_deck_badge.contains("Steam Deck 官方认证"));
            assert!(!with_hint.official_deck_badge.contains("Odin 3 ARM64"));
            assert!(with_hint.odin3_runtime_note.contains("Odin 3 ARM64"));
            assert!(with_hint.odin3_runtime_note.contains("Proton ARM64"));
            assert!(!with_hint.odin3_runtime_note.contains("Steam Deck 官方认证"));
        });
    }

    #[test]
    fn compatibility_summary_trims_blank_runtime_hints_to_disclaimer() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let blank = compatibility_summary(1, Some("   "));
            assert_eq!(blank.odin3_runtime_note, odin3_compatibility_disclaimer());
            assert!(blank.official_deck_badge.contains("Steam Deck official rating"));
            assert!(blank.odin3_runtime_note.contains("Odin 3 ARM64"));
        });
    }

    #[test]
    fn official_badge_and_filter_do_not_promote_unknown_wire_values() {
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let prefix = steam_deck_filter_heading();
                assert_eq!(steam_deck_filter_chip(None), format!("{prefix} · {}", t!("All")));
                for deck in u8::MIN..=u8::MAX {
                    let expected = match deck {
                        1 => t!("Unsupported"),
                        2 => t!("Playable"),
                        3 => t!("Verified"),
                        _ => t!("Unknown"),
                    };
                    let label = format!("{prefix} · {expected}");
                    assert_eq!(steam_deck_filter_chip(Some(deck)), label, "{lang:?}/{deck} filter");
                    let summary = compatibility_summary(deck, None);
                    assert_eq!(summary.official_deck_badge, label, "{lang:?}/{deck} summary");
                    assert_eq!(summary.odin3_runtime_note, odin3_compatibility_disclaimer());
                }
            });
        }
    }

    #[test]
    fn native_arm_runtime_hint_never_certifies_unknown_deck_rating() {
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let on_deck = compatibility_summary(3, None);
                let deck_unknown = steam_deck_filter_chip(Some(0));
                assert_ne!(on_deck.official_deck_badge, deck_unknown);
                let empty = compatibility_summary(0, Some(" \r\n\u{3000}\t "));
                assert_eq!(empty.official_deck_badge, deck_unknown);
                assert_eq!(empty.odin3_runtime_note, odin3_compatibility_disclaimer());

                let hint = "Native ARM64";
                let ready_to_try = compatibility_summary(0, Some(" \tNative ARM64\u{3000}"));
                assert_eq!(ready_to_try.official_deck_badge, deck_unknown);
                assert_eq!(ready_to_try.odin3_runtime_note, format!("{}: {hint}", odin3_runtime_note_label()));
            });
        }
    }
}
