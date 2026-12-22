//! Steam Game Mode Notifications & Do-Not-Disturb policy models.
//!
//! Pure, serializable notification policy and per-category toast/sound rules
//! persisted by `Settings -> Notifications`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

const NOTIF_RULES_FILENAME: &str = "notif_rules.json";
const LIVE_POLICY_POLL_INTERVAL: Duration = Duration::from_millis(250);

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
    TopLeft,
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

    /// True when Do-Not-Disturb is currently active (either globally or via
    /// `auto_dnd_in_game` while a game is running).
    #[must_use]
    pub fn effective_dnd(&self, in_game: bool) -> bool {
        self.do_not_disturb || (in_game && self.auto_dnd_in_game)
    }

    /// True when a toast for `category` should be shown under this policy.
    #[must_use]
    pub fn allows_category(&self, category: NotificationCategory, in_game: bool) -> bool {
        let rule = self.rule_for(category);
        if !rule.show_toast || (in_game && !rule.show_in_game) {
            return false;
        }
        if self.effective_dnd(in_game) {
            return match category {
                NotificationCategory::LowBattery => self.critical_battery_bypasses_dnd,
                NotificationCategory::ScreenshotSaved => true,
                _ => false,
            };
        }
        true
    }

    /// True when a notification sound for `category` is permitted under this policy.
    #[must_use]
    pub fn allows_sound(&self, category: NotificationCategory, in_game: bool) -> bool {
        self.allows_category(category, in_game)
            && self.rule_for(category).play_sound
            && !self.effective_dnd(in_game)
    }
}

struct LivePolicyCache {
    policy: NotificationPolicy,
    last_check: Instant,
    path: PathBuf,
    signature: Option<(SystemTime, u64)>,
    loaded_once: bool,
}

impl Default for LivePolicyCache {
    fn default() -> Self {
        Self {
            policy: NotificationPolicy::default(),
            last_check: Instant::now(),
            path: PathBuf::new(),
            signature: None,
            loaded_once: false,
        }
    }
}

static LIVE_POLICY: OnceLock<Mutex<LivePolicyCache>> = OnceLock::new();

/// Load `NotificationPolicy` from `path`, falling back to defaults if absent or invalid.
#[cfg(test)]
#[must_use]
pub(crate) fn load_policy_from_path(path: &Path) -> NotificationPolicy {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<NotificationPolicy>(&raw).ok())
        .unwrap_or_default()
}

/// Return the live cached `NotificationPolicy` from `$XDG_CONFIG_HOME/aurora/notif_rules.json`,
/// refreshing within `<= 250 ms` whenever Settings persists an update.
#[must_use]
pub(crate) fn live_policy() -> NotificationPolicy {
    let lock = LIVE_POLICY.get_or_init(|| Mutex::new(LivePolicyCache::default()));
    let mut cache = lock.lock().unwrap_or_else(|e| e.into_inner());
    if cache.loaded_once && cache.last_check.elapsed() < LIVE_POLICY_POLL_INTERVAL {
        return cache.policy.clone();
    }
    cache.refresh(&client::store::config_dir().join(NOTIF_RULES_FILENAME))
}

impl LivePolicyCache {
    fn refresh(&mut self, path: &Path) -> NotificationPolicy {
        self.last_check = Instant::now();
        if self.path != path {
            self.path = path.to_owned();
            self.signature = None;
            self.loaded_once = false;
            // Never borrow a prior profile's settings if this one is unreadable.
            self.policy = NotificationPolicy { do_not_disturb: true, hide_chat_previews: true, ..Default::default() };
        }
        match std::fs::metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.policy = NotificationPolicy::default();
                self.signature = None;
            }
            Ok(meta) => {
                let signature = meta.modified().ok().map(|time| (time, meta.len()));
                if (!self.loaded_once || signature.is_none() || signature != self.signature)
                    && let Some(policy) = std::fs::read_to_string(path).ok()
                        .and_then(|text| serde_json::from_str(&text).ok())
                {
                    self.policy = policy;
                    self.signature = signature;
                }
            }
            Err(_) => {}
        }
        // An unreadable/half-written update must never silently unmute the last
        // valid policy, expose previews, or change the selected corner.
        self.loaded_once = true;
        self.policy.clone()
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

    #[test]
    fn auto_dnd_in_game_and_critical_battery_and_category_rules() {
        let mut policy = NotificationPolicy::default();
        policy.auto_dnd_in_game = true;
        policy.critical_battery_bypasses_dnd = true;
        policy.corner = ToastCorner::TopRight;

        // Out of game: passive notifications allowed.
        assert!(!policy.effective_dnd(false));
        assert!(policy.allows_category(NotificationCategory::ChatMessage, false));
        assert!(policy.allows_category(NotificationCategory::AchievementUnlocked, false));

        // In game: auto_dnd_in_game suppresses passive toasts, while LowBattery & ScreenshotSaved bypass.
        assert!(policy.effective_dnd(true));
        assert!(!policy.allows_category(NotificationCategory::ChatMessage, true));
        assert!(!policy.allows_category(NotificationCategory::AchievementUnlocked, true));
        assert!(policy.allows_category(NotificationCategory::LowBattery, true));
        assert!(policy.allows_category(NotificationCategory::ScreenshotSaved, true));

        // Explicitly disabling ScreenshotSaved.show_toast suppresses it even out of DND.
        policy.rules.insert(
            NotificationCategory::ScreenshotSaved,
            CategoryNotifRule {
                show_toast: false,
                play_sound: false,
                show_in_game: false,
            },
        );
        assert!(!policy.allows_category(NotificationCategory::ScreenshotSaved, true));
        assert!(!policy.allows_category(NotificationCategory::ScreenshotSaved, false));

        // Disabling critical_battery_bypasses_dnd suppresses LowBattery under DND.
        policy.critical_battery_bypasses_dnd = false;
        assert!(!policy.allows_category(NotificationCategory::LowBattery, true));
    }

    #[test]
    fn wave3_invalid_update_retains_privacy_and_valid_corner_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let mut cache = LivePolicyCache::default();
        for corner in [ToastCorner::BottomRight, ToastCorner::TopRight, ToastCorner::BottomLeft, ToastCorner::TopLeft] {
            let policy = NotificationPolicy { corner, auto_dnd_in_game: true, hide_chat_previews: true,
                ..Default::default() };
            std::fs::write(&path, serde_json::to_vec(&policy).unwrap()).unwrap();
            cache.signature = None;
            assert_eq!(cache.refresh(&path), policy);
            std::fs::write(&path, b"{").unwrap();
            let protected = cache.refresh(&path);
            assert_eq!(protected.corner, corner);
            assert!(protected.hide_chat_previews && protected.allows_category(NotificationCategory::LowBattery, true));
            assert!(!protected.allows_sound(NotificationCategory::LowBattery, true));
            assert!(!protected.allows_category(NotificationCategory::ChatMessage, true));
        }
        let other = dir.path().join("other.json");
        std::fs::write(&other, b"{").unwrap();
        assert!(cache.refresh(&other).do_not_disturb);
        assert_eq!(cache.refresh(&dir.path().join("missing")), NotificationPolicy::default());
    }

    #[test]
    fn load_policy_from_path_reads_persisted_json_and_falls_back_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notif_rules.json");
        assert_eq!(load_policy_from_path(&path), NotificationPolicy::default());

        let mut custom = NotificationPolicy::default();
        custom.auto_dnd_in_game = true;
        custom.corner = ToastCorner::BottomLeft;
        std::fs::write(&path, serde_json::to_string(&custom).unwrap()).unwrap();
        let loaded = load_policy_from_path(&path);
        assert_eq!(loaded, custom);
    }
}
