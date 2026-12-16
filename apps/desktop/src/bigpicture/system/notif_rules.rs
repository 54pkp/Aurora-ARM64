//! Steam Game Mode Notifications & Do-Not-Disturb rule engine (N05.08 / N05.09).
//!
//! Pure, deterministic notification policy evaluation, per-category toast/sound
//! routing, Do-Not-Disturb (manual and automatic in-game) with critical-battery
//! safety bypass, chat preview redaction, and the non-focus-stealing invariant.

#![allow(dead_code)]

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

    /// Whether this category represents a critical low-battery safety warning.
    #[must_use]
    pub const fn is_critical_battery(self) -> bool {
        matches!(self, Self::LowBattery)
    }

    /// Whether this category carries private chat content subject to N05.08 redaction.
    #[must_use]
    pub const fn is_chat(self) -> bool {
        matches!(self, Self::ChatMessage)
    }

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
    /// N05.08: redact chat sender name and message body in live toasts and history.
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

    /// Whether Do-Not-Disturb is currently active for the given `in_game` state.
    #[must_use]
    pub const fn is_dnd_active(&self, in_game: bool) -> bool {
        self.do_not_disturb || (in_game && self.auto_dnd_in_game)
    }
}

/// Result of evaluating a notification event against a [`NotificationPolicy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationDecision {
    pub display_toast: bool,
    pub play_sound: bool,
    pub redact_content: bool,
    /// N05.09 invariant: notification toasts must NEVER steal keyboard or gamepad focus.
    pub steal_focus: bool,
}

/// Evaluate how a notification of `category` should be presented under `policy`.
///
/// Guarantees:
/// - `steal_focus` is ALWAYS `false` (N05.09).
/// - `LowBattery` bypasses manual DND and auto-DND in-game when
///   `policy.critical_battery_bypasses_dnd` is `true`.
/// - `redact_content` is `true` for `ChatMessage` whenever `policy.hide_chat_previews` is `true`
///   (N05.08), and `false` for non-chat categories.
#[must_use]
pub fn evaluate_notification(
    policy: &NotificationPolicy,
    category: NotificationCategory,
    in_game: bool,
) -> NotificationDecision {
    let rule = policy.rule_for(category);
    let dnd_active = policy.is_dnd_active(in_game);
    let bypasses_dnd = category.is_critical_battery() && policy.critical_battery_bypasses_dnd;
    let redact_content = policy.hide_chat_previews && category.is_chat();

    let suppressed_by_dnd = dnd_active && !bypasses_dnd;
    let suppressed_in_game = in_game && !rule.show_in_game && !bypasses_dnd;

    let (display_toast, play_sound) = if suppressed_by_dnd || suppressed_in_game {
        (false, false)
    } else {
        (rule.show_toast, rule.play_sound)
    };

    NotificationDecision {
        display_toast,
        play_sound,
        redact_content,
        steal_focus: false,
    }
}

/// Format or redact a chat notification's sender and message preview (N05.08).
///
/// When `hide_preview` is `true`, both `sender` and `body` are replaced with
/// localized privacy placeholders so neither the contact name nor message text
/// is exposed on screen.
#[must_use]
pub fn redact_preview_text(
    sender: &str,
    body: &str,
    hide_preview: bool,
    zh_cn: bool,
) -> (String, String) {
    if !hide_preview {
        return (sender.to_string(), body.to_string());
    }
    if zh_cn {
        ("新聊天消息".to_string(), "消息内容已隐藏".to_string())
    } else {
        ("New chat message".to_string(), "Message content hidden".to_string())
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
    fn dnd_suppresses_non_critical_notifications() {
        let policy = NotificationPolicy {
            do_not_disturb: true,
            ..NotificationPolicy::default()
        };

        for cat in NotificationCategory::ALL {
            if cat == NotificationCategory::LowBattery {
                continue;
            }
            for in_game in [false, true] {
                let d = evaluate_notification(&policy, cat, in_game);
                assert!(!d.display_toast, "{cat:?} toast should be suppressed by DND");
                assert!(!d.play_sound, "{cat:?} sound should be suppressed by DND");
                assert!(!d.steal_focus);
            }
        }
    }

    #[test]
    fn critical_battery_bypasses_dnd_when_enabled_and_respects_disable() {
        let mut policy = NotificationPolicy {
            do_not_disturb: true,
            auto_dnd_in_game: true,
            critical_battery_bypasses_dnd: true,
            ..NotificationPolicy::default()
        };

        for in_game in [false, true] {
            let d = evaluate_notification(&policy, NotificationCategory::LowBattery, in_game);
            assert!(d.display_toast, "LowBattery must bypass DND (in_game={in_game})");
            assert!(d.play_sound, "LowBattery sound must bypass DND (in_game={in_game})");
            assert!(!d.redact_content);
            assert!(!d.steal_focus);
        }

        // When critical_battery_bypasses_dnd is explicitly disabled, DND suppresses it.
        policy.critical_battery_bypasses_dnd = false;
        for in_game in [false, true] {
            let d = evaluate_notification(&policy, NotificationCategory::LowBattery, in_game);
            assert!(!d.display_toast);
            assert!(!d.play_sound);
            assert!(!d.steal_focus);
        }
    }

    #[test]
    fn auto_dnd_in_game_only_suppresses_while_in_game() {
        let policy = NotificationPolicy {
            do_not_disturb: false,
            auto_dnd_in_game: true,
            critical_battery_bypasses_dnd: true,
            ..NotificationPolicy::default()
        };

        // Outside a game, normal notifications still display.
        let chat_out = evaluate_notification(&policy, NotificationCategory::ChatMessage, false);
        assert!(chat_out.display_toast);
        assert!(chat_out.play_sound);
        assert!(!chat_out.steal_focus);

        // Inside a game, auto-DND suppresses normal notifications...
        let chat_in = evaluate_notification(&policy, NotificationCategory::ChatMessage, true);
        assert!(!chat_in.display_toast);
        assert!(!chat_in.play_sound);
        assert!(!chat_in.steal_focus);

        let ach_in = evaluate_notification(&policy, NotificationCategory::AchievementUnlocked, true);
        assert!(!ach_in.display_toast);
        assert!(!ach_in.play_sound);

        // ...but LowBattery still bypasses auto-DND in-game.
        let batt_in = evaluate_notification(&policy, NotificationCategory::LowBattery, true);
        assert!(batt_in.display_toast);
        assert!(batt_in.play_sound);
        assert!(!batt_in.steal_focus);
    }

    #[test]
    fn per_category_in_game_and_sound_rules_are_respected() {
        let mut policy = NotificationPolicy::default();
        // SystemUpdate defaults to show_in_game: false.
        let upd_out = evaluate_notification(&policy, NotificationCategory::SystemUpdate, false);
        assert!(upd_out.display_toast);
        assert!(!upd_out.play_sound);
        let upd_in = evaluate_notification(&policy, NotificationCategory::SystemUpdate, true);
        assert!(!upd_in.display_toast);
        assert!(!upd_in.play_sound);

        // Custom sound-only rule (toast off, sound on).
        policy.rules.insert(
            NotificationCategory::DownloadComplete,
            CategoryNotifRule {
                show_toast: false,
                play_sound: true,
                show_in_game: true,
            },
        );
        let dl = evaluate_notification(&policy, NotificationCategory::DownloadComplete, true);
        assert!(!dl.display_toast);
        assert!(dl.play_sound);
        assert!(!dl.steal_focus);

        // Missing rule falls back to category default.
        policy.rules.remove(&NotificationCategory::ScreenshotSaved);
        let shot = evaluate_notification(&policy, NotificationCategory::ScreenshotSaved, true);
        assert!(shot.display_toast);
        assert!(shot.play_sound);
    }

    #[test]
    fn chat_privacy_redaction_and_preview_text_hiding() {
        let policy = NotificationPolicy {
            hide_chat_previews: true,
            ..NotificationPolicy::default()
        };

        let chat = evaluate_notification(&policy, NotificationCategory::ChatMessage, false);
        assert!(chat.display_toast);
        assert!(chat.redact_content);
        assert!(!chat.steal_focus);

        // Non-chat categories are not redacted.
        for cat in NotificationCategory::ALL {
            if cat == NotificationCategory::ChatMessage {
                continue;
            }
            let d = evaluate_notification(&policy, cat, false);
            assert!(!d.redact_content, "{cat:?} should not be redacted");
        }

        // Visible preview preserves sender and body verbatim.
        let (s_vis, b_vis) = redact_preview_text("Alice", "Meet at 8pm", false, false);
        assert_eq!(s_vis, "Alice");
        assert_eq!(b_vis, "Meet at 8pm");

        // Redacted English preview hides both sender and body.
        let (s_en, b_en) = redact_preview_text("Alice", "Secret code 1234", true, false);
        assert!(!s_en.contains("Alice"));
        assert!(!b_en.contains("Secret code 1234"));
        assert!(!s_en.is_empty());
        assert!(!b_en.is_empty());

        // Redacted zh-CN preview hides both sender and body with Chinese placeholders.
        let (s_zh, b_zh) = redact_preview_text("张三", "机密消息内容", true, true);
        assert!(!s_zh.contains("张三"));
        assert!(!b_zh.contains("机密消息内容"));
        assert_eq!(s_zh, "新聊天消息");
        assert_eq!(b_zh, "消息内容已隐藏");
    }

    #[test]
    fn steal_focus_is_always_false_invariant() {
        for do_not_disturb in [false, true] {
            for auto_dnd_in_game in [false, true] {
                for hide_chat_previews in [false, true] {
                    for critical_battery_bypasses_dnd in [false, true] {
                        let policy = NotificationPolicy {
                            do_not_disturb,
                            auto_dnd_in_game,
                            hide_chat_previews,
                            critical_battery_bypasses_dnd,
                            corner: ToastCorner::TopRight,
                            rules: default_rules(),
                        };
                        for cat in NotificationCategory::ALL {
                            for in_game in [false, true] {
                                let d = evaluate_notification(&policy, cat, in_game);
                                assert!(
                                    !d.steal_focus,
                                    "N05.09 violation: steal_focus must always be false for {cat:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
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

        // Partial JSON object must restore safe defaults (critical battery bypass + BottomRight).
        let from_empty: NotificationPolicy =
            serde_json::from_str("{}").expect("deserialize empty object");
        assert_eq!(from_empty, NotificationPolicy::default());
        assert!(from_empty.critical_battery_bypasses_dnd);
        assert_eq!(from_empty.corner, ToastCorner::BottomRight);

        // Verify all ToastCorner variants round-trip cleanly.
        for corner in [
            ToastCorner::BottomRight,
            ToastCorner::TopRight,
            ToastCorner::BottomLeft,
        ] {
            let s = serde_json::to_string(&corner).expect("serialize ToastCorner");
            let back: ToastCorner = serde_json::from_str(&s).expect("deserialize ToastCorner");
            assert_eq!(back, corner);
        }
    }
}
