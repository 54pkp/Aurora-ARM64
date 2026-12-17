//! Instant interactive feedback & optimistic async action state machine for
//! Aurora's Big Picture / handheld UI.
//!
//! Eliminates "silent dead clicks" by giving every async UI press:
//! - Immediate (<16 ms) visual + audio/haptic acknowledgment descriptors.
//! - Idempotent double-submit prevention while an action is `Pending`.
//! - Bounded timeout enforcement via [`ActionFeedbackTracker::tick`] so no
//!   spinner can ever hang forever if a D-Bus or backend call stalls.
//! - Clean cancellation for cancellable actions and automatic 3,500 ms expiry
//!   for completed banners.
//! - Concurrent independent tracking keyed by [`AsyncActionKind`].
//! - `zh-CN` and `en` localized status strings and retryable error recovery.

#![allow(dead_code)]

use std::collections::BTreeMap;

/// Default auto-expiry window for completed (`Succeeded` / `Cancelled`) banners.
pub const BANNER_AUTO_EXPIRE_MS: u64 = 3_500;

/// Static idle phase returned by [`ActionFeedbackTracker::phase`] when no
/// entry is stored for a given [`AsyncActionKind`].
static IDLE_PHASE: ActionFeedbackPhase = ActionFeedbackPhase::Idle;

/// Supported language variants for action feedback copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FeedbackLocale {
    ZhCn,
    #[default]
    En,
}

impl FeedbackLocale {
    /// Resolve a locale from a BCP-47 / Steam language tag (e.g. `"zh-CN"`,
    /// `"zh_CN"`, `"schinese"`, `"en-US"`).
    pub fn from_lang_tag(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase();
        if lower.starts_with("zh") || lower == "schinese" || lower == "tchinese" {
            Self::ZhCn
        } else {
            Self::En
        }
    }
}

/// Logical audio cue paired with an immediate UI state transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeedbackAudio {
    /// Crisp confirmation chime when an action is accepted.
    Confirm,
    /// Soft subtle tick when a duplicate press is absorbed while already pending.
    BusyGuard,
    /// Soft descending tone when an action is cancelled.
    Cancel,
    /// Positive completion chime.
    Success,
    /// Distinct error tone when an action fails or times out.
    Error,
}

/// Logical haptic pulse hint for handheld controllers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HapticPulse {
    /// Short light tap on press acknowledgment.
    LightTap,
    /// Gentle double pulse when an action is already in flight.
    SoftBusy,
    /// Crisp confirmation pulse on success.
    SuccessPulse,
    /// Distinct double pulse on error/timeout.
    ErrorDouble,
    /// Soft release tap on cancellation.
    CancelTap,
}

/// Immediate (<16 ms) acknowledgment returned synchronously on press so the
/// caller can paint the spinner/pressed state and trigger audio + haptics on
/// the very same frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImmediateAck {
    pub audio: FeedbackAudio,
    pub haptic: HapticPulse,
    pub request_repaint: bool,
}

impl ImmediateAck {
    pub const fn started() -> Self {
        Self {
            audio: FeedbackAudio::Confirm,
            haptic: HapticPulse::LightTap,
            request_repaint: true,
        }
    }

    pub const fn busy_guard() -> Self {
        Self {
            audio: FeedbackAudio::BusyGuard,
            haptic: HapticPulse::SoftBusy,
            request_repaint: true,
        }
    }

    pub const fn cancelled() -> Self {
        Self {
            audio: FeedbackAudio::Cancel,
            haptic: HapticPulse::CancelTap,
            request_repaint: true,
        }
    }

    pub const fn succeeded() -> Self {
        Self {
            audio: FeedbackAudio::Success,
            haptic: HapticPulse::SuccessPulse,
            request_repaint: true,
        }
    }

    pub const fn failed() -> Self {
        Self {
            audio: FeedbackAudio::Error,
            haptic: HapticPulse::ErrorDouble,
            request_repaint: true,
        }
    }

    /// Maps this immediate action acknowledgment onto the canonical
    /// [`super::ui_feedback::UiFeedbackEvent`] for burst-safe audio/haptic routing.
    pub const fn ui_feedback_event(self) -> super::ui_feedback::UiFeedbackEvent {
        match self.audio {
            FeedbackAudio::Confirm | FeedbackAudio::Success => {
                super::ui_feedback::UiFeedbackEvent::Confirm
            }
            FeedbackAudio::Cancel => super::ui_feedback::UiFeedbackEvent::Back,
            FeedbackAudio::BusyGuard | FeedbackAudio::Error => {
                super::ui_feedback::UiFeedbackEvent::BoundaryBump
            }
        }
    }
}

/// Keyed async action categories across Aurora handheld UI.
///
/// Each variant occupies an independent slot in [`ActionFeedbackTracker`] so
/// concurrent actions (e.g. `DeckyReload` + `WishlistToggle`) never stomp each
/// other's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AsyncActionKind {
    WifiConnect,
    BluetoothPair,
    ClockSync,
    DlcApply,
    CacheClear,
    DeckyReload,
    GameLaunch,
    ProtonPreflight,
    WishlistToggle,
    CloudResync,
}

impl AsyncActionKind {
    /// All defined action kinds in canonical order.
    pub const ALL: [AsyncActionKind; 10] = [
        AsyncActionKind::WifiConnect,
        AsyncActionKind::BluetoothPair,
        AsyncActionKind::ClockSync,
        AsyncActionKind::DlcApply,
        AsyncActionKind::CacheClear,
        AsyncActionKind::DeckyReload,
        AsyncActionKind::GameLaunch,
        AsyncActionKind::ProtonPreflight,
        AsyncActionKind::WishlistToggle,
        AsyncActionKind::CloudResync,
    ];

    /// Default bounded timeout in milliseconds before the tracker auto-fails a
    /// stalled backend/D-Bus call.
    pub const fn default_timeout_ms(self) -> u64 {
        match self {
            Self::WifiConnect => 20_000,
            Self::BluetoothPair => 25_000,
            Self::ClockSync => 10_000,
            Self::DlcApply => 30_000,
            Self::CacheClear => 15_000,
            Self::DeckyReload => 15_000,
            Self::GameLaunch => 30_000,
            Self::ProtonPreflight => 25_000,
            Self::WishlistToggle => 8_000,
            Self::CloudResync => 30_000,
        }
    }

    /// Whether the user may cancel this action while it is in flight by default.
    pub const fn default_cancellable(self) -> bool {
        match self {
            Self::WifiConnect
            | Self::BluetoothPair
            | Self::ClockSync
            | Self::DeckyReload
            | Self::GameLaunch
            | Self::ProtonPreflight
            | Self::CloudResync => true,
            Self::DlcApply | Self::CacheClear | Self::WishlistToggle => false,
        }
    }

    /// Default `(label_zh, label_en)` progress labels shown while `Pending`.
    pub const fn default_labels(self) -> (&'static str, &'static str) {
        match self {
            Self::WifiConnect => ("正在连接 Wi-Fi…", "Connecting to Wi-Fi..."),
            Self::BluetoothPair => ("正在配对蓝牙设备…", "Pairing Bluetooth device..."),
            Self::ClockSync => ("正在同步系统时间…", "Syncing system clock..."),
            Self::DlcApply => ("正在应用 DLC 更改…", "Applying DLC changes..."),
            Self::CacheClear => ("正在清理缓存…", "Clearing cache..."),
            Self::DeckyReload => ("正在重载 Decky 插件…", "Reloading Decky plugins..."),
            Self::GameLaunch => ("正在启动游戏…", "Launching game..."),
            Self::ProtonPreflight => ("正在准备 Proton 环境…", "Running Proton preflight..."),
            Self::WishlistToggle => ("正在更新愿望单…", "Updating wishlist..."),
            Self::CloudResync => ("正在同步云存档…", "Resyncing Steam Cloud..."),
        }
    }

    /// Short localized action name for banners and timeout/error messages.
    pub const fn display_name(self, locale: FeedbackLocale) -> &'static str {
        match (self, locale) {
            (Self::WifiConnect, FeedbackLocale::ZhCn) => "Wi-Fi 连接",
            (Self::WifiConnect, FeedbackLocale::En) => "Wi-Fi connection",
            (Self::BluetoothPair, FeedbackLocale::ZhCn) => "蓝牙配对",
            (Self::BluetoothPair, FeedbackLocale::En) => "Bluetooth pairing",
            (Self::ClockSync, FeedbackLocale::ZhCn) => "时间同步",
            (Self::ClockSync, FeedbackLocale::En) => "Clock sync",
            (Self::DlcApply, FeedbackLocale::ZhCn) => "DLC 应用",
            (Self::DlcApply, FeedbackLocale::En) => "DLC update",
            (Self::CacheClear, FeedbackLocale::ZhCn) => "清理缓存",
            (Self::CacheClear, FeedbackLocale::En) => "Cache clear",
            (Self::DeckyReload, FeedbackLocale::ZhCn) => "Decky 重载",
            (Self::DeckyReload, FeedbackLocale::En) => "Decky reload",
            (Self::GameLaunch, FeedbackLocale::ZhCn) => "游戏启动",
            (Self::GameLaunch, FeedbackLocale::En) => "Game launch",
            (Self::ProtonPreflight, FeedbackLocale::ZhCn) => "Proton 预检",
            (Self::ProtonPreflight, FeedbackLocale::En) => "Proton preflight",
            (Self::WishlistToggle, FeedbackLocale::ZhCn) => "愿望单更新",
            (Self::WishlistToggle, FeedbackLocale::En) => "Wishlist update",
            (Self::CloudResync, FeedbackLocale::ZhCn) => "云存档同步",
            (Self::CloudResync, FeedbackLocale::En) => "Cloud resync",
        }
    }
}

/// Lifecycle phase of a single keyed async action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ActionFeedbackPhase {
    #[default]
    Idle,
    Pending {
        started_ms: u64,
        timeout_ms: u64,
        cancellable: bool,
        label_zh: &'static str,
        label_en: &'static str,
    },
    Succeeded {
        finished_ms: u64,
        message: String,
    },
    Failed {
        finished_ms: u64,
        reason: String,
        retryable: bool,
    },
    Cancelled {
        finished_ms: u64,
    },
}

impl ActionFeedbackPhase {
    /// Returns `true` if this phase represents an active in-flight spinner.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// Returns `true` if this phase is `Idle`.
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Returns `true` if this phase is `Pending` and allows user cancellation.
    pub fn is_cancellable(&self) -> bool {
        matches!(self, Self::Pending { cancellable: true, .. })
    }

    /// Returns `true` if this phase is `Failed` and marked `retryable`.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Failed { retryable: true, .. })
    }

    /// Returns the localized human-readable status string for this phase, or
    /// `None` when `Idle`.
    pub fn localized_status(&self, locale: FeedbackLocale) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Pending {
                label_zh, label_en, ..
            } => Some(match locale {
                FeedbackLocale::ZhCn => (*label_zh).to_owned(),
                FeedbackLocale::En => (*label_en).to_owned(),
            }),
            Self::Succeeded { message, .. } => {
                if !message.is_empty() {
                    Some(message.clone())
                } else {
                    Some(match locale {
                        FeedbackLocale::ZhCn => "已完成".to_owned(),
                        FeedbackLocale::En => "Completed".to_owned(),
                    })
                }
            }
            Self::Failed {
                reason, retryable, ..
            } => {
                let text = match (locale, *retryable) {
                    (FeedbackLocale::ZhCn, true) => {
                        if reason.is_empty() {
                            "操作失败，可重试".to_owned()
                        } else {
                            format!("{reason}（可重试）")
                        }
                    }
                    (FeedbackLocale::ZhCn, false) => {
                        if reason.is_empty() {
                            "操作失败".to_owned()
                        } else {
                            reason.clone()
                        }
                    }
                    (FeedbackLocale::En, true) => {
                        if reason.is_empty() {
                            "Action failed (retry available)".to_owned()
                        } else {
                            format!("{reason} (retry available)")
                        }
                    }
                    (FeedbackLocale::En, false) => {
                        if reason.is_empty() {
                            "Action failed".to_owned()
                        } else {
                            reason.clone()
                        }
                    }
                };
                Some(text)
            }
            Self::Cancelled { .. } => Some(match locale {
                FeedbackLocale::ZhCn => "已取消".to_owned(),
                FeedbackLocale::En => "Cancelled".to_owned(),
            }),
        }
    }
}

/// Result of attempting to start (or retry) an async action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginOutcome {
    /// Action transitioned to `Pending`; caller should dispatch the backend
    /// request and play `ack`.
    Started(ImmediateAck),
    /// Action is already `Pending`; duplicate submit was suppressed.
    AlreadyPending {
        elapsed_ms: u64,
        remaining_ms: u64,
        ack: ImmediateAck,
    },
    /// Retry was requested on a `Failed { retryable: false, .. }` action.
    NotRetryable,
}

impl BeginOutcome {
    /// Returns `true` if a fresh backend request should be dispatched.
    pub fn is_started(self) -> bool {
        matches!(self, Self::Started(_))
    }

    /// Returns `true` if a duplicate press was absorbed by the idempotent guard.
    pub fn is_duplicate(self) -> bool {
        matches!(self, Self::AlreadyPending { .. })
    }
}

/// Summary of automatic transitions performed during [`ActionFeedbackTracker::tick`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickSummary {
    /// Actions that exceeded their bounded `timeout_ms` and auto-transitioned
    /// to `Failed { retryable: true, .. }`.
    pub timed_out: Vec<AsyncActionKind>,
    /// Completed (`Succeeded` / `Cancelled`) banners that auto-expired back to
    /// `Idle` after `banner_expire_ms`.
    pub expired: Vec<AsyncActionKind>,
}

impl TickSummary {
    /// Returns `true` if any action changed state during the tick (meaning the
    /// UI should repaint).
    pub fn changed(&self) -> bool {
        !self.timed_out.is_empty() || !self.expired.is_empty()
    }
}

/// Multi-key optimistic async action state machine.
///
/// Tracks independent [`AsyncActionKind`] slots concurrently, enforces
/// idempotent double-submit protection, bounded timeouts, clean cancellation,
/// 3,500 ms banner auto-expiry, and `FramePacer` spinner queries.
#[derive(Clone, Debug)]
pub struct ActionFeedbackTracker {
    actions: BTreeMap<AsyncActionKind, ActionFeedbackPhase>,
    locale: FeedbackLocale,
    banner_expire_ms: u64,
}

impl Default for ActionFeedbackTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionFeedbackTracker {
    /// Create a new tracker with English default timeout copy and 3,500 ms
    /// completed banner auto-expiry.
    pub fn new() -> Self {
        Self {
            actions: BTreeMap::new(),
            locale: FeedbackLocale::En,
            banner_expire_ms: BANNER_AUTO_EXPIRE_MS,
        }
    }

    /// Create a new tracker configured for `locale`.
    pub fn with_locale(locale: FeedbackLocale) -> Self {
        Self {
            locale,
            ..Self::new()
        }
    }

    /// Update the active locale used for auto-generated timeout messages.
    pub fn set_locale(&mut self, locale: FeedbackLocale) {
        self.locale = locale;
    }

    /// Current locale used by this tracker.
    pub fn locale(&self) -> FeedbackLocale {
        self.locale
    }

    /// Begin an action using its built-in default timeout, cancellability, and
    /// localized labels.
    ///
    /// If `kind` is already `Pending`, this is an idempotent no-op and returns
    /// [`BeginOutcome::AlreadyPending`].
    pub fn begin(&mut self, kind: AsyncActionKind, now_ms: u64) -> BeginOutcome {
        let (label_zh, label_en) = kind.default_labels();
        self.begin_with(
            kind,
            now_ms,
            kind.default_timeout_ms(),
            kind.default_cancellable(),
            label_zh,
            label_en,
        )
    }

    /// Begin an action with explicit timeout, cancellability, and localized
    /// progress labels.
    ///
    /// If `kind` is already `Pending`, this is an idempotent no-op and returns
    /// [`BeginOutcome::AlreadyPending`].
    pub fn begin_with(
        &mut self,
        kind: AsyncActionKind,
        now_ms: u64,
        timeout_ms: u64,
        cancellable: bool,
        label_zh: &'static str,
        label_en: &'static str,
    ) -> BeginOutcome {
        if let Some(ActionFeedbackPhase::Pending {
            started_ms,
            timeout_ms: active_timeout,
            ..
        }) = self.actions.get(&kind)
        {
            let elapsed_ms = now_ms.saturating_sub(*started_ms);
            let remaining_ms = active_timeout.saturating_sub(elapsed_ms);
            return BeginOutcome::AlreadyPending {
                elapsed_ms,
                remaining_ms,
                ack: ImmediateAck::busy_guard(),
            };
        }

        self.actions.insert(
            kind,
            ActionFeedbackPhase::Pending {
                started_ms: now_ms,
                timeout_ms,
                cancellable,
                label_zh,
                label_en,
            },
        );
        BeginOutcome::Started(ImmediateAck::started())
    }

    /// Retry a failed action if it is marked `retryable == true` (or start it
    /// if `Idle` / `Cancelled` / `Succeeded`). Returns
    /// [`BeginOutcome::NotRetryable`] if the action failed with
    /// `retryable == false`.
    pub fn retry(&mut self, kind: AsyncActionKind, now_ms: u64) -> BeginOutcome {
        if let Some(ActionFeedbackPhase::Failed {
            retryable: false, ..
        }) = self.actions.get(&kind)
        {
            return BeginOutcome::NotRetryable;
        }
        self.begin(kind, now_ms)
    }

    /// Transition a `Pending` action to `Succeeded`.
    ///
    /// Returns `Some(ImmediateAck)` if the action was `Pending` and
    /// transitioned, or `None` if a stale completion arrived after the action
    /// already timed out, was cancelled, or is idle.
    pub fn succeed(
        &mut self,
        kind: AsyncActionKind,
        now_ms: u64,
        message: impl Into<String>,
    ) -> Option<ImmediateAck> {
        if !matches!(self.actions.get(&kind), Some(ActionFeedbackPhase::Pending { .. })) {
            return None;
        }
        self.actions.insert(
            kind,
            ActionFeedbackPhase::Succeeded {
                finished_ms: now_ms,
                message: message.into(),
            },
        );
        Some(ImmediateAck::succeeded())
    }

    /// Transition a `Pending` action to `Failed`.
    ///
    /// Returns `Some(ImmediateAck)` if the action was `Pending` and
    /// transitioned, or `None` if the action was no longer `Pending`.
    pub fn fail(
        &mut self,
        kind: AsyncActionKind,
        now_ms: u64,
        reason: impl Into<String>,
        retryable: bool,
    ) -> Option<ImmediateAck> {
        if !matches!(self.actions.get(&kind), Some(ActionFeedbackPhase::Pending { .. })) {
            return None;
        }
        self.actions.insert(
            kind,
            ActionFeedbackPhase::Failed {
                finished_ms: now_ms,
                reason: reason.into(),
                retryable,
            },
        );
        Some(ImmediateAck::failed())
    }

    /// Cancel an in-flight action if it is `Pending` and `cancellable == true`.
    ///
    /// Returns `true` if the action transitioned to `Cancelled`, or `false` if
    /// it was not `Pending` or was marked `cancellable == false`.
    pub fn cancel(&mut self, kind: AsyncActionKind, now_ms: u64) -> bool {
        self.cancel_with_ack(kind, now_ms).is_some()
    }

    /// Cancel an in-flight cancellable action and return its immediate audio/haptic
    /// acknowledgment descriptor on transition.
    pub fn cancel_with_ack(&mut self, kind: AsyncActionKind, now_ms: u64) -> Option<ImmediateAck> {
        if !matches!(
            self.actions.get(&kind),
            Some(ActionFeedbackPhase::Pending {
                cancellable: true,
                ..
            })
        ) {
            return None;
        }
        self.actions
            .insert(kind, ActionFeedbackPhase::Cancelled { finished_ms: now_ms });
        Some(ImmediateAck::cancelled())
    }

    /// Manually dismiss any non-pending banner (`Succeeded`, `Failed`, or
    /// `Cancelled`) back to `Idle`. Does not interrupt a `Pending` action.
    pub fn dismiss(&mut self, kind: AsyncActionKind) -> bool {
        if matches!(
            self.actions.get(&kind),
            Some(
                ActionFeedbackPhase::Succeeded { .. }
                    | ActionFeedbackPhase::Failed { .. }
                    | ActionFeedbackPhase::Cancelled { .. }
            )
        ) {
            self.actions.remove(&kind);
            true
        } else {
            false
        }
    }

    /// Clear all tracked actions (e.g. on account logout or session reset).
    pub fn clear_all(&mut self) {
        self.actions.clear();
    }

    /// Advance the state machine to `now_ms`:
    /// - Any `Pending` action with `now_ms - started_ms >= timeout_ms`
    ///   automatically transitions to `Failed { retryable: true, .. }` so no
    ///   spinner can ever spin indefinitely.
    /// - Any `Succeeded` or `Cancelled` banner with
    ///   `now_ms - finished_ms >= 3500` ms auto-expires back to `Idle`.
    pub fn tick(&mut self, now_ms: u64) -> TickSummary {
        let mut summary = TickSummary::default();
        let mut to_timeout: Vec<(AsyncActionKind, u64)> = Vec::new();
        let mut to_expire: Vec<AsyncActionKind> = Vec::new();

        for (&kind, phase) in &self.actions {
            match phase {
                ActionFeedbackPhase::Pending {
                    started_ms,
                    timeout_ms,
                    ..
                } => {
                    if now_ms.saturating_sub(*started_ms) >= *timeout_ms {
                        to_timeout.push((kind, *timeout_ms));
                    }
                }
                ActionFeedbackPhase::Succeeded { finished_ms, .. }
                | ActionFeedbackPhase::Cancelled { finished_ms } => {
                    if now_ms.saturating_sub(*finished_ms) >= self.banner_expire_ms {
                        to_expire.push(kind);
                    }
                }
                ActionFeedbackPhase::Idle | ActionFeedbackPhase::Failed { .. } => {}
            }
        }

        for (kind, timeout_ms) in to_timeout {
            let reason = format_timeout_reason(kind, timeout_ms, self.locale);
            self.actions.insert(
                kind,
                ActionFeedbackPhase::Failed {
                    finished_ms: now_ms,
                    reason,
                    retryable: true,
                },
            );
            summary.timed_out.push(kind);
        }

        for kind in to_expire {
            self.actions.remove(&kind);
            summary.expired.push(kind);
        }

        summary
    }

    /// Returns `true` if any action is currently `Pending` (used by
    /// `FramePacer` to keep animation frames ticking while a spinner is active).
    pub fn has_active_spinner(&self) -> bool {
        self.actions.values().any(ActionFeedbackPhase::is_pending)
    }

    /// Returns `true` if any action has a non-`Idle` phase to display.
    pub fn has_visible_feedback(&self) -> bool {
        self.actions.values().any(|phase| !phase.is_idle())
    }

    /// Number of concurrently active (`Pending`) actions.
    pub fn active_spinner_count(&self) -> usize {
        self.actions
            .values()
            .filter(|phase| phase.is_pending())
            .count()
    }

    /// Returns the earliest timestamp (`ms`) at which the next automatic
    /// timeout or banner expiry will fire, for `FramePacer` wakeup scheduling.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.actions
            .values()
            .filter_map(|phase| match phase {
                ActionFeedbackPhase::Pending {
                    started_ms,
                    timeout_ms,
                    ..
                } => Some(started_ms.saturating_add(*timeout_ms)),
                ActionFeedbackPhase::Succeeded { finished_ms, .. }
                | ActionFeedbackPhase::Cancelled { finished_ms } => {
                    Some(finished_ms.saturating_add(self.banner_expire_ms))
                }
                ActionFeedbackPhase::Idle | ActionFeedbackPhase::Failed { .. } => None,
            })
            .min()
    }

    /// Inspect the current phase of `kind` (`Idle` when untracked).
    pub fn phase(&self, kind: AsyncActionKind) -> &ActionFeedbackPhase {
        self.actions.get(&kind).unwrap_or(&IDLE_PHASE)
    }

    /// Normalized `[0.0, 1.0]` elapsed progress for a `Pending` action, or
    /// `None` if `kind` is not `Pending`.
    pub fn pending_progress(&self, kind: AsyncActionKind, now_ms: u64) -> Option<f32> {
        match self.actions.get(&kind) {
            Some(ActionFeedbackPhase::Pending {
                started_ms,
                timeout_ms,
                ..
            }) => {
                if *timeout_ms == 0 {
                    Some(1.0)
                } else {
                    let elapsed = now_ms.saturating_sub(*started_ms);
                    Some((elapsed as f32 / *timeout_ms as f32).clamp(0.0, 1.0))
                }
            }
            _ => None,
        }
    }

    /// Localized status string for `kind` in the requested `locale`, or `None`
    /// if `kind` is `Idle`.
    pub fn status_text(&self, kind: AsyncActionKind, locale: FeedbackLocale) -> Option<String> {
        self.phase(kind).localized_status(locale)
    }

    /// Localized status string for `kind` using the tracker's configured locale.
    pub fn current_status_text(&self, kind: AsyncActionKind) -> Option<String> {
        self.status_text(kind, self.locale)
    }

    /// Iterate over all non-`Idle` tracked actions in deterministic order.
    pub fn active_entries(&self) -> impl Iterator<Item = (AsyncActionKind, &ActionFeedbackPhase)> {
        self.actions
            .iter()
            .filter(|(_, phase)| !phase.is_idle())
            .map(|(&kind, phase)| (kind, phase))
    }
}

fn format_timeout_reason(kind: AsyncActionKind, timeout_ms: u64, locale: FeedbackLocale) -> String {
    let name = kind.display_name(locale);
    let secs = timeout_ms.div_ceil(1_000);
    match locale {
        FeedbackLocale::ZhCn => {
            if timeout_ms < 1_000 {
                format!("{name}超时（{timeout_ms} 毫秒），请重试")
            } else {
                format!("{name}超时（{secs} 秒），请重试")
            }
        }
        FeedbackLocale::En => {
            if timeout_ms < 1_000 {
                format!("{name} timed out after {timeout_ms}ms — please retry")
            } else {
                format!("{name} timed out after {secs}s — please retry")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_submit_is_prevented_while_pending() {
        let mut tracker = ActionFeedbackTracker::new();

        let first = tracker.begin(AsyncActionKind::WifiConnect, 1_000);
        assert_eq!(first, BeginOutcome::Started(ImmediateAck::started()));
        assert!(first.is_started());
        assert!(tracker.has_active_spinner());

        // Second press 120 ms later must be suppressed without resetting started_ms.
        let second = tracker.begin(AsyncActionKind::WifiConnect, 1_120);
        assert_eq!(
            second,
            BeginOutcome::AlreadyPending {
                elapsed_ms: 120,
                remaining_ms: AsyncActionKind::WifiConnect.default_timeout_ms() - 120,
                ack: ImmediateAck::busy_guard(),
            }
        );
        assert!(second.is_duplicate());
        assert!(!second.is_started());

        match tracker.phase(AsyncActionKind::WifiConnect) {
            ActionFeedbackPhase::Pending { started_ms, .. } => {
                assert_eq!(*started_ms, 1_000);
            }
            other => panic!("expected Pending with original started_ms, got {other:?}"),
        }
    }

    #[test]
    fn bounded_timeout_auto_fails_stalled_action_and_stops_spinner() {
        let mut tracker = ActionFeedbackTracker::with_locale(FeedbackLocale::ZhCn);

        let started = tracker.begin_with(
            AsyncActionKind::ClockSync,
            5_000,
            4_000,
            true,
            "正在同步系统时间…",
            "Syncing system clock...",
        );
        assert!(started.is_started());
        assert!(tracker.has_active_spinner());
        assert_eq!(tracker.next_deadline_ms(), Some(9_000));

        // 1 ms before timeout: still pending.
        let before = tracker.tick(8_999);
        assert!(!before.changed());
        assert!(tracker.has_active_spinner());

        // Exactly at timeout: auto-fails as retryable and clears spinner.
        let at_timeout = tracker.tick(9_000);
        assert_eq!(at_timeout.timed_out, vec![AsyncActionKind::ClockSync]);
        assert!(at_timeout.expired.is_empty());
        assert!(!tracker.has_active_spinner());

        match tracker.phase(AsyncActionKind::ClockSync) {
            ActionFeedbackPhase::Failed {
                finished_ms,
                reason,
                retryable,
            } => {
                assert_eq!(*finished_ms, 9_000);
                assert!(*retryable);
                assert!(reason.contains("时间同步超时"));
                assert!(reason.contains("4 秒"));
            }
            other => panic!("expected Failed after timeout, got {other:?}"),
        }

        // Stale backend completion arriving after timeout must be ignored.
        assert_eq!(
            tracker.succeed(AsyncActionKind::ClockSync, 9_500, "Late OK"),
            None
        );

        // User can retry a timed-out action cleanly.
        let retried = tracker.retry(AsyncActionKind::ClockSync, 10_000);
        assert!(retried.is_started());
        assert!(tracker.has_active_spinner());
    }

    #[test]
    fn cancellable_vs_non_cancellable_actions() {
        let mut tracker = ActionFeedbackTracker::new();

        // WifiConnect is cancellable by default.
        assert!(tracker.begin(AsyncActionKind::WifiConnect, 100).is_started());
        assert!(tracker.phase(AsyncActionKind::WifiConnect).is_cancellable());
        assert!(tracker.cancel(AsyncActionKind::WifiConnect, 450));
        assert_eq!(
            tracker.phase(AsyncActionKind::WifiConnect),
            &ActionFeedbackPhase::Cancelled { finished_ms: 450 }
        );
        assert_eq!(
            tracker.status_text(AsyncActionKind::WifiConnect, FeedbackLocale::ZhCn),
            Some("已取消".to_owned())
        );
        assert_eq!(
            tracker.status_text(AsyncActionKind::WifiConnect, FeedbackLocale::En),
            Some("Cancelled".to_owned())
        );

        // Second cancel on already-cancelled action is a no-op.
        assert!(!tracker.cancel(AsyncActionKind::WifiConnect, 500));

        // CacheClear is non-cancellable by default.
        assert!(tracker.begin(AsyncActionKind::CacheClear, 200).is_started());
        assert!(!tracker.phase(AsyncActionKind::CacheClear).is_cancellable());
        assert!(!tracker.cancel(AsyncActionKind::CacheClear, 300));
        assert!(tracker.phase(AsyncActionKind::CacheClear).is_pending());
        assert!(tracker.has_active_spinner());

        // Cancelled banner auto-expires after 3,500 ms while CacheClear stays Pending.
        let tick = tracker.tick(450 + BANNER_AUTO_EXPIRE_MS);
        assert_eq!(tick.expired, vec![AsyncActionKind::WifiConnect]);
        assert_eq!(
            tracker.phase(AsyncActionKind::WifiConnect),
            &ActionFeedbackPhase::Idle
        );
        assert!(tracker.phase(AsyncActionKind::CacheClear).is_pending());
    }

    #[test]
    fn success_banner_auto_expires_after_3500_ms() {
        let mut tracker = ActionFeedbackTracker::new();

        assert!(tracker.begin(AsyncActionKind::WishlistToggle, 1_000).is_started());
        let ack = tracker.succeed(AsyncActionKind::WishlistToggle, 1_250, "Added to wishlist");
        assert_eq!(ack, Some(ImmediateAck::succeeded()));
        assert!(!tracker.has_active_spinner());
        assert!(tracker.has_visible_feedback());
        assert_eq!(
            tracker.next_deadline_ms(),
            Some(1_250 + BANNER_AUTO_EXPIRE_MS)
        );

        // At +3,499 ms banner is still visible.
        let just_before = tracker.tick(1_250 + BANNER_AUTO_EXPIRE_MS - 1);
        assert!(!just_before.changed());
        assert!(matches!(
            tracker.phase(AsyncActionKind::WishlistToggle),
            ActionFeedbackPhase::Succeeded { .. }
        ));

        // At +3,500 ms banner expires back to Idle.
        let at_expiry = tracker.tick(1_250 + BANNER_AUTO_EXPIRE_MS);
        assert_eq!(at_expiry.expired, vec![AsyncActionKind::WishlistToggle]);
        assert_eq!(
            tracker.phase(AsyncActionKind::WishlistToggle),
            &ActionFeedbackPhase::Idle
        );
        assert!(!tracker.has_visible_feedback());
        assert_eq!(tracker.next_deadline_ms(), None);
    }

    #[test]
    fn concurrent_independent_actions_never_stomp_each_other() {
        let mut tracker = ActionFeedbackTracker::new();

        assert!(tracker.begin(AsyncActionKind::DeckyReload, 1_000).is_started());
        assert!(tracker.begin(AsyncActionKind::WishlistToggle, 1_100).is_started());
        assert!(tracker.begin(AsyncActionKind::CloudResync, 1_200).is_started());
        assert_eq!(tracker.active_spinner_count(), 3);
        assert!(tracker.has_active_spinner());

        // WishlistToggle succeeds quickly; DeckyReload and CloudResync stay Pending.
        assert!(tracker
            .succeed(AsyncActionKind::WishlistToggle, 1_400, "已加入愿望单")
            .is_some());
        assert_eq!(tracker.active_spinner_count(), 2);
        assert!(tracker.phase(AsyncActionKind::DeckyReload).is_pending());
        assert!(tracker.phase(AsyncActionKind::CloudResync).is_pending());

        // CloudResync fails with a non-retryable error; retry is refused, DeckyReload unaffected.
        assert!(tracker
            .fail(AsyncActionKind::CloudResync, 2_000, "Account offline", false)
            .is_some());
        assert_eq!(
            tracker.retry(AsyncActionKind::CloudResync, 2_100),
            BeginOutcome::NotRetryable
        );
        assert_eq!(tracker.active_spinner_count(), 1);
        assert!(tracker.phase(AsyncActionKind::DeckyReload).is_pending());

        // At 1_400 + 3_500 = 4_900 ms, WishlistToggle expires; DeckyReload is still pending;
        // CloudResync error banner remains visible until dismissed.
        let tick = tracker.tick(4_900);
        assert_eq!(tick.expired, vec![AsyncActionKind::WishlistToggle]);
        assert!(tick.timed_out.is_empty());
        assert_eq!(
            tracker.phase(AsyncActionKind::WishlistToggle),
            &ActionFeedbackPhase::Idle
        );
        assert!(tracker.phase(AsyncActionKind::DeckyReload).is_pending());
        assert!(matches!(
            tracker.phase(AsyncActionKind::CloudResync),
            ActionFeedbackPhase::Failed {
                retryable: false,
                ..
            }
        ));

        // Dismissing CloudResync clears only CloudResync.
        assert!(tracker.dismiss(AsyncActionKind::CloudResync));
        assert!(!tracker.dismiss(AsyncActionKind::DeckyReload));
        assert!(tracker.has_active_spinner());
    }

    #[test]
    fn localized_strings_and_progress_helpers() {
        let mut tracker = ActionFeedbackTracker::new();
        assert_eq!(
            FeedbackLocale::from_lang_tag("zh-CN"),
            FeedbackLocale::ZhCn
        );
        assert_eq!(
            FeedbackLocale::from_lang_tag("schinese"),
            FeedbackLocale::ZhCn
        );
        assert_eq!(FeedbackLocale::from_lang_tag("en-US"), FeedbackLocale::En);

        tracker.begin_with(
            AsyncActionKind::ProtonPreflight,
            10_000,
            20_000,
            true,
            "正在准备 Proton 环境…",
            "Running Proton preflight...",
        );
        assert_eq!(
            tracker.status_text(AsyncActionKind::ProtonPreflight, FeedbackLocale::ZhCn),
            Some("正在准备 Proton 环境…".to_owned())
        );
        assert_eq!(
            tracker.status_text(AsyncActionKind::ProtonPreflight, FeedbackLocale::En),
            Some("Running Proton preflight...".to_owned())
        );
        assert_eq!(
            tracker.pending_progress(AsyncActionKind::ProtonPreflight, 15_000),
            Some(0.25)
        );
        assert_eq!(
            tracker.pending_progress(AsyncActionKind::ProtonPreflight, 40_000),
            Some(1.0)
        );
        // Non-monotonic timestamp must saturate cleanly without panicking.
        assert_eq!(
            tracker.pending_progress(AsyncActionKind::ProtonPreflight, 9_000),
            Some(0.0)
        );
    }

    #[test]
    fn cancel_with_ack_and_ui_feedback_mapping_are_consistent() {
        let mut tracker = ActionFeedbackTracker::new();
        assert!(tracker.begin(AsyncActionKind::WifiConnect, 100).is_started());
        let ack = tracker
            .cancel_with_ack(AsyncActionKind::WifiConnect, 250)
            .expect("cancellable action returns ImmediateAck");
        assert_eq!(ack, ImmediateAck::cancelled());
        assert_eq!(
            ack.ui_feedback_event(),
            super::super::ui_feedback::UiFeedbackEvent::Back
        );
        assert_eq!(
            ImmediateAck::started().ui_feedback_event(),
            super::super::ui_feedback::UiFeedbackEvent::Confirm
        );
        assert_eq!(
            ImmediateAck::failed().ui_feedback_event(),
            super::super::ui_feedback::UiFeedbackEvent::BoundaryBump
        );
    }
}
