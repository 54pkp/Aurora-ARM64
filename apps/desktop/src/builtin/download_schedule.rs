//! Pure, deterministic Steam Game Mode download scheduler and bandwidth throttle evaluator.
//!
//! Evaluates:
//! - Daily allowed update time windows (including midnight-wrapping windows like `23:00–07:00`),
//! - Global and per-game "allow background downloads while playing" overrides,
//! - User-initiated manual download precedence over background auto-updates (`L09`),
//! - Exact byte/sec bandwidth caps from KiB/s settings with localized display formatting.

#![allow(dead_code)]

use client::download as client_download;
use i18n::{Lang, t};
use serde::{Deserialize, Serialize};

/// Number of bytes in one kibibyte (KiB).
pub const BYTES_PER_KIB: u64 = 1024;
const BYTES_PER_MIB: u64 = 1024 * 1024;
const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;
const MINUTES_PER_DAY: u16 = 24 * 60;

/// Local wall-clock time of day (`00:00`..=`23:59`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LocalTime {
    pub hour: u8,
    pub minute: u8,
}

impl LocalTime {
    /// Construct a normalized local time (`hour % 24`, `minute` clamped to `0..=59`).
    pub const fn new(hour: u8, minute: u8) -> Self {
        Self {
            hour: hour % 24,
            minute: if minute > 59 { 59 } else { minute },
        }
    }

    /// Construct a local time on the hour (`HH:00`).
    pub const fn from_hour(hour: u8) -> Self {
        Self::new(hour, 0)
    }

    /// Total minutes elapsed since local midnight (`0..1440`).
    pub const fn minutes_since_midnight(self) -> u16 {
        let h = (self.hour % 24) as u16;
        let m = (if self.minute > 59 { 59 } else { self.minute }) as u16;
        h * 60 + m
    }
}

/// Half-open daily time window `[start, end)` in local wall-clock time.
///
/// Supports midnight-wrapping windows (e.g. `23:00–07:00`) where `start > end`.
/// When `start == end`, the window spans the full 24-hour day and is always open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub start: LocalTime,
    pub end: LocalTime,
}

impl TimeWindow {
    /// Create a time window from explicit start and end times.
    pub const fn new(start: LocalTime, end: LocalTime) -> Self {
        Self { start, end }
    }

    /// Create an hour-aligned window `[start_hour:00, end_hour:00)`.
    pub const fn from_hours(start_hour: u8, end_hour: u8) -> Self {
        Self {
            start: LocalTime::from_hour(start_hour),
            end: LocalTime::from_hour(end_hour),
        }
    }

    /// Returns `true` if `now` falls inside this half-open window `[start, end)`.
    pub const fn contains(self, now: LocalTime) -> bool {
        let s = self.start.minutes_since_midnight();
        let e = self.end.minutes_since_midnight();
        let t = now.minutes_since_midnight();
        if s == e {
            true
        } else if s < e {
            t >= s && t < e
        } else {
            // Midnight wrap (e.g. 23:00–07:00): inside from start..24:00 or 00:00..end.
            t >= s || t < e
        }
    }

    /// Whole minutes until this window next opens, or `0` if `now` is already inside it.
    pub const fn minutes_until_open(self, now: LocalTime) -> u16 {
        if self.contains(now) {
            return 0;
        }
        let s = self.start.minutes_since_midnight();
        let t = now.minutes_since_midnight();
        if s >= t {
            s - t
        } else {
            (MINUTES_PER_DAY - t) + s
        }
    }
}

/// Per-game override for allowing background downloads while a game is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BackgroundDownloadOverride {
    /// Inherit the global `DownloadSchedulePolicy::allow_while_playing` setting.
    #[default]
    UseGlobal,
    /// Always allow background downloads while this game is active.
    AlwaysAllow,
    /// Never allow background downloads while this game is active.
    NeverAllow,
}

impl BackgroundDownloadOverride {
    /// Resolve whether background downloads are allowed while playing given the global policy.
    pub const fn allows_while_playing(self, global_allow: bool) -> bool {
        match self {
            Self::UseGlobal => global_allow,
            Self::AlwaysAllow => true,
            Self::NeverAllow => false,
        }
    }
}

/// Whether a download was started directly by the user or queued as a background auto-update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DownloadTrigger {
    /// Explicitly initiated or resumed by the user (always allowed immediately).
    Manual,
    /// Background automatic update (`L09`).
    #[default]
    AutoUpdate,
}

/// Configuration policy for Steam Game Mode download scheduling and throttling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadSchedulePolicy {
    /// Master switch for background auto-updates (`L09`).
    pub auto_updates_enabled: bool,
    /// Global setting for allowing background downloads while a game is running.
    pub allow_while_playing: bool,
    /// Optional daily time window during which background auto-updates may run.
    /// `None` means auto-updates are allowed at any time of day.
    pub allowed_window: Option<TimeWindow>,
    /// Whether bandwidth throttling is enabled.
    pub limit_bandwidth: bool,
    /// Configured bandwidth cap in KiB/s (`1 KiB = 1024 bytes`).
    /// Ignored when `limit_bandwidth` is `false` or when set to `0`.
    pub limit_kib_per_sec: u32,
}

impl Default for DownloadSchedulePolicy {
    fn default() -> Self {
        Self {
            auto_updates_enabled: true,
            allow_while_playing: false,
            allowed_window: None,
            limit_bandwidth: false,
            limit_kib_per_sec: 10_240,
        }
    }
}

impl DownloadSchedulePolicy {
    /// Build a policy from persisted [`super::downloads::DownloadSettings`] and the global
    /// auto-updates flag.
    pub fn from_settings(
        settings: &super::downloads::DownloadSettings,
        auto_updates_enabled: bool,
    ) -> Self {
        Self {
            auto_updates_enabled,
            allow_while_playing: settings.while_playing,
            allowed_window: settings
                .schedule
                .then(|| TimeWindow::from_hours(settings.schedule_from, settings.schedule_to)),
            limit_bandwidth: settings.limit_bandwidth,
            limit_kib_per_sec: settings.limit_kbps,
        }
    }

    /// Compute the exact byte/sec bandwidth cap from the KiB/s policy settings.
    ///
    /// Returns `None` when throttling is disabled or when `limit_kib_per_sec == 0`.
    pub const fn cap_bytes_per_sec(&self) -> Option<u64> {
        if !self.limit_bandwidth || self.limit_kib_per_sec == 0 {
            None
        } else {
            Some(self.limit_kib_per_sec as u64 * BYTES_PER_KIB)
        }
    }
}

/// Runtime context evaluated against a [`DownloadSchedulePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleContext {
    /// Current local wall-clock time (`00:00`..=`23:59`).
    pub now: LocalTime,
    /// Whether the download is user-initiated or a background auto-update.
    pub trigger: DownloadTrigger,
    /// Whether any game is currently running.
    pub is_playing: bool,
    /// Per-game background-download override for the active game.
    pub per_game_override: BackgroundDownloadOverride,
}

impl Default for ScheduleContext {
    fn default() -> Self {
        Self {
            now: LocalTime::from_hour(0),
            trigger: DownloadTrigger::AutoUpdate,
            is_playing: false,
            per_game_override: BackgroundDownloadOverride::UseGlobal,
        }
    }
}

/// Reason a background auto-update was deferred by the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferReason {
    /// Master auto-updates toggle is disabled (`L09`).
    AutoUpdatesDisabled,
    /// A game is running and background downloads are disallowed by the effective policy.
    BlockedWhilePlaying,
    /// Current local time falls outside the configured allowed update window.
    OutsideScheduleWindow {
        /// Local time when the next allowed update window begins.
        opens_at: LocalTime,
        /// Whole minutes remaining until `opens_at`.
        minutes_until_open: u16,
    },
}

/// Deterministic outcome of [`evaluate_download_schedule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleDecision {
    /// Download may proceed immediately with the optional exact byte/sec cap (`None` = unlimited).
    Allow { cap_bytes_per_sec: Option<u64> },
    /// Download should remain deferred until the blocking condition clears.
    Defer { reason: DeferReason },
}

impl ScheduleDecision {
    /// Returns `true` when the download is permitted to run immediately.
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow { .. })
    }

    /// Returns the effective byte/sec bandwidth cap if allowed, or `None` if unlimited or deferred.
    pub const fn cap_bytes_per_sec(self) -> Option<u64> {
        match self {
            Self::Allow { cap_bytes_per_sec } => cap_bytes_per_sec,
            Self::Defer { .. } => None,
        }
    }

    /// Returns the deferral reason if deferred, or `None` if allowed.
    pub const fn defer_reason(self) -> Option<DeferReason> {
        match self {
            Self::Allow { .. } => None,
            Self::Defer { reason } => Some(reason),
        }
    }
}

/// Pure, deterministic evaluator for Steam Game Mode download scheduling and throttling.
///
/// Precedence rules:
/// 1. User-initiated manual downloads (`DownloadTrigger::Manual`) are always permitted
///    immediately, bypassing auto-update disablement, gameplay blocks, and schedule windows,
///    while still enforcing the configured bandwidth cap.
/// 2. Background auto-updates (`DownloadTrigger::AutoUpdate`) are evaluated in order:
///    - `policy.auto_updates_enabled` must be `true`,
///    - when `ctx.is_playing` is `true`, `ctx.per_game_override` resolved against
///      `policy.allow_while_playing` must allow background downloads,
///    - when `policy.allowed_window` is `Some(window)`, `ctx.now` must be inside `[start, end)`.
pub const fn evaluate_download_schedule(
    policy: &DownloadSchedulePolicy,
    ctx: &ScheduleContext,
) -> ScheduleDecision {
    let cap_bytes_per_sec = policy.cap_bytes_per_sec();

    if matches!(ctx.trigger, DownloadTrigger::Manual) {
        return ScheduleDecision::Allow { cap_bytes_per_sec };
    }

    if !policy.auto_updates_enabled {
        return ScheduleDecision::Defer {
            reason: DeferReason::AutoUpdatesDisabled,
        };
    }

    if ctx.is_playing && !ctx.per_game_override.allows_while_playing(policy.allow_while_playing) {
        return ScheduleDecision::Defer {
            reason: DeferReason::BlockedWhilePlaying,
        };
    }

    if let Some(window) = policy.allowed_window {
        if !window.contains(ctx.now) {
            return ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: window.start,
                    minutes_until_open: window.minutes_until_open(ctx.now),
                },
            };
        }
    }

    ScheduleDecision::Allow { cap_bytes_per_sec }
}

/// Format an optional exact byte/sec bandwidth cap for display in the given UI language.
///
/// - `None` or `Some(0)` formats as localized unlimited (`"不限速"` in Simplified Chinese,
///   `"Unlimited"` in English).
/// - Non-zero caps format using binary units (`B/s`, `KB/s`, `MB/s`, `GB/s`) matching Steam's
///   display style (e.g. `10_485_760 B/s` -> `"10.0 MB/s"`).
pub fn format_bandwidth_cap(cap_bytes_per_sec: Option<u64>, lang: Lang) -> String {
    let Some(bytes) = cap_bytes_per_sec.filter(|&b| b > 0) else {
        return match lang {
            Lang::SimplifiedChinese => "不限速".to_string(),
            Lang::English => "Unlimited".to_string(),
            Lang::French => "Illimité".to_string(),
            Lang::Spanish => "Sin límite".to_string(),
            Lang::Russian => "Без ограничений".to_string(),
        };
    };

    if bytes >= BYTES_PER_GIB {
        format!("{:.1} GB/s", bytes as f64 / BYTES_PER_GIB as f64)
    } else if bytes >= BYTES_PER_MIB {
        format!("{:.1} MB/s", bytes as f64 / BYTES_PER_MIB as f64)
    } else if bytes >= BYTES_PER_KIB {
        if bytes % BYTES_PER_KIB == 0 {
            format!("{} KB/s", bytes / BYTES_PER_KIB)
        } else {
            format!("{:.1} KB/s", bytes as f64 / BYTES_PER_KIB as f64)
        }
    } else {
        format!("{bytes} B/s")
    }
}

/// Convenience wrapper around [`format_bandwidth_cap`] using the active [`i18n::language`].
pub fn format_bandwidth_cap_current(cap_bytes_per_sec: Option<u64>) -> String {
    format_bandwidth_cap(cap_bytes_per_sec, i18n::language())
}

/// Localized section title for download scheduling UI.
pub fn schedule_label() -> &'static str {
    t!("Download schedule")
}

impl From<LocalTime> for client_download::LocalClockTime {
    fn from(value: LocalTime) -> Self {
        Self::new(value.hour, value.minute)
    }
}

impl From<client_download::LocalClockTime> for LocalTime {
    fn from(value: client_download::LocalClockTime) -> Self {
        Self::new(value.hour, value.minute)
    }
}

impl From<TimeWindow> for client_download::ScheduleWindow {
    fn from(value: TimeWindow) -> Self {
        Self::new(value.start.into(), value.end.into())
    }
}

impl From<BackgroundDownloadOverride> for client_download::GameplayThrottleOverride {
    fn from(value: BackgroundDownloadOverride) -> Self {
        match value {
            BackgroundDownloadOverride::UseGlobal => Self::UseGlobal,
            BackgroundDownloadOverride::AlwaysAllow => Self::AlwaysAllow,
            BackgroundDownloadOverride::NeverAllow => Self::NeverAllow,
        }
    }
}

impl From<DownloadTrigger> for client_download::DownloadTriggerKind {
    fn from(value: DownloadTrigger) -> Self {
        match value {
            DownloadTrigger::Manual => Self::Manual,
            DownloadTrigger::AutoUpdate => Self::AutoUpdate,
        }
    }
}

impl From<DownloadSchedulePolicy> for client_download::ThrottlePolicy {
    fn from(value: DownloadSchedulePolicy) -> Self {
        Self {
            auto_updates_enabled: value.auto_updates_enabled,
            allow_while_playing: value.allow_while_playing,
            allowed_window: value.allowed_window.map(Into::into),
            limit_bandwidth: value.limit_bandwidth,
            limit_kib_per_sec: value.limit_kib_per_sec,
        }
    }
}

impl From<ScheduleContext> for client_download::ThrottleContext {
    fn from(value: ScheduleContext) -> Self {
        Self {
            now: value.now.into(),
            trigger: value.trigger.into(),
            is_playing: value.is_playing,
            per_game_override: value.per_game_override.into(),
        }
    }
}

impl From<client_download::ThrottleDeferReason> for DeferReason {
    fn from(value: client_download::ThrottleDeferReason) -> Self {
        match value {
            client_download::ThrottleDeferReason::AutoUpdatesDisabled => Self::AutoUpdatesDisabled,
            client_download::ThrottleDeferReason::BlockedWhilePlaying => Self::BlockedWhilePlaying,
            client_download::ThrottleDeferReason::OutsideScheduleWindow {
                opens_at,
                minutes_until_open,
            } => Self::OutsideScheduleWindow {
                opens_at: opens_at.into(),
                minutes_until_open,
            },
        }
    }
}

impl From<client_download::ThrottleDecision> for ScheduleDecision {
    fn from(value: client_download::ThrottleDecision) -> Self {
        match value {
            client_download::ThrottleDecision::Allow { cap_bytes_per_sec, .. } => {
                Self::Allow { cap_bytes_per_sec }
            }
            client_download::ThrottleDecision::Defer { reason } => Self::Defer {
                reason: reason.into(),
            },
        }
    }
}

/// Push `policy` into `client::download`'s active throttle policy.
pub fn sync_policy_to_client(policy: &DownloadSchedulePolicy) {
    client_download::set_active_throttle_policy((*policy).into());
}

/// Push a bandwidth limit in KiB/s (`0` = unlimited) directly to `client::download`.
pub fn sync_speed_limit_to_client(limit_kib_per_sec: u32) {
    client_download::set_speed_limit(limit_kib_per_sec);
}

/// Evaluate `policy` against `ctx` through `client::download::evaluate_throttle`.
pub fn evaluate_via_client(
    policy: &DownloadSchedulePolicy,
    ctx: &ScheduleContext,
) -> ScheduleDecision {
    let client_policy: client_download::ThrottlePolicy = (*policy).into();
    let client_ctx: client_download::ThrottleContext = (*ctx).into();
    client_download::evaluate_throttle(&client_policy, &client_ctx).into()
}

/// Evaluate the currently synced `client::download` throttle policy against `ctx`.
pub fn evaluate_active_via_client(ctx: &ScheduleContext) -> ScheduleDecision {
    let client_ctx: client_download::ThrottleContext = (*ctx).into();
    client_download::evaluate_active_throttle(&client_ctx).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daytime_window_enforces_half_open_boundaries() {
        let policy = DownloadSchedulePolicy {
            allowed_window: Some(TimeWindow::from_hours(1, 7)),
            ..Default::default()
        };

        let before = evaluate_download_schedule(
            &policy,
            &ScheduleContext { now: LocalTime::new(0, 59), ..Default::default() },
        );
        assert_eq!(
            before,
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(1),
                    minutes_until_open: 1,
                },
            }
        );

        assert!(
            evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: LocalTime::new(1, 0), ..Default::default() },
            )
            .is_allowed()
        );
        assert!(
            evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: LocalTime::new(6, 59), ..Default::default() },
            )
            .is_allowed()
        );

        let at_end = evaluate_download_schedule(
            &policy,
            &ScheduleContext { now: LocalTime::new(7, 0), ..Default::default() },
        );
        assert_eq!(
            at_end,
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(1),
                    minutes_until_open: 18 * 60,
                },
            }
        );
    }

    #[test]
    fn midnight_wrapping_window_handles_before_and_after_midnight() {
        let policy = DownloadSchedulePolicy {
            allowed_window: Some(TimeWindow::from_hours(23, 7)),
            ..Default::default()
        };

        // 22:59 -> 1 minute before window opens.
        assert_eq!(
            evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: LocalTime::new(22, 59), ..Default::default() },
            ),
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(23),
                    minutes_until_open: 1,
                },
            }
        );

        // Inside across midnight: 23:00, 23:59, 00:00, 03:30, 06:59.
        for t in [
            LocalTime::new(23, 0),
            LocalTime::new(23, 59),
            LocalTime::new(0, 0),
            LocalTime::new(3, 30),
            LocalTime::new(6, 59),
        ] {
            let decision = evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: t, ..Default::default() },
            );
            assert!(decision.is_allowed(), "expected {t:?} to be inside 23:00-07:00");
        }

        // 07:00 -> exclusive end, 16 hours until 23:00.
        assert_eq!(
            evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: LocalTime::new(7, 0), ..Default::default() },
            ),
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(23),
                    minutes_until_open: 16 * 60,
                },
            }
        );

        // Midday 15:00 -> 8 hours until 23:00.
        assert_eq!(
            evaluate_download_schedule(
                &policy,
                &ScheduleContext { now: LocalTime::new(15, 0), ..Default::default() },
            ),
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(23),
                    minutes_until_open: 8 * 60,
                },
            }
        );
    }

    #[test]
    fn midnight_boundary_and_equal_start_end_windows() {
        // Window ending exactly at midnight: 23:00–00:00.
        let late = TimeWindow::from_hours(23, 0);
        assert!(!late.contains(LocalTime::new(22, 59)));
        assert!(late.contains(LocalTime::new(23, 0)));
        assert!(late.contains(LocalTime::new(23, 59)));
        assert!(!late.contains(LocalTime::new(0, 0)));
        assert_eq!(late.minutes_until_open(LocalTime::new(0, 0)), 23 * 60);

        // Window starting exactly at midnight: 00:00–07:00.
        let early = TimeWindow::from_hours(0, 7);
        assert!(early.contains(LocalTime::new(0, 0)));
        assert!(early.contains(LocalTime::new(6, 59)));
        assert!(!early.contains(LocalTime::new(7, 0)));
        assert_eq!(early.minutes_until_open(LocalTime::new(23, 30)), 30);

        // Equal start and end means full 24h window (always open).
        for w in [TimeWindow::from_hours(0, 0), TimeWindow::from_hours(2, 2)] {
            for hour in 0..24 {
                let t = LocalTime::new(hour, 30);
                assert!(w.contains(t));
                assert_eq!(w.minutes_until_open(t), 0);
            }
        }
    }

    #[test]
    fn manual_downloads_bypass_all_auto_update_blocks_while_keeping_cap() {
        let policy = DownloadSchedulePolicy {
            auto_updates_enabled: false,
            allow_while_playing: false,
            allowed_window: Some(TimeWindow::from_hours(23, 7)),
            limit_bandwidth: true,
            limit_kib_per_sec: 10_240,
        };

        let base = ScheduleContext {
            now: LocalTime::new(14, 0),
            trigger: DownloadTrigger::AutoUpdate,
            is_playing: true,
            per_game_override: BackgroundDownloadOverride::NeverAllow,
        };

        // Background auto-update is blocked.
        assert_eq!(
            evaluate_download_schedule(&policy, &base),
            ScheduleDecision::Defer { reason: DeferReason::AutoUpdatesDisabled }
        );

        // Manual download proceeds immediately with the configured 10 MiB/s cap.
        let manual = ScheduleContext { trigger: DownloadTrigger::Manual, ..base };
        assert_eq!(
            evaluate_download_schedule(&policy, &manual),
            ScheduleDecision::Allow { cap_bytes_per_sec: Some(10 * 1024 * 1024) }
        );
    }

    #[test]
    fn auto_update_deferral_precedence_is_deterministic() {
        let ctx = ScheduleContext {
            now: LocalTime::new(14, 0),
            trigger: DownloadTrigger::AutoUpdate,
            is_playing: true,
            per_game_override: BackgroundDownloadOverride::UseGlobal,
        };

        // 1. AutoUpdatesDisabled wins over BlockedWhilePlaying and OutsideScheduleWindow.
        let mut policy = DownloadSchedulePolicy {
            auto_updates_enabled: false,
            allow_while_playing: false,
            allowed_window: Some(TimeWindow::from_hours(23, 7)),
            ..Default::default()
        };
        assert_eq!(
            evaluate_download_schedule(&policy, &ctx).defer_reason(),
            Some(DeferReason::AutoUpdatesDisabled)
        );

        // 2. BlockedWhilePlaying wins over OutsideScheduleWindow.
        policy.auto_updates_enabled = true;
        assert_eq!(
            evaluate_download_schedule(&policy, &ctx).defer_reason(),
            Some(DeferReason::BlockedWhilePlaying)
        );

        // 3. Once playing is allowed, OutsideScheduleWindow applies.
        policy.allow_while_playing = true;
        assert_eq!(
            evaluate_download_schedule(&policy, &ctx).defer_reason(),
            Some(DeferReason::OutsideScheduleWindow {
                opens_at: LocalTime::from_hour(23),
                minutes_until_open: 9 * 60,
            })
        );
    }

    #[test]
    fn per_game_background_download_overrides_respect_global_and_active_play() {
        let base_ctx = ScheduleContext {
            now: LocalTime::new(3, 0),
            trigger: DownloadTrigger::AutoUpdate,
            is_playing: true,
            per_game_override: BackgroundDownloadOverride::UseGlobal,
        };

        // Global = false.
        let disallow_global = DownloadSchedulePolicy {
            allow_while_playing: false,
            ..Default::default()
        };
        assert_eq!(
            evaluate_download_schedule(&disallow_global, &base_ctx).defer_reason(),
            Some(DeferReason::BlockedWhilePlaying)
        );
        assert!(
            evaluate_download_schedule(
                &disallow_global,
                &ScheduleContext {
                    per_game_override: BackgroundDownloadOverride::AlwaysAllow,
                    ..base_ctx
                },
            )
            .is_allowed()
        );
        assert_eq!(
            evaluate_download_schedule(
                &disallow_global,
                &ScheduleContext {
                    per_game_override: BackgroundDownloadOverride::NeverAllow,
                    ..base_ctx
                },
            )
            .defer_reason(),
            Some(DeferReason::BlockedWhilePlaying)
        );

        // Global = true.
        let allow_global = DownloadSchedulePolicy {
            allow_while_playing: true,
            ..Default::default()
        };
        assert!(evaluate_download_schedule(&allow_global, &base_ctx).is_allowed());
        assert!(
            evaluate_download_schedule(
                &allow_global,
                &ScheduleContext {
                    per_game_override: BackgroundDownloadOverride::AlwaysAllow,
                    ..base_ctx
                },
            )
            .is_allowed()
        );
        assert_eq!(
            evaluate_download_schedule(
                &allow_global,
                &ScheduleContext {
                    per_game_override: BackgroundDownloadOverride::NeverAllow,
                    ..base_ctx
                },
            )
            .defer_reason(),
            Some(DeferReason::BlockedWhilePlaying)
        );

        // Not playing: NeverAllow does not block idle background updates.
        assert!(
            evaluate_download_schedule(
                &disallow_global,
                &ScheduleContext {
                    is_playing: false,
                    per_game_override: BackgroundDownloadOverride::NeverAllow,
                    ..base_ctx
                },
            )
            .is_allowed()
        );

        // Per-game AlwaysAllow still respects the quiet-hours / allowed update window.
        let windowed = DownloadSchedulePolicy {
            allow_while_playing: false,
            allowed_window: Some(TimeWindow::from_hours(23, 7)),
            ..Default::default()
        };
        assert_eq!(
            evaluate_download_schedule(
                &windowed,
                &ScheduleContext {
                    now: LocalTime::new(12, 0),
                    is_playing: true,
                    per_game_override: BackgroundDownloadOverride::AlwaysAllow,
                    ..base_ctx
                },
            )
            .defer_reason(),
            Some(DeferReason::OutsideScheduleWindow {
                opens_at: LocalTime::from_hour(23),
                minutes_until_open: 11 * 60,
            })
        );
    }

    #[test]
    fn bandwidth_cap_exact_bytes_and_edge_cases() {
        let mut policy = DownloadSchedulePolicy {
            limit_bandwidth: false,
            limit_kib_per_sec: 10_240,
            ..Default::default()
        };
        assert_eq!(policy.cap_bytes_per_sec(), None);

        // Enabled with 0 KiB/s still means unlimited.
        policy.limit_bandwidth = true;
        policy.limit_kib_per_sec = 0;
        assert_eq!(policy.cap_bytes_per_sec(), None);

        // 1 KiB/s -> 1024 B/s.
        policy.limit_kib_per_sec = 1;
        assert_eq!(policy.cap_bytes_per_sec(), Some(1024));

        // 10_240 KiB/s -> exactly 10 MiB/s.
        policy.limit_kib_per_sec = 10_240;
        assert_eq!(policy.cap_bytes_per_sec(), Some(10_485_760));

        // u32::MAX KiB/s must not overflow u64.
        policy.limit_kib_per_sec = u32::MAX;
        assert_eq!(policy.cap_bytes_per_sec(), Some(u32::MAX as u64 * 1024));

        let decision = evaluate_download_schedule(&policy, &ScheduleContext::default());
        assert_eq!(decision.cap_bytes_per_sec(), Some(u32::MAX as u64 * 1024));
    }

    #[test]
    fn format_bandwidth_cap_localizes_unlimited_and_formats_units() {
        // Unlimited: None and Some(0) both localize cleanly.
        for cap in [None, Some(0)] {
            assert_eq!(format_bandwidth_cap(cap, Lang::SimplifiedChinese), "不限速");
            assert_eq!(format_bandwidth_cap(cap, Lang::English), "Unlimited");
            assert_eq!(format_bandwidth_cap(cap, Lang::French), "Illimité");
            assert_eq!(format_bandwidth_cap(cap, Lang::Spanish), "Sin límite");
            assert_eq!(format_bandwidth_cap(cap, Lang::Russian), "Без ограничений");
        }

        // Byte, KiB, MiB, and GiB tiers.
        assert_eq!(format_bandwidth_cap(Some(512), Lang::SimplifiedChinese), "512 B/s");
        assert_eq!(format_bandwidth_cap(Some(1024), Lang::English), "1 KB/s");
        assert_eq!(format_bandwidth_cap(Some(1536), Lang::English), "1.5 KB/s");
        assert_eq!(format_bandwidth_cap(Some(256 * 1024), Lang::SimplifiedChinese), "256 KB/s");
        assert_eq!(format_bandwidth_cap(Some(10 * 1024 * 1024), Lang::SimplifiedChinese), "10.0 MB/s");
        assert_eq!(format_bandwidth_cap(Some(10 * 1024 * 1024), Lang::English), "10.0 MB/s");
        assert_eq!(format_bandwidth_cap(Some(1536 * 1024), Lang::English), "1.5 MB/s");
        assert_eq!(format_bandwidth_cap(Some(1024 * 1024 * 1024), Lang::SimplifiedChinese), "1.0 GB/s");

        // Global language wrapper.
        super::super::with_language(Lang::SimplifiedChinese, || {
            assert_eq!(format_bandwidth_cap_current(None), "不限速");
            assert_eq!(format_bandwidth_cap_current(Some(10_485_760)), "10.0 MB/s");
        });
        super::super::with_language(Lang::English, || {
            assert_eq!(format_bandwidth_cap_current(None), "Unlimited");
        });
    }

    #[test]
    fn converts_from_download_settings() {
        let mut settings = super::super::downloads::DownloadSettings::default();
        settings.limit_bandwidth = true;
        settings.limit_kbps = 5_120;
        settings.while_playing = true;
        settings.schedule = true;
        settings.schedule_from = 23;
        settings.schedule_to = 7;

        let policy = DownloadSchedulePolicy::from_settings(&settings, true);
        assert!(policy.auto_updates_enabled);
        assert!(policy.allow_while_playing);
        assert_eq!(policy.allowed_window, Some(TimeWindow::from_hours(23, 7)));
        assert_eq!(policy.cap_bytes_per_sec(), Some(5 * 1024 * 1024));
        assert_eq!(
            format_bandwidth_cap(policy.cap_bytes_per_sec(), Lang::SimplifiedChinese),
            "5.0 MB/s"
        );
    }

    #[test]
    fn client_download_throttle_wiring_matches_schedule_evaluation() {
        let policy = DownloadSchedulePolicy {
            auto_updates_enabled: true,
            allow_while_playing: false,
            allowed_window: Some(TimeWindow::from_hours(23, 7)),
            limit_bandwidth: true,
            limit_kib_per_sec: 4_096,
        };

        // Inside wrap-around midnight window: both local and client evaluators permit at 4 MiB/s.
        let inside_ctx = ScheduleContext {
            now: LocalTime::new(1, 30),
            trigger: DownloadTrigger::AutoUpdate,
            is_playing: false,
            per_game_override: BackgroundDownloadOverride::UseGlobal,
        };
        assert_eq!(
            evaluate_via_client(&policy, &inside_ctx),
            evaluate_download_schedule(&policy, &inside_ctx)
        );
        assert_eq!(
            evaluate_via_client(&policy, &inside_ctx),
            ScheduleDecision::Allow { cap_bytes_per_sec: Some(4_096 * BYTES_PER_KIB) }
        );

        // Outside window: auto-update is deferred cleanly until 23:00.
        let outside_ctx = ScheduleContext {
            now: LocalTime::new(13, 0),
            ..inside_ctx
        };
        assert_eq!(
            evaluate_via_client(&policy, &outside_ctx),
            ScheduleDecision::Defer {
                reason: DeferReason::OutsideScheduleWindow {
                    opens_at: LocalTime::from_hour(23),
                    minutes_until_open: 10 * 60,
                },
            }
        );

        // Sync policy and speed limit overrides (0 = unlimited) through client::download.
        sync_policy_to_client(&policy);
        assert_eq!(client_download::speed_limit_kbps(), 4_096);
        assert_eq!(
            evaluate_active_via_client(&inside_ctx),
            ScheduleDecision::Allow { cap_bytes_per_sec: Some(4_096 * BYTES_PER_KIB) }
        );

        sync_speed_limit_to_client(0);
        assert_eq!(client_download::speed_limit_kbps(), 0);
        assert_eq!(
            evaluate_active_via_client(&inside_ctx),
            ScheduleDecision::Allow { cap_bytes_per_sec: None }
        );

        // Restore clean default policy and verify localized label.
        sync_policy_to_client(&DownloadSchedulePolicy::default());
        assert!(!schedule_label().is_empty());
    }
}
