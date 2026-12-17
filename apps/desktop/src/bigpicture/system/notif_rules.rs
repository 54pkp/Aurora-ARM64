//! Steam Game Mode Notifications & Do-Not-Disturb rule engine (N05.08 / N05.09).
//!
//! Pure, deterministic notification policy evaluation, per-category toast/sound
//! routing, Do-Not-Disturb (manual and automatic in-game) with critical-battery
//! safety bypass, chat preview redaction, and the non-focus-stealing invariant.

#![allow(dead_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Total minutes in a 24-hour day.
pub const MINUTES_PER_DAY: u16 = 24 * 60;
/// Default Quiet Hours start (`22:00`, minute 1320).
pub const DEFAULT_QUIET_HOURS_START_MIN: u16 = 22 * 60;
/// Default Quiet Hours end (`07:00`, minute 420).
pub const DEFAULT_QUIET_HOURS_END_MIN: u16 = 7 * 60;
/// Default deduplication window in seconds for suppressing rapid duplicate bursts.
pub const DEFAULT_DEDUP_WINDOW_SECS: u64 = 5;
/// Default maximum number of tracked deduplication keys.
pub const DEFAULT_DEDUP_MAX_ENTRIES: usize = 64;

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

/// Scheduled Quiet Hours window using half-open `[start_minute, end_minute)`
/// minute-of-day boundaries (`0..1440`), supporting midnight-wrap ranges such as
/// the default `22:00–07:00`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct QuietHoursSchedule {
    pub enabled: bool,
    /// Inclusive start minute of day (`0..1440`, default `1320` = 22:00).
    pub start_minute: u16,
    /// Exclusive end minute of day (`0..1440`, default `420` = 07:00).
    pub end_minute: u16,
}

impl Default for QuietHoursSchedule {
    fn default() -> Self {
        Self {
            enabled: false,
            start_minute: DEFAULT_QUIET_HOURS_START_MIN,
            end_minute: DEFAULT_QUIET_HOURS_END_MIN,
        }
    }
}

impl QuietHoursSchedule {
    /// Construct a Quiet Hours schedule with endpoints normalized modulo `MINUTES_PER_DAY`.
    #[must_use]
    pub const fn new(enabled: bool, start_minute: u16, end_minute: u16) -> Self {
        Self {
            enabled,
            start_minute: start_minute % MINUTES_PER_DAY,
            end_minute: end_minute % MINUTES_PER_DAY,
        }
    }

    /// Return a copy with both endpoints normalized modulo `MINUTES_PER_DAY`.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        Self::new(self.enabled, self.start_minute, self.end_minute)
    }

    /// Whether Quiet Hours are active at `minute_of_day` (normalized modulo 1440).
    #[must_use]
    pub const fn is_active_at(&self, minute_of_day: u16) -> bool {
        if !self.enabled {
            return false;
        }
        let m = minute_of_day % MINUTES_PER_DAY;
        let start = self.start_minute % MINUTES_PER_DAY;
        let end = self.end_minute % MINUTES_PER_DAY;
        if start == end {
            false
        } else if start < end {
            m >= start && m < end
        } else {
            m >= start || m < end
        }
    }

    /// Whether Quiet Hours are active at 24-hour clock `(hour, minute)`.
    /// Invalid times (`hour >= 24` or `minute >= 60`) return `false`.
    #[must_use]
    pub const fn is_active_at_hm(&self, hour: u8, minute: u8) -> bool {
        if hour >= 24 || minute >= 60 {
            return false;
        }
        self.is_active_at((hour as u16) * 60 + (minute as u16))
    }
}

/// Evaluate how a notification of `category` should be presented under `policy`
/// and an optional [`QuietHoursSchedule`] at `minute_of_day`.
///
/// Guarantees:
/// - `steal_focus` is ALWAYS `false` (N05.09).
/// - `LowBattery` bypasses manual DND, auto-DND in-game, AND Quiet Hours when
///   `policy.critical_battery_bypasses_dnd` is `true`.
#[must_use]
pub fn evaluate_notification_at(
    policy: &NotificationPolicy,
    quiet_hours: Option<&QuietHoursSchedule>,
    minute_of_day: u16,
    category: NotificationCategory,
    in_game: bool,
) -> NotificationDecision {
    let rule = policy.rule_for(category);
    let quiet_active = quiet_hours.is_some_and(|q| q.is_active_at(minute_of_day));
    let dnd_active = policy.is_dnd_active(in_game) || quiet_active;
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

/// Composite key identifying a notification source for burst deduplication.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NotificationDedupKey {
    pub category: NotificationCategory,
    pub dedup_id: String,
}

impl NotificationDedupKey {
    #[must_use]
    pub fn new(category: NotificationCategory, dedup_id: impl Into<String>) -> Self {
        Self {
            category,
            dedup_id: dedup_id.into(),
        }
    }
}

/// Bounded time-window deduplicator that suppresses rapid duplicate notification bursts.
#[derive(Clone, Debug)]
pub struct NotificationDeduplicator {
    window_secs: u64,
    max_entries: usize,
    last_seen: BTreeMap<NotificationDedupKey, u64>,
}

impl Default for NotificationDeduplicator {
    fn default() -> Self {
        Self::new(DEFAULT_DEDUP_WINDOW_SECS, DEFAULT_DEDUP_MAX_ENTRIES)
    }
}

impl NotificationDeduplicator {
    /// Construct a deduplicator with `window_secs` suppression window and bounded `max_entries`.
    #[must_use]
    pub fn new(window_secs: u64, max_entries: usize) -> Self {
        Self {
            window_secs,
            max_entries: max_entries.max(1),
            last_seen: BTreeMap::new(),
        }
    }

    #[must_use]
    pub const fn window_secs(&self) -> u64 {
        self.window_secs
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.last_seen.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.last_seen.is_empty()
    }

    pub fn clear(&mut self) {
        self.last_seen.clear();
    }

    /// Remove entries whose deduplication window has elapsed at `now_secs`.
    pub fn prune_expired(&mut self, now_secs: u64) {
        if self.window_secs == 0 {
            self.last_seen.clear();
            return;
        }
        let window = self.window_secs;
        self.last_seen
            .retain(|_, &mut ts| now_secs >= ts && (now_secs - ts) < window);
    }

    /// Returns `true` if `key` should be allowed at `now_secs`, recording it;
    /// returns `false` if an identical key was seen within `window_secs`.
    pub fn should_allow(&mut self, key: NotificationDedupKey, now_secs: u64) -> bool {
        if self.window_secs == 0 {
            return true;
        }
        if let Some(&prev_ts) = self.last_seen.get(&key) {
            if now_secs >= prev_ts && (now_secs - prev_ts) < self.window_secs {
                return false;
            }
        }
        if self.last_seen.len() >= self.max_entries && !self.last_seen.contains_key(&key) {
            self.prune_expired(now_secs);
            if self.last_seen.len() >= self.max_entries {
                if let Some(oldest_key) = self
                    .last_seen
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| k.clone())
                {
                    self.last_seen.remove(&oldest_key);
                }
            }
        }
        self.last_seen.insert(key, now_secs);
        true
    }

    /// Evaluate policy + Quiet Hours + burst deduplication in one step.
    ///
    /// Notifications already suppressed by DND / Quiet Hours / category rules do
    /// not populate the deduplication cache. `steal_focus` is always `false`.
    #[must_use]
    pub fn evaluate_and_dedup(
        &mut self,
        policy: &NotificationPolicy,
        quiet_hours: Option<&QuietHoursSchedule>,
        minute_of_day: u16,
        category: NotificationCategory,
        dedup_id: &str,
        in_game: bool,
        now_secs: u64,
    ) -> NotificationDecision {
        let mut decision =
            evaluate_notification_at(policy, quiet_hours, minute_of_day, category, in_game);
        if !decision.display_toast && !decision.play_sound {
            return decision;
        }
        let key = NotificationDedupKey::new(category, dedup_id);
        if !self.should_allow(key, now_secs) {
            decision.display_toast = false;
            decision.play_sound = false;
        }
        decision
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

    #[test]
    fn quiet_hours_midnight_wrap_boundaries_and_critical_battery_bypass() {
        let mut quiet = QuietHoursSchedule::default();
        assert!(!quiet.enabled);
        assert!(!quiet.is_active_at_hm(23, 0));

        quiet.enabled = true;
        // Default 22:00–07:00 half-open boundaries.
        assert!(!quiet.is_active_at_hm(21, 59));
        assert!(quiet.is_active_at_hm(22, 0));
        assert!(quiet.is_active_at_hm(23, 59));
        assert!(quiet.is_active_at_hm(0, 0));
        assert!(quiet.is_active_at(MINUTES_PER_DAY));
        assert!(quiet.is_active_at_hm(6, 59));
        assert!(!quiet.is_active_at_hm(7, 0));
        assert!(!quiet.is_active_at_hm(24, 0));
        assert!(!quiet.is_active_at_hm(22, 60));

        let policy = NotificationPolicy::default();
        // Inside Quiet Hours: ChatMessage is suppressed, LowBattery bypasses.
        let chat_quiet = evaluate_notification_at(
            &policy,
            Some(&quiet),
            23 * 60 + 30,
            NotificationCategory::ChatMessage,
            false,
        );
        assert!(!chat_quiet.display_toast);
        assert!(!chat_quiet.play_sound);
        assert!(!chat_quiet.steal_focus);

        let batt_quiet = evaluate_notification_at(
            &policy,
            Some(&quiet),
            23 * 60 + 30,
            NotificationCategory::LowBattery,
            false,
        );
        assert!(batt_quiet.display_toast);
        assert!(batt_quiet.play_sound);
        assert!(!batt_quiet.steal_focus);

        // At 07:00 exact boundary (exclusive end), ChatMessage displays again.
        let chat_morning = evaluate_notification_at(
            &policy,
            Some(&quiet),
            7 * 60,
            NotificationCategory::ChatMessage,
            false,
        );
        assert!(chat_morning.display_toast);
        assert!(chat_morning.play_sound);
        assert!(!chat_morning.steal_focus);
    }

    #[test]
    fn notification_deduplicator_window_eviction_and_policy_integration() {
        let policy = NotificationPolicy::default();
        let mut dedup = NotificationDeduplicator::new(5, 2);

        // First notification allowed.
        let d1 = dedup.evaluate_and_dedup(
            &policy,
            None,
            12 * 60,
            NotificationCategory::FriendOnline,
            "steam:1001",
            false,
            100,
        );
        assert!(d1.display_toast);
        assert!(!d1.steal_focus);

        // Duplicate within 5s window (t=104) is suppressed.
        let d2 = dedup.evaluate_and_dedup(
            &policy,
            None,
            12 * 60,
            NotificationCategory::FriendOnline,
            "steam:1001",
            false,
            104,
        );
        assert!(!d2.display_toast);
        assert!(!d2.play_sound);
        assert!(!d2.steal_focus);

        // At t=105 (window elapsed) it is allowed again.
        let d3 = dedup.evaluate_and_dedup(
            &policy,
            None,
            12 * 60,
            NotificationCategory::FriendOnline,
            "steam:1001",
            false,
            105,
        );
        assert!(d3.display_toast);

        // Different dedup_id is independent and bounded max_entries evicts oldest.
        assert!(dedup.should_allow(
            NotificationDedupKey::new(NotificationCategory::ChatMessage, "peer:a"),
            106,
        ));
        assert!(dedup.should_allow(
            NotificationDedupKey::new(NotificationCategory::ChatMessage, "peer:b"),
            107,
        ));
        assert_eq!(dedup.len(), 2);

        // Clock rollback does not permanently deadlock the key.
        assert!(dedup.should_allow(
            NotificationDedupKey::new(NotificationCategory::ChatMessage, "peer:b"),
            50,
        ));

        // DND-suppressed notifications must not pollute the dedup cache.
        dedup.clear();
        let dnd_policy = NotificationPolicy {
            do_not_disturb: true,
            ..NotificationPolicy::default()
        };
        let suppressed = dedup.evaluate_and_dedup(
            &dnd_policy,
            None,
            12 * 60,
            NotificationCategory::ChatMessage,
            "peer:dnd",
            false,
            200,
        );
        assert!(!suppressed.display_toast);
        assert!(dedup.is_empty());
    }
}
