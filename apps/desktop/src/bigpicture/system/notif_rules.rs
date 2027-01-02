//! Steam Game Mode Notifications & Do-Not-Disturb policy models.
//!
//! Pure, serializable notification policy and per-category toast/sound rules
//! persisted by `Settings -> Notifications`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const NOTIF_RULES_FILENAME: &str = "notif_rules.json";
const LIVE_POLICY_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_POLICY_BYTES: u64 = 64 * 1024;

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
    ControllerConnected,
    ControllerDisconnected,
    ControllerLowBattery,
    /// A verified local replay/recording save; never a screenshot or a failed save.
    RecordingSaved,
    /// A live message accepted into a current text chat room, not a DM or inbox item.
    ChatRoomMessage,
}

impl NotificationCategory {
    /// All supported notification categories in deterministic display order.
    pub const ALL: [Self; 14] = [
        Self::FriendOnline,
        Self::FriendInGame,
        Self::ChatMessage,
        Self::GameInvite,
        Self::AchievementUnlocked,
        Self::ScreenshotSaved,
        Self::DownloadComplete,
        Self::LowBattery,
        Self::SystemUpdate,
        Self::ControllerConnected,
        Self::ControllerDisconnected,
        Self::ControllerLowBattery,
        Self::RecordingSaved,
        Self::ChatRoomMessage,
    ];

    /// Default per-category toast, sound, and in-game visibility rule matching Steam Game Mode.
    #[must_use]
    pub const fn default_rule(self) -> CategoryNotifRule {
        match self {
            Self::FriendOnline | Self::FriendInGame | Self::ChatRoomMessage
            | Self::ControllerConnected | Self::ControllerDisconnected => CategoryNotifRule {
                show_toast: true,
                play_sound: false,
                show_in_game: true,
            },
            Self::ChatMessage
            | Self::GameInvite
            | Self::AchievementUnlocked
            | Self::ScreenshotSaved
            | Self::RecordingSaved
            | Self::DownloadComplete
            | Self::LowBattery | Self::ControllerLowBattery => CategoryNotifRule {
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

/// Shared priority for every presentation budget. Classify by trusted event kind,
/// never by translated text, sender, or the arrival order of a toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FeedbackPriority { Routine, OperationResult, CriticalFailure }

impl FeedbackPriority {
    /// Privacy still applies to the displayed text. This only bypasses quiet-mode
    /// suppression and keeps an explicit operation result eligible for the budget.
    pub(crate) const fn survives_quiet(self) -> bool {
        !matches!(self, Self::Routine)
    }
}

/// Screen corner where Game Mode notification toasts are anchored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToastCorner {
    BottomRight,
    #[default]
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

/// The controls below are deliberately limited to independently consumed
/// local channels. Other persisted category bits are kept for compatibility,
/// not exposed as if an account or native event provider existed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentationChannel {
    Popup,
    Sound,
    WhilePlaying,
}

impl PresentationChannel {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 3] = [Self::Popup, Self::Sound, Self::WhilePlaying];

    pub(crate) const fn supported(self, category: NotificationCategory) -> bool {
        use NotificationCategory::*;
        match self {
            // All three cells are backed by the app's actual local dispatch.
            // Other Steam inbox kinds are not aliases for a friend or chat event.
            Self::Popup | Self::Sound | Self::WhilePlaying => matches!(
                category, FriendOnline | FriendInGame | ChatMessage | ChatRoomMessage
                    | AchievementUnlocked
                    | DownloadComplete | ScreenshotSaved | ControllerConnected
                    | ControllerDisconnected | ControllerLowBattery | RecordingSaved
            ),
        }
    }

    fn value(self, rule: CategoryNotifRule) -> bool {
        match self {
            Self::Popup => rule.show_toast,
            Self::Sound => rule.play_sound,
            Self::WhilePlaying => rule.show_in_game,
        }
    }

    fn set(self, rule: &mut CategoryNotifRule, value: bool) {
        match self {
            Self::Popup => rule.show_toast = value,
            Self::Sound => rule.play_sound = value,
            Self::WhilePlaying => rule.show_in_game = value,
        }
    }
}

// These are local controller observations, never handheld power or Steam inbox
// events. The existing read-only inventory owns the connection generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerNoticeKind {
    Connected,
    Disconnected,
    LowBattery,
}

impl ControllerNoticeKind {
    pub(crate) const fn category(self) -> NotificationCategory {
        match self {
            Self::Connected => NotificationCategory::ControllerConnected,
            Self::Disconnected => NotificationCategory::ControllerDisconnected,
            Self::LowBattery => NotificationCategory::ControllerLowBattery,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ControllerNotice {
    pub(crate) kind: ControllerNoticeKind,
    instance: u32,
    at: Instant,
}

#[derive(Clone, Copy)]
struct ObservedController {
    connection: client::pads::ConnectionKind,
    battery: Option<u8>,
    armed: bool,
}

const CONTROLLER_INVENTORY_FRESH: Duration = Duration::from_secs(3);
const CONTROLLER_NOTICE_AGE: Duration = Duration::from_secs(8);
const CONTROLLER_NOTICE_LIMIT: usize = 64;
const CONTROLLER_LOW_PCT: u8 = 15;

/// Scope follows the existing header inventory guard. Invalid, discontinuous,
/// or initial observations are not evidence of an insertion or a removal.
#[derive(Default)]
pub(crate) struct ControllerNoticeFeed {
    seen_at: Option<Instant>,
    sampled_at: Option<Instant>,
    devices: BTreeMap<u32, ObservedController>,
    pending: Vec<ControllerNotice>,
    live: Vec<ControllerNotice>,
}

impl ControllerNoticeFeed {
    pub(crate) fn new(now: Instant) -> Self {
        Self { seen_at: Some(now), ..Self::default() }
    }

    fn invalidate(&mut self, now: Instant) -> bool {
        let changed = !self.live.is_empty() || !self.pending.is_empty();
        self.seen_at = Some(self.seen_at.map_or(now, |old| old.max(now)));
        self.sampled_at = None;
        self.devices.clear();
        self.pending.clear();
        self.live.clear();
        changed
    }

    fn matches(devices: &BTreeMap<u32, ObservedController>, notice: ControllerNotice) -> bool {
        let device = devices.get(&notice.instance);
        match notice.kind {
            ControllerNoticeKind::Connected => device.is_some(),
            ControllerNoticeKind::Disconnected => device.is_none(),
            ControllerNoticeKind::LowBattery => device.is_some_and(|d|
                d.connection == client::pads::ConnectionKind::Wireless
                    && d.battery.is_some_and(|pct| pct <= CONTROLLER_LOW_PCT)),
        }
    }

    pub(crate) fn observe(&mut self, snapshot: &client::pads::PadInventorySnapshot, now: Instant) -> bool {
        use client::pads::ConnectionKind;
        let Some(at) = snapshot.sampled_at else { return self.invalidate(now); };
        if !snapshot.valid { return self.invalidate(now); }
        if self.seen_at.is_some_and(|old| at <= old) { return false; }
        if now.checked_duration_since(at).is_none_or(|age| age >= CONTROLLER_INVENTORY_FRESH) {
            return self.invalidate(now);
        }

        let continuous = self.sampled_at.is_some_and(|last|
            at.checked_duration_since(last).is_some_and(|gap| gap < CONTROLLER_INVENTORY_FRESH));
        let mut next = BTreeMap::new();
        let mut low = Vec::new();
        for row in &snapshot.devices {
            let id = row.instance_generation;
            let prior = continuous.then(|| self.devices.get(&id)).flatten();
            if id == 0 || prior.is_some_and(|d| d.connection != row.connection) {
                return self.invalidate(now);
            }
            let battery = (row.connection == ConnectionKind::Wireless)
                .then(|| row.battery_percent.filter(|&pct| pct <= 100)).flatten();
            let armed = match battery {
                Some(pct) if pct > CONTROLLER_LOW_PCT => true,
                Some(_) => {
                    if prior.is_some_and(|d| d.armed) {
                        low.push(ControllerNotice { kind: ControllerNoticeKind::LowBattery, instance: id, at });
                    }
                    false
                }
                // Unknown never rearms a low device, nor creates a warning.
                None => prior.is_some_and(|d| d.armed),
            };
            if next.insert(id, ObservedController { connection: row.connection, battery, armed }).is_some() {
                return self.invalidate(now);
            }
        }

        let old_len = self.live.len();
        self.seen_at = Some(at);
        self.sampled_at = Some(at);
        if !continuous {
            self.devices = next;
            self.pending.clear();
            self.live.clear();
            return old_len != 0;
        }
        let removed: Vec<_> = self.devices.keys().filter(|id| !next.contains_key(*id)).copied().collect();
        let added: Vec<_> = next.keys().filter(|id| !self.devices.contains_key(*id)).copied().collect();
        let mut emitted = Vec::new();
        // The producer also rotates generation on connection reclassification.
        // Mixed disappearance/appearance in one sample cannot prove physical
        // unplug/replug. Only an unambiguous one-way edge is announced.
        if removed.is_empty() {
            emitted.extend(added.into_iter().map(|instance| ControllerNotice {
                kind: ControllerNoticeKind::Connected, instance, at,
            }));
        } else if added.is_empty() {
            emitted.extend(removed.into_iter().map(|instance| ControllerNotice {
                kind: ControllerNoticeKind::Disconnected, instance, at,
            }));
        }
        emitted.extend(low);
        self.devices = next;
        let devices = &self.devices;
        let supported = |notice: &ControllerNotice|
            Self::matches(devices, *notice)
                && now.checked_duration_since(notice.at).is_some_and(|age| age < CONTROLLER_NOTICE_AGE);
        self.live.retain(|notice| supported(notice));
        self.pending.retain(|notice| supported(notice));
        let changed = old_len != self.live.len() || !emitted.is_empty();
        self.pending.extend(emitted.iter().copied());
        self.live.extend(emitted);
        let excess = self.live.len().saturating_sub(CONTROLLER_NOTICE_LIMIT);
        self.live.drain(..excess);
        let excess = self.pending.len().saturating_sub(CONTROLLER_NOTICE_LIMIT);
        self.pending.drain(..excess);
        changed
    }

    pub(crate) fn keeps_visible(&self, notice: ControllerNotice, now: Instant) -> bool {
        self.sampled_at.and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age < CONTROLLER_INVENTORY_FRESH)
            && now.checked_duration_since(notice.at).is_some_and(|age| age < CONTROLLER_NOTICE_AGE)
            && self.live.contains(&notice) && Self::matches(&self.devices, notice)
    }

    pub(crate) fn take_pending(&mut self, now: Instant) -> Vec<ControllerNotice> {
        std::mem::take(&mut self.pending).into_iter().filter(|notice|
            now.checked_duration_since(notice.at).is_some_and(|age| age < CONTROLLER_INVENTORY_FRESH)
                && self.keeps_visible(*notice, now)).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FriendPresenceKind {
    Online,
    InGame(model::AppId),
}

impl FriendPresenceKind {
    #[cfg(test)]
    pub(crate) const fn category(self) -> NotificationCategory {
        match self {
            Self::Online => NotificationCategory::FriendOnline,
            Self::InGame(_) => NotificationCategory::FriendInGame,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FriendPresenceScope {
    owner: model::SteamId,
    login_epoch: u64,
}

impl FriendPresenceScope {
    fn current(state: &client::State) -> Option<Self> {
        (state.phase == client::state::Phase::LoggedIn && state.online()
            && state.steam_id != 0 && state.launch_epoch != 0 && state.account != "demo")
            .then_some(Self { owner: state.steam_id, login_epoch: state.launch_epoch })
    }

    fn accepts_friend(self, state: &client::State, friend: model::SteamId) -> bool {
        friend != 0 && friend != self.owner
            && state.friends.get(&friend) == Some(&model::Relationship::Friend)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FriendPresenceNotice {
    scope: FriendPresenceScope,
    edge: u64,
    pub(crate) friend: model::SteamId,
    pub(crate) kind: FriendPresenceKind,
}

#[derive(Clone, Copy)]
struct FriendPresenceSample {
    visible_online: bool,
    app_id: Option<model::AppId>,
    unresolved_game: bool,
    last_logoff: Option<u64>,
    confirmed_offline_since: Option<u64>,
    online_edge: Option<u64>,
    game_edge: Option<u64>,
}

const FRIEND_ONLINE_RECEIPT_LIMIT: usize = 4096;

#[derive(Default)]
pub(crate) struct FriendPresenceFeed {
    scope: Option<FriendPresenceScope>,
    roster_observed: bool,
    seen: BTreeMap<model::SteamId, FriendPresenceSample>,
    // Keep only the last accounted-for offline-to-online cycle per owner and
    // friend. Switching accounts (or refreshing the roster) retires transient
    // presentation state, not recent replay evidence. Never store personas here.
    online_receipts: BTreeMap<(model::SteamId, model::SteamId), u64>,
    receipt_order: VecDeque<(model::SteamId, model::SteamId)>,
    // Keep advancing across roster removals and same-login reconnects. A
    // later return to the same game must not reauthorize an earlier toast.
    last_edge: u64,
}

impl FriendPresenceFeed {
    fn remember_online(&mut self, scope: FriendPresenceScope, friend: model::SteamId, logoff: u64) {
        let key = (scope.owner, friend);
        if self.online_receipts.insert(key, logoff).is_some() {
            self.receipt_order.retain(|prior| *prior != key);
        }
        self.receipt_order.push_back(key);
        if self.receipt_order.len() > FRIEND_ONLINE_RECEIPT_LIMIT
            && let Some(oldest) = self.receipt_order.pop_front()
        {
            self.online_receipts.remove(&oldest);
        }
    }

    fn issue(&mut self, scope: FriendPresenceScope, friend: model::SteamId,
        kind: FriendPresenceKind, notices: &mut Vec<FriendPresenceNotice>) -> Option<u64>
    {
        let edge = self.last_edge.checked_add(1)?;
        self.last_edge = edge;
        notices.push(FriendPresenceNotice { scope, friend, kind, edge });
        Some(edge)
    }

    /// Called after the app has accepted and applied this FIFO event. Only
    /// Persona changes following a current roster can create notices. Cached
    /// State personas, initial observations, and policy unmute never replay.
    pub(crate) fn observe(
        &mut self, state: &client::State, event: &client::Event, session_permits: bool,
    ) -> Vec<FriendPresenceNotice> {
        use client::Event;
        use model::PersonaState::{Invisible, Offline};

        let scope = session_permits.then(|| FriendPresenceScope::current(state)).flatten();
        let boundary = matches!(event, Event::Connecting | Event::LoggedIn { .. }
            | Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_)
            | Event::ConnectionError { .. })
            || matches!(event, Event::Link(link) if *link != client::Link::Online);
        if boundary || self.scope != scope {
            self.seen.clear();
            self.roster_observed = false;
            self.scope = scope;
        }
        let Some(scope) = scope.filter(|_| !boundary) else { return Vec::new(); };
        if matches!(event, Event::Friends(_)) {
            // This is the accepted roster for the current transport, not
            // the cache populated by an earlier login of the same account.
            self.roster_observed = true;
            self.seen.retain(|&friend, _| scope.accepts_friend(state, friend));
            return Vec::new();
        }
        let Event::Personas(batch) = event else { return Vec::new(); };
        if !self.roster_observed { return Vec::new(); }

        // State applies the last row per identity. Compare only that final
        // accepted row so duplicate or contradictory rows in one packet
        // cannot produce several visible edges for one category.
        let ids: BTreeSet<_> = batch.iter().map(|p| p.steam_id).collect();
        let mut notices = Vec::new();
        for friend in ids {
            if !scope.accepts_friend(state, friend) { continue; }
            let Some(persona) = state.personas.get(&friend) else { continue; };

            let before = self.seen.get(&friend).copied();
            let last_logoff = persona.last_logoff.filter(|&n| n != 0);
            // PersonaState::Offline is also the wire projection's default
            // when a group roster or lookup does not supply presence. A
            // positive logoff is needed to arm an offline-to-online edge;
            // an old logoff on a named partial row cannot unseat a live one.
            if persona.state == Offline
                && (last_logoff.is_none() || before.is_some_and(|sample|
                    sample.visible_online && last_logoff <= sample.last_logoff)
                    || last_logoff.zip(self.online_receipts.get(&(scope.owner, friend)).copied())
                        .is_some_and(|(reported, delivered)| reported <= delivered))
            { continue; }
            if let Some((next, old)) = last_logoff.zip(before.and_then(|sample| sample.last_logoff))
                && next < old { continue; }

            let visible_online = !matches!(persona.state, Offline | Invisible);
            let confirmed_app = persona.game_app_id.filter(|&app| app != 0);
            let unresolved_game = visible_online && confirmed_app.is_none()
                && (persona.game_app_id.is_some()
                    || persona.game_name.as_deref().is_some_and(|name| !name.trim().is_empty()));
            let app_id = if !visible_online {
                None
            } else if unresolved_game {
                before.and_then(|sample| sample.app_id)
            } else {
                confirmed_app
            };
            let mut after = FriendPresenceSample {
                visible_online, app_id, unresolved_game,
                last_logoff: last_logoff.or(before.and_then(|sample| sample.last_logoff)),
                confirmed_offline_since: (persona.state == Offline).then_some(last_logoff).flatten(),
                online_edge: None, game_edge: None,
            };
            // Initial snapshots seed state silently. An online edge survives
            // game changes, but a game edge needs continuous confirmation of
            // that exact app. Title-only enrichment never starts a new edge.
            if let Some(before) = before && visible_online {
                after.online_edge = if before.visible_online {
                    before.online_edge
                } else {
                    let edge = self.issue(scope, friend, FriendPresenceKind::Online, &mut notices);
                    if edge.is_some() && let Some(logoff) = before.confirmed_offline_since {
                        self.remember_online(scope, friend, logoff);
                    }
                    edge
                };
                if !before.unresolved_game && !unresolved_game && let Some(app) = app_id {
                    after.game_edge = if Some(app) == before.app_id {
                        before.game_edge
                    } else {
                        self.issue(scope, friend, FriendPresenceKind::InGame(app), &mut notices)
                    };
                }
            }
            self.seen.insert(friend, after);
        }
        notices
    }

    pub(crate) fn keeps_visible(&self, state: &client::State, notice: FriendPresenceNotice) -> bool {
        self.roster_observed && self.scope == Some(notice.scope)
            && FriendPresenceScope::current(state) == Some(notice.scope)
            && notice.scope.accepts_friend(state, notice.friend)
            && self.seen.get(&notice.friend).is_some_and(|sample| match notice.kind {
                FriendPresenceKind::Online => sample.online_edge == Some(notice.edge),
                FriendPresenceKind::InGame(app) => sample.app_id == Some(app)
                    && sample.game_edge == Some(notice.edge),
            })
    }
}

/// Routine popup scheduling, independent from the shared Quick Access DND flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupSchedule {
    Always,
    OutsideGames,
    Never,
}

impl PopupSchedule {
    pub(crate) const ALL: [Self; 3] = [Self::Always, Self::OutsideGames, Self::Never];
}

/// A scope supplied by a verified event, never inferred from the current game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AppNotificationKey {
    account: u64,
    app: u32,
}

impl AppNotificationKey {
    pub(crate) fn new(account: u64, app: u32) -> Option<Self> {
        (account != 0 && app != 0).then_some(Self { account, app })
    }

    pub(crate) const CATEGORIES: [NotificationCategory; 4] = [
        NotificationCategory::AchievementUnlocked,
        NotificationCategory::FriendInGame,
        NotificationCategory::RecordingSaved,
        NotificationCategory::ScreenshotSaved,
    ];

    fn storage_key(self) -> String {
        format!("{}:{}", self.account, self.app)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppCategoryOverride {
    show_toast: Option<bool>,
    play_sound: Option<bool>,
    show_in_game: Option<bool>,
}

impl AppCategoryOverride {
    fn get(self, channel: PresentationChannel) -> Option<bool> {
        match channel {
            PresentationChannel::Popup => self.show_toast,
            PresentationChannel::Sound => self.play_sound,
            PresentationChannel::WhilePlaying => self.show_in_game,
        }
    }
}

const APP_CHANNELS: [PresentationChannel; 3] = [
    PresentationChannel::Popup,
    PresentationChannel::Sound,
    PresentationChannel::WhilePlaying,
];

/// Persisted Steam Game Mode notification and Do-Not-Disturb policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPolicy {
    pub do_not_disturb: bool,
    pub auto_dnd_in_game: bool,
    /// Master gate for the app's notification toast sound dispatcher.
    pub play_popup_sounds: bool,
    /// Redact chat sender name and message body in live toasts and history.
    pub hide_chat_previews: bool,
    /// Defaults to `true` so low-battery safety warnings still surface during DND.
    pub critical_battery_bypasses_dnd: bool,
    /// New or missing preference defaults to TopRight; explicit saved corners are unchanged.
    pub corner: ToastCorner,
    /// Per-category toast, sound, and in-game visibility overrides.
    pub rules: BTreeMap<NotificationCategory, CategoryNotifRule>,
    /// Sparse preferences keyed by the signed-in account's ID and confirmed AppId.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) app_rules: BTreeMap<String, BTreeMap<NotificationCategory, AppCategoryOverride>>,
}

impl Default for NotificationPolicy {
    fn default() -> Self {
        Self {
            do_not_disturb: false,
            auto_dnd_in_game: false,
            play_popup_sounds: true,
            hide_chat_previews: false,
            critical_battery_bypasses_dnd: true,
            corner: ToastCorner::default(),
            rules: default_rules(),
            app_rules: BTreeMap::new(),
        }
    }
}

impl NotificationPolicy {
    /// Fail closed when no trustworthy policy for this profile is available.
    pub(crate) fn protected_default() -> Self {
        Self::default().protected_presentation()
    }

    pub(crate) fn protected_presentation(mut self) -> Self {
        self.do_not_disturb = true;
        self.hide_chat_previews = true;
        // A read fault cannot revive a suppressed save confirmation or let
        // a stale app-specific "On" enable a globally disabled one.
        for app in self.app_rules.values_mut() {
            for category in app.values_mut() {
                for cell in [&mut category.show_toast, &mut category.play_sound, &mut category.show_in_game] {
                    if *cell == Some(true) { *cell = None; }
                }
            }
        }
        self
    }

    /// Look up the rule for `category`, falling back to `category.default_rule()` if absent.
    #[must_use]
    pub fn rule_for(&self, category: NotificationCategory) -> CategoryNotifRule {
        self.rules.get(&category).copied().unwrap_or_else(|| {
            if category == NotificationCategory::ChatRoomMessage {
                // Older policies used DM visual settings for rooms, but did not sound a cue.
                let direct = self.rule_for(NotificationCategory::ChatMessage);
                return CategoryNotifRule { play_sound: false, ..direct };
            }
            category.default_rule()
        })
    }

    pub(crate) fn app_cell_value(
        &self,
        key: AppNotificationKey,
        category: NotificationCategory,
        channel: PresentationChannel,
    ) -> Option<bool> {
        if !AppNotificationKey::CATEGORIES.contains(&category) {
            return None;
        }
        self.app_rules.get(&key.storage_key())?.get(&category)?.get(channel)
    }

    fn rule_for_app(
        &self, category: NotificationCategory, key: Option<AppNotificationKey>,
    ) -> CategoryNotifRule {
        let mut rule = self.rule_for(category);
        if let Some(key) = key
            && AppNotificationKey::CATEGORIES.contains(&category)
            && let Some(overrides) = self.app_rules.get(&key.storage_key()).and_then(|app| app.get(&category))
        {
            for channel in APP_CHANNELS {
                if let Some(value) = overrides.get(channel) {
                    // A title can further restrict in-game delivery, not
                    // lift the category's while-playing gate. Keep the stored
                    // override so it still applies if the global gate reopens.
                    let effective = match channel {
                        PresentationChannel::WhilePlaying => rule.show_in_game && value,
                        _ => value,
                    };
                    channel.set(&mut rule, effective);
                }
            }
        }
        rule
    }

    pub(crate) fn popup_schedule(&self) -> PopupSchedule {
        if self.do_not_disturb {
            PopupSchedule::Never
        } else if self.auto_dnd_in_game {
            PopupSchedule::OutsideGames
        } else {
            PopupSchedule::Always
        }
    }

    // Changing the schedule does not rewrite any event rule, corner or
    // redaction preference. Safety and explicit save confirmations retain their exceptions.
    pub(crate) fn set_popup_schedule(&mut self, schedule: PopupSchedule) {
        self.do_not_disturb = schedule == PopupSchedule::Never;
        self.auto_dnd_in_game = schedule == PopupSchedule::OutsideGames;
    }

    pub(crate) fn cell_value(
        &self,
        category: NotificationCategory,
        channel: PresentationChannel,
    ) -> Option<bool> {
        channel.supported(category).then(|| channel.value(self.rule_for(category)))
    }

    /// Both stored values, in connect/disconnect order. Reading legacy
    /// preferences must not pick one of two different values or reconcile them.
    pub(crate) fn controller_connection_cell(&self, channel: PresentationChannel) -> [bool; 2] {
        CONTROLLER_CONNECTION_CATEGORIES.map(|category| channel.value(self.rule_for(category)))
    }

    pub(crate) fn toggle_cell(
        &mut self,
        category: NotificationCategory,
        channel: PresentationChannel,
    ) -> bool {
        let Some(value) = self.cell_value(category, channel) else { return false; };
        if category == NotificationCategory::ChatMessage
            && channel != PresentationChannel::Sound
            && !self.rules.contains_key(&NotificationCategory::ChatRoomMessage)
        {
            let room = self.rule_for(NotificationCategory::ChatRoomMessage);
            self.rules.insert(NotificationCategory::ChatRoomMessage, room);
        }
        let mut rule = self.rule_for(category);
        channel.set(&mut rule, !value);
        self.rules.insert(category, rule);
        true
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
        self.allows_category_for(category, in_game, None)
    }

    pub(crate) fn allows_category_for(
        &self, category: NotificationCategory, in_game: bool, key: Option<AppNotificationKey>,
    ) -> bool {
        let rule = self.rule_for_app(category, key);
        if !rule.show_toast || (in_game && !rule.show_in_game) {
            return false;
        }
        if self.effective_dnd(in_game) {
            return match category {
                NotificationCategory::LowBattery => self.critical_battery_bypasses_dnd,
                // Explicit save confirmations stay eligible in quiet mode, but
                // their own popup and while-playing choices still win above.
                NotificationCategory::ScreenshotSaved | NotificationCategory::RecordingSaved => true,
                _ => false,
            };
        }
        true
    }

    /// True when a notification sound for `category` is permitted under this policy.
    #[must_use]
    pub fn allows_sound(&self, category: NotificationCategory, in_game: bool) -> bool {
        self.allows_sound_for(category, in_game, None)
    }

    pub(crate) fn allows_sound_for(
        &self, category: NotificationCategory, in_game: bool, key: Option<AppNotificationKey>,
    ) -> bool {
        let rule = self.rule_for_app(category, key);
        self.play_popup_sounds && rule.play_sound && (!in_game || rule.show_in_game)
            && !self.effective_dnd(in_game)
    }
}

#[cfg(test)]
#[test]
fn w52_recording_saved_legacy_policy_and_exact_owner_edits() {
    use NotificationCategory::{RecordingSaved, ScreenshotSaved};
    use PresentationChannel::{Popup, Sound, WhilePlaying};

    let mut raw = serde_json::json!({
        "play_popup_sounds": true,
        "rules": {
            "ScreenshotSaved": {"show_toast": false, "play_sound": true, "show_in_game": false}
        }
    });
    let legacy = serde_json::from_value::<NotificationPolicy>(raw.clone()).unwrap();
    let screenshot = raw["rules"]["ScreenshotSaved"].clone();
    assert!(raw["rules"].get("RecordingSaved").is_none());
    for channel in [Popup, Sound, WhilePlaying] {
        assert_eq!(legacy.cell_value(RecordingSaved, channel), Some(true));
    }

    let mut policy = legacy;
    for channel in [Popup, Sound, WhilePlaying] {
        let edited = edit_latest(
            &mut raw,
            &policy,
            &policy,
            PolicyEdit::Cell(RecordingSaved, channel, false),
        ).unwrap_or_else(|_| panic!("recording cell edit rejected: {channel:?}"));
        assert_eq!(edited.cell_value(RecordingSaved, channel), Some(false));
        assert_eq!(raw["rules"]["ScreenshotSaved"], screenshot);
        let readback = serde_json::from_value::<NotificationPolicy>(raw.clone()).unwrap();
        assert!(readback == edited);
        assert_eq!(readback.rule_for(ScreenshotSaved), policy.rule_for(ScreenshotSaved));
        policy = readback;
    }
    assert_eq!(raw["rules"]["RecordingSaved"], serde_json::json!({
        "show_toast": false, "play_sound": false, "show_in_game": false
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PolicyReadState { Saved, FirstUse, Invalid, Unreadable }

struct LivePolicyCache {
    policy: NotificationPolicy,
    last_check: Instant,
    path: PathBuf,
    // Atomic replacement can preserve both mtime and byte length. Only the
    // exact contents of the last successfully decoded revision are a receipt.
    last_good: Option<Vec<u8>>,
    // A combined row must not be rearmed by byte-identical policy after an
    // intervening edit. Keep its in-process receipt distinct from disk bytes.
    generation: Arc<()>,
    // Independent row witnesses survive unrelated changes, not target ABA.
    edit_witnesses: Arc<PolicyEditWitnesses>,
    loaded_once: bool,
    read: PolicyReadState,
    #[cfg(test)]
    refreshes: usize,
    #[cfg(test)]
    policy_copies: std::cell::Cell<usize>,
}

impl Default for LivePolicyCache {
    fn default() -> Self {
        Self {
            policy: NotificationPolicy::default(),
            last_check: Instant::now(),
            path: PathBuf::new(),
            last_good: None,
            generation: Arc::new(()),
            edit_witnesses: Arc::new(PolicyEditWitnesses::new()),
            loaded_once: false,
            read: PolicyReadState::FirstUse,
            #[cfg(test)]
            refreshes: 0,
            #[cfg(test)]
            policy_copies: std::cell::Cell::new(0),
        }
    }
}

static LIVE_POLICY: OnceLock<Mutex<LivePolicyCache>> = OnceLock::new();
static POLICY_WRITER: Mutex<()> = Mutex::new(());

/// The read receipt belongs to the exact profile path and bytes displayed,
/// not to a later callback's mutable SettingsState. None revision is a
/// positively observed first-use absence, never an unreadable file.
#[derive(Clone, Debug)]
pub(crate) struct PolicyObservation {
    path: PathBuf,
    revision: Option<Vec<u8>>,
    generation: Option<Arc<()>>,
    edit_witnesses: Option<Arc<PolicyEditWitnesses>>,
    pub(crate) policy: NotificationPolicy,
}

const CONTROLLER_CONNECTION_CATEGORIES: [NotificationCategory; 2] = [
    NotificationCategory::ControllerConnected,
    NotificationCategory::ControllerDisconnected,
];

#[derive(Clone, Copy, Debug)]
pub(crate) enum PolicyEdit {
    Schedule(PopupSchedule),
    MasterSound(bool),
    ChatPreviewPrivacy(bool),
    Corner(ToastCorner),
    Cell(NotificationCategory, PresentationChannel, bool),
    AppCell(AppNotificationKey, NotificationCategory, PresentationChannel, Option<bool>),
    ControllerConnectionCell(PresentationChannel, bool),
}

// Bounded in-memory identities, never serialized. Same-valued targets
// observed after an intervening edit are not the old rendered affordance.
const POLICY_WITNESS_COUNT: usize = 4 + NotificationCategory::ALL.len() * 3;
const MASTER_SOUND_WITNESS: usize = 1;
#[derive(Clone, Debug)]
struct PolicyEditWitnesses {
    slots: [Arc<()>; POLICY_WITNESS_COUNT],
}

impl PolicyEditWitnesses {
    fn new() -> Self {
        Self { slots: std::array::from_fn(|_| Arc::new(())) }
    }

    fn cell(category: NotificationCategory, channel: PresentationChannel) -> usize {
        let index = NotificationCategory::ALL.iter().position(|&c| c == category)
            .expect("every persisted notification category is enumerated");
        4 + index * 3 + match channel {
            PresentationChannel::Popup => 0,
            PresentationChannel::Sound => 1,
            PresentationChannel::WhilePlaying => 2,
        }
    }

    fn changed(&mut self, old: &NotificationPolicy, next: &NotificationPolicy) {
        let mut rotate = |slot: usize, changed: bool| {
            if changed { self.slots[slot] = Arc::new(()); }
        };
        rotate(0, (old.do_not_disturb, old.auto_dnd_in_game)
            != (next.do_not_disturb, next.auto_dnd_in_game));
        rotate(MASTER_SOUND_WITNESS, old.play_popup_sounds != next.play_popup_sounds);
        rotate(2, old.hide_chat_previews != next.hide_chat_previews);
        rotate(3, old.corner != next.corner);
        for category in NotificationCategory::ALL {
            for channel in [PresentationChannel::Popup, PresentationChannel::Sound, PresentationChannel::WhilePlaying] {
                rotate(Self::cell(category, channel),
                    channel.value(old.rule_for(category)) != channel.value(next.rule_for(category)));
            }
        }
    }

    fn accepts(&self, displayed: &Self, edit: PolicyEdit) -> bool {
        let same = |slot: usize| Arc::ptr_eq(&self.slots[slot], &displayed.slots[slot]);
        let channel_current = |category, channel| same(Self::cell(category, channel))
            && (channel != PresentationChannel::Sound || same(MASTER_SOUND_WITNESS));
        match edit {
            PolicyEdit::Schedule(_) => same(0),
            PolicyEdit::MasterSound(_) => same(MASTER_SOUND_WITNESS),
            PolicyEdit::ChatPreviewPrivacy(_) => same(2),
            PolicyEdit::Corner(_) => same(3),
            PolicyEdit::Cell(category, channel, _) | PolicyEdit::AppCell(_, category, channel, _) =>
                channel_current(category, channel),
            PolicyEdit::ControllerConnectionCell(channel, _) =>
                CONTROLLER_CONNECTION_CATEGORIES.into_iter().all(|category| channel_current(category, channel)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PolicyWriteError { ScopeChanged, Conflict, Invalid, TooLarge, Failed }

fn read_optional_revision(path: &Path) -> Result<Option<Vec<u8>>, PolicyWriteError> {
    match read_policy_revision(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => Err(PolicyWriteError::Invalid),
        Err(_) => Err(PolicyWriteError::Failed),
    }
}

/// Project only categories this client understands. Read/modify/write keeps
/// the original JSON separately, so a newer client's rules remain untouched.
fn project_known_policy(raw: &serde_json::Value) -> Result<NotificationPolicy, PolicyWriteError> {
    fn retain_known_categories(map: &mut serde_json::Value) {
        if let Some(map) = map.as_object_mut() {
            map.retain(|key, _| {
                use serde::de::value::{Error, StrDeserializer};
                NotificationCategory::deserialize(StrDeserializer::<Error>::new(key)).is_ok()
            });
        }
    }

    let mut known = raw.clone();
    let root = known.as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    if let Some(rules) = root.get_mut("rules") {
        retain_known_categories(rules);
        // Only an absent room sound field is a migration default. An explicit
        // but invalid value still fails closed, and this projection never
        // rewrites unrelated or unknown fields on disk.
        if let Some(room) = rules.as_object_mut()
            .and_then(|rules| rules.get_mut("ChatRoomMessage"))
            .and_then(serde_json::Value::as_object_mut)
        {
            room.entry("play_sound").or_insert(false.into());
        }
    }
    if let Some(apps) = root.get_mut("app_rules").and_then(serde_json::Value::as_object_mut) {
        for (_, rules) in apps {
            retain_known_categories(rules);
        }
    }
    // Malformed known rules, policy fields or containers still fail closed.
    serde_json::from_value(known).map_err(|_| PolicyWriteError::Invalid)
}

pub(crate) fn decode_policy_revision(bytes: &[u8]) -> io::Result<NotificationPolicy> {
    canonical_from_revision(Some(bytes)).map(|(_, policy)| policy)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid notification policy"))
}

// A Value materialization collapses duplicate object keys (last value wins).
// An ambiguous on-disk revision cannot authorize a privacy or quiet-mode
// change, even if the conflicting final value would deserialize successfully.
struct UniquePolicyKeys;

impl<'de> Deserialize<'de> for UniquePolicyKeys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Check;
        impl<'de> serde::de::Visitor<'de> for Check {
            type Value = UniquePolicyKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object members")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniquePolicyKeys) }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<UniquePolicyKeys>()?.is_some() {}
                Ok(UniquePolicyKeys)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate notification policy member"));
                    }
                    map.next_value::<UniquePolicyKeys>()?;
                }
                Ok(UniquePolicyKeys)
            }
        }
        d.deserialize_any(Check)
    }
}

fn canonical_from_revision(revision: Option<&[u8]>) -> Result<(serde_json::Value, NotificationPolicy), PolicyWriteError> {
    match revision {
        Some(bytes) => {
            serde_json::from_slice::<UniquePolicyKeys>(bytes).map_err(|_| PolicyWriteError::Invalid)?;
            let raw = serde_json::from_slice(bytes).map_err(|_| PolicyWriteError::Invalid)?;
            let policy = project_known_policy(&raw)?;
            Ok((raw, policy))
        }
        None => {
            let policy = NotificationPolicy::default();
            let raw = serde_json::to_value(&policy).map_err(|_|PolicyWriteError::Invalid)?;
            Ok((raw, policy))
        }
    }
}

fn write_cell_to_policy(
    root: &mut serde_json::Map<String, serde_json::Value>,
    latest: &NotificationPolicy,
    next: &mut NotificationPolicy,
    category: NotificationCategory,
    channel: PresentationChannel,
    value: bool,
) -> Result<(), PolicyWriteError> {
    // Preserve unknown and unrelated fields, including other cells in
    // the same category. A missing stored category uses real defaults.
    let rules = root.entry("rules").or_insert(serde_json::to_value(&latest.rules).map_err(|_|PolicyWriteError::Invalid)?)
        .as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    let key = serde_json::to_value(category).map_err(|_|PolicyWriteError::Invalid)?;
    let key = key.as_str().ok_or(PolicyWriteError::Invalid)?;
    let cell = rules.entry(key).or_insert(serde_json::to_value(latest.rule_for(category)).map_err(|_|PolicyWriteError::Invalid)?)
        .as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    let field = match channel { PresentationChannel::Popup => "show_toast",
        PresentationChannel::Sound => "play_sound", PresentationChannel::WhilePlaying => "show_in_game" };
    cell.insert(field.into(), value.into());
    let mut rule = latest.rule_for(category);
    channel.set(&mut rule, value);
    next.rules.insert(category, rule);
    Ok(())
}

fn write_app_cell(
    root: &mut serde_json::Map<String, serde_json::Value>,
    key: AppNotificationKey,
    category: NotificationCategory,
    channel: PresentationChannel,
    value: Option<bool>,
) -> Result<(), PolicyWriteError> {
    use serde_json::{Map, Value};
    let empty_object = || Value::Object(Map::new());
    let all = root.entry("app_rules").or_insert_with(empty_object)
        .as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    let key = key.storage_key();
    let app = all.entry(key.as_str()).or_insert_with(empty_object)
        .as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    let category = serde_json::to_value(category).map_err(|_| PolicyWriteError::Invalid)?;
    let category = category.as_str().ok_or(PolicyWriteError::Invalid)?;
    let cells = app.entry(category).or_insert_with(empty_object)
        .as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    let field = match channel {
        PresentationChannel::Popup => "show_toast",
        PresentationChannel::Sound => "play_sound",
        PresentationChannel::WhilePlaying => "show_in_game",
    };
    if let Some(value) = value {
        cells.insert(field.into(), value.into());
    } else {
        cells.remove(field);
        if cells.is_empty() { app.remove(category); }
        if app.is_empty() { all.remove(&key); }
        if all.is_empty() { root.remove("app_rules"); }
    }
    Ok(())
}

fn edit_latest(raw: &mut serde_json::Value, displayed: &NotificationPolicy,
    latest: &NotificationPolicy, edit: PolicyEdit) -> Result<NotificationPolicy, PolicyWriteError>
{
    use PolicyEdit::*;
    let mut next = latest.clone();
    let root = raw.as_object_mut().ok_or(PolicyWriteError::Invalid)?;
    match edit {
        Schedule(schedule) => {
            if (latest.do_not_disturb, latest.auto_dnd_in_game) != (displayed.do_not_disturb, displayed.auto_dnd_in_game) {
                return Err(PolicyWriteError::Conflict);
            }
            next.set_popup_schedule(schedule);
            root.insert("do_not_disturb".into(), next.do_not_disturb.into());
            root.insert("auto_dnd_in_game".into(), next.auto_dnd_in_game.into());
        }
        MasterSound(on) => {
            if latest.play_popup_sounds != displayed.play_popup_sounds { return Err(PolicyWriteError::Conflict); }
            next.play_popup_sounds = on;
            root.insert("play_popup_sounds".into(), on.into());
        }
        ChatPreviewPrivacy(hide) => {
            if latest.hide_chat_previews != displayed.hide_chat_previews {
                return Err(PolicyWriteError::Conflict);
            }
            next.hide_chat_previews = hide;
            root.insert("hide_chat_previews".into(), hide.into());
        }
        Corner(corner) => {
            if latest.corner != displayed.corner { return Err(PolicyWriteError::Conflict); }
            next.corner = corner;
            root.insert("corner".into(), serde_json::to_value(corner).map_err(|_|PolicyWriteError::Invalid)?);
        }
        Cell(category, channel, value) => {
            let expected = displayed.cell_value(category, channel).ok_or(PolicyWriteError::Invalid)?;
            if latest.cell_value(category, channel) != Some(expected)
                || (channel == PresentationChannel::Sound && (!displayed.play_popup_sounds || !latest.play_popup_sounds))
            { return Err(PolicyWriteError::Conflict); }
            if category == NotificationCategory::ChatMessage && channel != PresentationChannel::Sound
                && !latest.rules.contains_key(&NotificationCategory::ChatRoomMessage)
            {
                // Freeze legacy room visual values before the first DM visual
                // edit, so editing one row does not silently change the other.
                let room = NotificationCategory::ChatRoomMessage;
                let inherited = channel.value(latest.rule_for(room));
                write_cell_to_policy(root, latest, &mut next, room, channel, inherited)?;
            }
            write_cell_to_policy(root, latest, &mut next, category, channel, value)?;
        }
        AppCell(key, category, channel, value) => {
            if !AppNotificationKey::CATEGORIES.contains(&category) || !channel.supported(category) {
                return Err(PolicyWriteError::Invalid);
            }
            if latest.app_rules != displayed.app_rules {
                return Err(PolicyWriteError::Conflict);
            }
            // Store intent even during mute; the sound master still gates dispatch.
            write_app_cell(root, key, category, channel, value)?;
            next.app_rules = project_known_policy(raw)?.app_rules;
        }
        ControllerConnectionCell(channel, value) => {
            if latest.controller_connection_cell(channel) != displayed.controller_connection_cell(channel)
                || (channel == PresentationChannel::Sound && (!displayed.play_popup_sounds || !latest.play_popup_sounds))
            { return Err(PolicyWriteError::Conflict); }
            // Stage both edits before the single policy publication and readback.
            for category in CONTROLLER_CONNECTION_CATEGORIES {
                write_cell_to_policy(root, latest, &mut next, category, channel, value)?;
            }
        }
    }
    Ok(next)
}

fn serialize_policy_bounded(raw: &serde_json::Value) -> Result<String, PolicyWriteError> {
    let pretty = serde_json::to_string_pretty(raw).map_err(|_| PolicyWriteError::Invalid)?;
    if pretty.len() as u64 <= MAX_POLICY_BYTES {
        return Ok(pretty);
    }
    // Large valid policies stay editable under the 64 KiB reader cap by
    // dropping formatting whitespace before reporting genuine capacity exhaustion.
    let compact = serde_json::to_string(raw).map_err(|_| PolicyWriteError::Invalid)?;
    if compact.len() as u64 <= MAX_POLICY_BYTES {
        return Ok(compact);
    }
    Err(PolicyWriteError::TooLarge)
}

fn save_policy_json_durable_with(
    path: &Path,
    json: &str,
    sync_staged: impl FnOnce(&std::fs::File) -> io::Result<()>,
    sync_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::io::Write;
    if json.len() as u64 > MAX_POLICY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Notification policy exceeds limit",
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (!meta.is_file() || meta.file_type().is_symlink())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Notification policy path is not a regular file",
        ));
    }
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(json.as_bytes())?;
    sync_staged(tmp.as_file())?;
    tmp.persist(path).map_err(|err| err.error)?;
    sync_parent(parent)?;
    Ok(())
}

fn sync_policy_parent_dir(parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
    }
    Ok(())
}

/// Stage into a unique temporary file in the destination directory, sync its
/// contents before atomic replacement, and sync the parent directory on Unix
/// so a verified readback is never acknowledged on a merely cached rename.
pub(crate) fn save_policy_json_durable(path: &Path, json: &str) -> io::Result<()> {
    save_policy_json_durable_with(path, json, std::fs::File::sync_all, sync_policy_parent_dir)
}

/// Serialize disk edits and publication to the live dispatcher. Re-read
/// exact bytes before replacing the file and verify the actual destination.
/// External changes to other individual fields may still merge.
pub(crate) fn transact_policy(
    current_path: &Path, observed: &PolicyObservation, edit: PolicyEdit,
    write: impl FnOnce(&Path, &str) -> io::Result<()>,
) -> Result<NotificationPolicy, PolicyWriteError> {
    let _writer = POLICY_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = LIVE_POLICY.get().map(|cache| cache.lock().unwrap_or_else(|e| e.into_inner()));
    transact_policy_with_cache(current_path, observed, edit, write, cache.as_deref_mut())
}

fn transact_policy_with_cache(
    current_path: &Path, observed: &PolicyObservation, edit: PolicyEdit,
    write: impl FnOnce(&Path, &str) -> io::Result<()>,
    cache: Option<&mut LivePolicyCache>,
) -> Result<NotificationPolicy, PolicyWriteError> {
    if current_path != observed.path {
        return Err(PolicyWriteError::ScopeChanged);
    }
    let same_scope_cache = cache.filter(|cache| cache.path == current_path);
    if let Some(witnesses) = &observed.edit_witnesses
        && !same_scope_cache.as_ref().is_some_and(|cache|
            cache.edit_witnesses.accepts(witnesses, edit))
    {
        return Err(PolicyWriteError::Conflict);
    }
    let combined = matches!(edit, PolicyEdit::ControllerConnectionCell(..) | PolicyEdit::AppCell(..));
    if combined && let Some(generation) = &observed.generation
        && !same_scope_cache.as_ref().is_some_and(|cache| Arc::ptr_eq(&cache.generation, generation))
    {
        return Err(PolicyWriteError::Conflict);
    }
    let (_, rendered) = canonical_from_revision(observed.revision.as_deref())?;
    if rendered != observed.policy { return Err(PolicyWriteError::Invalid); }
    let latest_rev = read_optional_revision(current_path)?;
    if (latest_rev.is_none() && observed.revision.is_some())
        || (combined && latest_rev != observed.revision)
    { return Err(PolicyWriteError::Conflict); }
    let (mut raw, latest) = canonical_from_revision(latest_rev.as_deref())?;
    let next = edit_latest(&mut raw, &rendered, &latest, edit)?;
    if project_known_policy(&raw)? != next {
        return Err(PolicyWriteError::Invalid);
    }
    let json = serialize_policy_bounded(&raw)?;
    if read_optional_revision(current_path)? != latest_rev { return Err(PolicyWriteError::Conflict); }
    write(current_path, &json).map_err(|_|PolicyWriteError::Failed)?;
    let readback = read_policy_revision(current_path).map_err(|_|PolicyWriteError::Failed)?;
    let (read_raw, read_policy) = canonical_from_revision(Some(&readback))?;
    if read_raw != raw || read_policy != next { return Err(PolicyWriteError::Conflict); }
    if let Some(cache) = same_scope_cache {
        // Every live reader takes the same writer fence. The very next popup
        // or cue cannot use the old policy in the gap before UI repaint.
        cache.publish_verified(read_policy.clone(), readback);
    }
    Ok(read_policy)
}

/// Load `NotificationPolicy` from `path`, falling back to defaults if absent or invalid.
#[cfg(test)]
#[must_use]
pub(crate) fn load_policy_from_path(path: &Path) -> NotificationPolicy {
    LivePolicyCache::default().refresh(path)
}

// Keep the verified writer fence and cache lock in their original order.
// Resolve the current profile on every request, without creating its directory.
// The poll updates state; only the caller's chosen projection copies anything.
fn with_live_policy<R>(project: impl FnOnce(&LivePolicyCache) -> R) -> R {
    let _writer = POLICY_WRITER.lock().unwrap_or_else(|e|e.into_inner());
    let path = client::store::config_dir_for_read().join(NOTIF_RULES_FILENAME);
    let mut cache = LIVE_POLICY.get_or_init(|| Mutex::new(LivePolicyCache::default()))
        .lock().unwrap_or_else(|e| e.into_inner());
    cache.read_at(&path, Instant::now(), project)
}

/// Return the live cached `NotificationPolicy` from the current config path,
/// picking up verified Settings changes immediately and outside edits on poll.
#[must_use]
pub(crate) fn live_policy() -> NotificationPolicy {
    with_live_policy(LivePolicyCache::presentation_policy)
}

/// Toast placement only needs the effective corner, not a copy of the maps.
#[must_use]
pub(crate) fn live_policy_corner() -> ToastCorner {
    with_live_policy(LivePolicyCache::presentation_corner)
}

/// The bounded cache tracks the last actual disk read separately from
/// the last valid active policy. A warm settings view uses both.
pub(crate) fn live_policy_readback() -> (NotificationPolicy, PolicyReadState) {
    with_live_policy(|cache| (cache.presentation_policy(), cache.read))
}

/// Snapshot the actual cached read and its exact identity for row callbacks.
pub(crate) fn live_policy_observation() -> (NotificationPolicy, PolicyReadState, Option<PolicyObservation>) {
    with_live_policy(LivePolicyCache::observation)
}

pub(crate) fn invalidate_live_policy_readback() {
    if let Some(cache) = LIVE_POLICY.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).loaded_once = false;
    }
}

pub(crate) fn read_policy_revision(path: &Path) -> io::Result<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(io::Error::new(io::ErrorKind::Other, "Notification policy path is not a regular file"));
    }
    if meta.len() > MAX_POLICY_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Notification policy exceeds limit"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)?.take(MAX_POLICY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Notification policy exceeds limit"));
    }
    Ok(bytes)
}

impl LivePolicyCache {
    fn copy_policy(&self) -> NotificationPolicy {
        #[cfg(test)]
        self.policy_copies.set(self.policy_copies.get() + 1);
        self.policy.clone()
    }

    // A known-good prior preference remains the edit/recovery baseline, not
    // current authorization to disclose a preview or play a routine sound.
    // Dispatch and public readback use this effective projection on a failed
    // read. No preference bits or last-good revision are overwritten.
    fn presentation_policy(&self) -> NotificationPolicy {
        let policy = self.copy_policy();
        match self.read {
            PolicyReadState::Invalid | PolicyReadState::Unreadable => policy.protected_presentation(),
            PolicyReadState::Saved | PolicyReadState::FirstUse => policy,
        }
    }

    fn presentation_corner(&self) -> ToastCorner {
        // protected_presentation retains the last valid corner on a fault.
        self.policy.corner
    }

    fn observation(&self) -> (NotificationPolicy, PolicyReadState, Option<PolicyObservation>) {
        let receipt = match self.read {
            PolicyReadState::Saved => self.last_good.clone().map(|bytes| PolicyObservation {
                path: self.path.clone(),
                revision: Some(bytes),
                generation: Some(self.generation.clone()),
                edit_witnesses: Some(self.edit_witnesses.clone()),
                policy: self.copy_policy(),
            }),
            PolicyReadState::FirstUse => Some(PolicyObservation {
                path: self.path.clone(),
                revision: None,
                generation: Some(self.generation.clone()),
                edit_witnesses: Some(self.edit_witnesses.clone()),
                policy: self.copy_policy(),
            }),
            PolicyReadState::Invalid | PolicyReadState::Unreadable => None,
        };
        // Show the very same effective policy the renderer receives. Only a
        // real read grants an edit receipt, and its comparison uses stored bits.
        (self.presentation_policy(), self.read, receipt)
    }

    fn publish_verified(&mut self, policy: NotificationPolicy, revision: Vec<u8>) {
        Arc::make_mut(&mut self.edit_witnesses).changed(&self.policy, &policy);
        self.policy = policy;
        self.last_good = Some(revision);
        self.last_check = Instant::now();
        self.generation = Arc::new(());
        self.loaded_once = true;
        self.read = PolicyReadState::Saved;
    }

    fn read_at<R>(&mut self, path: &Path, now: Instant,
        project: impl FnOnce(&Self) -> R) -> R
    {
        // A profile switch invalidates immediately, even inside the poll window.
        if self.path != path || !self.loaded_once
            || now.saturating_duration_since(self.last_check) >= LIVE_POLICY_POLL_INTERVAL
        {
            self.refresh_at(path, now);
        }
        project(self)
    }

    // The historical fixture accessors deliberately return the retained
    // preference baseline; production always takes an effective projection.
    #[cfg(test)]
    fn get(&mut self, path: &Path) -> NotificationPolicy {
        self.read_at(path, Instant::now(), Self::copy_policy)
    }

    #[cfg(test)]
    fn refresh(&mut self, path: &Path) -> NotificationPolicy {
        self.refresh_at(path, Instant::now());
        self.copy_policy()
    }

    fn refresh_at(&mut self, path: &Path, now: Instant) {
        #[cfg(test)]
        { self.refreshes += 1; }
        self.last_check = now;
        let old_read = self.read;
        let old_policy = self.copy_policy();
        let path_changed = self.path != path;
        let mut revision_changed = path_changed;
        if revision_changed {
            self.path = path.to_owned();
            self.last_good = None;
            self.loaded_once = false;
            self.read = PolicyReadState::FirstUse;
            // Never borrow a prior profile's settings if this one is unreadable.
            self.policy = NotificationPolicy::protected_default();
        }
        match read_policy_revision(path) {
            Ok(bytes) => {
                self.read = PolicyReadState::Saved;
                if self.last_good.as_deref() != Some(bytes.as_slice()) {
                    if let Ok((_, policy)) = canonical_from_revision(Some(&bytes)) {
                        self.policy = policy;
                        self.last_good = Some(bytes);
                        revision_changed = true;
                    } else {
                        self.read = PolicyReadState::Invalid;
                        if self.last_good.is_none() {
                            self.policy = NotificationPolicy::protected_default();
                        }
                    }
                }
            }
            // Only an absence without a previous read fault or save is first use.
            // A gap while recovering damaged settings is not consent to unmute
            // or disclose previews, even before a last-good revision exists.
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    && self.read == PolicyReadState::FirstUse
                    && self.last_good.is_none() =>
            {
                self.read = PolicyReadState::FirstUse;
                self.policy = NotificationPolicy::default();
            }
            Err(err) => {
                self.read = if err.kind() == io::ErrorKind::InvalidData { PolicyReadState::Invalid }
                    else { PolicyReadState::Unreadable };
                if self.last_good.is_none() {
                    self.policy = NotificationPolicy::protected_default();
                }
            }
        }
        // An unreadable/half-written update must never silently unmute the last
        // valid policy, expose previews, or change the selected corner.
        if revision_changed || self.read != old_read {
            self.generation = Arc::new(());
        }
        let fault = |read| matches!(read, PolicyReadState::Invalid | PolicyReadState::Unreadable);
        if path_changed || (self.read != old_read && (fault(old_read) || fault(self.read))) {
            // A retired profile or untrusted read cannot resurrect old actions.
            self.edit_witnesses = Arc::new(PolicyEditWitnesses::new());
        } else if self.policy != old_policy {
            Arc::make_mut(&mut self.edit_witnesses).changed(&old_policy, &self.policy);
        }
        self.loaded_once = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_quiet_notice_ambiguous_revision_retires_private_delivery_and_receipt() {
        use NotificationCategory::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-policy.json");
        let mut cache = LivePolicyCache::default();
        let private = NotificationPolicy { do_not_disturb: true, hide_chat_previews: true,
            auto_dnd_in_game: true, ..NotificationPolicy::default() };
        let bytes = serde_json::to_vec(&private).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        cache.refresh_at(&path, Instant::now());
        let retired = cache.observation().2.unwrap();
        // Raw JSON, not json! or Value: those would erase the ambiguity.
        let damaged = br#"{"do_not_disturb":true,"hide_chat_previews":true,"auto_dnd_in_game":true,"do_not_disturb":false,"hide_chat_previews":false,"auto_dnd_in_game":false}"#;
        std::fs::write(&path, damaged).unwrap();
        assert_eq!(transact_policy_with_cache(&path, &retired, PolicyEdit::Corner(ToastCorner::BottomLeft),
            |_, _| panic!("ambiguous revision must not persist"), Some(&mut cache)), Err(PolicyWriteError::Invalid));
        cache.refresh_at(&path, Instant::now());
        let (fault, read, receipt) = cache.observation();
        assert!(matches!(read, PolicyReadState::Invalid));
        assert!(receipt.is_none() && fault.hide_chat_previews && fault.do_not_disturb);
        assert_eq!(cache.policy, private);
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        for playing in [false, true] {
            for category in [FriendOnline, FriendInGame, ChatMessage, ChatRoomMessage, GameInvite,
                AchievementUnlocked, DownloadComplete] {
                assert!(!fault.allows_category(category, playing));
                assert!(!fault.allows_sound(category, playing));
            }
            assert!(fault.allows_category(LowBattery, playing));
        }
        // Cold faults cannot borrow saved or first-use authorization.
        let mut cold = LivePolicyCache::default();
        cold.refresh_at(&path, Instant::now());
        assert!(cold.presentation_policy().hide_chat_previews);
        assert!(cold.observation().2.is_none());

        // A distinct verified revision permits exactly the new routine events.
        let good = NotificationPolicy { auto_dnd_in_game: true,
            ..NotificationPolicy::default() };
        std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
        cache.refresh_at(&path, Instant::now());
        let (recovered, read, receipt) = cache.observation();
        assert!(matches!(read, PolicyReadState::Saved));
        assert!(receipt.is_some());
        assert_eq!(recovered, good);
        for category in [AchievementUnlocked, DownloadComplete, ChatMessage, FriendOnline] {
            assert!(recovered.allows_category(category, false));
            assert!(!recovered.allows_category(category, true));
        }
        assert!(recovered.allows_category(LowBattery, true));
        assert_eq!(transact_policy_with_cache(&path, &retired, PolicyEdit::Corner(ToastCorner::BottomLeft),
            |_, _| panic!("retired receipt must not persist"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
    }

    #[test]
    fn w53_quiet_notice_duplicate_scalars_never_become_saved_presentation() {
        use NotificationCategory::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-policy.json");
        // The decoded second member must not silently overrule the first.
        std::fs::write(&path, br#"{"hide_chat_previews":true,"hide_chat_previews":false,"do_not_disturb":true,"do_not_disturb":false}"#).unwrap();
        let mut cache = LivePolicyCache::default();
        cache.refresh_at(&path, Instant::now());
        let (present, read, receipt) = cache.observation();
        assert!(present.hide_chat_previews && present.effective_dnd(false));
        assert!(matches!(read, PolicyReadState::Invalid) && receipt.is_none());
        assert!(!present.allows_category(ChatMessage, false));
        assert!(!present.allows_category(FriendOnline, false));
        assert!(present.allows_category(LowBattery, false));
    }

    #[test]
    fn w53_quiet_notice_rejects_nested_duplicate_members_and_keeps_unique_future_rules() {
        for bytes in [
            br#"{"hide_chat_previews":true,"hide_chat_\u0070reviews":false}"#.as_slice(),
            br#"{"rules":{"ChatMessage":{"show_toast":false,"show_toast":true,"play_sound":true,"show_in_game":true}}}"#.as_slice(),
            br#"{"app_rules":{"7:31":{"AchievementUnlocked":{"show_toast":false,"show_toast":true}}}}"#.as_slice(),
            br#"{"future":[{"source":"private","source":"public"}]}"#.as_slice(),
        ] {
            assert!(decode_policy_revision(bytes).is_err(), "ambiguous keys were accepted");
        }
        let valid = br#"{"hide_chat_previews":true,"future":[{"source":"new","flags":[true,false,null,1,-2,0.5]}],"rules":{"FutureUnknown":{"show_toast":true}}}"#;
        let (raw, policy) = canonical_from_revision(Some(valid)).unwrap();
        assert!(policy.hide_chat_previews);
        assert_eq!(raw["future"][0]["source"], "new");
        assert_eq!(raw["rules"]["FutureUnknown"]["show_toast"], true);
    }

    #[test]
    fn w53_friend_notification_channels_recover_after_durable_schedule_and_bad_read() {
        use NotificationCategory::{FriendInGame, FriendOnline};
        use PolicyReadState::{Invalid, Saved, Unreadable};
        use PopupSchedule::{Always, Never, OutsideGames};
        use PresentationChannel::{Popup, Sound, WhilePlaying};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-policy.json");
        let app = AppNotificationKey::new(7, 31).unwrap();
        let other_app = AppNotificationKey::new(7, 32).unwrap();
        let mut cache = LivePolicyCache::default();
        cache.refresh_at(&path, Instant::now());
        let edit = |cache: &mut LivePolicyCache, change| {
            let receipt = cache.observation().2.unwrap();
            transact_policy_with_cache(&path, &receipt, change, save_policy_json_durable, Some(cache))
                .unwrap()
        };
        let channels = |p: &NotificationPolicy, category, playing, key| {
            (p.allows_category_for(category, playing, key), p.allows_sound_for(category, playing, key))
        };

        edit(&mut cache, PolicyEdit::Cell(FriendOnline, Popup, true));
        edit(&mut cache, PolicyEdit::Cell(FriendOnline, Sound, false));
        edit(&mut cache, PolicyEdit::Cell(FriendOnline, WhilePlaying, true));
        edit(&mut cache, PolicyEdit::Cell(FriendInGame, Popup, true));
        edit(&mut cache, PolicyEdit::Cell(FriendInGame, Sound, false));
        edit(&mut cache, PolicyEdit::Cell(FriendInGame, WhilePlaying, true));
        edit(&mut cache, PolicyEdit::AppCell(app, FriendInGame, Popup, Some(false)));
        edit(&mut cache, PolicyEdit::AppCell(app, FriendInGame, Sound, Some(true)));
        let visible = |cache: &mut LivePolicyCache| {
            cache.read_at(&path, cache.last_check, LivePolicyCache::presentation_policy)
        };
        let check_open = |p: &NotificationPolicy| {
            assert_eq!(channels(p, FriendOnline, true, None), (true, false));
            assert_eq!(channels(p, FriendInGame, true, Some(app)), (false, true));
            assert_eq!(channels(p, FriendInGame, true, Some(other_app)), (true, false));
        };
        check_open(&visible(&mut cache));

        edit(&mut cache, PolicyEdit::Schedule(Never));
        assert_eq!(channels(&visible(&mut cache), FriendOnline, false, None), (false, false));
        assert_eq!(channels(&visible(&mut cache), FriendInGame, false, Some(app)), (false, false));
        edit(&mut cache, PolicyEdit::Schedule(OutsideGames));
        let during_game = visible(&mut cache);
        assert_eq!(channels(&during_game, FriendOnline, true, None), (false, false));
        assert_eq!(channels(&during_game, FriendInGame, true, Some(app)), (false, false));
        assert_eq!(channels(&during_game, FriendOnline, false, None), (true, false));
        assert_eq!(channels(&during_game, FriendInGame, false, Some(app)), (false, true));

        edit(&mut cache, PolicyEdit::Schedule(Always));
        edit(&mut cache, PolicyEdit::Cell(FriendInGame, WhilePlaying, false));
        let blocked = visible(&mut cache);
        assert_eq!(channels(&blocked, FriendOnline, true, None), (true, false));
        assert_eq!(channels(&blocked, FriendInGame, true, Some(app)), (false, false));
        assert_eq!(channels(&blocked, FriendInGame, false, Some(app)), (false, true));
        let verified = edit(&mut cache, PolicyEdit::Cell(FriendInGame, WhilePlaying, true));
        let saved = read_policy_revision(&path).unwrap();
        assert_eq!(decode_policy_revision(&saved).unwrap(), verified);
        check_open(&visible(&mut cache));

        let retired = cache.observation().2.unwrap();
        // A malformed external revision, and then a missing file during
        // recovery, cannot show routine cards or act on the prior preview.
        save_policy_json_durable(&path, "{").unwrap();
        cache.refresh_at(&path, Instant::now());
        let (faulted, state, receipt) = cache.observation();
        assert!(matches!(state, Invalid));
        assert!(receipt.is_none());
        assert_eq!(channels(&faulted, FriendOnline, false, None), (false, false));
        assert_eq!(channels(&faulted, FriendInGame, false, Some(app)), (false, false));
        assert_eq!(cache.policy, verified);
        assert_eq!(read_policy_revision(&path).unwrap(), b"{");

        let parked = dir.path().join("synthetic-faulted.json");
        std::fs::rename(&path, &parked).unwrap();
        cache.refresh_at(&path, Instant::now());
        let (missing, state, receipt) = cache.observation();
        assert!(matches!(state, Unreadable));
        assert!(receipt.is_none());
        assert_eq!(channels(&missing, FriendOnline, true, None), (false, false));
        assert_eq!(channels(&missing, FriendInGame, true, Some(app)), (false, false));

        save_policy_json_durable(&path, std::str::from_utf8(&saved).unwrap()).unwrap();
        cache.refresh_at(&path, Instant::now());
        let (recovered, state, receipt) = cache.observation();
        assert!(matches!(state, Saved));
        assert!(receipt.is_some());
        assert_eq!(recovered, verified);
        assert_eq!(read_policy_revision(&path).unwrap(), saved);
        check_open(&recovered);
        assert_eq!(
            transact_policy_with_cache(&path, &retired, PolicyEdit::Cell(FriendOnline, Popup, false),
                |_, _| panic!("faulted preview may not write after recovery"), Some(&mut cache)),
            Err(PolicyWriteError::Conflict),
        );
    }


    #[test]
    fn w52_app_rules_inherit_and_revert_without_crossing_scope_or_gates() {
        use NotificationCategory::{AchievementUnlocked, ChatMessage, RecordingSaved};
        use PresentationChannel::{Popup, Sound, WhilePlaying};
        let app = AppNotificationKey::new(7, 12).unwrap();
        let other_owner = AppNotificationKey::new(8, 12).unwrap();
        let other_app = AppNotificationKey::new(7, 13).unwrap();
        assert_eq!(AppNotificationKey::new(0, 12), None);
        assert_eq!(AppNotificationKey::new(7, 0), None);
        let mut raw = serde_json::json!({"future": {"untouched": true}});
        let baseline: NotificationPolicy = serde_json::from_value(raw.clone()).unwrap();
        let mut policy = edit_latest(&mut raw, &baseline, &baseline,
            PolicyEdit::AppCell(app, AchievementUnlocked, Popup, Some(false))).unwrap();
        assert_eq!(policy.app_cell_value(app, AchievementUnlocked, Popup), Some(false));
        let reloaded: NotificationPolicy = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(reloaded, policy);
        assert_eq!(reloaded.app_cell_value(app, AchievementUnlocked, Sound), None);
        assert!(!reloaded.allows_category_for(AchievementUnlocked, true, Some(app)));
        for scope in [None, Some(other_owner), Some(other_app)] {
            assert!(reloaded.allows_category_for(AchievementUnlocked, true, scope));
        }
        assert!(reloaded.allows_sound_for(AchievementUnlocked, true, Some(app)));
        assert!(matches!(edit_latest(&mut raw, &baseline, &baseline,
            PolicyEdit::AppCell(app, ChatMessage, Popup, Some(true))), Err(PolicyWriteError::Invalid)));

        policy = edit_latest(&mut raw, &policy, &policy,
            PolicyEdit::AppCell(app, AchievementUnlocked, Popup, None)).unwrap();
        assert_eq!(policy, baseline);
        assert!(raw.get("app_rules").is_none());
        assert_eq!(raw["future"]["untouched"], true);
        let policy = edit_latest(&mut raw, &policy, &policy,
            PolicyEdit::AppCell(app, RecordingSaved, WhilePlaying, Some(false))).unwrap();
        assert!(!policy.allows_category_for(RecordingSaved, true, Some(app)));
        assert!(!policy.allows_sound_for(RecordingSaved, true, Some(app)));
        assert!(policy.allows_category_for(RecordingSaved, true, Some(other_app)));

        let mut audible = edit_latest(&mut raw, &policy, &policy,
            PolicyEdit::AppCell(app, AchievementUnlocked, Sound, Some(true))).unwrap();
        audible.play_popup_sounds = false;
        assert!(!audible.allows_sound_for(AchievementUnlocked, false, Some(app)));
        audible.play_popup_sounds = true;
        audible.do_not_disturb = true;
        assert!(!audible.allows_sound_for(AchievementUnlocked, false, Some(app)));
        assert!(!audible.allows_category_for(AchievementUnlocked, false, Some(app)));
    }

    #[test]
    fn w52_app_notification_on_does_not_raise_the_in_game_ceiling() {
        use NotificationCategory::{AchievementUnlocked, RecordingSaved, ScreenshotSaved};
        use PresentationChannel::{Popup, Sound, WhilePlaying};

        let app = AppNotificationKey::new(7, 12).unwrap();
        let other_app = AppNotificationKey::new(7, 13).unwrap();
        let other_owner = AppNotificationKey::new(8, 12).unwrap();
        for category in [AchievementUnlocked, RecordingSaved, ScreenshotSaved] {
            let mut raw = serde_json::json!({"future": {"untouched": true}});
            let mut policy: NotificationPolicy = serde_json::from_value(raw.clone()).unwrap();
            for channel in [Popup, Sound, WhilePlaying] {
                policy = edit_latest(&mut raw, &policy, &policy,
                    PolicyEdit::AppCell(app, category, channel, Some(true))).unwrap();
            }
            let written = edit_latest(&mut raw, &policy, &policy,
                PolicyEdit::Cell(category, WhilePlaying, false)).unwrap();
            let mut policy: NotificationPolicy = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(policy, written);
            assert_eq!(policy.app_cell_value(app, category, WhilePlaying), Some(true));
            for scope in [Some(app), Some(other_app), Some(other_owner), None] {
                assert!(!policy.allows_category_for(category, true, scope));
                assert!(!policy.allows_sound_for(category, true, scope));
            }
            assert!(policy.allows_category_for(category, false, Some(app)));
            assert!(policy.allows_sound_for(category, false, Some(app)));

            policy = edit_latest(&mut raw, &policy, &policy,
                PolicyEdit::Cell(category, WhilePlaying, true)).unwrap();
            assert!(policy.allows_category_for(category, true, Some(app)));
            assert!(policy.allows_sound_for(category, true, Some(app)));
            policy = edit_latest(&mut raw, &policy, &policy,
                PolicyEdit::AppCell(app, category, WhilePlaying, Some(false))).unwrap();
            assert!(!policy.allows_category_for(category, true, Some(app)));
            assert!(!policy.allows_sound_for(category, true, Some(app)));
            assert!(policy.allows_category_for(category, true, Some(other_app)));
            assert!(policy.allows_sound_for(category, true, Some(other_owner)));
            policy = edit_latest(&mut raw, &policy, &policy,
                PolicyEdit::AppCell(app, category, WhilePlaying, None)).unwrap();
            assert!(policy.allows_category_for(category, true, Some(app)));
            assert_eq!(policy.app_cell_value(app, category, WhilePlaying), None);
            assert_eq!(raw["future"]["untouched"], true);
        }
    }

    #[test]
    fn w52_app_policy_readback_rejects_a_retired_edit_receipt() {
        use NotificationCategory::ScreenshotSaved;
        use PresentationChannel::Popup;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let mut cache = LivePolicyCache::default();
        cache.refresh(&path);
        let observed = cache.observation().2.unwrap();
        let game = AppNotificationKey::new(19, 55).unwrap();
        let set = PolicyEdit::AppCell(game, ScreenshotSaved, Popup, Some(false));
        let restore = PolicyEdit::AppCell(game, ScreenshotSaved, Popup, None);
        let stored = transact_policy_with_cache(&path, &observed, set,
            |file, json| std::fs::write(file, json), Some(&mut cache)).unwrap();
        assert!(!stored.allows_category_for(ScreenshotSaved, true, Some(game)));
        assert!(!stored.clone().protected_presentation().allows_category_for(ScreenshotSaved, true, Some(game)));
        assert_eq!(transact_policy_with_cache(&path, &observed, restore,
            |_, _| panic!("a stale receipt cannot write"), Some(&mut cache)), Err(PolicyWriteError::Conflict));

        let confirmed = cache.observation().2.unwrap();
        let restored = transact_policy_with_cache(&path, &confirmed, restore,
            |file, json| std::fs::write(file, json), Some(&mut cache)).unwrap();
        assert!(restored.allows_category_for(ScreenshotSaved, true, Some(game)));
        assert_eq!(load_policy_from_path(&path), restored);
    }

    #[test]
    fn w38_notification_observation_protects_dispatch_without_editing_saved_choices() {
        use NotificationCategory::*;
        let mut cache = LivePolicyCache::default();
        let mut saved = NotificationPolicy::default();
        saved.corner = ToastCorner::TopLeft;
        cache.policy = saved.clone();
        cache.last_good = Some(b"synthetic valid revision".to_vec());
        cache.read = PolicyReadState::Saved;

        let (visible, _, receipt) = cache.observation();
        assert_eq!(visible, saved);
        assert_eq!(receipt.unwrap().policy, saved);
        assert!(visible.allows_category(AchievementUnlocked, true));
        assert!(visible.allows_category(ChatMessage, false));

        for state in [PolicyReadState::Invalid, PolicyReadState::Unreadable] {
            cache.read = state;
            let (visible, _, receipt) = cache.observation();
            assert_eq!(visible, cache.presentation_policy());
            assert!(visible.hide_chat_previews && receipt.is_none());
            assert!(!visible.allows_category(AchievementUnlocked, true));
            assert!(!visible.allows_category(ChatMessage, false));
            assert!(!visible.allows_sound(ScreenshotSaved, true));
            assert!(visible.allows_category(ScreenshotSaved, true));
            assert_eq!(visible.corner, saved.corner);
            assert_eq!(visible.rules, saved.rules);
            assert_eq!(cache.policy, saved);
        }
        cache.read = PolicyReadState::Saved;
        let (visible, _, receipt) = cache.observation();
        assert_eq!(visible, saved);
        assert!(receipt.is_some());
        assert!(visible.allows_sound(ScreenshotSaved, true));
        for category in [GameInvite, LowBattery, SystemUpdate] {
            assert!(PresentationChannel::ALL.into_iter().all(|c| visible.cell_value(category, c).is_none()));
        }
    }

    fn w41_apply_presence(
        feed: &mut FriendPresenceFeed, state: &mut client::State, event: client::Event,
    ) -> Vec<FriendPresenceNotice> {
        state.apply(&event);
        feed.observe(state, &event, true)
    }

    fn w41_log_in(feed: &mut FriendPresenceFeed, state: &mut client::State, owner: u64, epoch: u64) {
        use client::Event;
        for e in [
            Event::LoggedIn { steam_id: owner, account: "synthetic".into() },
            Event::LaunchEpoch { owner, epoch },
            Event::Link(client::Link::Online),
        ] {
            assert!(w41_apply_presence(feed, state, e).is_empty());
        }
    }

    fn w41_persona(id: u64, state: model::PersonaState, game_app_id: Option<u32>) -> model::Persona {
        model::Persona {
            steam_id: id, name: "Fixture".into(), state, game_app_id,
            last_logoff: (state == model::PersonaState::Offline).then_some(50), ..Default::default()
        }
    }

    #[test]
    fn w41_initial_roster_personas_and_replay_never_notify() {
        use client::Event;
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let mut send = |event| w41_apply_presence(&mut feed, &mut state, event);
        assert!(send(Event::Personas(vec![w41_persona(9, Online, Some(10))])).is_empty());
        assert!(send(Event::Friends(vec![
            (7, Relationship::Friend), (8, Relationship::RequestRecipient),
            (9, Relationship::Friend), (10, Relationship::Friend),
        ])).is_empty());
        assert!(send(Event::Personas(vec![
            w41_persona(7, Offline, None), w41_persona(8, Offline, None),
            w41_persona(9, Online, Some(10)), w41_persona(10, Offline, None),
        ])).is_empty());
        let packet = Event::Personas(vec![
            w41_persona(7, Online, None), w41_persona(8, Online, None),
            w41_persona(9, Online, Some(10)), w41_persona(10, Online, None),
            w41_persona(10, Online, None),
        ]);
        let edges = send(packet.clone());
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].friend, edges[0].kind), (10, FriendPresenceKind::Online));
        assert!(send(packet).is_empty());
    }

    #[test]
    fn w41_only_confirmed_game_edges_and_no_replay_after_placeholder_or_name_update() {
        use client::Event;
        use model::{PersonaState::{Invisible, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let mut send = |event| w41_apply_presence(&mut feed, &mut state, event);
        assert!(send(Event::Friends(vec![(9, Relationship::Friend)])).is_empty());
        let mut a = w41_persona(9, Online, Some(10));
        assert!(send(Event::Personas(vec![a.clone()])).is_empty());
        assert!(send(Event::Personas(vec![model::Persona { steam_id: 9, ..Default::default() }])).is_empty());
        a.game_name = Some("Different display name".into());
        assert!(send(Event::Personas(vec![a.clone()])).is_empty());
        a.game_app_id = Some(11);
        let edges = send(Event::Personas(vec![a.clone()]));
        assert_eq!(edges.iter().map(|n| n.kind).collect::<Vec<_>>(), [FriendPresenceKind::InGame(11)]);
        assert!(send(Event::Personas(vec![a.clone()])).is_empty());
        a.game_app_id = None;
        assert!(send(Event::Personas(vec![a.clone()])).is_empty()); // title alone is unknown
        a.game_app_id = Some(12);
        assert!(send(Event::Personas(vec![a.clone()])).is_empty()); // ID enrichment of an unknown title
        assert!(send(Event::Personas(vec![w41_persona(9, Online, None)])).is_empty()); // game disappearance
        assert!(send(Event::Personas(vec![w41_persona(9, Invisible, Some(13))])).is_empty());
    }

    #[test]
    fn w41_reconnect_or_new_owner_retires_old_notification_and_reseeds_friends() {
        use client::Event;
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let roster = || Event::Friends(vec![(9, Relationship::Friend)]);
        let p = |status| Event::Personas(vec![w41_persona(9, status, None)]);
        w41_apply_presence(&mut feed, &mut state, roster());
        w41_apply_presence(&mut feed, &mut state, p(Offline));
        let notice = w41_apply_presence(&mut feed, &mut state, p(Online))[0];
        assert!(feed.keeps_visible(&state, notice));
        w41_apply_presence(&mut feed, &mut state, Event::Friends(vec![(9, Relationship::Blocked)]));
        assert!(!feed.keeps_visible(&state, notice));
        assert!(w41_apply_presence(&mut feed, &mut state, p(Online)).is_empty());
        w41_apply_presence(&mut feed, &mut state, roster());
        assert!(w41_apply_presence(&mut feed, &mut state, p(Online)).is_empty());
        for (owner, epoch) in [(7, 2), (8, 3)] {
            w41_apply_presence(&mut feed, &mut state, Event::Link(client::Link::Offline));
            assert!(!feed.keeps_visible(&state, notice));
            w41_log_in(&mut feed, &mut state, owner, epoch);
            assert!(w41_apply_presence(&mut feed, &mut state, p(Offline)).is_empty()); // before fresh roster
            w41_apply_presence(&mut feed, &mut state, roster());
            assert!(w41_apply_presence(&mut feed, &mut state, p(Online)).is_empty()); // initial snapshot
            assert!(!feed.keeps_visible(&state, notice));
        }
    }

    #[test]
    fn w51_friend_queue_retires_only_the_superseded_presence_edge() {
        use client::Event;
        use model::{PersonaState::{Busy, Invisible, Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let roster = Event::Friends(vec![(9, Relationship::Friend)]);
        let p = |status, app| Event::Personas(vec![w41_persona(9, status, app)]);
        w41_apply_presence(&mut feed, &mut state, roster);
        w41_apply_presence(&mut feed, &mut state, p(Offline, None));
        let first = w41_apply_presence(&mut feed, &mut state, p(Online, Some(10)));
        assert_eq!(first.len(), 2);
        let (online, game) = (first[0], first[1]);
        assert!(w41_apply_presence(&mut feed, &mut state, p(Busy, Some(10))).is_empty());
        // This named partial row has no newer logoff, so it cannot cancel either edge.
        assert!(w41_apply_presence(&mut feed, &mut state, p(Offline, None)).is_empty());
        assert!(first.iter().all(|&n| feed.keeps_visible(&state, n)));

        let second = w41_apply_presence(&mut feed, &mut state, p(Online, Some(11)));
        assert_eq!(second.len(), 1);
        assert!(!feed.keeps_visible(&state, game));
        assert!(feed.keeps_visible(&state, online) && feed.keeps_visible(&state, second[0]));
        assert!(w41_apply_presence(&mut feed, &mut state, p(Online, None)).is_empty());
        assert!(!feed.keeps_visible(&state, second[0]));
        let restarted = w41_apply_presence(&mut feed, &mut state, p(Online, Some(10)));
        assert_eq!(restarted.len(), 1);
        assert!(feed.keeps_visible(&state, restarted[0]) && !feed.keeps_visible(&state, game));

        let mut unknown = w41_persona(9, Online, None);
        unknown.game_name = Some("Unconfirmed".into());
        assert!(w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![unknown])).is_empty());
        assert!(w41_apply_presence(&mut feed, &mut state, p(Online, Some(10))).is_empty());
        assert!(!feed.keeps_visible(&state, restarted[0]) && feed.keeps_visible(&state, online));
        assert!(w41_apply_presence(&mut feed, &mut state, p(Invisible, Some(10))).is_empty());
        assert!(!feed.keeps_visible(&state, online));
    }

    #[test]
    fn w51_friend_queue_never_revives_after_same_login_reconnect_or_refriend() {
        use client::{Event, Link};
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let roster = || Event::Friends(vec![(9, Relationship::Friend)]);
        let live = || Event::Personas(vec![w41_persona(9, Online, Some(10))]);
        w41_apply_presence(&mut feed, &mut state, roster());
        w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![w41_persona(9, Offline, None)]));
        let mut old = w41_apply_presence(&mut feed, &mut state, live());
        for (next_logoff, boundary) in [
            (51, Event::Link(Link::Offline)),
            (52, Event::Friends(vec![(9, Relationship::Blocked)])),
        ] {
            assert_eq!(old.len(), 2);
            assert!(old.iter().all(|&n| feed.keeps_visible(&state, n)));
            w41_apply_presence(&mut feed, &mut state, boundary);
            assert!(old.iter().all(|&n| !feed.keeps_visible(&state, n)));
            if !state.online() {
                assert!(w41_apply_presence(&mut feed, &mut state, live()).is_empty());
                w41_apply_presence(&mut feed, &mut state, Event::Link(Link::Online));
            }
            w41_apply_presence(&mut feed, &mut state, roster());
            assert!(w41_apply_presence(&mut feed, &mut state, live()).is_empty());
            assert!(old.iter().all(|&n| !feed.keeps_visible(&state, n)));
            let new_cycle = model::Persona {
                last_logoff: Some(next_logoff),
                ..w41_persona(9, Offline, None)
            };
            w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![new_cycle]));
            let next = w41_apply_presence(&mut feed, &mut state, live());
            assert_eq!(next.len(), 2);
            assert!(next.iter().all(|&n| feed.keeps_visible(&state, n)));
            assert!(old.iter().all(|&n| !feed.keeps_visible(&state, n)));
            old = next;
        }
    }

    #[test]
    fn w52_same_owner_rejoin_never_arms_a_replayed_friend_logoff() {
        use client::{Event, Link};
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        let roster = || Event::Friends(vec![(9, Relationship::Friend)]);
        let offline = |stamp| Event::Personas(vec![model::Persona {
            last_logoff: Some(stamp), ..w41_persona(9, Offline, None)
        }]);
        let online = || Event::Personas(vec![w41_persona(9, Online, None)]);
        w41_log_in(&mut feed, &mut state, 7, 1);
        w41_apply_presence(&mut feed, &mut state, roster());
        assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
        let first = w41_apply_presence(&mut feed, &mut state, online());
        assert_eq!(first.len(), 1);
        for epoch in 2..=4 {
            w41_apply_presence(&mut feed, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 0 }));
            assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
            assert!(w41_apply_presence(&mut feed, &mut state, online()).is_empty());
            w41_log_in(&mut feed, &mut state, 7, epoch);
            w41_apply_presence(&mut feed, &mut state, roster());
            assert!(w41_apply_presence(&mut feed, &mut state, offline(49)).is_empty());
            assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
            assert!(w41_apply_presence(&mut feed, &mut state, online()).is_empty());
            assert!(!feed.keeps_visible(&state, first[0]));
        }
        assert!(w41_apply_presence(&mut feed, &mut state, offline(51)).is_empty());
        assert_eq!(w41_apply_presence(&mut feed, &mut state, online()).len(), 1);
        w41_log_in(&mut feed, &mut state, 8, 5);
        w41_apply_presence(&mut feed, &mut state, roster());
        assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
        assert_eq!(w41_apply_presence(&mut feed, &mut state, online()).len(), 1);
    }

    #[test]
    fn w52_friend_online_hidden_in_game_cannot_replay_after_account_return() {
        use client::Event;
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        let mut policy = NotificationPolicy { auto_dnd_in_game: true, ..Default::default() };
        assert!(policy.toggle_cell(NotificationCategory::FriendOnline, PresentationChannel::Sound));
        let roster = || Event::Friends(vec![(9, Relationship::Friend)]);
        let offline = |logoff| Event::Personas(vec![model::Persona {
            last_logoff: Some(logoff), ..w41_persona(9, Offline, None)
        }]);
        let online = || Event::Personas(vec![w41_persona(9, Online, None)]);
        for (owner, epoch) in [(7, 1), (8, 2)] {
            w41_log_in(&mut feed, &mut state, owner, epoch);
            w41_apply_presence(&mut feed, &mut state, roster());
            assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
            let edge = w41_apply_presence(&mut feed, &mut state, online());
            assert_eq!(edge.len(), 1, "other accounts do not share receipt identity");
            assert!(!policy.allows_category(edge[0].kind.category(), true));
            assert!(!policy.allows_sound(edge[0].kind.category(), true));
        }
        policy.set_popup_schedule(PopupSchedule::Always);
        w41_log_in(&mut feed, &mut state, 7, 3);
        w41_apply_presence(&mut feed, &mut state, roster());
        assert!(w41_apply_presence(&mut feed, &mut state, offline(50)).is_empty());
        assert!(w41_apply_presence(&mut feed, &mut state, online()).is_empty());
        assert!(w41_apply_presence(&mut feed, &mut state, offline(51)).is_empty());
        let next = w41_apply_presence(&mut feed, &mut state, online());
        assert_eq!(next.len(), 1);
        assert!(policy.allows_category(next[0].kind.category(), true));
        assert!(policy.allows_sound(next[0].kind.category(), true));
    }


    #[test]
    fn m56t_mixed_presence_edges_and_quiet_categories_preserve_independent_choices() {
        use client::Event;
        use model::{PersonaState::{Offline, Online}, Relationship};
        use NotificationCategory::*;
        use PresentationChannel::*;

        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let roster = Event::Friends(vec![(9, Relationship::Friend), (10, Relationship::Friend)]);
        assert!(w41_apply_presence(&mut feed, &mut state, roster).is_empty());

        let first_app = AppNotificationKey::new(7, 31).unwrap();
        let second_app = AppNotificationKey::new(7, 32).unwrap();
        let mut policy = NotificationPolicy::default();
        assert!(policy.toggle_cell(DownloadComplete, Popup));
        assert!(policy.toggle_cell(FriendOnline, Sound));
        policy.app_rules.entry(first_app.storage_key()).or_default().insert(
            AchievementUnlocked, AppCategoryOverride { show_toast: Some(false), ..Default::default() },
        );
        policy.app_rules.entry(first_app.storage_key()).or_default().insert(
            RecordingSaved, AppCategoryOverride { show_in_game: Some(false), ..Default::default() },
        );
        let stored = policy.clone();
        let channels = |p: &NotificationPolicy, kind, key| {
            (p.allows_category_for(kind, true, key), p.allows_sound_for(kind, true, key))
        };
        let expected = |p: &NotificationPolicy| {
            assert_eq!(channels(p, AchievementUnlocked, Some(first_app)), (false, true));
            assert_eq!(channels(p, AchievementUnlocked, Some(second_app)), (true, true));
            assert_eq!(channels(p, DownloadComplete, None), (false, true));
            assert_eq!(channels(p, RecordingSaved, Some(first_app)), (false, false));
            assert_eq!(channels(p, RecordingSaved, Some(second_app)), (true, true));
            assert_eq!(channels(p, FriendOnline, None), (true, true));
            assert_eq!(channels(p, FriendInGame, Some(first_app)), (true, false));
        };
        expected(&policy);

        // Consume two different friends' offline-to-online cycles under DND.
        // Equal logoff stamps and the same app must not share receipt identity.
        policy.set_popup_schedule(PopupSchedule::Never);
        let a_off = Event::Personas(vec![w41_persona(9, Offline, None)]);
        assert!(w41_apply_presence(&mut feed, &mut state, a_off).is_empty());
        let a_live = w41_persona(9, Online, Some(31));
        let a = w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![a_live.clone(), a_live.clone()]));
        assert_eq!(a.len(), 2);
        assert!(w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![w41_persona(10, Offline, None)])).is_empty());
        let b_live = w41_persona(10, Online, Some(31));
        let b = w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![b_live.clone(), b_live.clone()]));
        assert_eq!(b.len(), 2);
        for (notices, friend) in [(&a, 9), (&b, 10)] {
            assert_eq!(notices.iter().map(|n| (n.friend, n.kind)).collect::<Vec<_>>(),
                [(friend, FriendPresenceKind::Online), (friend, FriendPresenceKind::InGame(31))]);
            assert!(notices.iter().all(|n| channels(&policy, n.kind.category(), Some(first_app)) == (false, false)));
        }
        assert_eq!(channels(&policy, AchievementUnlocked, Some(second_app)), (false, false));
        assert_eq!(channels(&policy, DownloadComplete, None), (false, false));
        assert_eq!(channels(&policy, RecordingSaved, Some(first_app)), (false, false));
        assert_eq!(channels(&policy, RecordingSaved, Some(second_app)), (true, false));

        // Resuming presentation never reissues the same accepted feed event;
        // all user channel choices, including intentional mutes, survive.
        policy.set_popup_schedule(PopupSchedule::Always);
        assert_eq!(policy, stored);
        expected(&policy);
        assert!(w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![a_live.clone(), b_live.clone()])).is_empty());

        // Only a new, confirmed edge may consume a new presentation slot.
        let a_new = w41_persona(9, Online, Some(32));
        let next = w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![a_new.clone(), b_live.clone(), a_new]));
        assert_eq!(next.len(), 1);
        assert_eq!((next[0].friend, next[0].kind), (9, FriendPresenceKind::InGame(32)));
        assert!(!feed.keeps_visible(&state, a[1]));
        assert!(feed.keeps_visible(&state, next[0]));
        assert!(feed.keeps_visible(&state, a[0]));
        assert!(b.iter().all(|&n| feed.keeps_visible(&state, n)));

        // A same-stamp stale logoff cannot retire the other still-live cards.
        assert!(w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![w41_persona(10, Offline, None)])).is_empty());
        assert!(b.iter().all(|&n| feed.keeps_visible(&state, n)));
        let new_offline = model::Persona { last_logoff: Some(51), ..w41_persona(9, Offline, None) };
        assert!(w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![new_offline])).is_empty());
        assert!(!feed.keeps_visible(&state, a[0]));
        assert!(!feed.keeps_visible(&state, next[0]));
        assert!(b.iter().all(|&n| feed.keeps_visible(&state, n)));
        let fresh = w41_apply_presence(&mut feed, &mut state, Event::Personas(vec![a_live, b_live]));
        assert_eq!(fresh.len(), 2);
        assert!(fresh.iter().all(|&n| n.friend == 9 && feed.keeps_visible(&state, n)));
        assert!(!feed.keeps_visible(&state, a[0]));
        assert!(!feed.keeps_visible(&state, a[1]));
    }

    #[test]
    fn w41_named_partial_and_old_logoff_do_not_create_false_online_edges() {
        use client::Event;
        use model::{PersonaState::{Offline, Online}, Relationship};
        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        w41_log_in(&mut feed, &mut state, 7, 1);
        let mut send = |event| w41_apply_presence(&mut feed, &mut state, event);
        assert!(send(Event::Friends(vec![(9, Relationship::Friend)])).is_empty());

        let mut live = w41_persona(9, Online, None);
        live.last_logoff = Some(45);
        let mut named_partial = w41_persona(9, Offline, None);
        named_partial.last_logoff = None;
        assert!(send(Event::Personas(vec![named_partial.clone()])).is_empty());
        assert!(send(Event::Personas(vec![live.clone()])).is_empty()); // first real online snapshot
        assert!(send(Event::Personas(vec![named_partial])).is_empty());
        assert!(send(Event::Personas(vec![live.clone()])).is_empty());

        let mut older = w41_persona(9, Offline, None);
        older.last_logoff = Some(45);
        assert!(send(Event::Personas(vec![older.clone()])).is_empty());
        assert!(send(Event::Personas(vec![live.clone()])).is_empty());
        older.last_logoff = Some(60);
        assert!(send(Event::Personas(vec![older])).is_empty());
        live.last_logoff = Some(60);
        let edges = send(Event::Personas(vec![live]));
        assert_eq!(edges.iter().map(|n| n.kind).collect::<Vec<_>>(), [FriendPresenceKind::Online]);
    }

    fn fixture_observation(path: &Path) -> PolicyObservation {
        let revision = read_optional_revision(path).unwrap();
        let (_,policy) = canonical_from_revision(revision.as_deref()).unwrap();
        PolicyObservation { path: path.to_owned(), revision, generation: None, edit_witnesses: None, policy }
    }

    #[test]
    fn w18_notification_transaction_merges_other_cells_and_unknown_fields() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let mut raw = serde_json::to_value(NotificationPolicy::default()).unwrap();
        raw["opaque"] = serde_json::json!({"future":17});
        raw["rules"]["ChatMessage"]["future_cell"] = serde_json::json!("retained");
        std::fs::write(&path,serde_json::to_vec(&raw).unwrap()).unwrap();
        let shown = fixture_observation(&path);
        // A separate editor changes another attribute of the same category.
        raw["rules"]["ChatMessage"]["play_sound"] = false.into();
        raw["corner"] = serde_json::json!("TopLeft");
        std::fs::write(&path,serde_json::to_vec(&raw).unwrap()).unwrap();
        let saved = transact_policy(&path,&shown,PolicyEdit::Cell(ChatMessage,Popup,false),
            |p,s|std::fs::write(p,s)).unwrap();
        assert_eq!(saved.corner,ToastCorner::TopLeft);
        assert_eq!(saved.cell_value(ChatMessage,Popup),Some(false));
        assert_eq!(saved.cell_value(ChatMessage,Sound),Some(false));
        let bytes = std::fs::read(&path).unwrap();
        let after:serde_json::Value=serde_json::from_slice(&bytes).unwrap();
        assert_eq!(after["opaque"],raw["opaque"]);
        assert_eq!(after["rules"]["ChatMessage"]["future_cell"],raw["rules"]["ChatMessage"]["future_cell"]);
        // Same rendered target, but it already changed; do not overwrite it.
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::Cell(ChatMessage,Popup,false),
            |_,_|panic!("stale target wrote")),Err(PolicyWriteError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
    }

    #[test]
    fn w52_notification_policy_keeps_future_events_and_all_four_known_delivery_choices() {
        use NotificationCategory::{FriendOnline, RecordingSaved, SystemUpdate};
        use PresentationChannel::{Popup, Sound, WhilePlaying};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let app = AppNotificationKey::new(7, 42).unwrap();
        let app_name = app.storage_key();
        let mut raw = serde_json::to_value(NotificationPolicy::default()).unwrap();
        raw["rules"]["FutureNotificationKind"] = serde_json::json!({"opaque": [true, 5]});
        raw["app_rules"] = serde_json::json!({
            (app_name.clone()): {"FutureAppEvent": {"keep": "newer-client"}}
        });
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let mut cache = LivePolicyCache::default();
        cache.refresh(&path);
        assert!(matches!(cache.observation().1, PolicyReadState::Saved));

        let mut save = |edit| {
            let receipt = cache.observation().2.expect("the known rows still have a receipt");
            transact_policy_with_cache(&path, &receipt, edit, |p, json| std::fs::write(p, json), Some(&mut cache))
        };
        for (popup, sound) in [(false, false), (false, true), (true, true), (true, false)] {
            save(PolicyEdit::Cell(FriendOnline, Popup, popup)).unwrap();
            let reloaded = save(PolicyEdit::Cell(FriendOnline, Sound, sound)).unwrap();
            assert_eq!((reloaded.allows_category(FriendOnline, false), reloaded.allows_sound(FriendOnline, false)), (popup, sound));
            assert_eq!(decode_policy_revision(&std::fs::read(&path).unwrap()).unwrap(), reloaded);
            assert_eq!(reloaded.cell_value(FriendOnline, WhilePlaying), Some(true));
        }

        save(PolicyEdit::Cell(FriendOnline, Sound, true)).unwrap();
        let quiet = save(PolicyEdit::Schedule(PopupSchedule::OutsideGames)).unwrap();
        assert!(quiet.allows_category(FriendOnline, false));
        assert!(quiet.allows_sound(FriendOnline, false));
        assert!(!quiet.allows_category(FriendOnline, true));
        assert!(!quiet.allows_sound(FriendOnline, true));
        assert_eq!(quiet.cell_value(FriendOnline, Popup), Some(true));
        assert_eq!(quiet.cell_value(FriendOnline, Sound), Some(true));
        assert_eq!(save(PolicyEdit::Cell(SystemUpdate, Popup, true)), Err(PolicyWriteError::Invalid));

        let scoped = save(PolicyEdit::AppCell(app, RecordingSaved, Popup, Some(false))).unwrap();
        assert_eq!(scoped.app_cell_value(app, RecordingSaved, Popup), Some(false));
        let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["rules"]["FutureNotificationKind"], raw["rules"]["FutureNotificationKind"]);
        assert_eq!(after["app_rules"][app_name.as_str()]["FutureAppEvent"],
            raw["app_rules"][app_name.as_str()]["FutureAppEvent"]);

        let mut malformed = after;
        malformed["rules"]["FriendOnline"]["play_sound"] = serde_json::json!("not a boolean");
        assert_eq!(decode_policy_revision(&serde_json::to_vec(&malformed).unwrap()).unwrap_err().kind(),
            io::ErrorKind::InvalidData);
    }

    #[test]
    fn w52_warm_notification_reads_copy_only_requested_snapshot_and_never_create() {
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("not-created");
        let path = absent.join(NOTIF_RULES_FILENAME);
        let now = Instant::now();
        let mut cache = LivePolicyCache::default();
        let first = cache.read_at(&path, now, LivePolicyCache::presentation_policy);
        assert_eq!(first, NotificationPolicy::default());
        assert!(cache.read == PolicyReadState::FirstUse);
        assert_eq!(cache.refreshes, 1);
        cache.policy_copies.set(0);
        for tick in 0..120 {
            let at = now + Duration::from_millis(tick);
            let before = cache.policy_copies.get();
            assert_eq!(cache.read_at(&path, at, LivePolicyCache::presentation_corner), first.corner);
            assert_eq!(cache.policy_copies.get(), before);
            assert_eq!(cache.read_at(&path, at, LivePolicyCache::presentation_policy), first);
            assert_eq!(cache.policy_copies.get(), before + 1);
        }
        assert_eq!(cache.refreshes, 1, "warm reads must not poll disk");
        assert_eq!(cache.policy_copies.get(), 120, "only the requested full snapshots copy");
        let (policy, state) = cache.read_at(&path, now, |c| (c.presentation_policy(), c.read));
        assert_eq!(policy, first);
        assert!(state == PolicyReadState::FirstUse);
        assert_eq!(cache.policy_copies.get(), 121, "readback needs one snapshot");
        let (policy, state, receipt) = cache.read_at(&path, now, LivePolicyCache::observation);
        assert_eq!(policy, first);
        assert!(state == PolicyReadState::FirstUse);
        let receipt = receipt.expect("verified first-use observation");
        assert_eq!(receipt.policy, first);
        assert!(receipt.revision.is_none());
        assert_eq!(cache.policy_copies.get(), 123, "observation needs public and receipt snapshots only");
        assert_eq!(cache.refreshes, 1);
        assert!(!absent.exists(), "read-only path must not create a config directory");

        // A different path must retire the old profile even within the poll.
        let other = dir.path().join("other.json");
        let saved = NotificationPolicy { corner: ToastCorner::BottomLeft, hide_chat_previews: true,
            ..Default::default() };
        std::fs::write(&other, serde_json::to_vec(&saved).unwrap()).unwrap();
        let at = now + Duration::from_millis(120);
        assert_eq!(cache.read_at(&other, at, LivePolicyCache::presentation_policy), saved);
        assert_eq!(cache.refreshes, 2);
        let external = NotificationPolicy { corner: ToastCorner::BottomRight, ..saved.clone() };
        std::fs::write(&other, serde_json::to_vec(&external).unwrap()).unwrap();
        assert_eq!(cache.read_at(&other, at + Duration::from_millis(1), LivePolicyCache::presentation_policy), saved);
        let poll = at + LIVE_POLICY_POLL_INTERVAL;
        assert_eq!(cache.read_at(&other, poll, LivePolicyCache::presentation_policy), external);
        assert_eq!(cache.refreshes, 3);
        std::fs::write(&other, b"{").unwrap();
        let fault = poll + LIVE_POLICY_POLL_INTERVAL;
        let (effective, state, receipt) = cache.read_at(&other, fault, LivePolicyCache::observation);
        assert!(state == PolicyReadState::Invalid && receipt.is_none());
        assert!(effective.hide_chat_previews && effective.do_not_disturb);
        assert_eq!(effective.corner, external.corner);
        assert_eq!(cache.policy, external);
        let before = cache.policy_copies.get();
        assert_eq!(cache.read_at(&other, fault, LivePolicyCache::presentation_corner), effective.corner);
        assert_eq!(cache.policy_copies.get(), before, "corner projection must not copy even on a fault");
        assert_eq!(cache.refreshes, 4);
        assert!(!absent.exists());
    }

    #[test]
    fn w52_verified_edit_reaches_warm_dispatch_before_the_next_poll() {
        use NotificationCategory::*;
        use PresentationChannel::Sound;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let mut cache = LivePolicyCache::default();
        cache.get(&path);
        for category in [FriendOnline, FriendInGame] {
            let shown = cache.observation().2.unwrap();
            transact_policy_with_cache(&path, &shown, PolicyEdit::Cell(category, Sound, true),
                |p, json| std::fs::write(p, json), Some(&mut cache)).unwrap();
        }
        let events = [AchievementUnlocked, DownloadComplete, FriendOnline, FriendInGame, ScreenshotSaved];
        for edit in [PolicyEdit::ChatPreviewPrivacy(true), PolicyEdit::MasterSound(false),
            PolicyEdit::MasterSound(true), PolicyEdit::Schedule(PopupSchedule::OutsideGames)] {
            let shown = cache.observation().2.unwrap();
            let saved = transact_policy_with_cache(&path, &shown, edit,
                |p, json| std::fs::write(p, json), Some(&mut cache)).unwrap();
            // The warm dispatcher must see the verified edit without a disk
            // refresh that could hide a stale cache.
            let at = cache.last_check;
            let refreshes = cache.refreshes;
            assert_eq!(cache.read_at(&path, at, LivePolicyCache::presentation_policy), saved);
            assert_eq!(cache.refreshes, refreshes);
            // Observation consumes the in-memory dispatcher projection, not an
            // explicit refresh that could mask a stale cache.
            let (live, _, receipt) = cache.observation();
            assert_eq!(live, saved);
            assert_eq!(receipt.unwrap().revision.unwrap(), read_policy_revision(&path).unwrap());
            assert!(live.hide_chat_previews);
            for playing in [false, true] {
                for category in events {
                    assert_eq!(live.allows_sound(category, playing),
                        live.play_popup_sounds && !live.effective_dnd(playing));
                    assert_eq!(live.allows_category(category, playing),
                        category == ScreenshotSaved || !live.effective_dnd(playing));
                }
            }
        }
    }


    #[test]
    fn w52_room_policy_migrates_only_legacy_visual_values_and_missing_sound() {
        use NotificationCategory::{ChatMessage, ChatRoomMessage};
        use PresentationChannel::{Popup, Sound, WhilePlaying};
        let mut raw = serde_json::json!({
            "rules": {
                "ChatMessage": {"show_toast": false, "play_sound": true, "show_in_game": false},
                "FutureCategory": {"unknown": true}
            }
        });
        let first = project_known_policy(&raw).unwrap();
        assert!(!first.rules.contains_key(&ChatRoomMessage));
        assert_eq!([Popup, Sound, WhilePlaying].map(|c| first.cell_value(ChatRoomMessage, c)),
            [Some(false), Some(false), Some(false)]);
        assert_eq!(first.cell_value(ChatMessage, Sound), Some(true));
        let direct = edit_latest(&mut raw, &first, &first, PolicyEdit::Cell(ChatMessage, Popup, true)).unwrap();
        assert_eq!(direct.cell_value(ChatMessage, Popup), Some(true));
        assert_eq!(direct.cell_value(ChatRoomMessage, Popup), Some(false));
        assert_eq!(raw["rules"]["ChatRoomMessage"]["show_in_game"], false);
        assert_eq!(raw["rules"]["FutureCategory"]["unknown"], true);
        let room = edit_latest(&mut raw, &direct, &direct, PolicyEdit::Cell(ChatRoomMessage, Sound, true)).unwrap();
        let bytes = serde_json::to_vec(&raw).unwrap();
        assert_eq!(decode_policy_revision(&bytes).unwrap(), room);
        assert_eq!(room.cell_value(ChatRoomMessage, Popup), Some(false));
        assert_eq!(room.cell_value(ChatRoomMessage, Sound), Some(true));
        assert_eq!(room.rule_for(ChatMessage), direct.rule_for(ChatMessage));
        raw["rules"]["ChatRoomMessage"].as_object_mut().unwrap().remove("play_sound");
        assert_eq!(project_known_policy(&raw).unwrap().cell_value(ChatRoomMessage, Sound), Some(false));
        assert!(raw["rules"]["ChatRoomMessage"].get("play_sound").is_none());
        raw["rules"]["ChatRoomMessage"]["play_sound"] = "not a boolean".into();
        assert_eq!(project_known_policy(&raw), Err(PolicyWriteError::Invalid));
    }

    #[test]
    fn w52_room_policy_transaction_keeps_cells_independent_and_rejects_conflicts() {
        use NotificationCategory::{ChatMessage, ChatRoomMessage};
        use PresentationChannel::{Popup, Sound};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rules.json");
        std::fs::write(&path, br#"{"rules":{"ChatMessage":{"show_toast":true,"play_sound":false,"show_in_game":true}}}"#).unwrap();
        let mut cache = LivePolicyCache::default();
        cache.get(&path);
        let rendered = cache.observation().2.unwrap();
        let write = |p: &Path, json: &str| std::fs::write(p, json);
        transact_policy_with_cache(&path, &rendered, PolicyEdit::Cell(ChatMessage, Popup, false),
            write, Some(&mut cache)).unwrap();
        // Same rendered room popup is still current when the DM choice is committed.
        let rooms = transact_policy_with_cache(&path, &rendered, PolicyEdit::Cell(ChatRoomMessage, Popup, false),
            write, Some(&mut cache)).unwrap();
        assert_eq!(rooms.cell_value(ChatMessage, Popup), Some(false));
        assert_eq!(rooms.cell_value(ChatRoomMessage, Popup), Some(false));
        let stale = cache.observation().2.unwrap();
        for on in [true, false] {
            let shown = cache.observation().2.unwrap();
            transact_policy_with_cache(&path, &shown, PolicyEdit::Cell(ChatRoomMessage, Popup, on),
                write, Some(&mut cache)).unwrap();
        }
        assert_eq!(transact_policy_with_cache(&path, &stale, PolicyEdit::Cell(ChatRoomMessage, Popup, true),
            |_, _| panic!("room popup ABA must not write"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
        let next = transact_policy_with_cache(&path, &stale, PolicyEdit::Cell(ChatRoomMessage, Sound, true),
            write, Some(&mut cache)).unwrap();
        assert_eq!(next.cell_value(ChatRoomMessage, Sound), Some(true));
        assert_eq!(next.cell_value(ChatMessage, Sound), Some(false));
        assert_eq!(next.cell_value(ChatRoomMessage, Popup), Some(false));
        assert_eq!(decode_policy_revision(&std::fs::read(&path).unwrap()).unwrap(), next);
        let other = temp.path().join("other-profile.json");
        assert_eq!(transact_policy_with_cache(&other, &rendered, PolicyEdit::Cell(ChatRoomMessage, Sound, true),
            |_, _| panic!("different profile must not write"), Some(&mut cache)), Err(PolicyWriteError::ScopeChanged));
    }

    #[test]
    fn w52_notification_cell_witnesses_retire_aba_without_aliasing_unrelated_columns() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let mut cache = LivePolicyCache::default();
        cache.get(&path);
        let shown = cache.observation().2.unwrap();
        // One independent schedule edit does not invalidate a popup row.
        let write = |p: &Path, json: &str| std::fs::write(p, json);
        transact_policy_with_cache(&path, &shown, PolicyEdit::Schedule(PopupSchedule::OutsideGames),
            write, Some(&mut cache)).unwrap();
        for value in [false, true] {
            let current = cache.observation().2.unwrap();
            transact_policy_with_cache(&path, &current, PolicyEdit::MasterSound(value),
                write, Some(&mut cache)).unwrap();
        }
        assert_eq!(transact_policy_with_cache(&path, &shown, PolicyEdit::Cell(ChatMessage, Sound, false),
            |_, _| panic!("pre-mute sound action wrote"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
        transact_policy_with_cache(&path, &shown, PolicyEdit::Cell(ChatMessage, Popup, false),
            write, Some(&mut cache)).unwrap();
        let stale = cache.observation().2.unwrap();
        for value in [true, false] {
            let current = cache.observation().2.unwrap();
            transact_policy_with_cache(&path, &current, PolicyEdit::Cell(ChatMessage, Popup, value),
                write, Some(&mut cache)).unwrap();
        }
        assert_eq!(transact_policy_with_cache(&path, &stale, PolicyEdit::Cell(ChatMessage, Popup, true),
            |_, _| panic!("old popup action wrote after ABA"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
        let next = transact_policy_with_cache(&path, &stale, PolicyEdit::Cell(ChatMessage, Sound, false),
            write, Some(&mut cache)).unwrap();
        assert_eq!(next.cell_value(ChatMessage, Popup), Some(false));
        assert_eq!(next.cell_value(ChatMessage, Sound), Some(false));
        // A real observed read fault and recovery retire every old target,
        // even when the last valid bytes are restored unchanged.
        let before = cache.observation().2.unwrap();
        let bytes = read_policy_revision(&path).unwrap();
        std::fs::write(&path, b"invalid json").unwrap();
        cache.refresh(&path);
        assert!(cache.observation().2.is_none());
        std::fs::write(&path, &bytes).unwrap();
        cache.refresh(&path);
        assert_eq!(transact_policy_with_cache(&path, &before, PolicyEdit::Corner(ToastCorner::TopLeft),
            |_, _| panic!("pre-fault action wrote"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
        assert_eq!(read_policy_revision(&path).unwrap(), bytes);
    }

    #[test]
    fn w52_folded_row_cannot_overwrite_a_new_choice_after_byte_identical_round_trip() {
        use PresentationChannel::Popup;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let initial = serde_json::to_value(NotificationPolicy::default()).unwrap();
        let bytes = serde_json::to_vec_pretty(&initial).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let mut cache = LivePolicyCache::default();
        cache.get(&path);
        let old = cache.observation().2.unwrap();
        for on in [false, true] {
            let shown = cache.observation().2.unwrap();
            let saved = transact_policy_with_cache(&path, &shown, PolicyEdit::ControllerConnectionCell(Popup, on),
                |p, json| std::fs::write(p, json), Some(&mut cache)).unwrap();
            assert_eq!(saved.controller_connection_cell(Popup), [on; 2]);
        }
        assert_eq!(read_policy_revision(&path).unwrap(), bytes);
        assert_eq!(transact_policy_with_cache(&path, &old, PolicyEdit::ControllerConnectionCell(Popup, false),
            |_, _| panic!("retired folded action wrote"), Some(&mut cache)), Err(PolicyWriteError::Conflict));
        assert_eq!(cache.observation().0.controller_connection_cell(Popup), [true; 2]);
    }

    #[test]
    fn w52_controller_connection_cell_publishes_one_column_once() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let mut original = NotificationPolicy::default();
        original.play_popup_sounds = true;
        assert!(original.toggle_cell(ControllerConnected, Popup));
        assert!(original.toggle_cell(ControllerDisconnected, Sound));
        let mut raw = serde_json::to_value(&original).unwrap();
        raw["rules"]["ControllerConnected"]["future"] = "preserve".into();
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let shown = fixture_observation(&path);
        assert_eq!(shown.policy.controller_connection_cell(Popup), [false, true]);
        assert_eq!(shown.policy.controller_connection_cell(Sound), [false, true]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut calls = 0;
        let saved = transact_policy(&path, &shown, PolicyEdit::ControllerConnectionCell(Popup, true), |p,json| {
            calls += 1;
            let projected: NotificationPolicy = serde_json::from_str(json).unwrap();
            assert_eq!(projected.controller_connection_cell(Popup), [true, true]);
            assert_eq!(projected.controller_connection_cell(Sound), [false, true]);
            assert_eq!(projected.controller_connection_cell(WhilePlaying), original.controller_connection_cell(WhilePlaying));
            std::fs::write(p,json)
        }).unwrap();
        assert_eq!(calls, 1);
        assert_eq!(saved.rule_for(ControllerLowBattery), original.rule_for(ControllerLowBattery));
        assert_eq!(saved.controller_connection_cell(Popup), [true, true]);
        let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["rules"]["ControllerConnected"]["future"], "preserve");
        let fresh = fixture_observation(&path);
        let off = transact_policy(&path, &fresh, PolicyEdit::ControllerConnectionCell(Popup, false),
            |p,json| std::fs::write(p,json)).unwrap();
        assert_eq!(off.controller_connection_cell(Popup), [false, false]);
    }

    #[test]
    fn w52_controller_connection_cell_refuses_stale_scope_and_failed_write() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.json");
        let other = dir.path().join("other.json");
        let mut original = NotificationPolicy::default();
        original.play_popup_sounds = true;
        assert!(original.toggle_cell(ControllerConnected, Popup));
        std::fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        let shown = fixture_observation(&path);
        let bytes = std::fs::read(&path).unwrap();
        let edit = PolicyEdit::ControllerConnectionCell(Popup, true);
        assert_eq!(transact_policy(&other, &shown, edit, |_,_| panic!("wrong scope wrote")),
            Err(PolicyWriteError::ScopeChanged));
        assert_eq!(transact_policy(&path, &shown, edit, |_,_| Err(io::ErrorKind::PermissionDenied.into())),
            Err(PolicyWriteError::Failed));
        assert_eq!(transact_policy(&path, &shown, edit, |_,_| Ok(())), Err(PolicyWriteError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // Different bytes, including an unrelated edit, require a new observation.
        original.corner = ToastCorner::TopLeft;
        std::fs::write(&path, serde_json::to_vec_pretty(&original).unwrap()).unwrap();
        assert_eq!(transact_policy(&path, &shown, edit, |_,_| panic!("stale revision wrote")),
            Err(PolicyWriteError::Conflict));
        assert_eq!(fixture_observation(&path).policy.controller_connection_cell(Popup), [false, true]);
        original.play_popup_sounds = false;
        std::fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        let muted = fixture_observation(&path);
        assert_eq!(transact_policy(&path, &muted, PolicyEdit::ControllerConnectionCell(Sound, true),
            |_,_| panic!("blocked sound wrote")), Err(PolicyWriteError::Conflict));
    }

    #[test]
    fn w18_notification_transaction_sound_gate_and_profile_switch_fail_closed() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("profile-a.json");
        let other=dir.path().join("profile-b.json");
        let shown=fixture_observation(&path);
        assert_eq!(transact_policy(&other,&shown,PolicyEdit::MasterSound(false),
            |_,_|panic!("wrong path wrote")),Err(PolicyWriteError::ScopeChanged));
        let first=transact_policy(&path,&shown,PolicyEdit::MasterSound(false),
            |p,s|std::fs::write(p,s)).unwrap();
        assert!(!first.play_popup_sounds);
        assert_eq!(first.cell_value(ChatMessage,Sound),Some(true));
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::Cell(ChatMessage,Sound,false),
            |_,_|panic!("muted sound cell wrote")),Err(PolicyWriteError::Conflict));
        // An independent target can still merge a first-use observation.
        let second=transact_policy(&path,&shown,PolicyEdit::Corner(ToastCorner::TopLeft),
            |p,s|std::fs::write(p,s)).unwrap();
        assert!(!second.play_popup_sounds);
        assert_eq!(second.corner,ToastCorner::TopLeft);
    }

    #[test]
    fn w18_notification_transaction_corruption_refusal_and_readback_mismatch_never_commit() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("rules.json");
        std::fs::write(&path,serde_json::to_vec(&NotificationPolicy::default()).unwrap()).unwrap();
        let shown=fixture_observation(&path);
        let original=std::fs::read(&path).unwrap();
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::MasterSound(false),
            |_,_|Err(io::ErrorKind::PermissionDenied.into())),Err(PolicyWriteError::Failed));
        assert_eq!(std::fs::read(&path).unwrap(),original);
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::MasterSound(false),
            |_,_|Ok(())),Err(PolicyWriteError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(),original);
        std::fs::write(&path,b"{bad json").unwrap();
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::MasterSound(false),
            |_,_|panic!("corrupt source wrote")),Err(PolicyWriteError::Invalid));
        assert_eq!(std::fs::read(&path).unwrap(),b"{bad json".to_vec());
    }

    #[test]
    fn w36_chat_preview_policy_edit_is_independent_and_cas_readback_preserves_old_value() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.json");
        let mut original = NotificationPolicy::default();
        assert!(original.toggle_cell(ChatMessage, Popup));
        assert!(original.toggle_cell(DownloadComplete, Sound));
        let mut raw = serde_json::to_value(&original).unwrap();
        raw["future_privacy_field"] = serde_json::json!(17);
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let shown = fixture_observation(&path);
        let stored = transact_policy(&path, &shown, PolicyEdit::ChatPreviewPrivacy(true),
            |p,s| std::fs::write(p,s)).unwrap();
        assert!(stored.hide_chat_previews);
        assert_eq!(stored.rules, original.rules);
        assert_eq!(stored.play_popup_sounds, original.play_popup_sounds);
        assert_eq!(stored.corner, original.corner);
        assert!(!stored.allows_category(ChatMessage, false));
        assert!(stored.allows_sound(ChatMessage, false));
        let bytes = std::fs::read(&path).unwrap();
        let after: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(after["future_privacy_field"], raw["future_privacy_field"]);
        assert_eq!(transact_policy(&path, &shown, PolicyEdit::ChatPreviewPrivacy(false),
            |_,_| panic!("stale preview edited")), Err(PolicyWriteError::Conflict));
        let fresh = fixture_observation(&path);
        assert_eq!(transact_policy(&path, &fresh, PolicyEdit::ChatPreviewPrivacy(false),
            |_,_| Err(io::ErrorKind::PermissionDenied.into())), Err(PolicyWriteError::Failed));
        assert_eq!(transact_policy(&path, &fresh, PolicyEdit::ChatPreviewPrivacy(false),
            |_,_| Ok(())), Err(PolicyWriteError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let restored = transact_policy(&path, &fresh, PolicyEdit::ChatPreviewPrivacy(false),
            |p,s| std::fs::write(p,s)).unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn w36_failed_revision_protects_actual_presentation_without_rewriting_old_preferences() {
        use NotificationCategory::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let mut cache = LivePolicyCache::default();
        let original = NotificationPolicy { corner: ToastCorner::TopLeft, ..Default::default() };
        let bytes = serde_json::to_vec(&original).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(cache.refresh(&path), original);
        assert_eq!(cache.presentation_policy(), original);
        assert!(cache.presentation_policy().allows_category(ChatMessage, false));
        assert!(cache.presentation_policy().allows_sound(ChatMessage, false));
        for invalid in [Some(b"{".as_slice()), Some(b"[]".as_slice()), None] {
            if let Some(bytes) = invalid {
                std::fs::write(&path, bytes).unwrap();
            } else {
                // Missing after a known-good revision is not first use.
                std::fs::remove_file(&path).unwrap();
            }
            assert_eq!(cache.refresh(&path), original, "retained preference baseline");
            let effective = cache.presentation_policy();
            assert!(effective.hide_chat_previews && effective.do_not_disturb);
            assert!(!effective.allows_category(ChatMessage, false));
            assert!(!effective.allows_sound(ChatMessage, false));
            assert!(effective.allows_category(LowBattery, true));
            assert!(effective.allows_category(ScreenshotSaved, true));
            assert_eq!(effective.corner, original.corner);
            assert_eq!(effective.rules, original.rules);
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(cache.refresh(&path), original);
            assert_eq!(cache.presentation_policy(), original, "verified recovery");
        }
    }

    #[test]
    fn w18_notification_transaction_schedule_treats_both_fields_as_one_target() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("rules.json");
        let mut original=NotificationPolicy::default();
        original.do_not_disturb=true;
        std::fs::write(&path,serde_json::to_vec(&original).unwrap()).unwrap();
        let shown=fixture_observation(&path);
        original.auto_dnd_in_game=true; // same visible Never, different stored target
        std::fs::write(&path,serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(transact_policy(&path,&shown,PolicyEdit::Schedule(PopupSchedule::Always),
            |_,_|panic!("stale hidden schedule bit wrote")),Err(PolicyWriteError::Conflict));
    }

    fn controller_fixture(at: Instant, devices: &[(u32, client::pads::ConnectionKind, Option<u8>)])
        -> client::pads::PadInventorySnapshot
    {
        client::pads::PadInventorySnapshot { valid: true, sampled_at: Some(at),
            devices: devices.iter().map(|&(instance_generation, connection, battery_percent)|
                client::pads::PadInventoryEntry { instance_generation, connection, battery_percent }).collect() }
    }

    #[test]
    fn w46_controller_observer_seeds_rearms_and_retires_exact_instances() {
        use client::pads::ConnectionKind::{Wireless, Wired};
        use ControllerNoticeKind::*;
        let base = Instant::now();
        let at = |n| base + Duration::from_millis(n);
        let mut feed = ControllerNoticeFeed::new(base);
        // A cached first delivery, first fresh low sample and repeating low do not notify.
        assert!(!feed.observe(&controller_fixture(base, &[(1, Wireless, Some(10))]), base));
        assert!(!feed.observe(&controller_fixture(at(100), &[(1, Wireless, Some(10))]), at(100)));
        assert!(!feed.observe(&controller_fixture(at(200), &[(1, Wireless, Some(9))]), at(200)));
        assert!(feed.take_pending(at(200)).is_empty());
        feed.observe(&controller_fixture(at(300), &[(1, Wireless, Some(20))]), at(300));
        feed.observe(&controller_fixture(at(400), &[(1, Wireless, Some(15)), (2, Wired, Some(1))]), at(400));
        let notices = feed.take_pending(at(400));
        assert_eq!(notices.iter().map(|n| n.kind).collect::<Vec<_>>(), [Connected, LowBattery]);
        let low = notices[1];
        assert!(feed.keeps_visible(low, at(400)));
        assert!(feed.take_pending(at(401)).is_empty());
        feed.observe(&controller_fixture(at(500), &[(1, Wireless, None), (2, Wired, Some(0))]), at(500));
        assert!(!feed.keeps_visible(low, at(500)));
        feed.observe(&controller_fixture(at(600), &[(1, Wireless, Some(14)), (2, Wired, Some(0))]), at(600));
        assert!(feed.take_pending(at(600)).is_empty()); // unknown did not rearm
        feed.observe(&controller_fixture(at(700), &[(1, Wireless, Some(16)), (2, Wired, None)]), at(700));
        feed.observe(&controller_fixture(at(800), &[(1, Wireless, Some(13)), (2, Wired, None)]), at(800));
        let next = feed.take_pending(at(800));
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].kind, LowBattery);
        assert_ne!(next[0], low);
        feed.observe(&controller_fixture(at(900), &[(2, Wired, None)]), at(900));
        assert!(!feed.keeps_visible(next[0], at(900)));
        let gone = feed.take_pending(at(900));
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].kind, Disconnected);
        assert!(!feed.keeps_visible(notices[0], at(4000))); // stale observation, not a new unplug
    }

    #[test]
    fn w46_controller_loss_invalid_and_ambiguous_generation_swap_never_synthesize_hotplug() {
        use client::pads::ConnectionKind::{Wireless, Wired};
        let base = Instant::now();
        let at = |n| base + Duration::from_millis(n);
        let mut feed = ControllerNoticeFeed::new(base);
        feed.observe(&controller_fixture(at(100), &[(1, Wireless, Some(70))]), at(100));
        // Same underlying native key could be reclassified; generation swap is ambiguous.
        assert!(!feed.observe(&controller_fixture(at(200), &[(2, Wired, Some(2))]), at(200)));
        assert!(feed.take_pending(at(200)).is_empty());
        feed.observe(&controller_fixture(at(300), &[(2, Wired, None), (3, Wireless, Some(60))]), at(300));
        let first = feed.take_pending(at(300));
        assert_eq!(first.len(), 1);
        feed.observe(&controller_fixture(at(400), &[(2, Wired, None), (3, Wireless, Some(12))]), at(400));
        // A loss of inventory is not a disconnect and queued low must be revoked.
        feed.observe(&client::pads::PadInventorySnapshot::default(), at(500));
        assert!(!feed.keeps_visible(first[0], at(500)));
        assert!(feed.take_pending(at(500)).is_empty());
        feed.observe(&controller_fixture(at(600), &[]), at(600));
        assert!(feed.take_pending(at(600)).is_empty());
        feed.observe(&controller_fixture(at(4000), &[(4, Wireless, Some(9))]), at(4000));
        assert!(feed.take_pending(at(4000)).is_empty()); // new baseline after gap
        feed.observe(&controller_fixture(at(4100), &[(4, Wireless, Some(9)), (4, Wireless, Some(5))]), at(4100));
        assert!(feed.take_pending(at(4100)).is_empty()); // duplicate generation invalidates all
        feed.observe(&controller_fixture(at(4200), &[]), at(4200));
        assert!(feed.take_pending(at(4200)).is_empty()); // no false disconnect after invalid
    }

    #[test]
    fn w46_controller_policy_distinguishes_handheld_safety_and_all_three_channels() {
        use NotificationCategory::*;
        let mut p = NotificationPolicy::default();
        for category in [ControllerConnected, ControllerDisconnected, ControllerLowBattery] {
            p.rules.insert(category, CategoryNotifRule { show_toast: true, play_sound: true, show_in_game: true });
        }
        assert!(p.toggle_cell(ControllerConnected, PresentationChannel::Popup));
        assert!(!p.allows_category(ControllerConnected, false) && p.allows_sound(ControllerConnected, false));
        assert!(p.allows_category(ControllerDisconnected, false));
        assert!(p.allows_category(ControllerLowBattery, false));
        p.do_not_disturb = true;
        for category in [ControllerConnected, ControllerDisconnected, ControllerLowBattery] {
            assert!(!p.allows_category(category, false) && !p.allows_sound(category, true));
        }
        assert!(p.allows_category(LowBattery, true)); // handheld exception is not a controller rule
    }

    #[test]
    fn local_event_cells_are_independent_and_unsupported_channels_never_mutate() {
        for category in NotificationCategory::ALL {
            for channel in PresentationChannel::ALL {
                let mut actual = NotificationPolicy::default();
                let mut expected = actual.clone();
                if channel.supported(category) {
                    let old = expected.rule_for(category);
                    let new = match channel {
                        PresentationChannel::Popup => CategoryNotifRule { show_toast: !old.show_toast, ..old },
                        PresentationChannel::Sound => CategoryNotifRule { play_sound: !old.play_sound, ..old },
                        PresentationChannel::WhilePlaying => CategoryNotifRule { show_in_game: !old.show_in_game, ..old },
                    };
                    expected.rules.insert(category, new);
                    assert!(actual.toggle_cell(category, channel));
                    assert_eq!(actual, expected);
                    assert!(actual.toggle_cell(category, channel));
                    assert_eq!(actual, NotificationPolicy::default());
                } else {
                    assert_eq!(actual.cell_value(category, channel), None);
                    assert!(!actual.toggle_cell(category, channel));
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn w51_game_schedule_readback_preserves_event_choices_and_screenshot_exception() {
        use NotificationCategory::*;
        use PopupSchedule::*;
        let events = [AchievementUnlocked, ScreenshotSaved, FriendOnline, FriendInGame, DownloadComplete];
        let mut saved = NotificationPolicy::default();
        for friend in [FriendOnline, FriendInGame] {
            assert!(saved.toggle_cell(friend, PresentationChannel::Sound));
        }
        assert!(saved.toggle_cell(DownloadComplete, PresentationChannel::Popup));
        let original = saved.clone();
        let mut raw = serde_json::to_value(&saved).unwrap();
        for schedule in [OutsideGames, Never, Always] {
            let next = edit_latest(&mut raw, &saved, &saved, PolicyEdit::Schedule(schedule)).unwrap();
            let bytes = serde_json::to_vec(&raw).unwrap();
            let (_, readback) = canonical_from_revision(Some(&bytes)).unwrap();
            assert_eq!(readback, next);
            assert_eq!(readback.rules, original.rules);
            assert_eq!(readback.popup_schedule(), schedule);
            for playing in [false, true] {
                let quiet = schedule == Never || (schedule == OutsideGames && playing);
                for category in events {
                    assert_eq!(readback.allows_sound(category, playing), !quiet);
                    assert_eq!(readback.allows_category(category, playing),
                        category == ScreenshotSaved || (!quiet && category != DownloadComplete));
                }
            }
            saved = readback;
        }
        assert_eq!(saved, original);
    }

    #[test]
    fn schedule_master_sound_and_gameplay_gate_keep_independent_event_preferences() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let mut policy = NotificationPolicy::default();
        assert!(policy.toggle_cell(ChatMessage, WhilePlaying));
        assert!(policy.allows_category(ChatMessage, false));
        assert!(!policy.allows_category(ChatMessage, true));
        let saved = policy.rules.clone();

        policy.set_popup_schedule(PopupSchedule::OutsideGames);
        assert!(!policy.effective_dnd(false) && policy.effective_dnd(true));
        assert!(policy.allows_category(DownloadComplete, false));
        assert!(!policy.allows_category(DownloadComplete, true));
        policy.set_popup_schedule(PopupSchedule::Never);
        assert!(policy.effective_dnd(false));
        assert!(policy.allows_category(ScreenshotSaved, true));
        assert!(policy.allows_category(LowBattery, true));
        assert!(!policy.allows_sound(DownloadComplete, false));
        policy.set_popup_schedule(PopupSchedule::Always);
        assert!(!policy.effective_dnd(true));
        assert!(policy.allows_category(DownloadComplete, true));
        assert!(!policy.allows_category(ChatMessage, true));
        assert_eq!(policy.rules, saved);

        policy.play_popup_sounds = false;
        for category in NotificationCategory::ALL {
            assert!(!policy.allows_sound(category, false));
        }
        assert!(policy.allows_category(DownloadComplete, false));
        assert_eq!(policy.cell_value(DownloadComplete, Sound), Some(true));
        policy.play_popup_sounds = true;
        assert!(policy.allows_sound(DownloadComplete, false));
        assert!(policy.toggle_cell(DownloadComplete, Sound));
        assert!(policy.allows_category(DownloadComplete, false));
        assert!(!policy.allows_sound(DownloadComplete, false));
        assert_eq!(policy.cell_value(DownloadComplete, Popup), Some(true));
    }

    #[test]
    fn w11_event_sound_is_independent_of_popup_and_other_event_rows() {
        use NotificationCategory::*;
        for event in [ChatMessage, AchievementUnlocked, ScreenshotSaved, DownloadComplete] {
            let mut p = NotificationPolicy::default();
            assert!(p.toggle_cell(event, PresentationChannel::Popup));
            assert!(!p.allows_category(event, false) && p.allows_sound(event, false));
            assert!(p.toggle_cell(event, PresentationChannel::WhilePlaying));
            assert!(!p.allows_sound(event, true) && p.allows_sound(event, false));
            assert!(p.toggle_cell(event, PresentationChannel::Sound));
            assert!(!p.allows_sound(event, false));
            for other in [ChatMessage, AchievementUnlocked, ScreenshotSaved, DownloadComplete] {
                if other != event { assert!(p.allows_sound(other, false)); }
            }
            p.do_not_disturb = true;
            for c in NotificationCategory::ALL { assert!(!p.allows_sound(c, false)); }
        }
        assert!(FeedbackPriority::CriticalFailure > FeedbackPriority::OperationResult);
        assert!(FeedbackPriority::OperationResult.survives_quiet());
        assert!(!FeedbackPriority::Routine.survives_quiet());
    }

    #[test]
    fn default_policy_matches_steamos_safety_and_corner() {
        let policy = NotificationPolicy::default();
        assert!(!policy.do_not_disturb);
        assert!(!policy.auto_dnd_in_game);
        assert!(!policy.hide_chat_previews);
        assert!(policy.critical_battery_bypasses_dnd);
        assert_eq!(policy.corner, ToastCorner::TopRight);
        assert_eq!(ToastCorner::default(), ToastCorner::TopRight);
        assert_eq!(policy.rules.len(), NotificationCategory::ALL.len());
    }

    #[test]
    fn serde_json_round_trip_and_partial_defaults() {
        let mut policy = NotificationPolicy {
            do_not_disturb: true,
            auto_dnd_in_game: true,
            play_popup_sounds: false,
            hide_chat_previews: true,
            critical_battery_bypasses_dnd: false,
            corner: ToastCorner::BottomLeft,
            rules: default_rules(),
            app_rules: BTreeMap::new(),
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
        assert!(from_empty.play_popup_sounds);
        assert!(from_empty.critical_battery_bypasses_dnd);
        assert_eq!(from_empty.corner, ToastCorner::TopRight);
        let partial: NotificationPolicy = serde_json::from_str(r#"{"auto_dnd_in_game":true}"#).unwrap();
        assert!(partial.auto_dnd_in_game);
        assert_eq!(partial.corner, ToastCorner::TopRight);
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
    fn same_size_atomic_revisions_refresh_and_failed_save_preserves_privacy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let mut cache = LivePolicyCache::default();
        let policy = NotificationPolicy { corner: ToastCorner::TopRight, hide_chat_previews: true,
            auto_dnd_in_game: true, ..Default::default() };
        let previous = serde_json::to_vec(&policy).unwrap();
        std::fs::write(&path, &previous).unwrap();
        assert_eq!(cache.get(&path), policy);
        // Same byte length; a coarse file system mtime is not a revision id.
        let next = NotificationPolicy { corner: ToastCorner::BottomLeft, ..policy.clone() };
        let next_bytes = serde_json::to_vec(&next).unwrap();
        // Pad the shorter JSON with permitted whitespace so sizes match exactly.
        let n = previous.len().max(next_bytes.len());
        let mut original = previous.clone(); original.resize(n, b' ');
        let mut padded = next_bytes.clone(); padded.resize(n, b' ');
        std::fs::write(&path, original).unwrap();
        assert_eq!(cache.refresh(&path), policy);
        std::fs::write(&path, padded).unwrap();
        assert_eq!(cache.refresh(&path), next);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(cache.refresh(&path), next);
        std::fs::write(&path, vec![b' '; MAX_POLICY_BYTES as usize + 1]).unwrap();
        assert!(read_policy_revision(&path).is_err());
        assert_eq!(cache.refresh(&path), next);
        std::fs::write(&path, b"{").unwrap();
        assert_eq!(cache.refresh(&path), next);
        assert!(next.hide_chat_previews && next.effective_dnd(true));
        assert!(!next.allows_category(NotificationCategory::ChatMessage, true));
        assert!(next.allows_category(NotificationCategory::LowBattery, true));
        assert!(!next.allows_sound(NotificationCategory::LowBattery, true));
        let other = dir.path().join("new-profile.json");
        std::fs::write(&other, b"{").unwrap();
        let changed = cache.get(&other);
        assert!(changed.hide_chat_previews && changed.do_not_disturb);
        assert_eq!(changed.corner, ToastCorner::TopRight);
        let first_use = dir.path().join("first-use.json");
        assert_eq!(cache.get(&first_use), NotificationPolicy::default());
        std::fs::write(&first_use, b"{").unwrap();
        assert!(cache.refresh(&first_use).hide_chat_previews);
    }

    #[test]
    fn w42_cold_notification_fault_then_missing_is_not_first_use() {
        use NotificationCategory::{ChatMessage, LowBattery, ScreenshotSaved};

        let temp = tempfile::tempdir().unwrap();
        for (fixture, initial_read) in [
            ("corrupt", PolicyReadState::Invalid),
            ("not-a-file", PolicyReadState::Unreadable),
        ] {
            let path = temp.path().join(fixture);
            if initial_read == PolicyReadState::Invalid {
                std::fs::write(&path, b"{").unwrap();
            } else {
                std::fs::create_dir(&path).unwrap();
            }
            let mut cache = LivePolicyCache::default();
            cache.refresh(&path);
            assert!(cache.read == initial_read && cache.last_good.is_none());

            // A transient gap at the same settings path must not create a
            // writable first-use observation, including after page reopen.
            std::fs::rename(&path, temp.path().join(format!("{fixture}.away"))).unwrap();
            for _ in 0..2 {
                cache.loaded_once = false;
                cache.get(&path);
                let (policy, read, receipt) = cache.observation();
                assert!(read == PolicyReadState::Unreadable && receipt.is_none());
                for in_game in [false, true] {
                    assert!(policy.hide_chat_previews);
                    assert!(!policy.allows_category(ChatMessage, in_game));
                    assert!(!policy.allows_sound(ChatMessage, in_game));
                    assert!(policy.allows_category(LowBattery, in_game));
                    assert!(policy.allows_category(ScreenshotSaved, in_game));
                }
            }

            let mut restored = NotificationPolicy::default();
            restored.set_popup_schedule(PopupSchedule::OutsideGames);
            std::fs::write(&path, serde_json::to_vec(&restored).unwrap()).unwrap();
            cache.refresh(&path);
            let (policy, read, receipt) = cache.observation();
            assert!(read == PolicyReadState::Saved && receipt.is_some());
            assert_eq!(policy, restored);
            assert!(policy.allows_category(ChatMessage, false));
            assert!(policy.allows_sound(ChatMessage, false));
            assert!(!policy.allows_category(ChatMessage, true));
            assert!(!policy.allows_sound(ChatMessage, true));
        }

        // A genuinely new, absent profile has always supported first use.
        let mut cache = LivePolicyCache::default();
        cache.refresh(&temp.path().join("not-yet-created"));
        let (policy, read, receipt) = cache.observation();
        assert!(read == PolicyReadState::FirstUse && receipt.is_some());
        assert_eq!(policy, NotificationPolicy::default());
    }

    #[test]
    fn load_policy_from_path_reads_persisted_json_and_falls_back_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notif_rules.json");
        assert_eq!(load_policy_from_path(&path), NotificationPolicy::default());
        assert_eq!(load_policy_from_path(&path).corner, ToastCorner::TopRight);
        assert!(!path.exists(), "a default read must not create a policy");

        let mut custom = NotificationPolicy::default();
        custom.auto_dnd_in_game = true;
        for corner in [ToastCorner::BottomLeft, ToastCorner::BottomRight, ToastCorner::TopLeft, ToastCorner::TopRight] {
            custom.corner = corner;
            let original = serde_json::to_vec(&custom).unwrap();
            std::fs::write(&path, &original).unwrap();
            assert_eq!(load_policy_from_path(&path), custom);
            assert_eq!(std::fs::read(&path).unwrap(), original, "explicit stored corner must not migrate");
        }
        let partial = br#"{"auto_dnd_in_game":true}"#;
        std::fs::write(&path, partial).unwrap();
        let loaded = load_policy_from_path(&path);
        assert!(loaded.auto_dnd_in_game);
        assert_eq!(loaded.corner, ToastCorner::TopRight);
        assert_eq!(std::fs::read(&path).unwrap(), partial);
    }

    #[test]
    fn w53_large_compact_notification_policy_stays_editable() {
        use NotificationCategory::{
            AchievementUnlocked, FriendInGame, RecordingSaved, ScreenshotSaved,
        };
        use PresentationChannel::{Popup, Sound, WhilePlaying};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NOTIF_RULES_FILENAME);
        let owner: u64 = 76561198000000001;
        let mut raw = serde_json::to_value(NotificationPolicy::default()).unwrap();
        let mut app_rules = serde_json::Map::new();
        for index in 1u32..=123 {
            let key = AppNotificationKey::new(owner, 100_000 + index).unwrap();
            let mut per_app = serde_json::Map::new();
            for category in [AchievementUnlocked, FriendInGame, RecordingSaved, ScreenshotSaved] {
                let name = serde_json::to_value(category).unwrap();
                per_app.insert(
                    name.as_str().unwrap().to_owned(),
                    serde_json::json!({
                        "show_toast": true,
                        "play_sound": false,
                        "show_in_game": true,
                    }),
                );
            }
            if index == 1 {
                per_app.insert("FutureAppEvent".into(), serde_json::json!({"keep": "newer-client"}));
            }
            app_rules.insert(key.storage_key(), serde_json::Value::Object(per_app));
        }
        raw["app_rules"] = serde_json::Value::Object(app_rules);
        raw["future_policy_sibling"] = serde_json::json!({"keep": true, "version": 9});

        let compact_initial = serde_json::to_vec(&raw).unwrap();
        let pretty_initial = serde_json::to_vec_pretty(&raw).unwrap();
        assert!(compact_initial.len() as u64 <= MAX_POLICY_BYTES);
        assert!(
            pretty_initial.len() as u64 > MAX_POLICY_BYTES,
            "synthetic 123-title fixture must overflow 64 KiB when pretty-printed"
        );
        std::fs::write(&path, &compact_initial).unwrap();

        let mut cache = LivePolicyCache::default();
        cache.refresh(&path);
        let (initial_policy, state, receipt) = cache.observation();
        assert!(state == PolicyReadState::Saved);
        let initial_receipt = receipt.expect("valid large compact policy yields a receipt");
        assert_eq!(initial_policy.popup_schedule(), PopupSchedule::Always);

        // Schedule edit succeeds via compact fallback even though pretty JSON exceeds 64 KiB.
        let outside = transact_policy_with_cache(
            &path,
            &initial_receipt,
            PolicyEdit::Schedule(PopupSchedule::OutsideGames),
            save_policy_json_durable,
            Some(&mut cache),
        )
        .expect("OutsideGames edit must stay editable for large valid compact policies");
        assert_eq!(outside.popup_schedule(), PopupSchedule::OutsideGames);
        let disk_after_schedule = read_policy_revision(&path).unwrap();
        assert!(disk_after_schedule.len() as u64 <= MAX_POLICY_BYTES);
        let after_schedule: serde_json::Value =
            serde_json::from_slice(&disk_after_schedule).unwrap();
        assert!(serde_json::to_vec_pretty(&after_schedule).unwrap().len() as u64 > MAX_POLICY_BYTES);
        assert_eq!(after_schedule["future_policy_sibling"], raw["future_policy_sibling"]);
        let first_app = AppNotificationKey::new(owner, 100_001).unwrap();
        assert_eq!(
            after_schedule["app_rules"][first_app.storage_key().as_str()]["FutureAppEvent"],
            serde_json::json!({"keep": "newer-client"})
        );
        assert_eq!(
            transact_policy_with_cache(
                &path,
                &initial_receipt,
                PolicyEdit::Schedule(PopupSchedule::Always),
                |_, _| panic!("stale CAS receipt must not write"),
                Some(&mut cache),
            ),
            Err(PolicyWriteError::Conflict)
        );

        // Per-game AppCell edit on one title preserves all other titles, schedule, and unknown siblings.
        let second_app = AppNotificationKey::new(owner, 100_002).unwrap();
        let fresh = cache.observation().2.unwrap();
        let after_cell = transact_policy_with_cache(
            &path,
            &fresh,
            PolicyEdit::AppCell(second_app, ScreenshotSaved, Popup, Some(false)),
            save_policy_json_durable,
            Some(&mut cache),
        )
        .expect("per-game edit on large compact policy must succeed");
        assert_eq!(after_cell.popup_schedule(), PopupSchedule::OutsideGames);
        assert_eq!(after_cell.app_cell_value(second_app, ScreenshotSaved, Popup), Some(false));
        assert_eq!(after_cell.app_cell_value(second_app, ScreenshotSaved, Sound), Some(false));
        assert_eq!(after_cell.app_cell_value(second_app, ScreenshotSaved, WhilePlaying), Some(true));
        assert_eq!(after_cell.app_cell_value(first_app, ScreenshotSaved, Popup), Some(true));
        let after_app_edit: serde_json::Value =
            serde_json::from_slice(&read_policy_revision(&path).unwrap()).unwrap();
        assert_eq!(after_app_edit["future_policy_sibling"], raw["future_policy_sibling"]);

        // Genuine capacity exhaustion returns TooLarge without writing, while shrinking/reset edits stay available.
        let mut padded = after_app_edit;
        padded["capacity_pad"] = serde_json::Value::String(String::new());
        let overhead = serde_json::to_vec(&padded).unwrap().len() as u64;
        assert!(overhead + 32 < MAX_POLICY_BYTES);
        let fill = (MAX_POLICY_BYTES - overhead).saturating_sub(16) as usize;
        padded["capacity_pad"] = serde_json::Value::String("x".repeat(fill));
        let near_cap_bytes = serde_json::to_vec(&padded).unwrap();
        assert!(near_cap_bytes.len() as u64 <= MAX_POLICY_BYTES);
        assert!(MAX_POLICY_BYTES - near_cap_bytes.len() as u64 <= 32);
        std::fs::write(&path, &near_cap_bytes).unwrap();
        cache.refresh(&path);
        let (near_policy, near_state, near_receipt) = cache.observation();
        assert!(near_state == PolicyReadState::Saved);
        let near_receipt = near_receipt.expect("near-cap compact policy stays observable");

        let extra_app = AppNotificationKey::new(owner, 100_999).unwrap();
        assert_eq!(
            transact_policy_with_cache(
                &path,
                &near_receipt,
                PolicyEdit::AppCell(extra_app, AchievementUnlocked, Popup, Some(false)),
                |_, _| panic!("genuine capacity exhaustion must fail before writing"),
                Some(&mut cache),
            ),
            Err(PolicyWriteError::TooLarge)
        );
        assert_eq!(std::fs::read(&path).unwrap(), near_cap_bytes);
        assert_eq!(cache.presentation_policy(), near_policy);

        // Resetting an existing override shrinks the policy and succeeds under the 64 KiB cap.
        let reset_receipt = cache.observation().2.unwrap();
        let shrunk = transact_policy_with_cache(
            &path,
            &reset_receipt,
            PolicyEdit::AppCell(first_app, AchievementUnlocked, Popup, None),
            save_policy_json_durable,
            Some(&mut cache),
        )
        .expect("reset/shrinking edit must remain available at capacity");
        assert_eq!(shrunk.app_cell_value(first_app, AchievementUnlocked, Popup), None);
        assert_eq!(shrunk.app_cell_value(first_app, AchievementUnlocked, Sound), Some(false));
        assert_eq!(shrunk.app_cell_value(second_app, ScreenshotSaved, Popup), Some(false));
        let shrunk_bytes = read_policy_revision(&path).unwrap();
        assert!(shrunk_bytes.len() < near_cap_bytes.len());
        let shrunk_raw: serde_json::Value = serde_json::from_slice(&shrunk_bytes).unwrap();
        assert_eq!(shrunk_raw["future_policy_sibling"], raw["future_policy_sibling"]);
        assert_eq!(shrunk_raw["capacity_pad"], padded["capacity_pad"]);

        // Hard 64 KiB read cap still fails closed on genuinely oversized files.
        let mut oversized = shrunk_bytes;
        oversized.resize(MAX_POLICY_BYTES as usize + 1, b' ');
        std::fs::write(&path, &oversized).unwrap();
        assert_eq!(read_policy_revision(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut fresh_cache = LivePolicyCache::default();
        fresh_cache.refresh(&path);
        let (protected, read_state, read_receipt) = fresh_cache.observation();
        assert!(read_state == PolicyReadState::Invalid && read_receipt.is_none());
        assert!(protected.do_not_disturb && protected.hide_chat_previews);
    }

    #[test]
    fn w53_native_notification_save_durability_faults() {
        use NotificationCategory::{AchievementUnlocked, DownloadComplete};
        use PresentationChannel::Popup;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NOTIF_RULES_FILENAME);
        let dir_entries = |root: &Path| -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        let mut initial = NotificationPolicy {
            corner: ToastCorner::BottomLeft,
            ..Default::default()
        };
        assert!(initial.toggle_cell(DownloadComplete, Popup));
        let app = AppNotificationKey::new(7, 42).unwrap();
        let mut raw = serde_json::to_value(&initial).unwrap();
        raw["future_durable"] = serde_json::json!({"tag": 42, "keep": true});
        initial = edit_latest(
            &mut raw,
            &initial,
            &initial,
            PolicyEdit::AppCell(app, AchievementUnlocked, Popup, Some(false)),
        )
        .unwrap();
        let initial_json = serde_json::to_string_pretty(&raw).unwrap();
        save_policy_json_durable(&path, &initial_json).unwrap();
        let initial_bytes = read_policy_revision(&path).unwrap();
        assert_eq!(dir_entries(dir.path()), vec![NOTIF_RULES_FILENAME.to_owned()]);

        let mut cache = LivePolicyCache::default();
        cache.refresh(&path);
        let (visible, read, receipt) = cache.observation();
        assert!(read == PolicyReadState::Saved && visible == initial);
        let observed = receipt.expect("initial saved observation");

        // 1. Staged-file sync failure: single attempt, no destination overwrite, no leftover temp, no cache publish.
        let mut staged_calls = 0usize;
        let staged_err = transact_policy_with_cache(
            &path,
            &observed,
            PolicyEdit::Schedule(PopupSchedule::OutsideGames),
            |p, json| {
                save_policy_json_durable_with(
                    p,
                    json,
                    |_| {
                        staged_calls += 1;
                        Err(io::Error::other("synthetic staged file sync fault"))
                    },
                    |_| panic!("parent dir sync must not run after staged file sync fails"),
                )
            },
            Some(&mut cache),
        );
        assert_eq!(staged_err, Err(PolicyWriteError::Failed));
        assert_eq!(staged_calls, 1, "staged sync failure must not trigger blind retry");
        assert_eq!(std::fs::read(&path).unwrap(), initial_bytes);
        assert_eq!(dir_entries(dir.path()), vec![NOTIF_RULES_FILENAME.to_owned()]);
        assert_eq!(cache.presentation_policy(), initial);
        assert_eq!(cache.last_good.as_deref(), Some(initial_bytes.as_slice()));

        // 2. Parent-directory sync failure: single attempt, no false cache publication, uncertain reload recovers reality.
        let mut staged_ok_calls = 0usize;
        let mut parent_calls = 0usize;
        let parent_err = transact_policy_with_cache(
            &path,
            &observed,
            PolicyEdit::Schedule(PopupSchedule::OutsideGames),
            |p, json| {
                save_policy_json_durable_with(
                    p,
                    json,
                    |file| {
                        staged_ok_calls += 1;
                        file.sync_all()
                    },
                    |_| {
                        parent_calls += 1;
                        Err(io::Error::other("synthetic parent dir sync fault"))
                    },
                )
            },
            Some(&mut cache),
        );
        assert_eq!(parent_err, Err(PolicyWriteError::Failed));
        assert_eq!((staged_ok_calls, parent_calls), (1, 1), "parent sync failure must not blind-retry");
        assert_eq!(dir_entries(dir.path()), vec![NOTIF_RULES_FILENAME.to_owned()]);
        assert_eq!(
            cache.presentation_policy(),
            initial,
            "cache must not publish unconfirmed write before durability/readback receipt"
        );
        assert_eq!(cache.last_good.as_deref(), Some(initial_bytes.as_slice()));

        // Invalidate-and-reload path surfaces actual disk state without clobbering unrelated fields.
        cache.loaded_once = false;
        let reloaded_after_fault =
            cache.read_at(&path, Instant::now(), LivePolicyCache::presentation_policy);
        assert_eq!(reloaded_after_fault.popup_schedule(), PopupSchedule::OutsideGames);
        assert_eq!(reloaded_after_fault.corner, ToastCorner::BottomLeft);
        assert_eq!(reloaded_after_fault.cell_value(DownloadComplete, Popup), Some(false));
        assert_eq!(reloaded_after_fault.app_cell_value(app, AchievementUnlocked, Popup), Some(false));
        let disk_after_fault: serde_json::Value =
            serde_json::from_slice(&read_policy_revision(&path).unwrap()).unwrap();
        assert_eq!(disk_after_fault["future_durable"], raw["future_durable"]);
        assert_eq!(
            transact_policy_with_cache(
                &path,
                &observed,
                PolicyEdit::Schedule(PopupSchedule::Never),
                |_, _| panic!("pre-fault receipt must not write after reload"),
                Some(&mut cache),
            ),
            Err(PolicyWriteError::Conflict)
        );

        // 3. Durable success publishes to warm cache and is readable from a fresh cache.
        let fresh_receipt = cache.observation().2.expect("reloaded receipt");
        let saved = transact_policy_with_cache(
            &path,
            &fresh_receipt,
            PolicyEdit::ChatPreviewPrivacy(true),
            save_policy_json_durable,
            Some(&mut cache),
        )
        .expect("durable notification policy save must succeed");
        assert!(saved.hide_chat_previews);
        assert_eq!(saved.popup_schedule(), PopupSchedule::OutsideGames);
        assert_eq!(saved.corner, ToastCorner::BottomLeft);
        assert_eq!(saved.cell_value(DownloadComplete, Popup), Some(false));
        assert_eq!(saved.app_cell_value(app, AchievementUnlocked, Popup), Some(false));
        assert_eq!(dir_entries(dir.path()), vec![NOTIF_RULES_FILENAME.to_owned()]);
        let saved_raw: serde_json::Value =
            serde_json::from_slice(&read_policy_revision(&path).unwrap()).unwrap();
        assert_eq!(saved_raw["future_durable"], raw["future_durable"]);

        let mut cold_cache = LivePolicyCache::default();
        cold_cache.refresh(&path);
        let (cold_policy, cold_state, cold_receipt) = cold_cache.observation();
        assert!(cold_state == PolicyReadState::Saved && cold_receipt.is_some());
        assert_eq!(cold_policy, saved);

        // 4. Bounded fail-closed handling for corrupt input and non-regular destinations stays intact.
        let dir_target = dir.path().join("not-a-regular-file");
        std::fs::create_dir(&dir_target).unwrap();
        assert_eq!(
            save_policy_json_durable(&dir_target, "{}").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        std::fs::write(&path, b"{truncated").unwrap();
        assert_eq!(
            transact_policy_with_cache(
                &path,
                cold_receipt.as_ref().unwrap(),
                PolicyEdit::ChatPreviewPrivacy(false),
                |_, _| panic!("corrupt disk state must fail closed before writing"),
                Some(&mut cold_cache),
            ),
            Err(PolicyWriteError::Invalid)
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{truncated");
        let mut corrupt_cache = LivePolicyCache::default();
        corrupt_cache.refresh(&path);
        let (protected, corrupt_state, corrupt_receipt) = corrupt_cache.observation();
        assert!(corrupt_state == PolicyReadState::Invalid && corrupt_receipt.is_none());
        assert!(protected.do_not_disturb && protected.hide_chat_previews);
    }
}

#[cfg(test)]
mod wave32_notifications {
    use super::*;
    #[test]
    fn damaged_first_revision_stays_private_at_all_corners() {
        for corner in [ToastCorner::TopLeft, ToastCorner::TopRight, ToastCorner::BottomLeft, ToastCorner::BottomRight] {
            let p = NotificationPolicy { corner, auto_dnd_in_game: true, ..NotificationPolicy::protected_default() };
            assert_eq!(p.corner, corner);
            assert!(p.hide_chat_previews && p.effective_dnd(true));
            assert!(!p.allows_category(NotificationCategory::ChatMessage, true));
            assert!(p.allows_category(NotificationCategory::LowBattery, true));
            assert!(!p.allows_sound(NotificationCategory::LowBattery, true));
        }
    }

    #[test]
    fn m54l_group_mute_and_schedule_roundtrip_preserve_distinct_app_and_event_children() {
        use NotificationCategory::*;
        use PresentationChannel::*;
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("synthetic-notifications.json");
        let key=AppNotificationKey::new(77,31).unwrap();
        let other=AppNotificationKey::new(77,32).unwrap();
        let other_owner=AppNotificationKey::new(78,31).unwrap();
        let mut raw=serde_json::to_value(NotificationPolicy::default()).unwrap();
        raw["future"]=serde_json::json!({"keep":17});
        std::fs::write(&path,serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
        let mut cache=LivePolicyCache::default();cache.refresh(&path);
        for edit in [
            PolicyEdit::Cell(ChatMessage,Popup,false),
            PolicyEdit::Cell(ChatRoomMessage,Sound,true),
            PolicyEdit::Cell(FriendInGame,Sound,true),
            PolicyEdit::Cell(ScreenshotSaved,Sound,false),
            PolicyEdit::AppCell(key,FriendInGame,Popup,Some(false)),
            PolicyEdit::AppCell(key,FriendInGame,Sound,Some(true)),
            PolicyEdit::AppCell(key,RecordingSaved,WhilePlaying,Some(false)),
            PolicyEdit::AppCell(other,FriendInGame,Sound,Some(false)),
        ] {
            let shown=cache.observation().2.unwrap();
            transact_policy_with_cache(&path,&shown,edit,save_policy_json_durable,Some(&mut cache)).unwrap();
        }
        let initial=cache.observation().0;
        let receipt=cache.observation().2.unwrap();
        let pairs=|p:&NotificationPolicy, cat, playing, k| (p.allows_category_for(cat,playing,k),p.allows_sound_for(cat,playing,k));
        assert_eq!(pairs(&initial,FriendInGame,true,Some(key)),(false,true));
        assert_eq!(pairs(&initial,FriendInGame,true,Some(other)),(true,false));
        assert_eq!(pairs(&initial,FriendInGame,true,Some(other_owner)),(true,true));
        assert_eq!(pairs(&initial,ChatMessage,true,None),(false,true));
        assert_eq!(pairs(&initial,ChatRoomMessage,true,None),(true,true));
        for edit in [PolicyEdit::MasterSound(false),PolicyEdit::Schedule(PopupSchedule::OutsideGames),
            PolicyEdit::Schedule(PopupSchedule::Never),PolicyEdit::Schedule(PopupSchedule::Always),PolicyEdit::MasterSound(true)] {
            let shown=cache.observation().2.unwrap();
            let p=transact_policy_with_cache(&path,&shown,edit,save_policy_json_durable,Some(&mut cache)).unwrap();
            assert_eq!(p.rules,initial.rules);assert_eq!(p.app_rules,initial.app_rules);
            assert_eq!(cache.presentation_policy(),p);
            assert_eq!(decode_policy_revision(&read_policy_revision(&path).unwrap()).unwrap(),p);
            if !p.play_popup_sounds {
                for cat in NotificationCategory::ALL {
                    for playing in [false,true] {
                        for k in [None,Some(key),Some(other),Some(other_owner)] { assert!(!p.allows_sound_for(cat,playing,k)); }
                    }
                }
            }
            if p.effective_dnd(true) {
                assert_eq!(pairs(&p,FriendInGame,true,Some(other)),(false,false));
                assert_eq!(pairs(&p,ChatRoomMessage,true,None),(false,false));
                assert_eq!(pairs(&p,ScreenshotSaved,true,None),(true,false));
                assert_eq!(pairs(&p,RecordingSaved,true,Some(key)),(false,false));
                assert_eq!(pairs(&p,RecordingSaved,true,Some(other)),(true,false));
            }
        }
        assert_eq!(cache.observation().0,initial);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&read_policy_revision(&path).unwrap()).unwrap()["future"],serde_json::json!({"keep":17}));
        assert_eq!(transact_policy_with_cache(&path,&receipt,PolicyEdit::AppCell(key,FriendInGame,Sound,Some(false)),
            |_,_|panic!("pre-mute reviewed child may not write after group ABA"),Some(&mut cache)),Err(PolicyWriteError::Conflict));
        assert_eq!(cache.observation().0,initial);
    }

}
