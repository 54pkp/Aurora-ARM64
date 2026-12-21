//! Explicit unsupported-scope notices for Steam Remote Play & Remote Play Together.
//!
//! Standalone Aurora does not implement full Remote Play / Remote Play Together
//! streaming and must never show dead streaming buttons or silently launch
//! official Steam. Every entry point that references Remote Play features or
//! settings uses the Simplified Chinese notices defined here.

use std::collections::BTreeSet;

/// Steam store category IDs associated with Remote Play / Remote Play Together.
pub const CAT_REMOTE_PLAY_PHONE: u32 = 41;
pub const CAT_REMOTE_PLAY_TABLET: u32 = 42;
pub const CAT_REMOTE_PLAY_TV: u32 = 43;
pub const CAT_REMOTE_PLAY_TOGETHER: u32 = 44;

/// Settings row / card title.
pub const SETTINGS_TITLE: &str = "Remote Play 远程畅玩";

/// Compact status value for Big Picture Settings info rows.
pub const SETTINGS_SHORT_STATUS: &str = "独立版 Aurora 暂不支持完整远程串流 / 远程同乐";

/// Detailed notice for Desktop Settings and Game Properties.
pub const SETTINGS_DETAIL: &str = "独立版 Aurora 暂不支持完整的 Steam Remote Play 远程畅玩及 Remote Play Together 远程同乐串流功能，且不会静默启动官方 Steam 客户端。离线时仅可查看缓存的功能标签，不能发送邀请；在线常规大厅邀请与本地运行不受影响。";

/// Notice shown when filtering the library by Remote Play store feature tags.
pub const FILTER_NOTICE: &str = "提示：独立版 Aurora 暂不支持完整的 Remote Play 远程畅玩 / 远程同乐串流，此处仅按商店特性标签筛选，不会静默启动官方 Steam。";

/// Notice shown on a friend's page while playing a Remote Play Together game.
pub const TOGETHER_INVITE_NOTICE: &str = "当前游戏标注支持 Remote Play Together，但独立版 Aurora 暂不支持远程同乐串流（不会静默启动官方 Steam），仅在线时支持常规好友联机/大厅邀请。";

/// Notice shown for a game that advertises Remote Play Together.
const GAME_TOGETHER_NOTICE: &str = "此游戏在商店中标注支持 Remote Play Together 远程同乐，但独立版 Aurora 暂不支持完整的 Remote Play 串流功能，且不会静默启动官方 Steam。";

/// Notice shown for a game that advertises Remote Play (Phone/Tablet/TV).
const GAME_STREAMING_NOTICE: &str = "此游戏在商店中标注支持 Remote Play 远程畅玩，但独立版 Aurora 暂不支持完整的远程串流功能，且不会静默启动官方 Steam。";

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

/// Returns `true` if the game's Steam store categories include any Remote Play tag.
pub fn has_remote_play(categories: &[u32]) -> bool {
    categories.iter().copied().any(is_remote_play_category)
}

/// Returns `true` if the game's Steam store categories include Remote Play Together.
pub fn has_remote_play_together(categories: &[u32]) -> bool {
    categories.contains(&CAT_REMOTE_PLAY_TOGETHER)
}

/// Explicit Simplified Chinese notice for a game's properties / manage screen,
/// or `None` if the game has no Remote Play tags.
pub fn game_notice(categories: &[u32]) -> Option<&'static str> {
    if has_remote_play_together(categories) {
        Some(GAME_TOGETHER_NOTICE)
    } else if has_remote_play(categories) {
        Some(GAME_STREAMING_NOTICE)
    } else {
        None
    }
}

/// Explicit Simplified Chinese notice when any Remote Play filter tag is active
/// in the library feature filter panel.
pub fn filter_notice(selected_features: &BTreeSet<u32>) -> Option<&'static str> {
    selected_features
        .iter()
        .copied()
        .any(is_remote_play_category)
        .then_some(FILTER_NOTICE)
}

/// Explicit Simplified Chinese notice on the friend invite screen when the user
/// is currently playing a game tagged with Remote Play Together.
pub fn friend_invite_notice(playing_categories: Option<&[u32]>) -> Option<&'static str> {
    playing_categories
        .filter(|cats| has_remote_play_together(cats))
        .map(|_| TOGETHER_INVITE_NOTICE)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(streaming.contains("Remote Play"));
        assert!(streaming.contains("暂不支持"));
        assert!(streaming.contains("独立版 Aurora"));

        let together = game_notice(&[CAT_REMOTE_PLAY_PHONE, CAT_REMOTE_PLAY_TOGETHER]).unwrap();
        assert!(together.contains("Remote Play Together"));
        assert!(together.contains("暂不支持"));
        assert!(together.contains("独立版 Aurora"));
    }

    #[test]
    fn filter_notice_triggers_only_when_remote_play_filter_is_selected() {
        let mut features = BTreeSet::new();
        assert_eq!(filter_notice(&features), None);

        features.insert(28); // Full controller support
        features.insert(30); // Steam Workshop
        assert_eq!(filter_notice(&features), None);

        features.insert(CAT_REMOTE_PLAY_TOGETHER);
        let notice = filter_notice(&features).unwrap();
        assert!(notice.contains("暂不支持"));
        assert!(notice.contains("Remote Play"));

        features.remove(&CAT_REMOTE_PLAY_TOGETHER);
        features.insert(CAT_REMOTE_PLAY_PHONE);
        assert!(filter_notice(&features).is_some());
    }

    #[test]
    fn friend_invite_notice_triggers_only_for_remote_play_together_games() {
        assert_eq!(friend_invite_notice(None), None);
        assert_eq!(friend_invite_notice(Some(&[1, 2, 28])), None);
        assert_eq!(friend_invite_notice(Some(&[CAT_REMOTE_PLAY_PHONE])), None);

        let notice = friend_invite_notice(Some(&[1, CAT_REMOTE_PLAY_TOGETHER])).unwrap();
        assert!(notice.contains("Remote Play Together"));
        assert!(notice.contains("暂不支持"));
        assert!(notice.contains("独立版 Aurora"));
    }

    #[test]
    fn settings_notices_explicitly_state_standalone_aurora_scope_in_chinese() {
        for text in [
            SETTINGS_SHORT_STATUS,
            SETTINGS_DETAIL,
            FILTER_NOTICE,
            TOGETHER_INVITE_NOTICE,
        ] {
            assert!(text.contains("独立版 Aurora"), "missing standalone Aurora scope: {text}");
            assert!(text.contains("暂不支持"), "missing explicit unsupported notice: {text}");
        }
        assert!(SETTINGS_DETAIL.contains("不会静默启动官方 Steam"));
        assert!(SETTINGS_DETAIL.contains("离线"));
        assert!(TOGETHER_INVITE_NOTICE.contains("仅在线时"));
    }
}
