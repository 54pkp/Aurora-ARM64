//! Explicit unsupported-scope notices for Steam Remote Play & Remote Play Together.
//!
//! Standalone Aurora does not implement full Remote Play / Remote Play Together
//! streaming and must never show dead streaming buttons or silently launch
//! official Steam. Every entry point that references Remote Play features or
//! settings uses the localized read-only notices defined here.

use i18n::t;
use std::collections::BTreeSet;

/// Steam store category IDs associated with Remote Play / Remote Play Together.
pub const CAT_REMOTE_PLAY_PHONE: u32 = 41;
pub const CAT_REMOTE_PLAY_TABLET: u32 = 42;
pub const CAT_REMOTE_PLAY_TV: u32 = 43;
pub const CAT_REMOTE_PLAY_TOGETHER: u32 = 44;

/// Settings row / card title.
pub fn settings_title() -> &'static str {
    t!("Remote Play")
}

// Both the settings card and the library filter distinguish metadata from
// a streaming capability. Until a locale gets the shared key, retain its
// already-translated context-specific notice rather than replacing it with English.
const TAGS_ONLY: &str = "Steam Store feature tags only. Standalone Aurora does not support full Remote Play streaming and will not start the official Steam client.";

fn tags_only_notice(previous: &'static str) -> &'static str {
    let shared = t!("Steam Store feature tags only. Standalone Aurora does not support full Remote Play streaming and will not start the official Steam client.");
    if i18n::language() != i18n::Lang::English && shared == TAGS_ONLY {
        previous
    } else {
        shared
    }
}

/// Compact read-only status for Big Picture Settings.
pub fn settings_short_status() -> &'static str {
    tags_only_notice(t!("Standalone Aurora does not support full Remote Play or Remote Play Together streaming."))
}

/// Detailed notice for Desktop Settings and Game Properties.
pub fn settings_detail() -> &'static str {
    t!("Standalone Aurora does not support full Steam Remote Play or Remote Play Together streaming and will not silently start the official Steam client. Offline, you can view cached feature tags but cannot send invitations. Local play and regular online lobby invitations are unaffected.")
}

/// Localized notice for callers that render the feature filter at runtime.
pub fn filter_notice_text() -> &'static str {
    tags_only_notice(t!("This filter uses Steam Store feature tags only. Standalone Aurora does not support full Remote Play or Remote Play Together streaming and will not silently start the official Steam client."))
}

/// Returns `true` if `cat` is any Steam Remote Play / Remote Play Together category ID.
pub const fn is_remote_play_category(cat: u32) -> bool {
    matches!(
        cat,
        CAT_REMOTE_PLAY_PHONE
            | CAT_REMOTE_PLAY_TABLET
            | CAT_REMOTE_PLAY_TV
            | CAT_REMOTE_PLAY_TOGETHER
    )
}

// A store tag is metadata, never a runtime streaming capability. Resolve it
// identically for the game notice, the filter and the offline invite surface.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreTag { Streaming, Together }

fn store_tag(categories: impl IntoIterator<Item = u32>) -> Option<StoreTag> {
    let mut tag = None;
    for category in categories {
        if category == CAT_REMOTE_PLAY_TOGETHER {
            return Some(StoreTag::Together);
        }
        if is_remote_play_category(category) {
            tag = Some(StoreTag::Streaming);
        }
    }
    tag
}

/// Live, paired-host app inventory (not Steam Store feature metadata).
/// Standalone Aurora currently has no authenticated streaming-host provider.
/// A missing provider fails closed until a verified host inventory is wired.
pub(crate) fn remote_play_active_apps() -> &'static [model::AppId] {
    &[]
}

pub(crate) fn remote_play_active_count() -> usize {
    remote_play_active_apps().len()
}

pub fn has_remote_play(categories: &[u32]) -> bool {
    store_tag(categories.iter().copied()).is_some()
}

pub fn has_remote_play_together(categories: &[u32]) -> bool {
    store_tag(categories.iter().copied()) == Some(StoreTag::Together)
}

/// Localized notice for a game's properties / manage screen,
/// or `None` if the game has no Remote Play tags.
pub fn game_notice(categories: &[u32]) -> Option<&'static str> {
    if has_remote_play_together(categories) {
        Some(t!("The Steam Store lists this game as supporting Remote Play Together. Standalone Aurora does not support full Remote Play streaming and will not silently start the official Steam client."))
    } else if has_remote_play(categories) {
        Some(t!("The Steam Store lists this game as supporting Remote Play. Standalone Aurora does not support full remote streaming and will not silently start the official Steam client."))
    } else {
        None
    }
}

/// Localized notice when any Remote Play filter tag is active
/// in the library feature filter panel.
pub fn filter_notice(selected_features: &BTreeSet<u32>) -> Option<&'static str> {
    store_tag(selected_features.iter().copied()).map(|_| filter_notice_text())
}

/// Localized notice on the friend invite screen when the user
/// is currently playing a game tagged with Remote Play Together.
pub fn friend_invite_notice(playing_categories: Option<&[u32]>) -> Option<&'static str> {
    playing_categories
        .filter(|cats| has_remote_play_together(cats))
        .map(|_| t!("This game is tagged Remote Play Together. Standalone Aurora does not support streaming it and will not silently start the official Steam client. Regular friend and lobby invitations are available only while online."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_remote_tabs_never_use_local_store_metadata() {
        assert!(has_remote_play(&[CAT_REMOTE_PLAY_PHONE, CAT_REMOTE_PLAY_TOGETHER]));
        assert!(remote_play_active_apps().is_empty());
        assert_eq!(remote_play_active_count(), 0);
    }

    #[test]
    fn category_detection_covers_remote_play_and_together_only() {
        for cat in [
            CAT_REMOTE_PLAY_PHONE,
            CAT_REMOTE_PLAY_TABLET,
            CAT_REMOTE_PLAY_TV,
            CAT_REMOTE_PLAY_TOGETHER,
        ] {
            assert!(is_remote_play_category(cat));
            assert!(has_remote_play(&[2, cat, 28]));
        }
        assert!(has_remote_play_together(&[1, CAT_REMOTE_PLAY_TOGETHER]));
        assert!(!has_remote_play_together(&[CAT_REMOTE_PLAY_PHONE, CAT_REMOTE_PLAY_TV]));
        assert!(!has_remote_play(&[1, 2, 22, 23, 28, 30]));
    }

    #[test]
    fn game_notice_distinguishes_together_streaming_and_normal_games() {
        assert_eq!(game_notice(&[]), None);
        assert_eq!(game_notice(&[1, 2, 28, 30]), None);
        let streaming = game_notice(&[2, CAT_REMOTE_PLAY_PHONE]).unwrap();
        let together = game_notice(&[CAT_REMOTE_PLAY_TOGETHER]).unwrap();
        assert_ne!(streaming, together);
        assert_eq!(game_notice(&[CAT_REMOTE_PLAY_PHONE, CAT_REMOTE_PLAY_TOGETHER]), Some(together));
    }

    #[test]
    fn filter_notice_triggers_only_when_remote_play_filter_is_selected() {
        let mut features = BTreeSet::from([28, 30]);
        assert_eq!(filter_notice(&BTreeSet::new()), None);
        assert_eq!(filter_notice(&features), None);
        for tag in [CAT_REMOTE_PLAY_TOGETHER, CAT_REMOTE_PLAY_PHONE] {
            features.insert(tag);
            assert_eq!(filter_notice(&features), Some(filter_notice_text()));
            features.remove(&tag);
        }
    }

    #[test]
    fn mixed_cached_tags_have_one_consistent_read_only_scope() {
        for tags in [[99, 44, 41, 41], [41, 41, 44, 99]] {
            assert!(has_remote_play(&tags) && has_remote_play_together(&tags));
            assert_eq!(game_notice(&tags), game_notice(&[44]));
            assert_eq!(filter_notice(&tags.into_iter().collect()), Some(filter_notice_text()));
            assert_eq!(friend_invite_notice(Some(&tags)), friend_invite_notice(Some(&[44])));
        }
    }

    #[test]
    fn friend_invite_notice_triggers_only_for_remote_play_together_games() {
        assert_eq!(friend_invite_notice(None), None);
        assert_eq!(friend_invite_notice(Some(&[1, 2, 28])), None);
        assert_eq!(friend_invite_notice(Some(&[CAT_REMOTE_PLAY_PHONE])), None);
        assert!(friend_invite_notice(Some(&[1, CAT_REMOTE_PLAY_TOGETHER])).is_some());
    }

    #[test]
    fn notices_follow_runtime_language_changes() {
        // The locale is process-wide. Switch it in a child running only this test
        // so concurrent UI tests keep their own language.
        const CHILD: &str = "AURORA_REMOTE_PLAY_LOCALE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let name = thread.name().expect("named test thread");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }

        let all = || [
            settings_title(),
            settings_short_status(),
            settings_detail(),
            filter_notice_text(),
            filter_notice(&BTreeSet::from([CAT_REMOTE_PLAY_TV])).unwrap(),
            game_notice(&[CAT_REMOTE_PLAY_PHONE]).unwrap(),
            game_notice(&[CAT_REMOTE_PLAY_TOGETHER]).unwrap(),
            friend_invite_notice(Some(&[CAT_REMOTE_PLAY_TOGETHER])).unwrap(),
        ];

        i18n::set_language(i18n::Lang::English);
        let english = all();
        assert!(english.iter().all(|s| s.is_ascii()));
        assert_eq!(english[0], "Remote Play");
        assert_eq!(english[1], english[3]);
        assert!(english[1].contains("does not support"));
        assert!(english[2].contains("cannot send invitations"));
        assert!(english[3].contains("feature tags only"));
        assert!(english[5].contains("supporting Remote Play."));
        assert!(english[6].contains("supporting Remote Play Together"));
        assert!(english[7].contains("only while online"));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::Spanish, i18n::Lang::French, i18n::Lang::Russian] {
            i18n::set_language(lang);
            let localized = all();
            for (index, (mut key, actual)) in english.into_iter().zip(localized).enumerate() {
                if key == TAGS_ONLY && i18n::tr(TAGS_ONLY) == TAGS_ONLY {
                    key = if index == 1 {
                        "Standalone Aurora does not support full Remote Play or Remote Play Together streaming."
                    } else {
                        "This filter uses Steam Store feature tags only. Standalone Aurora does not support full Remote Play or Remote Play Together streaming and will not silently start the official Steam client."
                    };
                }
                // When a key is not yet in the shared catalog, the documented
                // fallback is the English key, never a hardcoded Chinese notice.
                assert_eq!(actual, i18n::tr(key), "{lang:?}: {key}");
            }
            if lang == i18n::Lang::SimplifiedChinese {
                assert_ne!(localized[0], english[0]);
            }
        }
        i18n::set_language(i18n::Lang::English);
        assert_eq!(all(), english);
    }
}
