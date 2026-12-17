//! Steam Game Mode Notifications & Do-Not-Disturb policy models.
//!
//! Pure, serializable notification policy and per-category toast/sound rules
//! persisted by `Settings -> Notifications`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Steam Game Mode notification categories configurable under Settings -> Notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NotificationCategory {
    FriendOnline,
    FriendInGame,
    ChatMessage,
    GameInvite,
    AchievementUnlocked,
    ScreenshotSaved,
    DownloadComplete,
    LowBattery,
    SystemUpdate,
}

impl NotificationCategory {
    /// All supported notification categories in deterministic display order.
    pub const ALL: [Self; 9] = [
        Self::FriendOnline,
        Self::FriendInGame,
        Self::ChatMessage,
        Self::GameInvite,
        Self::AchievementUnlocked,
        Self::ScreenshotSaved,
        Self::DownloadComplete,
        Self::LowBattery,
        Self::SystemUpdate,
    ];

    /// Default per-category toast, sound, and in-game visibility rule matching Steam Game Mode.
    #[must_use]
    pub const fn default_rule(self) -> CategoryNotifRule {
        match self {
            Self::FriendOnline | Self::FriendInGame => CategoryNotifRule {
                show_toast: true,
                play_sound: false,
                show_in_game: true,
            },
            Self::ChatMessage
            | Self::GameInvite
            | Self::AchievementUnlocked
            | Self::ScreenshotSaved
            | Self::DownloadComplete
            | Self::LowBattery => CategoryNotifRule {
                show_toast: true,
                play_sound: true,
                show_in_game: true,
            },
            Self::SystemUpdate => CategoryNotifRule {
                show_toast: true,
                play_sound: false,
                show_in_game: false,
            },
        }
    }
}

/// Screen corner where Game Mode notification toasts are anchored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToastCorner {
    #[default]
    BottomRight,
    TopRight,
    BottomLeft,
}

/// Per-category notification presentation rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryNotifRule {
    pub show_toast: bool,
    pub play_sound: bool,
    pub show_in_game: bool,
}

impl Default for CategoryNotifRule {
    fn default() -> Self {
        Self {
            show_toast: true,
            play_sound: true,
            show_in_game: true,
        }
    }
}

fn default_rules() -> BTreeMap<NotificationCategory, CategoryNotifRule> {
    NotificationCategory::ALL
        .into_iter()
        .map(|cat| (cat, cat.default_rule()))
        .collect()
}

/// Persisted Steam Game Mode notification and Do-Not-Disturb policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPolicy {
    pub do_not_disturb: bool,
    pub auto_dnd_in_game: bool,
    /// Redact chat sender name and message body in live toasts and history.
    pub hide_chat_previews: bool,
    /// Defaults to `true` so low-battery safety warnings still surface during DND.
    pub critical_battery_bypasses_dnd: bool,
    /// Toast anchor corner (defaults to `ToastCorner::BottomRight` matching SteamOS).
    pub corner: ToastCorner,
    /// Per-category toast, sound, and in-game visibility overrides.
    pub rules: BTreeMap<NotificationCategory, CategoryNotifRule>,
}

impl Default for NotificationPolicy {
    fn default() -> Self {
        Self {
            do_not_disturb: false,
            auto_dnd_in_game: false,
            hide_chat_previews: false,
            critical_battery_bypasses_dnd: true,
            corner: ToastCorner::BottomRight,
            rules: default_rules(),
        }
    }
}

impl NotificationPolicy {
    /// Look up the rule for `category`, falling back to `category.default_rule()` if absent.
    #[must_use]
    pub fn rule_for(&self, category: NotificationCategory) -> CategoryNotifRule {
        self.rules
            .get(&category)
            .copied()
            .unwrap_or_else(|| category.default_rule())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_matches_steamos_safety_and_corner() {
        let policy = NotificationPolicy::default();
        assert!(!policy.do_not_disturb);
        assert!(!policy.auto_dnd_in_game);
        assert!(!policy.hide_chat_previews);
        assert!(policy.critical_battery_bypasses_dnd);
        assert_eq!(policy.corner, ToastCorner::BottomRight);
        assert_eq!(policy.rules.len(), NotificationCategory::ALL.len());
    }

    #[test]
    fn serde_json_round_trip_and_partial_defaults() {
        let mut policy = NotificationPolicy {
            do_not_disturb: true,
            auto_dnd_in_game: true,
            hide_chat_previews: true,
            critical_battery_bypasses_dnd: false,
            corner: ToastCorner::BottomLeft,
            rules: default_rules(),
        };
        policy.rules.insert(
            NotificationCategory::GameInvite,
            CategoryNotifRule {
                show_toast: true,
                play_sound: false,
                show_in_game: false,
            },
        );

        let json = serde_json::to_string(&policy).expect("serialize NotificationPolicy");
        let parsed: NotificationPolicy =
            serde_json::from_str(&json).expect("deserialize NotificationPolicy");
        assert_eq!(parsed, policy);

        let from_empty: NotificationPolicy =
            serde_json::from_str("{}").expect("deserialize empty object");
        assert_eq!(from_empty, NotificationPolicy::default());
        assert!(from_empty.critical_battery_bypasses_dnd);
        assert_eq!(from_empty.corner, ToastCorner::BottomRight);
    }

    #[test]
    fn rule_for_falls_back_to_category_default() {
        let mut policy = NotificationPolicy::default();
        policy.rules.remove(&NotificationCategory::ScreenshotSaved);
        let shot = policy.rule_for(NotificationCategory::ScreenshotSaved);
        assert!(shot.show_toast);
        assert!(shot.play_sound);
        assert!(shot.show_in_game);
    }
}
