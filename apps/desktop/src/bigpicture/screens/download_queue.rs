//! Big Picture cancellation is a decision about one visible job. A queued
//! removal must never turn into consent to delete an active download.
// The logical selection/input contract serves both native and ordinary
// downloads. Only the ARM client exposes its held queue/confirmation actor.
// Keep the existing native items in this same module (no twin implementation
// or path changes), with one explicit gate for each group of native items.
use super::{AppId, BigPicture, Frame, Id, Ui};
use model::SteamId;

macro_rules! native_download_items {
    ($($item:item)*) => {
        $(#[cfg(all(target_os = "linux", target_arch = "aarch64"))] $item)*
    };
}

native_download_items! {
use super::super::steam_skin::SpPalette;
use super::{Command, Kind, Page, Tab, button, heading, icons, paint, pos2, t, w};
use crate::builtin::downloads::held_ui;
use crate::odin_resume::{Input, InputStamp};
use model::DownloadStatus;
use crate::bigpicture::settings::StorageIssue;
use crate::builtin::downloads::{NativeTransferOutcome, NativeTransferResult};

use client::download::held::{CancelTarget as Target, Queue as HeldQueue};
use client::download::{TransferActivity, TransferPause, TransferReadback};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) use super::download_rate::qualify_transfer_rates;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::download_rate::{measured_transfer_progress, observed_rate_label, observed_wire_rate};
#[cfg(test)]
use super::qualify_top_rates;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use crate::builtin::downloads::{DownloadSettings, NativeTransfer, PreferenceRequest};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use client::download::ThrottlePolicy;

/// This label describes permission, never a booking for a title.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn available_hours(lang: i18n::Lang, from: u8, to: u8) -> String {
    use i18n::Lang::*;
    let caption = match lang {
        English => "Available window", SimplifiedChinese => "可用时段",
        French => "Plage autorisée", Spanish => "Horario permitido", Russian => "Допустимое время",
    };
    format!("{caption}: {from:02}:00–{to:02}:00")
}

/// The legend is display-only. Use the same native worker leased to the hero
/// and do not substitute a raw AppID, which survives job and login changes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn throttle_legend_job_matches(
    scope: (SteamId, u64), worker: Option<(AppId, u64)>, painted_app: AppId, job: &NativeTransfer,
) -> bool {
    scope.0 != 0 && scope.1 != 0 && painted_app != 0 && job.job != 0
        && (job.owner, job.login_epoch, job.app) == (scope.0, scope.1, painted_app)
        && worker == Some((job.app, job.job))
}

/// A global publication by itself lacks an account; a stored preference or
/// worker ack by itself does not prove the effective published policy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn confirmed_throttle_bytes(
    settings: &DownloadSettings, limits: PreferenceRequest, local_matches: bool,
    published: ThrottlePolicy,
) -> Option<u64> {
    if limits != PreferenceRequest::WorkerReadback || !local_matches || !settings.limit_bandwidth
        || published.limit_kib_per_sec != settings.limit_kbps
    {
        return None;
    }
    // Admission hours control NEW automatic work. This is only the cap on an
    // already identified worker. A locally verified closed policy can still
    // publish a positive cap, even when no new background job is admissible.
    published.cap_bytes_per_sec()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn throttle_rate_text(bytes_per_sec: u64, show_bits: bool) -> String {
    observed_wire_rate(bytes_per_sec, show_bits, |bytes| {
        if show_bits {
            format!("{:.1} Mbps", bytes as f64 * 8.0 / 1_000_000.0)
        } else {
            // The verified cap is an integral number of KiB/s, never decimal KB/s.
            format!("{} KiB/s", bytes / 1024)
        }
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scoped_throttle_rate(
    scope: (SteamId, u64), worker: Option<(AppId, u64)>, painted_app: AppId, job: &NativeTransfer,
    readback: impl FnOnce() -> Option<(DownloadSettings, PreferenceRequest, bool, ThrottlePolicy)>,
) -> Option<String> {
    if !throttle_legend_job_matches(scope, worker, painted_app, job) {
        return None;
    }
    let (settings, limits, local_matches, published) = readback()?;
    let bytes_per_sec = confirmed_throttle_bytes(&settings, limits, local_matches, published)?;
    Some(throttle_rate_text(bytes_per_sec, settings.show_bits))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn published_throttle_rate(
    downloads: &crate::builtin::downloads::Downloads, state: &client::State,
    painted_app: AppId, job: &NativeTransfer,
) -> Option<String> {
    scoped_throttle_rate((state.steam_id, state.launch_epoch), state.held.worker(), painted_app, job, || {
        let published = client::download::active_throttle_policy();
        published.cap_bytes_per_sec()?;
        let settings = downloads.tv_settings();
        // This existing receipt projection rejects offline/demo, replaced owner or
        // login epoch, displaced request IDs, expired attempts and differing values.
        let (_, limits, local_matches) = downloads.tv_preference_readout(state);
        Some((settings, limits, local_matches, published))
    })
}

#[cfg(test)]
mod throttle_legend_tests {
    use super::*;

    fn enabled() -> (DownloadSettings, ThrottlePolicy) {
        let settings = DownloadSettings { limit_bandwidth: true, limit_kbps: 1_000, ..Default::default() };
        let policy = ThrottlePolicy { limit_bandwidth: true, limit_kib_per_sec: 1_000, ..Default::default() };
        (settings, policy)
    }

    #[test]
    fn w42_throttle_legend_needs_an_enabled_positive_matching_publication() {
        let (mut settings, enabled) = enabled();
        let readback = PreferenceRequest::WorkerReadback;
        assert_eq!(confirmed_throttle_bytes(&settings, readback, true, enabled), Some(1_024_000));
        assert_eq!(confirmed_throttle_bytes(&settings, readback, false, enabled), None);
        for bad in [
            ThrottlePolicy { limit_bandwidth: false, ..enabled },
            ThrottlePolicy { limit_kib_per_sec: 0, ..enabled },
            ThrottlePolicy { limit_kib_per_sec: 2_000, ..enabled },
        ] {
            assert_eq!(confirmed_throttle_bytes(&settings, readback, true, bad), None);
        }
        settings.limit_bandwidth = false;
        assert_eq!(settings.limit_kbps, 1_000);
        assert_eq!(confirmed_throttle_bytes(&settings, readback, true, enabled), None);
    }

    #[test]
    fn w42_throttle_legend_keeps_a_verified_cap_when_admission_is_closed_and_fails_closed_without_proof() {
        use client::download::ScheduleWindow;
        let (mut settings, mut policy) = enabled();
        (settings.schedule, settings.schedule_from, settings.schedule_to) = (true, 23, 7);
        policy.allowed_window = Some(ScheduleWindow::from_hours(23, 7));
        let readback = PreferenceRequest::WorkerReadback;
        assert_eq!(confirmed_throttle_bytes(&settings, readback, true, policy), Some(1_024_000));
        let stale_window = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(23, 8)), ..policy };
        // The readout's full published-vs-local policy check still gates the caption.
        assert_eq!(confirmed_throttle_bytes(&settings, readback, false, stale_window), None);
        (settings.schedule_from, settings.schedule_to) = (7, 7);
        policy.allowed_window = None;
        policy.auto_updates_enabled = false;
        assert_eq!(confirmed_throttle_bytes(&settings, readback, true, policy), Some(1_024_000));
        settings.schedule_to = 24;
        assert_eq!(confirmed_throttle_bytes(&settings, readback, true, policy), Some(1_024_000));
        assert_eq!(confirmed_throttle_bytes(&settings, readback, false, policy), None);
    }

    #[test]
    fn w53_verified_worker_cap_survives_overnight_cutoff_and_sleep() {
        use client::download::{
            DownloadTriggerKind::{AdmittedBackground, AutoUpdate, Manual},
            LocalClockTime, ScheduleWindow, ThrottleContext, evaluate_throttle, transfer_readback,
        };
        let (mut settings, mut policy) = enabled();
        (settings.schedule, settings.schedule_from, settings.schedule_to) = (true, 23, 7);
        policy.allowed_window = Some(ScheduleWindow::from_hours(23, 7));
        let mut status = DownloadStatus {
            app_id: 30, phase: model::DownloadPhase::Downloading, downloaded: 400,
            download_total: 1_000, speed: 200, disk_done: 100, disk_total: 1_000, disk_speed: 50,
            ..Default::default()
        };
        let mut job = NativeTransfer {
            owner: 71, login_epoch: 5, app: 30, job: 19, metrics: transfer_readback(&status, true, None),
            cancellable: false, pausable: true, resumable: false,
        };
        let scope = (job.owner, job.login_epoch);
        let worker = Some((job.app, job.job));
        let readback = PreferenceRequest::WorkerReadback;
        for (hour, minute, admitted) in [(6, 59, true), (7, 0, false), (7, 1, false)] {
            let ctx = ThrottleContext {
                now: LocalClockTime::new(hour, minute), trigger: AutoUpdate, ..Default::default()
            };
            assert_eq!(evaluate_throttle(&policy, &ctx).is_allowed(), admitted);
            for trigger in [Manual, AdmittedBackground] {
                let decision = evaluate_throttle(&policy, &ThrottleContext { trigger, ..ctx });
                assert_eq!(decision.cap_bytes_per_sec(), Some(1_024_000));
            }
            for (bits, expected) in [(false, "1000 KiB/s"), (true, "8.2 Mbps")] {
                settings.show_bits = bits;
                assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
                    || Some((settings.clone(), readback, true, policy))).as_deref(), Some(expected));
            }
        }

        // Closing automatic admission (the published representation of equal
        // hours) does not stop the same worker's receipt or turn the cap into I/O.
        (settings.schedule_from, settings.schedule_to) = (7, 7);
        policy = ThrottlePolicy { auto_updates_enabled: false, allowed_window: None, ..policy };
        let wake = ThrottleContext { now: LocalClockTime::new(7, 1), trigger: AutoUpdate, ..Default::default() };
        assert!(!evaluate_throttle(&policy, &wake).is_allowed());
        status.paused = true;
        job.metrics = transfer_readback(&status, true, None);
        assert!(matches!(job.metrics.phase, TransferActivity::Paused(_)));
        let drawn = qualify_transfer_rates(job.metrics, Some((status.speed, status.disk_speed)));
        assert_eq!((drawn.network_bps, drawn.disk_bps, drawn.eta_seconds), (0, 0, None));
        assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
            || Some((settings.clone(), readback, true, policy))).as_deref(), Some("8.2 Mbps"));

        // Synthetic explicit resume on A. The qualified rate and ETA are
        // measured inputs, independent of the positive cap.
        status.paused = false;
        job.metrics = transfer_readback(&status, true, None);
        let drawn = qualify_transfer_rates(job.metrics, Some((status.speed, status.disk_speed)));
        assert_eq!((drawn.network_bps, drawn.disk_bps, drawn.eta_seconds), (200, 50, Some(3)));
        assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
            || Some((settings.clone(), readback, true, policy))).as_deref(), Some("8.2 Mbps"));

        // Identical cap and AppID are not authority for a different job.
        assert_eq!(scoped_throttle_rate(scope, Some((job.app, job.job + 1)), job.app, &job,
            || panic!("mismatched worker must not request a cap receipt")), None);
        assert_eq!(scoped_throttle_rate(scope, None, job.app, &job,
            || panic!("missing worker must not request a cap receipt")), None);
        for receipt in [PreferenceRequest::LocalOnly, PreferenceRequest::WorkerDifferent] {
            assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
                || Some((settings.clone(), receipt, true, policy))), None);
        }
        assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
            || Some((settings.clone(), readback, false, policy))), None);
        let unlimited = ThrottlePolicy { limit_bandwidth: false, ..policy };
        settings.limit_bandwidth = false;
        assert_eq!(scoped_throttle_rate(scope, worker, job.app, &job,
            || Some((settings.clone(), readback, true, unlimited))), None);
    }

    #[test]
    fn w42_throttle_legend_hides_until_the_current_limit_readback() {
        use PreferenceRequest::*;
        let (settings, policy) = enabled();
        // The producer rejects late, superseded and wrong-account request IDs
        // before surfacing WorkerReadback; rendering must not bypass it.
        for status in [LocalOnly, AttemptedUnconfirmed, DeliveryFailed, WorkerPending,
            WorkerDifferent, WorkerRejected, ReceiptExpired]
        {
            assert_eq!(confirmed_throttle_bytes(&settings, status, true, policy), None);
        }
        assert_eq!(confirmed_throttle_bytes(&settings, WorkerReadback, true, policy), Some(1_024_000));
    }

    #[test]
    fn w42_throttle_legend_does_not_reuse_job_after_account_or_login_switch() {
        let job = NativeTransfer {
            owner: 71, login_epoch: 5, app: 30, job: 19,
            metrics: client::download::transfer_readback(&DownloadStatus::default(), true, None),
            cancellable: false, pausable: false, resumable: false,
        };
        let worker = Some((30, 19));
        assert!(throttle_legend_job_matches((71, 5), worker, 30, &job));
        assert!(!throttle_legend_job_matches((72, 5), worker, 30, &job));
        assert!(!throttle_legend_job_matches((71, 6), worker, 30, &job));
        assert!(!throttle_legend_job_matches((71, 5), Some((30, 20)), 30, &job));
        assert!(!throttle_legend_job_matches((71, 5), worker, 31, &job));
        assert!(!throttle_legend_job_matches((71, 5), None, 30, &job));
        assert!(!throttle_legend_job_matches((71, 0), worker, 30, &job));
        assert!(!throttle_legend_job_matches((71, 5), Some((30, 0)), 30, &NativeTransfer { job: 0, ..job }));
    }

    #[test]
    fn w42_throttle_legend_keeps_kib_and_decimal_megabits_distinct() {
        assert_eq!(throttle_rate_text(1_024_000, false), "1000 KiB/s");
        assert_eq!(throttle_rate_text(1_024_000, true), "8.2 Mbps");
        assert_eq!(throttle_rate_text(102_400_000, false), "100000 KiB/s");
        assert_eq!(throttle_rate_text(102_400_000, true), "819.2 Mbps");
    }
}

fn held_pause(held: &HeldQueue, id: AppId) -> Option<TransferPause> {
    match (held.paused_for_game(id), held.paused.as_ref().is_some_and(|(app, _)| *app == id)) {
        (true, false) => Some(TransferPause::Gameplay),
        (false, true) => Some(TransferPause::Storage),
        (true, true) => Some(TransferPause::Unspecified),
        (false, false) => None,
    }
}

fn active_target(id: AppId, worker: Option<(AppId, u64)>, status: Option<&DownloadStatus>) -> Option<Target> {
    let (worker_app, job) = worker?;
    if id == 0 || worker_app != id || job == 0 { return None; }
    let d = status.filter(|d| d.app_id == id && d.error.is_none() && !d.verifying()
        && held_ui::active_controls(d, worker))?;
    Some(Target::Active { job, paused: d.paused })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Review {
    owner: SteamId,
    login_epoch: u64,
    id: AppId,
    target: Target,
    held_pause: Option<TransferPause>,
    online: bool,
    stamp: Option<InputStamp>,
    expired: bool,
}

impl Review {
    fn current(state: &client::State, id: AppId, input: Option<&Input>) -> Option<Self> {
        if id == 0 || state.steam_id == 0 || state.launch_epoch == 0 || state.account == "demo"
            || state.phase != client::state::Phase::LoggedIn || state.download_held(id)
            || matches!(state.link, client::Link::Reconnecting { .. })
        {
            return None;
        }
        let target = if state.download_queue.contains(&id) {
            // The queue actor requires exactly one pending match. A raw
            // list or a stale revision with no admitted catalog is not one.
            if !state.held.catalog_ready || held_ui::worker_active(state, id)
                || state.download_queue.iter().filter(|&&app| app == id).count() != 1
            {
                return None;
            }
            state.held.queued_target()?
        } else {
            active_target(id, state.held.worker(), state.downloads.get(&id))?
        };
        Some(Self {
            owner: state.steam_id,
            login_epoch: state.launch_epoch,
            id,
            target,
            held_pause: if matches!(target, Target::Active { .. }) { held_pause(&state.held, id) } else { None },
            online: state.online(),
            stamp: input.map(Input::stamp),
            expired: false,
        })
    }

    pub(crate) fn observe(&mut self, event: &client::Event) {
        use client::Event;
        // Even two identical lists can represent removal followed by requeue
        // between frames. A reconnect can also finish within one frame.
        self.expired |= match event {
            Event::DownloadQueue(_) => matches!(self.target, Target::Queued { .. }),
            Event::Download(d) if d.app_id == self.id => match self.target {
                Target::Active { job, .. } => {
                    active_target(self.id, Some((self.id, job)), Some(d)) != Some(self.target)
                }
                Target::Queued { .. } => false,
            },
            Event::DownloadFinished { app_id, .. } => *app_id == self.id,
            Event::HeldDownloads { owner, state } if *owner == self.owner => match self.target {
                Target::Active { job, .. } => state.worker() != Some((self.id, job))
                    || state.has(self.id) || held_pause(state, self.id) != self.held_pause,
                Target::Queued { .. } => !state.catalog_ready || state.has(self.id)
                    || state.worker().is_some_and(|(app, _)| app == self.id)
                    || state.queued_target() != Some(self.target),
            },
            Event::LaunchEpoch { owner, epoch } => *owner == self.owner && *epoch > self.login_epoch,
            // Offline and reconnecting both have online=false. A consent
            // contact never survives the transition between those modes.
            Event::Link(link) => matches!(link, client::Link::Reconnecting { .. })
                || (*link == client::Link::Online) != self.online,
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::ConnectionError { .. }
                | Event::LoginFailed(_) | Event::LoginCancelled => true,
            _ => false,
        };
    }

    fn control_key(self) -> (bool, u64, bool) {
        match self.target {
            Target::Queued { revision } => (false, revision, false),
            Target::Active { job, paused } => (true, job, paused),
        }
    }

    fn send(self, input: Option<&Input>, enqueue: impl FnOnce(Command)) {
        if self.expired || self.owner==0 || self.login_epoch==0 || self.id==0 { return; }
        let cmd = Command::CancelReviewedDownload {
            owner: self.owner, app_id: self.id, expected: self.target, online: self.online,
        };
        match (input, self.stamp) {
            (Some(i), Some(stamp)) => { let _ = i.if_current(stamp, || enqueue(cmd)); }
            (None, None) => enqueue(cmd),
            _ => {}
        }
    }
}

fn deliberate(first: bool, moved: bool, activated: bool, focused: bool, clicked: bool) -> bool {
    !first && !moved && activated && (focused || clicked)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelDecision { Dismiss, StopTransfer }

fn cancel_decision(first: bool, moved: bool, dismiss: bool, stop: bool, focused: bool, clicked: bool) -> Option<CancelDecision> {
    if dismiss { Some(CancelDecision::Dismiss) }
    else if deliberate(first, moved, stop, focused, clicked) { Some(CancelDecision::StopTransfer) }
    else { None }
}

fn input(ui: &Ui) -> Option<Input> {
    ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL))
}

pub(super) fn review(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, queued: bool) {
    if available(bp, ui, f) && !bp.focus.moved && ui.ctx().current_pass_index() == 0
        && let Some(review) = Review::current(&f.app.state, id, input(ui).as_ref())
        && matches!(review.target, Target::Queued { .. }) == queued
    {
        bp.open(Page::CancelDownload(review), f.now);
        ui.ctx().request_repaint();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueVisualState {
    Empty,
    Queued,
    Active,
    Paused,
    AutoPausedForGameplay,
    OfflineRetry,
    Forbidden,
    PausedFailure,
    Error,
}

const MIN_HIT_TARGET_PX: f32 = 44.0;

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

fn min_button_height(scale: f32) -> f32 {
    (56.0 * sanitize_scale(scale)).max(MIN_HIT_TARGET_PX)
}

fn min_row_height(scale: f32) -> f32 {
    (68.0 * sanitize_scale(scale)).max(MIN_HIT_TARGET_PX)
}

fn has_paused_failure(state: &client::State, id: AppId) -> bool {
    state.held.rows.iter().any(|row| {
        row.request.app_id == id
            && matches!(row.reason, client::download::held::Reason::PausedFailure(_))
    })
}

fn transfer_state_for_app(
    state: &client::State,
    id: AppId,
    target: Target,
    status: Option<&DownloadStatus>,
) -> QueueVisualState {
    if has_paused_failure(state, id) {
        return QueueVisualState::PausedFailure;
    }
    // The worker owns the game-pause marker. Playing a game, or flagging a
    // row as paused, alone does not give reconnect/game exit permission to resume it.
    transfer_state(target, status, state.online(), state.held.paused_for_game(id))
}

#[derive(Clone, Debug, PartialEq)]
struct TransferMetrics {
    fraction: f32,
    known_total: bool,
    bytes_line: String,
    rate_eta_line: String,
}

impl TransferMetrics {
    // This card is still an active review. Exact bytes can finish before
    // the actor publishes a terminal outcome, so do not paint a full bar.
    fn has_inflight_bar(&self) -> bool {
        self.known_total && self.fraction < 1.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ConfirmLayout {
    card: egui::Rect,
    title_pos: egui::Pos2,
    badge_pos: egui::Pos2,
    bar: Option<egui::Rect>,
    bytes_pos: egui::Pos2,
    rate_pos: egui::Pos2,
    text_w: f32,
    bytes_w: f32,
    rate_w: f32,
    warning_top: f32,
    button_min_w: f32,
    button_step: f32,
}

fn display_title(id: AppId, name: Option<&str>) -> String {
    match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => format!("{n}  ·  #{id}"),
        None => format!("#{id}"),
    }
}

// Keep the reviewed AppId fully visible even when the game name must be elided.
fn paint_review_identity(
    p: &egui::Painter,
    layout: &ConfirmLayout,
    id: AppId,
    name: Option<&str>,
    s: f32,
    color: egui::Color32,
) {
    let pos = layout.title_pos;
    let pad = pos.x - layout.card.left();
    let clip = p.clip_rect();
    let left = pos.x.max(clip.left());
    let right = (pos.x + layout.text_w).min(layout.card.right() - pad).min(clip.right());
    let width = right - left;
    if width <= 0.0 {
        return;
    }
    let font = w::font_bold(26.0 * s);
    let title = display_title(id, name);
    if paint::text_width(p, &title, font.clone()) <= width {
        paint::line(p, pos2(left, pos.y), egui::Align2::LEFT_TOP, &title, font, color, width);
        return;
    }

    let app_id = format!("#{id}");
    let mut id_galley = p.layout_no_wrap(app_id.clone(), font.clone(), color);
    if id_galley.size().x > width {
        // The digits take precedence over the name at extreme zoom or width.
        let size = (font.size * width / id_galley.size().x * 0.9).max(1.0);
        id_galley = p.layout_no_wrap(app_id, w::font_bold(size), color);
    }
    let has_name = name.map(str::trim).filter(|n| !n.is_empty());
    let id_left = if has_name.is_some() { (right - id_galley.size().x).max(left) } else { left };
    let name_width = id_left - left - 10.0 * s;
    if let Some(name) = has_name.filter(|_| name_width >= font.size) {
        paint::line(p, pos2(left, pos.y), egui::Align2::LEFT_TOP, name, font, color, name_width);
    }
    p.galley(pos2(id_left, pos.y), id_galley, color);
}

fn retryable_connection_error(reason: &str) -> bool {
    // Only recognize known transport messages, never infer a retry policy
    // from a URL, a number in a path, or an unrelated failure while offline.
    matches!(reason.trim(), "download failed: error sending request" | "download failed: request timed out"
        | "Download failed due to a network or server error.")
}

fn transfer_state(target: Target, status: Option<&DownloadStatus>, online: bool, gameplay_pause: bool) -> QueueVisualState {
    match target {
        Target::Queued { .. } => QueueVisualState::Queued,
        Target::Active { paused, .. } => {
            if let Some(d) = status.filter(|d| d.phase == model::DownloadPhase::Failed || d.error.is_some()) {
                let error = d.error.as_deref().unwrap_or_default();
                if paused {
                    // The controller target captured user pause. A late error is
                    // reviewable, not a new active or reconnecting transfer.
                    QueueVisualState::PausedFailure
                } else if matches!(crate::builtin::downloads::http_access_code(error), Some(401 | 403)) {
                    QueueVisualState::Forbidden
                } else if retryable_connection_error(error) {
                    QueueVisualState::OfflineRetry
                } else {
                    QueueVisualState::Error
                }
            } else if paused || status.is_some_and(|d| d.paused) {
                if gameplay_pause { QueueVisualState::AutoPausedForGameplay } else { QueueVisualState::Paused }
            } else if status.is_none() {
                QueueVisualState::Empty
            } else if !online && status.is_some_and(|d| d.phase == model::DownloadPhase::Downloading) {
                QueueVisualState::OfflineRetry
            } else {
                QueueVisualState::Active
            }
        }
    }
}

fn transfer_rates(status: &DownloadStatus, online: bool, display: QueueVisualState) -> (u64, u64) {
    // A disconnected wire can coexist with a real disk write. A held,
    // paused, terminal or failed worker never contributes an old sample.
    if display == QueueVisualState::Active || (!online && display == QueueVisualState::OfflineRetry) {
        crate::builtin::downloads::live_rates(status, online)
    } else {
        (0, 0)
    }
}

// Build one receipt for progress and both speed fields. During an active
// network transfer, disk reuse is not downloaded data: keep exactly the same
// shown() pair as the queue. Local check/failure may still show its own bytes.
fn transfer_sample(status: &DownloadStatus, online: bool, state: QueueVisualState) -> (u64, u64, u64, u64) {
    let (mut done, mut total) = status.shown();
    let live_download = state == QueueVisualState::Active && status.phase == model::DownloadPhase::Downloading
        && total > 0;
    if done == 0 && !live_download {
        // Reused stage data is not network data. If no network progress is
        // available, show the real local count against its own denominator.
        if status.disk_done > 0 {
            (done, total) = (status.disk_done, status.disk_total);
        } else if status.downloaded > 0 {
            (done, total) = (status.downloaded, status.download_total);
        }
    }
    if total > 0 { done = done.min(total); }
    let (wire, disk) = transfer_rates(status, online, state);
    (done, total, wire, disk)
}

fn transfer_metrics(status: &DownloadStatus, online: bool, state: QueueVisualState) -> TransferMetrics {
    let (done, total, net, disk) = transfer_sample(status, online, state);
    let eta = (net > 0 && status.download_total > status.downloaded)
        .then(|| (status.download_total - status.downloaded).div_ceil(net));
    render_transfer_metrics(done, total, net, disk, eta, state)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observed_review_rates(
    sample: TransferReadback, show_bits: bool,
) -> (Option<String>, Option<String>) {
    // The native summary's network, peak and disk all use the selected rate
    // unit. Keep the same unit in the review, but only for qualified values.
    let label = |rate| (rate > 0).then(|| observed_rate_label(rate, show_bits));
    (label(sample.network_bps), label(sample.disk_bps))
}

// The modal must use the same phase-owned axes as the visible queue hero.
fn current_review_metrics(
    id: AppId, sample: TransferReadback, raw: Option<&DownloadStatus>, state: QueueVisualState,
    network_rate: Option<&str>, disk_rate: Option<&str>,
) -> TransferMetrics {
    let (mut sample, _) = super::queue_phase_sample(id, sample, raw);
    // An absent denominator can mean genuinely unknown or a torn nonzero
    // total. The readback deliberately preserves the counter in either case.
    // Follow Settings for a corroborated torn axis, without borrowing bytes
    // from the AppId cache or discarding the independently valid other axis.
    if let Some(raw) = raw.filter(|raw| id != 0 && raw.app_id == id
        && raw.error.is_none() && raw.phase == model::DownloadPhase::Downloading)
    {
        if sample.network.total.is_none() && sample.network.done == raw.downloaded
            && raw.download_total != 0 && raw.downloaded > raw.download_total
        {
            sample.network.done = 0;
        }
        if sample.disk.total.is_none() && sample.disk.done == raw.disk_done
            && raw.disk_total != 0 && raw.disk_done > raw.disk_total
        {
            sample.disk.done = 0;
        }
    }
    reviewed_transfer_metrics_with_units(sample, state, network_rate, disk_rate)
}

fn reviewed_transfer_metrics_with_units(
    sample: TransferReadback, state: QueueVisualState,
    network_rate: Option<&str>, disk_rate: Option<&str>,
) -> TransferMetrics {
    // Only the reviewed worker owns these amounts and rate windows. Name the
    // axis explicitly: a measured disk denominator is not a wire denominator.
    // An unknown wire denominator is not permission to substitute the
    // known disk percentage. In particular the admitted sample may be
    // Downloading with actual wire work before its final size is measured.
    // A transfer can keep a valid wire count while the same job checks or
    // writes files. In those stages, that count is history, not local progress.
    if sample.phase == TransferActivity::Preparing {
        // Planning has no current amount or rate window. A retained wire
        // count from before this phase cannot serve as its progress.
        return TransferMetrics {
            fraction: 0.0, known_total: false, bytes_line: String::new(),
            rate_eta_line: String::new(),
        };
    }
    let local_phase = matches!(
        sample.phase,
        TransferActivity::Checking | TransferActivity::LocalVerify | TransferActivity::DiskWrite
            | TransferActivity::DiskReuse | TransferActivity::Finishing
    );
    let has_wire = sample.network.total.is_some() || sample.network.done > 0;
    // Pause/connection loss may arrive during a real disk phase. A completed
    // wire axis is history in that case; retain the same worker's unfinished
    // measured disk progress instead of jumping back to 100% network.
    let held_local = matches!(sample.phase,
        TransferActivity::Paused(_) | TransferActivity::Offline | TransferActivity::Waiting)
        && sample.network.remaining() == Some(0)
        && (sample.disk.done > 0 || sample.disk.total.is_some())
        && sample.disk.remaining() != Some(0);
    let wire_axis = !local_phase && !held_local
        && (has_wire || sample.phase == TransferActivity::Downloading);
    let (axis, amount) = if wire_axis {
        (t!("Network"), sample.network)
    } else {
        (t!("Disk"), sample.disk)
    };
    let measured = amount.total.and_then(|total| {
        measured_transfer_progress(amount.done, total)
            .map(|(fraction, percent)| (total, fraction, percent))
    });
    let fraction = measured.map_or(0.0, |(_, fraction, _)| fraction);
    let bytes_line = match measured {
        Some((total, _, percent)) => {
            let done_text = ui::bytes(amount.done);
            let total_text = ui::bytes(total);
            if amount.done == total { format!("{axis} {done_text} / {total_text}") }
            else {
                if done_text == total_text {
                    format!("{axis} {percent}%  ·  {} / {total} {}", amount.done, t!("B"))
                } else { format!("{axis} {percent}%  ·  {done_text} / {total_text}") }
            }
        }
        None if amount.done > 0 => format!("{axis} {}", ui::bytes(amount.done)),
        None => String::new(),
    };
    let net = if state == QueueVisualState::Active && sample.phase == TransferActivity::Downloading
    { sample.network_bps } else { 0 };
    let disk = if matches!(state, QueueVisualState::Active | QueueVisualState::OfflineRetry)
        && !matches!(sample.phase, TransferActivity::Paused(_) | TransferActivity::Failed | TransferActivity::Queued)
    { sample.disk_bps } else { 0 };
    // The badge already states Paused. No second pause label, stale rate or ETA.
    let rate_eta_line = transfer_rate_eta_line(net, disk, sample.eta_seconds, network_rate, disk_rate);
    TransferMetrics { fraction, known_total: measured.is_some(), bytes_line, rate_eta_line }
}

fn render_transfer_metrics(
    done: u64, total: u64, net: u64, disk: u64, eta: Option<u64>, state: QueueVisualState,
) -> TransferMetrics {
    let fraction = if total == 0 { 0.0 } else { (done as f32 / total as f32).clamp(0.0, 1.0) };
    let bytes_line = if total > 0 {
        let done_text = ui::bytes(done);
        let total_text = ui::bytes(total);
        // Byte equality is not a success event. These values are also used by
        // failed history; never round an incomplete transfer to 100%.
        if done == total {
            format!("{done_text} / {total_text}")
        } else {
            let percent = u128::from(done) * 100 / u128::from(total);
            if done_text == total_text {
                format!("{percent}%  ·  {done} / {total} {}", t!("B"))
            } else {
                format!("{percent}%  ·  {done_text} / {total_text}")
            }
        }
    } else if done > 0 {
        ui::bytes(done)
    } else {
        String::new()
    };
    // Reconciliation may still publish the previous worker's network sample
    // while a local stage is checked or finished. It is never a wire rate/ETA.
    let rate_eta_line = if state == QueueVisualState::Paused {
        t!("Paused").to_owned()
    } else { transfer_rate_eta_line(net, disk, eta, None, None) };
    TransferMetrics { fraction, known_total: total > 0, bytes_line, rate_eta_line }
}

fn transfer_rate_eta_line(
    net: u64, disk: u64, eta: Option<u64>, network_rate: Option<&str>, disk_rate: Option<&str>,
) -> String {
    let mut fields = Vec::with_capacity(3);
    if net > 0 {
        let formatted = network_rate.map(str::to_owned).unwrap_or_else(|| format!("{}/s", ui::bytes(net)));
        fields.push(t!("network {rate}", rate = formatted).to_owned());
    }
    if disk > 0 {
        let formatted = disk_rate.map(str::to_owned).unwrap_or_else(|| format!("{}/s", ui::bytes(disk)));
        fields.push(t!("disk {rate}", rate = formatted).to_owned());
    }
    if let Some(seconds) = eta.filter(|_| net > 0) {
        fields.push(t!("{time} left", time = ui::playtime(seconds.div_ceil(60))).to_owned());
    }
    fields.join("  ·  ")
}

// Fixed card heights and reserved single-line metric slots prevent layout
// jitter under the user's thumb/focus while transfer speed or ETA fluctuates.
fn has_transfer_metrics(state: QueueVisualState) -> bool {
    !matches!(state, QueueVisualState::Empty | QueueVisualState::Queued)
}

fn confirm_layout(left: f32, top: f32, width: f32, s: f32, state: QueueVisualState, steam: bool) -> ConfirmLayout {
    let s = sanitize_scale(s);
    let show_bar = has_transfer_metrics(state);
    let pad = (20.0 * s).min(width.max(0.0) * 0.25);
    let text_w = (width - 2.0 * pad).max(0.0);
    // Compact Steam cards reserve two full measure lines. The layout depends on the
    // viewport, not transient speed or ETA values, so focus targets do not jump.
    let stack = steam && show_bar && width <= 720.0 * s;
    let card_h = if stack { 176.0 * s } else if show_bar { 148.0 * s } else { 96.0 * s };
    let card = egui::Rect::from_min_size(pos2(left, top), egui::vec2(width, card_h));
    ConfirmLayout {
        card,
        title_pos: pos2(left + pad, top + 16.0 * s),
        badge_pos: pos2(left + pad, top + 52.0 * s),
        bar: show_bar.then(|| egui::Rect::from_min_size(pos2(left + pad, top + 88.0 * s), egui::vec2(text_w, 12.0 * s))),
        bytes_pos: pos2(left + pad, top + 112.0 * s),
        rate_pos: pos2(card.right() - pad, top + (if stack { 138.0 } else { 112.0 }) * s),
        bytes_w: if stack { text_w } else { text_w * 0.56 },
        rate_w: if stack { text_w } else { text_w * 0.42 },
        text_w,
        warning_top: card.bottom() + 22.0 * s,
        button_min_w: (260.0 * s).min(width),
        button_step: (96.0 * s).max(min_button_height(s) + 16.0),
    }
}

#[cfg(test)]
fn suppress_confirm_ring(focus: &mut super::super::focus::Focus, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        focus.hide_ring();
    }
}

#[cfg(test)]
fn steam_cancel_button_style(focused: bool) -> (egui::Color32, egui::Color32, f32, egui::Color32) {
    if focused {
        (SpPalette::DANGER, SpPalette::HIGH_EMPHASIS, 2.0, SpPalette::FOCUS_BG)
    } else {
        (
            super::super::steam_skin_views::STEAM_SURFACE_ELEVATED,
            egui::Color32::from_rgb(0xe9, 0x6b, 0x6b),
            1.0,
            super::super::steam_skin_views::STEAM_BORDER_SUBTLE,
        )
    }
}

/// Compute centered SteamOS `D01` modal card rect for `Page::CancelDownload` (`660 CSS` wide).
fn d01_cancel_modal_rect(view: egui::Rect, s: f32, has_bar: bool) -> egui::Rect {
    let s = sanitize_scale(s);
    let max_w = (view.width() - 32.0 * s).max(1.0);
    let max_h = (view.height() - 32.0 * s).max(1.0);
    let card_w = (660.0 * s).min(max_w);
    let card_h = ((if has_bar { 410.0 } else { 340.0 }) * s).min(max_h);
    egui::Rect::from_center_size(view.center(), egui::vec2(card_w, card_h))
}

struct SteamCancelLayout {
    scale: f32,
    title: egui::Pos2,
    divider_y: f32,
    metrics: ConfirmLayout,
    warning: egui::Rect,
    keep: egui::Rect,
    stop: egui::Rect,
}

fn steam_cancel_layout(card: egui::Rect, scale: f32, state: QueueVisualState) -> Option<SteamCancelLayout> {
    // Preserve the configured scale when the card fits. In a short
    // viewport reserve both a complete warning and two physical hit floors
    // before sizing the body (including the taller stacked metric variant).
    let body_h = if has_transfer_metrics(state) { 340.0 } else { 260.0 };
    let s = sanitize_scale(scale)
        .min(card.height() / (body_h + 46.0))
        .min((card.height() - MIN_HIT_TARGET_PX) / body_h)
        .min((card.width() - 2.0 * MIN_HIT_TARGET_PX) / 60.0);
    if !s.is_finite() || s < 0.5 {
        return None;
    }
    let pad = (24.0 * s).min(card.width() * 0.12);
    let left = card.left() + pad;
    let width = card.width() - 2.0 * pad;
    let title = pos2(left, card.top() + pad);
    let divider_y = title.y + 34.0 * s;
    let metrics = confirm_layout(left, divider_y + 14.0 * s, width, s, state, true);

    let btn_h = (46.0 * s).max(MIN_HIT_TARGET_PX);
    let btn_gap = 12.0 * s;
    let btn_top = card.bottom() - pad - btn_h;
    let btn_w = ((width - btn_gap) * 0.5).max(MIN_HIT_TARGET_PX);
    let keep = egui::Rect::from_min_size(pos2(left, btn_top), egui::vec2(btn_w, btn_h));
    let stop = egui::Rect::from_min_size(pos2(keep.right() + btn_gap, btn_top), keep.size());
    let warn_top = metrics.card.bottom() + 12.0 * s;
    let warn_h = (btn_top - warn_top - 12.0 * s).min(72.0 * s);
    let warning = egui::Rect::from_min_size(pos2(left, warn_top), egui::vec2(width, warn_h));
    if !warning.is_positive() || !card.contains_rect(warning)
        || !cancel_buttons_visible(keep, stop, card)
    {
        return None;
    }
    Some(SteamCancelLayout { scale: s, title, divider_y, metrics, warning, keep, stop })
}

// The shared callout's three-line elision is suitable for short notices, not
// informed consent to remove a download. Use its exact chrome and measure the
// complete warning before making Stop available at this geometry.
fn cancel_warning_galley(p: &egui::Painter, rect: egui::Rect, text: &str, s: f32)
    -> (f32, std::sync::Arc<egui::Galley>) {
    use super::super::steam_skin::SpTypography;
    let icon_width = p.layout_no_wrap(icons::WARNING.to_owned(), w::font(16.0 * s), SpPalette::AMBER).size().x;
    let left = rect.left() + 14.0 * s + icon_width + 10.0 * s;
    let width = (rect.right() - left - 12.0 * s).max(1.0);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s), SpPalette::HIGH_EMPHASIS, width);
    job.wrap.break_anywhere = true;
    (left, p.layout_job(job))
}

fn fitted_cancel_warning(p: &egui::Painter, card: egui::Rect, scale: f32, state: QueueVisualState, text: &str)
    -> Option<(SteamCancelLayout, f32, std::sync::Arc<egui::Galley>)> {
    let mut requested = sanitize_scale(scale);
    // Keep the configured appearance at ordinary sizes. At a constrained
    // viewport use the existing legal compact scale before refusing consent.
    for _ in 0..16 {
        let mut layout = steam_cancel_layout(card, requested, state)?;
        let s = layout.scale;
        let (left, galley) = cancel_warning_galley(p, layout.warning, text, s);
        let room = layout.stop.top() - layout.warning.top() - 12.0 * s;
        let need = galley.size().y + 4.0 * s;
        if !galley.elided && left + galley.size().x <= layout.warning.right() - 12.0 * s + 0.01
            && need <= room + 0.01 {
            layout.warning.max.y = layout.warning.top() + layout.warning.height().max(need);
            let text_rect = egui::Align2::LEFT_CENTER.anchor_size(pos2(left, layout.warning.center().y), galley.size());
            if layout.warning.contains_rect(text_rect) && p.clip_rect().contains_rect(layout.warning) {
                return Some((layout,left,galley));
            }
        }
        if s <= 0.5 { break; }
        requested = (s * 0.85).max(0.5);
    }
    None
}

fn cancel_buttons_visible(keep: egui::Rect, stop: egui::Rect, clip: egui::Rect) -> bool {
    keep.is_positive() && stop.is_positive()
        && clip.contains_rect(keep) && clip.contains_rect(stop)
        && keep.right() <= stop.left()
}

// The raw State map is keyed by AppId. A fresh worker id can arrive before
// its first progress sample, including a restart of the same AppId.
fn active_review_sample(
    review: Review, frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
) -> Option<TransferReadback> {
    let Target::Active { job, paused } = review.target else { return None; };
    if review.expired { return None; }
    let frame = frame.filter(|frame| frame.worker == Some((review.id, job)))?;
    let live = frame.current.filter(|live| live.cancellable
        && (live.owner, live.login_epoch, live.app, live.job)
            == (review.owner, review.login_epoch, review.id, job))?;
    let observed_pause = match live.metrics.phase {
        TransferActivity::Paused(reason) => Some(reason),
        _ => None,
    };
    let expected_pause = review.held_pause.or(paused.then_some(TransferPause::Unspecified));
    // An automatically held pause can be published before the raw status bit.
    // It is part of the decision just as the raw target's pause bit is.
    (expected_pause == observed_pause).then_some(live.metrics)
}

fn review_evidence(
    review: Review, frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
) -> (bool, Option<TransferReadback>) {
    if review.expired || review.owner==0 || review.login_epoch==0 || review.id==0 { return (false, None); }
    match review.target {
        Target::Active { .. } => {
            let sampled = active_review_sample(review, frame);
            (sampled.is_some(), sampled)
        }
        Target::Queued { .. } => {
            // The initial row and the modal use the same admitted queue.
            // The actor's revision remains the independent write check.
            (frame.is_some_and(|f| published_pending_target(f, review.id)), None)
        }
    }
}

fn review_visual_state(
    base: QueueVisualState, observed: Option<TransferReadback>,
) -> QueueVisualState {
    match observed.map(|sample| sample.phase) {
        Some(TransferActivity::Paused(TransferPause::Gameplay)) => QueueVisualState::AutoPausedForGameplay,
        Some(TransferActivity::Paused(_)) => QueueVisualState::Paused,
        _ => base,
    }
}

fn review_activity(observed: Option<TransferReadback>) -> &'static str {
    use TransferActivity::*;
    match observed.map(|sample| sample.phase) {
        Some(Preparing) => t!("Preparing…"),
        Some(Checking) => t!("Checking existing files…"),
        Some(Downloading) => t!("Downloading"),
        Some(DiskWrite | DiskReuse) => t!("Writing to disk"),
        Some(LocalVerify) => t!("Verifying files…"),
        Some(Finishing) => t!("Finishing…"),
        Some(Waiting) => t!("Waiting for content servers…"),
        _ => "",
    }
}

// Do not keep the review's moving sheen alive after the same worker loses
// its rate window (Waiting), pauses, or is publishing/retired. The bar helper
// already scopes visibility and reduced-motion preferences.
fn review_progress_animates(state: QueueVisualState, sample: Option<TransferReadback>) -> bool {
    state == QueueVisualState::Active && sample.is_some_and(|s| match s.phase {
        TransferActivity::Downloading => s.network_bps > 0 || s.disk_bps > 0,
        TransferActivity::Checking | TransferActivity::DiskWrite | TransferActivity::DiskReuse =>
            s.disk_bps > 0,
        _ => false,
    })
}

#[derive(Clone, Copy)]
struct StopContact {
    frame: u64,
    rect: egui::Rect,
    clip: egui::Rect,
    down: Option<super::super::RecordingContactDown>,
}

impl StopContact {
    fn continues(self, frame: u64, rect: egui::Rect, clip: egui::Rect) -> bool {
        self.frame.checked_add(1) == Some(frame) && self.rect == rect && self.clip == clip
    }
}

fn review_stop_input(
    ui: &Ui,
    key: Id,
    rect: egui::Rect,
    clip: egui::Rect,
    moved: bool,
    controller: bool,
    hit: &super::Hit,
) -> (bool, bool) {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        return (false, false);
    }
    let clip = clip.intersect(ui.clip_rect()).intersect(ctx.content_rect());
    let frame = ctx.cumulative_frame_nr();
    let visible = !moved && ui.is_enabled() && !ui.input(super::re5_download_scroll_active)
        && super::super::recording_full_rect(rect, clip);
    let prior = ctx.data(|d| d.get_temp::<StopContact>(key));
    let continuous = visible && prior.is_some_and(|p| p.continues(frame, rect, clip));
    let (down, released, pointer_busy) = ui.input(|i| {
        let pointer_busy = i.pointer.primary_down() || i.pointer.primary_pressed()
            || i.pointer.primary_released()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let (down, released) = super::super::recording_contact_edges(
            &i.events, rect,
            prior.filter(|_| continuous && !controller).and_then(|p| p.down),
            continuous && !controller,
        );
        (down, released, pointer_busy)
    });
    ctx.data_mut(|d| {
        if visible && !(controller && pointer_busy) {
            d.insert_temp(key, StopContact { frame, rect, clip, down });
        } else {
            d.remove::<StopContact>(key);
        }
    });
    let clicked = continuous && released && hit.response.as_ref().is_some_and(|r| {
        r.clicked_by(egui::PointerButton::Primary)
    });
    (clicked || (continuous && controller && !pointer_busy && hit.activated), clicked)
}

// A terminal result opens the app-specific Manage/Details entry, not a
// download command. It still requires fresh controller provenance like the
// other queue actions. Keep the raw controller claim in review_stop_input
// so a repeated/synthetic hint cannot instead complete a mixed pointer click.
fn terminal_result_input(
    ui: &Ui, key: Id, rect: egui::Rect, clip: egui::Rect,
    moved: bool, controller: bool, fresh: bool, hit: &super::Hit,
) -> bool {
    let (activated, clicked) = review_stop_input(ui, key, rect, clip, moved, controller, hit);
    clicked || (activated && fresh)
}

fn keep_requested(first: bool, moved: bool, activated: bool, clicked: bool, outside: bool) -> bool {
    // A held over from opening the review must not close it; a real pointer
    // dismissal still has precedence over any simultaneous stop intent.
    outside || clicked || (!first && !moved && activated)
}

fn queued_cancel_neighbors(queue: &[AppId], removed: AppId) -> impl Iterator<Item = AppId> + '_ {
    queue.iter().position(|&id| id == removed).into_iter()
        .flat_map(move |index| ((index + 1)..queue.len()).chain((0..index).rev()))
        .map(move |index| queue[index])
        .filter(move |&id| id != 0 && id != removed)
}

fn unique_queue_app_ids(queue: &[AppId]) -> std::collections::HashSet<AppId> {
    let mut seen = std::collections::HashSet::new();
    let mut repeated = std::collections::HashSet::new();
    for &id in queue.iter().filter(|&&id| id != 0) {
        if !seen.insert(id) {
            repeated.insert(id);
        }
    }
    seen.retain(|id| !repeated.contains(id));
    seen
}

fn published_pending_target(frame: &crate::builtin::downloads::NativeQueueFrame, id: AppId) -> bool {
    id != 0 && frame.queue_published && frame.catalog_ready
        && frame.worker.is_none_or(|(app, _)| app != id)
        && frame.upcoming.iter().filter(|&&app| app == id).count() == 1
}

fn published_cancel_neighbors(
    frame: &crate::builtin::downloads::NativeQueueFrame,
    raw: &[AppId],
    removed: AppId,
) -> Option<std::sync::Arc<[AppId]>> {
    if !published_pending_target(frame, removed) {
        return None;
    }
    // The native display catalog deduplicates the raw queue. In particular,
    // the display list alone cannot certify a unique re-selection target.
    let raw_unique = unique_queue_app_ids(raw);
    if !raw_unique.contains(&removed) {
        return None;
    }
    let published_unique = unique_queue_app_ids(&frame.upcoming);
    let worker = frame.worker.map(|(id, _)| id);
    Some(queued_cancel_neighbors(&frame.upcoming, removed)
        .filter(|id| Some(*id) != worker && raw_unique.contains(id) && published_unique.contains(id))
        .collect::<Vec<_>>().into())
}

} // native queue review and storage/worker projections

fn available(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    ui.is_enabled() && !f.app.demo && !f.app.exiting && !bp.launch_dialog
        && bp.menu.is_none() && bp.quick_access.is_none() && super::super::handoff::focused(ui.ctx())
}

fn pending_row_key(owner:SteamId,id:AppId)->Id{
    Id::unique(("bp-re5-dl-queue",owner,id))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn select_dragged_transfer(bp: &mut BigPicture, owner: SteamId, source: AppId,
    rows: &[super::Re5DownloadRow]) {
    let key = pending_row_key(owner, source);
    if source != 0 && rows.iter().filter(|row| row.app == Some(source)).count() == 1
        && rows.iter().any(|row| row.app == Some(source) && row.key == key) && bp.focus.exists(key)
    {
        // Drop geometry can move pointer focus to the destination. The
        // interaction was with the original source, not its new neighbor.
        // Do not convert this visual selection into activation or scrolling
        // on the release frame. The published update owns later reveal.
        bp.focus.current = Some(key);
        bp.focus.by_pointer = false;
        bp.focus.take_press();
    }
}

// A logical selection can follow one published app between roles, never the
// old row number. A navigation handoff is not authority to act on either job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferPlace { Pending, PendingHero, Worker, History, Other }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransferRow { app: AppId, key: Id, place: TransferPlace }

#[derive(Clone, Copy, Debug, PartialEq)]
struct TransferBand { start: f32, end: f32 }

impl TransferBand {
    fn from_paint(rect: egui::Rect, top: f32) -> Option<Self> {
        let start = rect.top() - top;
        let end = rect.bottom() - top;
        (rect.is_positive() && start.is_finite() && end.is_finite())
            .then_some(Self { start, end })
    }

    fn moved_from(self, old: Self) -> bool {
        // Content coordinates are independent of the scroll animation.
        // Tolerate small roundoff when a moving viewport translates the paint.
        (self.start - old.start).abs() > 0.5 || (self.end - old.end).abs() > 0.5
    }

    fn outside(self, start: f32, height: f32) -> bool {
        height > 0.0 && (self.start < start - 0.5
            || self.end.min(self.start + height) > start + height + 0.5)
    }
}

#[derive(Clone, Copy)]
struct TransferSelection {
    scope: Id,
    frame: u64,
    row: TransferRow,
    waiting_since: Option<f64>,
    band: Option<TransferBand>,
    deferred_reveal: bool,
}

fn transfer_successor(old: TransferRow, rows: impl Iterator<Item = TransferRow>) -> Option<TransferRow> {
    use TransferPlace::*;
    if old.place == Other { return None; }
    // An available update or a held card for the same app is not another
    // publication of the focused transfer. Only two transfer rows are ambiguous.
    let mut same = rows.filter(|row| row.app == old.app && row.app != 0 && row.place != Other);
    let next = same.next()?;
    if same.next().is_some() { return None; }
    let allowed = old == next || matches!((old.place, next.place),
        (Pending | PendingHero, Pending | PendingHero | Worker | History)
        | (Worker, Pending | PendingHero | History));
    // An active-to-active job replacement is not a pause/resume, even if the
    // new job reused the AppID. History must not grant focus to a new job.
    allowed.then_some(next)
}

fn transfer_waits_for_publication(
    old: TransferRow,
    mut rows: impl Iterator<Item = TransferRow>,
    transitioning: bool,
    worker: Option<AppId>,
) -> bool {
    // A successor worker can be painted before the previous app's pending
    // row or completion arrives. Its presence does not settle that selection.
    (transitioning || worker.is_some_and(|app| app != old.app))
        && !rows.any(|row| row.app == old.app && row.place != TransferPlace::Other)
}

fn selection_continues(p: TransferSelection, scope: Id, frame: u64, current: Option<Id>, neutral: Id, manual: bool) -> bool {
    !manual && p.scope == scope && p.frame.checked_add(1) == Some(frame)
        && current == Some(if p.waiting_since.is_some() {neutral} else {p.row.key})
}

const TRANSFER_PUBLICATION_WAIT: f64 = 2.0;

fn transfer_publication_open(since: f64, now: f64) -> bool {
    now >= since && now - since < TRANSFER_PUBLICATION_WAIT
}

fn transfer_reveal_pending(old: TransferSelection, now: Option<TransferBand>, handoff: bool) -> bool {
    handoff || old.deferred_reveal
        || now.zip(old.band).is_some_and(|(now, old)| now.moved_from(old))
}

fn transfer_page_band(bp: &BigPicture, top: f32) -> Option<TransferBand> {
    match bp.focus.focused() {
        Some((rect, super::super::focus::Place::Page)) => TransferBand::from_paint(rect, top),
        _ => None,
    }
}

fn reveal_transfer_band(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scale: f32, band: TransferBand) {
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if clip.is_positive() && band.outside(clip.top() - top, clip.height()) {
        let offset = (clip.top() - f.view.top()).max(0.0);
        bp.scroller("page").reveal(band.start - offset, band.end - offset, clip.height(), 12.0 * scale);
        ui.ctx().request_repaint();
    }
}

pub(super) fn settle_transfer_selection(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scale: f32,
    identity: Id, display: super::Re5DownloadTop<'_>, hero: Option<&super::Re5DownloadRow>,
    groups: &[Vec<super::Re5DownloadRow>], active: bool,
) -> bool {
    use TransferPlace::*;
    if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return false; }
    let saved = Id::unique(("bp-download-browse-selection", ui.ctx().viewport_id()));
    let prior = ui.data_mut(|d| {
        let p = d.get_temp::<TransferSelection>(saved);
        d.remove::<TransferSelection>(saved);
        p
    });
    // A reviewed cancel has a stricter, receipt-based successor policy.
    // Let that ticket settle first; browsing must never consume its opener.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let cancel_pending = {
        let key = cancel_focus_key(ui);
        ui.data(|d| d.get_temp::<CancelFocus>(key)).is_some()
    };
    // The ordinary desktop has no native CancelFocus receipt or modal.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let cancel_pending = false;
    if cancel_pending || !available(bp, ui, f) || f.app.state.steam_id == 0 || f.app.state.launch_epoch == 0 {
        return false;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let current = bp.focus.current;
    let owner = f.app.state.steam_id;
    let rows = || hero.into_iter().filter_map(|r| Some(TransferRow { app: r.app?, key: r.key,
        place: match display { super::Re5DownloadTop::Pending(_) => PendingHero,
            super::Re5DownloadTop::Transfer(_) => Worker, _ => Other } }))
        .chain(groups.iter().enumerate().flat_map(move |(group, rows)| rows.iter().filter_map(move |r| {
            let id = r.app?;
            let place = match group {
                0 if r.key == pending_row_key(owner,id) => Pending,
                3 => History,
                _ => Other,
            };
            Some(TransferRow { app: id, key: r.key, place })
        })));
    let neutral = |app: AppId| saved.with(("unpublished", identity, app));
    let save = |row, waiting_since, band, deferred_reveal| ui.data_mut(|d|
        d.insert_temp(saved, TransferSelection { scope: identity, frame, row, waiting_since,
            band, deferred_reveal }));
    let (wheel, contact) = ui.input(|i| (super::re5_download_scroll_active(i),
        i.pointer.any_down() || i.pointer.any_released()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }))));
    let manual = f.stick_scroll != 0.0 || wheel || bp.focus.last_dir.is_some() || bp.focus.moved;
    if !active {
        // Hold the original painted row while *its own* menu owns focus, or
        // on the inactive close frame. A different menu/owner cannot adopt it.
        let menu_key = Id::unique(("bp-re5-download-options", owner, bp.in_game()));
        let opener = ui.data(|d| d.get_temp::<super::Re5DownloadMenu>(menu_key)).map(|menu| menu.target);
        if let Some(p) = prior.filter(|p| p.waiting_since.is_none()
            && selection_continues(*p, identity, frame, opener.or(current), neutral(p.row.app), false))
        {
            save(p.row, None, p.band, p.deferred_reveal);
        }
        return false;
    }
    let prior = prior.filter(|p| {
        selection_continues(*p, identity, frame, current, neutral(p.row.app), manual)
            && p.waiting_since.is_none_or(|since| transfer_publication_open(since, f.now))
    });
    if let Some(p) = prior {
        if let Some(next) = transfer_successor(p.row, rows()).filter(|next| bp.focus.exists(next.key)) {
            let handoff = next != p.row || p.waiting_since.is_some();
            if handoff {
                bp.focus.current = Some(next.key);
                bp.focus.by_pointer = false;
                bp.focus.moved = !contact;
                bp.focus.take_press();
                ui.ctx().request_repaint();
            }
            let band = transfer_page_band(bp, top);
            let moved = transfer_reveal_pending(p, band, handoff);
            // Follow the actual identity's new location, not the old index.
            // Don't scroll under a live/releasing contact. A new selection or
            // deliberate wheel/stick navigation supersedes this deferred reveal.
            if let Some(band) = band.filter(|_| moved && !contact) {
                reveal_transfer_band(bp, ui, f, top, scale, band);
            }
            save(next, None, band, moved && contact);
            if moved && contact && !p.deferred_reveal {
                ui.ctx().request_repaint();
            }
            return handoff;
        } else if f.now.is_finite() && transfer_waits_for_publication(
            p.row, rows(), matches!(display, super::Re5DownloadTop::Transition),
            display.transfer().map(|worker| worker.app_id),
        ) {
            // Keep the same non-interactive selection even if publication
            // races an old pointer hold/up. Dropping it here lets Focus::end
            // select a different download under the contact. Actual pointer
            // selection changes and manual navigation already retire prior.
            // No pointer proof or scroll request is carried by this sentinel.
            let id = neutral(p.row.app);
            bp.focus.current = Some(id);
            bp.focus.by_pointer = false;
            bp.focus.take_press();
            let anchor = egui::Rect::from_min_size(f.view.min,egui::vec2(1.0,1.0));
            bp.focus.item(ui,id,anchor,egui::Rect::NOTHING,super::super::focus::Place::Page);
            bp.focus.hide_ring();
            let since = p.waiting_since.unwrap_or(f.now);
            save(p.row, Some(since), None, false);
            let remaining = (TRANSFER_PUBLICATION_WAIT - (f.now - since))
                .clamp(0.0, TRANSFER_PUBLICATION_WAIT);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            return true;
        }
    }
    if let Some(row) = rows().find(|r| Some(r.key) == current.or(bp.preferred) && r.place != Other)
        && bp.focus.exists(row.key) && transfer_successor(row, rows()) == Some(row) {
        save(row, None, transfer_page_band(bp, top), false);
    }
    false
}

pub(super) fn fresh_transfer_press(bp: &BigPicture, ui: &Ui) -> bool {
    bp.recording_fresh_a && !ui.input(|i| i.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. })))
}

// A controller activation must be the single fresh physical A / non-repeat
// Enter or Space captured by the shell, not a held key or footer hint.
// Pointer proof is independent and already includes the exact contact stamp.
pub(super) fn transfer_activation(stable: bool, controller: bool, fresh: bool,
    pointer_busy: bool, activated: bool, proven_pointer: bool) -> bool {
    proven_pointer || (stable && controller && fresh && !pointer_busy && activated)
}

#[derive(Clone, Copy)]
struct CancelModalFooterState {
    frame: u64,
    buttons_visible: bool,
}

fn cancel_modal_footer_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-download-cancel-footer-buttons", ctx.viewport_id()))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn publish_cancel_modal_buttons_visible(
    ctx: &egui::Context,
    buttons_visible: bool,
) {
    let key = cancel_modal_footer_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        d.insert_temp(key, CancelModalFooterState { frame, buttons_visible });
    });
}

pub(in crate::bigpicture) fn cancel_modal_buttons_visible(ctx: &egui::Context) -> Option<bool> {
    let key = cancel_modal_footer_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<CancelModalFooterState>(key))
        .filter(|state| state.frame == frame)
        .map(|state| state.buttons_visible)
}

native_download_items! {
#[derive(Clone)]
struct CancelFocus {
    owner:SteamId,login:u64,original:AppId,expected:Target,neighbors:std::sync::Arc<[AppId]>,
    page_epoch:u64,armed_at:f64,online:bool,
    // A painted review can return after B or after it loses its target,
    // without ever submitting a cancellation. Its witness is short lived.
    modal_paint: Option<u64>,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum CancelFocusResult { Wait, Retire, Focus(AppId) }

fn cancel_focus_key(ui:&Ui)->Id{
    Id::unique(("bp-download-cancel-focus",ui.ctx().viewport_id()))
}
fn remember_painted_queued_review(
    ui: &Ui, return_visit: u64, now: f64, review: Review,
    neighbors: Option<std::sync::Arc<[AppId]>>,
) {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        return;
    }
    let paint = ctx.cumulative_frame_nr();
    let key = cancel_focus_key(ui);
    ctx.data_mut(|d| {
        let prior = d.get_temp::<CancelFocus>(key).filter(|old| {
            old.modal_paint.is_some() && old.page_epoch == return_visit
                && (old.owner, old.login, old.original, old.expected, old.online)
                    == (review.owner, review.login_epoch, review.id, review.target, review.online)
        });
        if let Some(mut old) = prior {
            // Subsequent paints keep the original neighbor order.
            old.modal_paint = Some(paint);
            old.armed_at = now;
            d.insert_temp(key, old);
        } else if let Some(neighbors) = neighbors.filter(|ids| !ids.is_empty()) {
            d.insert_temp(key, CancelFocus {
                owner: review.owner, login: review.login_epoch, original: review.id,
                expected: review.target, neighbors, page_epoch: return_visit,
                armed_at: now, online: review.online, modal_paint: Some(paint),
            });
        }
    });
}

fn cancel_focus_result(
    ticket: &CancelFocus,
    current: Option<Target>,
    raw: &[AppId],
    held: bool,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    registered: impl Fn(AppId) -> bool,
) -> CancelFocusResult {
    use CancelFocusResult::*;
    let Some(frame) = frame.filter(|f| f.queue_published && f.catalog_ready) else {
        return Wait;
    };
    // A new queue revision alone does not prove removal. Preservation wins
    // on rejection/reorder, hold or promotion; only actual absence can move.
    if current == Some(ticket.expected) || !matches!(current, Some(Target::Queued { .. })) {
        return Wait;
    }
    if raw.contains(&ticket.original) || frame.upcoming.contains(&ticket.original) || held
        || frame.worker.is_some_and(|(id, _)| id == ticket.original)
    {
        return Retire;
    }
    let raw_unique = unique_queue_app_ids(raw);
    let published_unique = unique_queue_app_ids(&frame.upcoming);
    let worker = frame.worker.map(|(id, _)| id);
    // If the first frozen successor was removed or moved into the worker,
    // continue to the next original identity, not this snapshot's old index.
    ticket.neighbors.iter().copied().find(|id| {
        Some(*id) != worker && raw_unique.contains(id) && published_unique.contains(id)
            && registered(*id)
    }).map_or(Retire, Focus)
}

pub(super) fn settle_cancel_focus(bp:&mut BigPicture,ui:&Ui,f:&Frame,top:f32,scale:f32,
    frame:Option<&crate::builtin::downloads::NativeQueueFrame>,active:bool)->bool{
    if ui.ctx().current_pass_index()!=0 || ui.ctx().will_discard(){return false;}
    let key=cancel_focus_key(ui);
    let Some(ticket)=ui.ctx().data(|d|d.get_temp::<CancelFocus>(key))else{return false;};
    // Analog scrolling is carried on Frame, not egui's pointer/scroll events.
    // A late cancel acknowledgement must not pull the user's view back.
    let (manual, contact) = ui.input(|i| {
        let touches = i.events.iter().filter_map(|event| match event {
            egui::Event::Touch { phase, .. } => Some(*phase),
            _ => None,
        });
        let manual = super::re5_download_scroll_active(i) || i.pointer.primary_pressed()
            || touches.clone().any(|phase| phase == egui::TouchPhase::Start);
        let contact = i.pointer.primary_down() || i.pointer.primary_released()
            || touches.count() != 0;
        (manual, contact)
    });
    let state=&f.app.state;
    let passive = ticket.modal_paint.is_some();
    let original = Some(pending_row_key(ticket.owner,ticket.original));
    let pass_frame = ui.ctx().cumulative_frame_nr();
    let result=if !active||manual||f.stick_scroll != 0.0||bp.focus.last_dir.is_some()||!available(bp,ui,f)
        ||bp.page()!=Page::Tab(Tab::Downloads)||bp.page_focus_epoch!=ticket.page_epoch
        ||(state.steam_id,state.launch_epoch,state.online())!=(ticket.owner,ticket.login,ticket.online)
        ||f.now<ticket.armed_at||f.now-ticket.armed_at>5.0
        ||ticket.modal_paint.is_some_and(|paint| pass_frame.checked_sub(paint).is_none_or(|gap| gap > 3))
        ||(bp.focus.current!=original && !(passive && bp.focus.current.is_none()))
        ||(!passive && contact)
    {
        CancelFocusResult::Retire
    } else if contact {
        // Don't scroll under the retiring modal's pointer release. A new
        // press, move of focus, or scroll above always wins over this return.
        ui.ctx().request_repaint();
        CancelFocusResult::Wait
    } else {
        cancel_focus_result(&ticket,state.held.queued_target(),&state.download_queue,
            state.download_held(ticket.original),frame,
            |id| bp.focus.exists(pending_row_key(ticket.owner,id)))
    };
    if result==CancelFocusResult::Wait && (!passive || contact){return false;}
    ui.ctx().data_mut(|d|d.remove::<CancelFocus>(key));
    let CancelFocusResult::Focus(id)=result else{return false;};
    let target=pending_row_key(ticket.owner,id);
    bp.focus.current=Some(target);
    bp.focus.by_pointer=false;
    bp.focus.moved=true;
    bp.focus.take_press();
    // The real current row was registered in this paint. Retain the parent's
    // scroller, reveal that row only, not the neighbor's obsolete ordinal.
    if let Some((bounds,super::super::focus::Place::Page))=bp.focus.focused(){
        let clip=f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        if clip.is_positive()&&bounds.is_positive() {
            let offset=(clip.top()-f.view.top()).max(0.0);
            bp.scroller("page").reveal(bounds.top()-top-offset,bounds.bottom()-top-offset,
                clip.height(),12.0*scale);
        }
    }
    ui.ctx().request_repaint();
    true
}

fn stop_and_return(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, review: Review, input: Option<&Input>) {
    // Capture only initially published pending identities in reading order
    // (next first, then previous). This is navigation, not a mutation receipt.
    let queued=matches!(review.target,Target::Queued{..})&&super::is_steam_skin(ui.ctx());
    let published=if queued{super::with_downloads(f.app,f.actions,|dl,cx|{
        let frame=dl.native_queue_frame(cx.state)?;
        published_cancel_neighbors(&frame,&cx.state.download_queue,review.id)
    }).flatten()}else{None};
    let mut dispatched=false;
    review.send(input,|command|{
        f.app.client.send(command);
        dispatched=true;
    });
    bp.back(f.now);
    let key=cancel_focus_key(ui);
    ui.ctx().data_mut(|d|d.remove::<CancelFocus>(key));
    if let Some(neighbors)=published
        && bp.page()==Page::Tab(Tab::Downloads)
        && (f.app.state.steam_id,f.app.state.launch_epoch)==(review.owner,review.login_epoch){
        // The original row remains the selected identity, even if enqueue
        // was refused. Never preemptively select a different operation.
        bp.focus.current=Some(pending_row_key(review.owner,review.id));
        bp.focus.by_pointer=false;
        bp.focus.moved=true;
        bp.focus.take_press();
        if dispatched && !neighbors.is_empty() {
            ui.ctx().data_mut(|d|d.insert_temp(key,CancelFocus{owner:review.owner,login:review.login_epoch,
                original:review.id,expected:review.target,neighbors,page_epoch:bp.page_focus_epoch,
                armed_at:f.now,online:review.online,modal_paint:None}));
        }
    }
    ui.ctx().request_repaint();
}

pub(super) fn confirm(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, review: Review) -> f32 {
    use super::super::steam_skin::{SpMetrics, SpTypography};
    use super::super::steam_ui::primitives::{
        SpButtonKind, sp_button, sp_modal_dialog_shell, sp_warning_callout,
    };
    publish_cancel_modal_buttons_visible(ui.ctx(), false);
    let input = input(ui);
    if !available(bp, ui, f) || Review::current(&f.app.state, review.id, input.as_ref()) != Some(review) {
        bp.back(f.now);
        ui.ctx().request_repaint();
        return 0.0;
    }
    let steam_skin = super::is_steam_skin(ui.ctx());
    let s = if steam_skin { super::steam_views_scale(bp, ui, f) } else { f.s };
    let (label, warning) = match review.target {
        Target::Queued { .. } => (t!("Remove from queue"), t!("Removing this task may stop automatic updates for this version.")),
        Target::Active { .. } => (t!("Cancel download"), t!("Canceling may delete partial files and stop automatic updates for this version.")),
    };
    let remember_queue = steam_skin && bp.tab == Tab::Downloads && bp.stack.len() == 1
        && matches!(review.target, Target::Queued { .. });
    let (admitted, observed, (network_rate, disk_rate), neighbors) =
        super::with_downloads(f.app, f.actions, |dl, cx| {
        let live = dl.native_queue_frame(cx.state);
        let (admitted, sampled) = review_evidence(review, live.as_ref());
        let neighbors = if admitted && remember_queue {
            live.as_ref().and_then(|frame| {
                published_cancel_neighbors(frame, &cx.state.download_queue, review.id)
            })
        } else {
            None
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (sampled, rates) = {
            let fresh_rates = live.as_ref().and_then(|frame| frame.current.as_ref())
                .filter(|_| sampled.is_some())
                .and_then(|job| dl.native_throughput(cx.state, job))
                .and_then(|throughput| throughput.rates);
            let sampled = sampled.map(|sample| qualify_transfer_rates(sample, fresh_rates));
            let rates = sampled.map(|sample| {
                observed_review_rates(sample, dl.tv_settings().show_bits)
            }).unwrap_or_default();
            (sampled, rates)
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let rates: (Option<String>, Option<String>) = (None, None);
        (admitted, sampled, rates, neighbors)
    }).unwrap_or_default();
    if !admitted {
        // Lost proof retires the review itself (including any held press).
        // Never rebind an open confirmation to a new task or show its bytes.
        if ui.ctx().current_pass_index() == 0 {
            f.actions.push(extensions::Action::Toast(t!("Unavailable").to_owned()));
        }
        bp.back(f.now);
        ui.ctx().request_repaint();
        return 0.0;
    }
    let status = match review.target {
        Target::Active { .. } => f.app.state.downloads.get(&review.id),
        Target::Queued { .. } => None,
    };
    let state = review_visual_state(
        transfer_state_for_app(&f.app.state, review.id, review.target, status), observed,
    );
    let current_metrics = observed.map(|sample| current_review_metrics(
        review.id, sample, status, state, network_rate.as_deref(), disk_rate.as_deref(),
    ));

    let key = Id::unique(("bp-download-review", ui.ctx().viewport_id(), review.owner,
        review.login_epoch, review.id, review.control_key(), bp.page_focus_epoch, bp.page_since.to_bits()));
    let back = key.with("back");
    let accept = key.with("accept");
    bp.preferred = Some(back);
    let frame = ui.ctx().cumulative_frame_nr();
    let first = ui.ctx().data_mut(|data| {
        let last = data.get_temp::<u64>(key);
        data.insert_temp(key, frame);
        !last.is_some_and(|n| n == frame || n.saturating_add(1) == frame)
    });
    if first {
        bp.focus.current = Some(back);
        ui.ctx().request_repaint();
    }

    if steam_skin {
        let screen = f.view.intersect(ui.clip_rect());
        if !screen.is_positive() {
            return f.view.height();
        }
        let modal_rect = d01_cancel_modal_rect(screen, s, has_transfer_metrics(state));
        // Official `D01` `rgba(0,0,0,0.85)` scrim + `#0E141B` modal card with `2px #23262E` border.
        ui.painter().rect_filled(
            screen,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 115),
        );
        let chrome = sp_modal_dialog_shell(ui, screen, modal_rect, 1.0, s);
        let card = chrome.content_rect;
        let clip = card.intersect(screen);
        let p = ui.painter().with_clip_rect(clip);
        let fitted = fitted_cancel_warning(&p, card, s, state, warning);
        let (placement, warning_text) = match fitted {
            Some((layout,left,galley)) => (Some(layout), Some((left,galley))),
            None => (steam_cancel_layout(card,s,state), None),
        };
        let Some(placement) = placement else {
            // At an unusably small size, do not register invisible actions.
            // The outside gesture and physical Back still dismiss the review.
            if chrome.dismissed_outside {
                bp.back(f.now);
                ui.ctx().request_repaint();
            }
            return f.view.height();
        };
        let s = placement.scale;
        let p = ui.painter().with_clip_rect(clip);

        paint::line(
            &p,
            placement.title,
            egui::Align2::LEFT_TOP,
            label,
            w::font_bold(SpTypography::PAGE_TITLE * s),
            SpPalette::HIGH_EMPHASIS,
            placement.warning.width(),
        );
        p.line_segment(
            [pos2(placement.warning.left(), placement.divider_y),
             pos2(placement.warning.right(), placement.divider_y)],
            egui::Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );

        let layout = placement.metrics;
        p.rect_filled(layout.card, paint::radius(SpMetrics::RADIUS_SM * s), SpPalette::GREYNEUTRAL_6);
        let away_color = SpPalette::AMBER;
        let dim_color = SpPalette::GREYNEUTRAL_11;
        paint_review_identity(&p, &layout, review.id, f.app.state.app_name(review.id), s, SpPalette::HIGH_EMPHASIS);
        let (badge, badge_color) = match state {
            QueueVisualState::Queued => (t!("Queued").to_owned(), dim_color),
            QueueVisualState::Paused => (t!("Paused").to_owned(), away_color),
            QueueVisualState::AutoPausedForGameplay => (t!("Downloads paused while you play").to_owned(), away_color),
            QueueVisualState::OfflineRetry => (
                if status.is_some_and(|d| d.error.is_some() || d.phase == model::DownloadPhase::Failed) {
                    t!("Temporary network error. You can retry shortly.").to_owned()
                } else {
                    t!("Offline").to_owned()
                },
                away_color,
            ),
            QueueVisualState::Forbidden => (
                status
                    .and_then(|d| d.error.as_deref())
                    .map(crate::builtin::downloads::format_download_error)
                    .unwrap_or_else(|| t!("The last download did not finish.").to_owned()),
                away_color,
            ),
            QueueVisualState::PausedFailure => (
                t!("Download failed while paused. Review before resuming.").to_owned(),
                away_color,
            ),
            QueueVisualState::Active => (
                review_activity(observed).to_owned(),
                SpPalette::BLUE_8,
            ),
            QueueVisualState::Error => (t!("Failed").to_owned(), away_color),
            QueueVisualState::Empty => (String::new(), dim_color),
        };
        if !badge.is_empty() {
            paint::line(&p, layout.badge_pos, egui::Align2::LEFT_TOP, &badge, w::font_medium(16.0 * s), badge_color, layout.text_w);
        }
        if let (Some(bar), Some(metrics)) = (layout.bar, current_metrics.as_ref()) {
            if metrics.has_inflight_bar() {
                let steam_t = super::super::steam_skin_modals::steam_surface_theme(&f.t);
                paint::bar(ui, &steam_t, bar, metrics.fraction, review_progress_animates(state, observed));
            }
            if !metrics.bytes_line.is_empty() {
                paint::line(&p, layout.bytes_pos, egui::Align2::LEFT_TOP, &metrics.bytes_line, w::font(14.5 * s), dim_color, layout.bytes_w);
            }
            if !metrics.rate_eta_line.is_empty() {
                paint::line(
                    &p,
                    layout.rate_pos,
                    egui::Align2::RIGHT_TOP,
                    &metrics.rate_eta_line,
                    w::font_medium(14.5 * s),
                    if state == QueueVisualState::Paused { away_color } else { dim_color },
                    layout.rate_w,
                );
            }
        }

        let full_warning = warning_text.is_some();
        let destructive = matches!(review.target, Target::Active { .. });
        if let Some((left,galley)) = warning_text {
            sp_warning_callout(&p, placement.warning, "", destructive, s);
            let pos = egui::Align2::LEFT_CENTER.anchor_size(pos2(left,placement.warning.center().y),galley.size()).min;
            p.with_clip_rect(placement.warning.intersect(clip)).galley(pos,galley,SpPalette::HIGH_EMPHASIS);
        } else {
            // Even on a tiny viewport a safe dismissal remains usable; never
            // paint a clipped warning as consent, nor register a hidden Stop.
            sp_warning_callout(&p, placement.warning, t!("Unavailable"), destructive, s);
        }
        let (back_rect, accept_rect) = (placement.keep, placement.stop);
        // Do not register even a partially clipped destructive button. The
        // focus primitive permits A on a sliver; the full review does not.
        if cancel_buttons_visible(back_rect, accept_rect, clip) {
            publish_cancel_modal_buttons_visible(ui.ctx(), true);
            super::super::qa_state::record_focus_label(back, back_rect, t!("Cancel"));
            let keep = sp_button(ui, &mut bp.focus, back, back_rect, clip, None, t!("Cancel"), SpButtonKind::Neutral, None, s);
            if full_warning && remember_queue {
                remember_painted_queued_review(
                    ui, bp.page_focus_epoch.wrapping_add(1), f.now, review, neighbors,
                );
            }
            let controller = full_warning && fresh_transfer_press(bp, ui)
                && bp.focus.controller_press_on(accept);
            let cancel = full_warning.then(|| {
                super::super::qa_state::record_focus_label(accept, accept_rect, label);
                sp_button(ui, &mut bp.focus, accept, accept_rect, clip, Some(icons::TRASH), label, SpButtonKind::Danger, None, s)
            });
            let primary = |hit: &super::Hit| hit.response.as_ref()
                .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            let moved = bp.focus.moved;
            let dismiss = keep_requested(first, moved, keep.activated, primary(&keep), chrome.dismissed_outside);
            let (stop, clicked) = if let Some(cancel) = cancel.as_ref() {
                review_stop_input(ui, accept.with("contact"), accept_rect, clip,
                    moved || f.stick_scroll != 0.0, controller, cancel)
            } else {
                ui.ctx().data_mut(|d|d.remove::<StopContact>(accept.with("contact")));
                (false,false)
            };
            match cancel_decision(first, moved, dismiss, stop, controller, clicked) {
                Some(CancelDecision::Dismiss) => { bp.back(f.now); }
                Some(CancelDecision::StopTransfer) if ui.ctx().current_pass_index() == 0 => {
                    stop_and_return(bp, ui, f, review, input.as_ref());
                }
                _ => {}
            }
        } else if chrome.dismissed_outside {
            bp.back(f.now);
        }
        return f.view.height();
    }

    let pad = f.pad;
    let left = f.view.left() + pad;
    let width = (f.view.width() - 2.0 * pad).max(1.0);
    let mut y = top + 28.0 * s;
    heading(ui, f, &mut y, label);

    let layout = confirm_layout(left, y, width, s, state, false);
    let p = ui.painter();
    p.rect_filled(layout.card, paint::radius(16.0 * s), egui::Color32::from_black_alpha(110));
    let away_color = f.t.away;
    let dim_color = f.t.text_dim;
    let title_color = f.t.text;
    paint_review_identity(p, &layout, review.id, f.app.state.app_name(review.id), s, title_color);
    let (badge, badge_color) = match state {
        QueueVisualState::Queued => (t!("Queued").to_owned(), dim_color),
        QueueVisualState::Paused => (t!("Paused").to_owned(), away_color),
        QueueVisualState::AutoPausedForGameplay => (t!("Downloads paused while you play").to_owned(), away_color),
        QueueVisualState::OfflineRetry => (
            if status.is_some_and(|d| d.error.is_some() || d.phase == model::DownloadPhase::Failed) {
                t!("Temporary network error. You can retry shortly.").to_owned()
            } else {
                t!("Offline").to_owned()
            }, away_color,
        ),
        QueueVisualState::Forbidden => (
            status.and_then(|d| d.error.as_deref()).map(crate::builtin::downloads::format_download_error)
                .unwrap_or_else(|| t!("The last download did not finish.").to_owned()), away_color,
        ),
        QueueVisualState::PausedFailure => (
            t!("Download failed while paused. Review before resuming.").to_owned(),
            away_color,
        ),
        QueueVisualState::Active => (
            review_activity(observed).to_owned(),
            f.t.accent,
        ),
        QueueVisualState::Error => (t!("Failed").to_owned(), away_color),
        QueueVisualState::Empty => (String::new(), dim_color),
    };
    if !badge.is_empty() {
        paint::line(p, layout.badge_pos, egui::Align2::LEFT_TOP, &badge, w::font_medium(20.0 * s), badge_color, layout.text_w);
    }
    if let (Some(bar), Some(metrics)) = (layout.bar, current_metrics.as_ref()) {
        if metrics.has_inflight_bar() {
            paint::bar(ui, &f.t, bar, metrics.fraction, review_progress_animates(state, observed));
        }
        if !metrics.bytes_line.is_empty() {
            paint::line(
                p,
                layout.bytes_pos,
                egui::Align2::LEFT_TOP,
                &metrics.bytes_line,
                w::font(18.0 * s),
                dim_color,
                layout.bytes_w,
            );
        }
        if !metrics.rate_eta_line.is_empty() {
            paint::line(
                p,
                layout.rate_pos,
                egui::Align2::RIGHT_TOP,
                &metrics.rate_eta_line,
                w::font_medium(18.0 * s),
                if state == QueueVisualState::Paused { away_color } else { dim_color },
                layout.rate_w,
            );
        }
    }
    y = paint::wrapped(ui.painter(), pos2(left, layout.warning_top), warning, w::font(23.0 * s), away_color, width, 6).bottom() + 34.0 * s;

    let back_label = t!("Cancel");
    let btn_w = paint::pill_width(ui, false, back_label, s)
        .max(paint::pill_width(ui, true, label, s))
        .max(layout.button_min_w)
        .min(width);
    let (back_rect, keep) = button(bp, ui, f, back, pos2(left, y), btn_w, None, back_label, Kind::Primary, None);
    publish_cancel_modal_buttons_visible(ui.ctx(), true);
    super::super::qa_state::record_focus_label(back, back_rect, back_label);
    y += layout.button_step;
    let controller = fresh_transfer_press(bp, ui) && bp.focus.controller_press_on(accept);
    let (accept_rect, cancel) = button(bp, ui, f, accept, pos2(left, y), btn_w, Some(icons::TRASH), label, Kind::Danger, None);
    super::super::qa_state::record_focus_label(accept, accept_rect, label);
    let (stop, clicked) = review_stop_input(
        ui, accept.with("contact"), accept_rect, ui.clip_rect(),
        bp.focus.moved || f.stick_scroll != 0.0, controller, &cancel,
    );
    match cancel_decision(first, bp.focus.moved, keep.activated, stop, controller, clicked) {
        Some(CancelDecision::Dismiss) => { bp.back(f.now); }
        Some(CancelDecision::StopTransfer) if ui.ctx().current_pass_index() == 0 => {
            review.send(input.as_ref(), |command| f.app.client.send(command));
            bp.back(f.now);
        }
        _ => {}
    }
    y - top + 116.0 * s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Outcome {
    Failed,
    Canceled,
    Completed,
}

fn outcome(d: &DownloadStatus) -> Outcome {
    if d.phase == model::DownloadPhase::Done && d.error.is_none() {
        return Outcome::Completed;
    }
    let reason = d.error.as_deref().unwrap_or_default().trim();
    if crate::builtin::downloads::cancelled_result(reason) {
        Outcome::Canceled
    } else {
        Outcome::Failed
    }
}

// Don't let eight low-numbered successes hide an actionable failure.
pub(super) fn select_results(history: &mut Vec<&DownloadStatus>) {
    let key = |d: &&DownloadStatus| (outcome(d), d.app_id);
    if history.len() > 8 {
        history.select_nth_unstable_by_key(8, key);
        history.truncate(8);
    }
    history.sort_unstable_by_key(key);
}

fn detail(error: &str) -> String {
    if let Some(issue) = StorageIssue::from_receipt(error) {
        format!("{}: {}", t!("Storage"), issue.label())
    } else if retryable_connection_error(error) {
        t!("Temporary network error. You can retry shortly.").to_owned()
    } else {
        held_ui::failure_detail(error.trim())
    }
}

fn failed_detail(d: &DownloadStatus) -> String {
    let reason = detail(d.error.as_deref().unwrap_or_default());
    if d.downloaded == 0 && d.disk_done == 0 { return reason; }
    // An error is not a new transfer snapshot. Preserve the reported count,
    // but never animate the bar or repeat an obsolete rate/ETA in history.
    let metrics = transfer_metrics(d, false, QueueVisualState::Error);
    if metrics.bytes_line.is_empty() { reason } else { format!("{}  {}", reason, metrics.bytes_line) }
}

fn result_focus_key(owner: SteamId, login: u64, id: AppId, result: Outcome, manage: bool) -> Id {
    // Same real result can regain focus after Back, but the separate contact
    // below expires across page visits. A new account/result never inherits it.
    Id::unique(("bp-dl-done",owner,login,id,result,manage))
}
fn result_contact_key(row:Id,visit:u64)->Id {row.with(("result-contact",visit))}

/// The renderer can only use the already-retained current native terminal
/// receipt. A same-AppID new worker/hold, replaced account or contradictory
/// raw status cannot inherit a failure card's action.
pub(super) fn current_terminal_receipt(
    state: &client::State, d: &DownloadStatus, receipt: Option<NativeTransferResult>,
) -> Option<NativeTransferResult> {
    let r = receipt?;
    let live = state.downloads.get(&d.app_id)?;
    (state.phase == client::state::Phase::LoggedIn && state.account != "demo"
        && state.steam_id != 0 && state.launch_epoch != 0
        && (r.owner, r.login_epoch, r.app) == (state.steam_id, state.launch_epoch, d.app_id)
        && r.matches_terminal(d) && r.matches_terminal(live)
        && (d.phase, &d.error, &d.install_dir) == (live.phase, &live.error, &live.install_dir)
        && !state.download_queue.contains(&r.app) && !state.download_held(r.app)
        && state.held.worker().is_none_or(|(app, _)| app != r.app))
        .then_some(r)
}

pub(super) fn result_task_key(
    base: Id, receipt: NativeTransferResult, issue: Option<StorageIssue>, d: &DownloadStatus,
) -> Id {
    // Destination path is only an ephemeral local focus identity, never
    // rendered or used to identify a remounted volume. No retry capability
    // can be reconstructed from it.
    base.with(("terminal-job", receipt.owner, receipt.login_epoch, receipt.app, receipt.job,
        std::mem::discriminant(&receipt.outcome), issue, &d.install_dir))
}

pub(super) fn result_row(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, d: &DownloadStatus, y: &mut f32) {
    let id = d.app_id;
    let observed = super::with_downloads(f.app, f.actions, |dl, cx| dl.native_queue_terminal_result(cx.state, id)).flatten();
    let state = &f.app.state;
    let Some(receipt) = current_terminal_receipt(state, d, observed) else { return; };
    let name = state.app_name(id).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("#{id}"));
    let result = match receipt.outcome {
        NativeTransferOutcome::Completed => Outcome::Completed,
        NativeTransferOutcome::Cancelled => Outcome::Canceled,
        NativeTransferOutcome::Failed => Outcome::Failed,
    };
    let issue = (result == Outcome::Failed).then(||
        d.error.as_deref().and_then(StorageIssue::from_receipt)).flatten();
    // The download row is still historical while a separate local move,
    // backup or restore owns this AppId. Do not relabel it as that worker or
    // route a stale Retry CTA into its progress/confirmation UI.
    let manage = result == Outcome::Failed && issue.is_none()
        && !super::super::manage::local_storage_worker_active(state, id)
        && state.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|app| !app.is_dlc())
        && !super::is_soundtrack_app(state, &f.app.local, id);
    let (icon, label) = match result {
        Outcome::Completed => (icons::CHECK, t!("Completed")),
        Outcome::Canceled => (icons::X, t!("Download canceled.")),
        Outcome::Failed if manage => (icons::WARNING, t!("Manage")),
        Outcome::Failed => (icons::WARNING, t!("Failed")),
    };
    let steam_skin = super::is_steam_skin(ui.ctx());
    let vs = if steam_skin { super::steam_views_scale(bp, ui, f) } else { f.s };
    let pad = if steam_skin { (24.0 * vs).min(f.view.width() * 0.12) } else { f.pad };
    let left = f.view.left() + pad;
    let width = (f.view.width() - 2.0 * pad).max(1.0);
    let key = result_task_key(result_focus_key(state.steam_id,state.launch_epoch,id,result,manage),
        receipt, issue, d);
    let contact=result_contact_key(key,bp.page_focus_epoch);
    let controller = bp.focus.controller_press_on(key);
    let fresh = fresh_transfer_press(bp, ui);
    let activated = if steam_skin {
        use super::super::steam_skin_views as ssv;
        let row_h = (ssv::DOWNLOADS_ROW_HEIGHT_CSS * vs).max(min_row_height(vs));
        let rect = egui::Rect::from_min_size(pos2(left, *y), egui::vec2(width, row_h));
        let rl = ssv::layout_download_queue_row(rect, vs);
        let hit = super::downloads_focus_item(&mut bp.focus, ui, key, rect, ui.clip_rect(), &name);
        let p = ui.painter().clone();
        let row_bg = if hit.focused { ssv::STEAM_SURFACE_HOVER } else { ssv::STEAM_SURFACE_ELEVATED };
        p.rect_filled(rect, egui::CornerRadius::ZERO, row_bg);
        p.rect_filled(rl.art_rect, egui::CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
        if !w::paint_cover(ui, rl.art_rect, &model::art::header(id), egui::CornerRadius::ZERO) {
            paint::skeleton(ui, &f.t, rl.art_rect, egui::CornerRadius::ZERO);
        }
        let title_y = rect.center().y - 12.0 * vs;
        paint::line(
            &p,
            pos2(rl.text_rect.left(), title_y),
            egui::Align2::LEFT_CENTER,
            &name,
            w::font(18.0 * vs),
            ssv::STEAM_TEXT_PRIMARY,
            rl.text_rect.width(),
        );
        let size_str = if d.downloaded > 0 { ui::bytes(d.downloaded) } else { String::new() };
        let meta = ssv::format_download_meta(&[label, &size_str]);
        let meta_ink = if result == Outcome::Failed { SpPalette::AMBER } else { ssv::STEAM_TEXT_MUTED };
        paint::line(
            &p,
            pos2(rl.text_rect.left(), title_y + 22.0 * vs),
            egui::Align2::LEFT_CENTER,
            &meta,
            w::font_bold(11.5 * vs),
            meta_ink,
            rl.text_rect.width(),
        );
        let act_r = paint::radius(2.0 * vs);
        let (abg, aink) = if hit.focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (SpPalette::GREYNEUTRAL_8, SpPalette::HIGH_EMPHASIS)
        };
        p.rect_filled(rl.action_rect, act_r, abg);
        p.text(rl.action_rect.center(), egui::Align2::CENTER_CENTER, icon, w::font(16.0 * vs), aink);
        if hit.focused {
            bp.focus.hide_ring();
            p.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new((2.0 * vs).max(1.5), SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside,
            );
        }
        *y = rect.bottom() + 6.0 * vs;
        terminal_result_input(ui,contact,rect,f.view,
            bp.focus.moved || f.stick_scroll != 0.0 || !available(bp,ui,f),controller,fresh,&hit)
    } else {
        let row_h = min_row_height(f.s);
        let rect = egui::Rect::from_min_size(pos2(left, *y), egui::vec2(width, row_h));
        super::super::qa_state::record_focus_label(key, rect, &name);
        let hit = super::compact_row(bp, ui, f, key, rect, icon, &name, label);
        let activated = terminal_result_input(ui,contact,rect,f.view,
            bp.focus.moved || f.stick_scroll != 0.0 || !available(bp,ui,f),controller,fresh,&hit);
        *y = rect.bottom() + 10.0 * f.s;
        activated
    };
    if activated {
        // Management already checks ownership, installed copy, connectivity
        // and cooldown. Opening the result never sends an install command.
        if manage {
            bp.open(Page::GameManage(id), f.now);
        } else {
            super::open_game(bp, f, id);
        }
    }
    if result == Outcome::Failed {
        let reason = if d.error.as_deref().is_some_and(crate::builtin::downloads::cancelled_result) {
            t!("The last download did not finish.").to_owned()
        } else { failed_detail(d) };
        let warn_col = if steam_skin { SpPalette::AMBER } else { f.t.away };
        let text_rect = paint::wrapped(
            ui.painter(),
            pos2(left + 20.0 * vs, *y),
            &reason,
            w::font(if steam_skin { 14.0 * vs } else { 20.0 * vs }),
            warn_col,
            (width - 36.0 * vs).max(1.0),
            usize::MAX,
        );
        if steam_skin {
            let panel = egui::Rect::from_min_max(
                pos2(left, text_rect.top() - 4.0 * vs),
                pos2(left + width, text_rect.bottom() + 4.0 * vs),
            );
            ui.painter().rect_stroke(
                panel,
                paint::radius(4.0 * vs),
                egui::Stroke::new(1.0, super::super::steam_skin_views::STEAM_BORDER_SUBTLE),
                egui::StrokeKind::Inside,
            );
        }
        let accent = egui::Rect::from_min_max(
            pos2(left + 8.0 * vs, text_rect.top() + 2.0 * vs),
            pos2(left + 11.0 * vs, text_rect.bottom() - 2.0 * vs),
        );
        ui.painter().rect_filled(accent, paint::radius(1.5 * vs), warn_col);
        *y = text_rect.bottom() + 18.0 * vs;
    }
}

} // native cancellation and result receipt paths

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_transfer_selection_follows_one_app_not_its_ordinal_or_prior_role() {
        use TransferPlace::*;
        let row = |app, key, place| TransferRow {app, key: Id::new(key), place};
        let q = row(17,1,Pending);
        let head = row(17,1,PendingHero); // same logical key, opposite geometry
        let running = row(17,2,Worker);
        let replacement = row(17,3,Worker);
        let completed = row(17,4,History);
        let other = row(24,5,Worker);
        let moved = |from, candidates: &[TransferRow]| transfer_successor(from,candidates.iter().copied());
        assert_eq!(moved(q,&[head]),Some(head));
        assert_eq!(moved(head,&[other,q]),Some(q));
        assert_eq!(moved(q,&[other,running]),Some(running));
        assert_eq!(moved(running,&[running]),Some(running)); // pause/resume keeps the worker
        assert_eq!(moved(running,&[other,q]),Some(q));
        assert_eq!(moved(running,&[other,completed]),Some(completed));
        assert_eq!(moved(q,&[other,completed]),Some(completed)); // batched publications
        assert_eq!(moved(running,&[replacement]),None); // AppID reused by a different job
        assert_eq!(moved(q,&[other]),None);
        assert_eq!(moved(q,&[running,completed]),None);
        assert_eq!(moved(q,&[row(17,6,Other)]),None);
        assert_eq!(moved(completed,&[replacement]),None);
    }

    #[test]
    fn w53_m45e_selection_does_not_adopt_the_takeover_worker_or_new_update() {
        use TransferPlace::*;
        let row = |app, key, place| TransferRow { app, key: Id::unique(key), place };
        let original = row(17, "original", Worker);
        let takeover = row(24, "next", Worker);
        let queued = row(17, "resumed-queue", Pending);
        let completed = row(17, "completed", History);
        let update = row(17, "new-update", Other);
        let replacement = row(17, "new-worker", Worker);

        let gap = [takeover, update];
        assert_eq!(transfer_successor(original, gap.into_iter()), None);
        assert!(transfer_waits_for_publication(original, gap.into_iter(), false, Some(24)));
        assert!(!transfer_waits_for_publication(original, gap.into_iter(), false, Some(17)));
        assert!(!transfer_waits_for_publication(original, gap.into_iter(), false, None));

        let resumed = [takeover, update, queued];
        assert_eq!(transfer_successor(original, resumed.into_iter()), Some(queued));
        assert!(!transfer_waits_for_publication(original, resumed.into_iter(), false, Some(24)));

        let finished = [takeover, update, completed];
        assert_eq!(transfer_successor(original, finished.into_iter()), Some(completed));
        assert_eq!(transfer_successor(completed, finished.into_iter()), Some(completed));
        assert_eq!(transfer_successor(completed, [replacement, update].into_iter()), None);
        assert_eq!(transfer_successor(original, [queued, completed, update].into_iter()), None);
    }

    #[test]
    fn w52_transfer_reservation_needs_same_visit_selection_and_adjacent_paint() {
        let scope = Id::new("owner-login-visit");
        let row = TransferRow { app: 17, key: Id::new("queue-17"), place: TransferPlace::Pending };
        let neutral = Id::new("published-soon");
        let ticket = TransferSelection { scope, frame: 8, row, waiting_since: None, band: None, deferred_reveal: false };
        assert!(selection_continues(ticket,scope,9,Some(row.key),neutral,false));
        assert!(!selection_continues(ticket,scope,10,Some(row.key),neutral,false));
        assert!(!selection_continues(ticket,Id::new("new-login"),9,Some(row.key),neutral,false));
        assert!(!selection_continues(ticket,scope,9,Some(row.key),neutral,true));
        assert!(!selection_continues(ticket,scope,9,Some(Id::new("changed-game")),neutral,false));
        let waiting = TransferSelection { waiting_since: Some(10.0), ..ticket };
        assert!(selection_continues(waiting,scope,9,Some(neutral),neutral,false));
        assert!(!selection_continues(waiting,scope,9,Some(row.key),neutral,false));
    }

    #[test]
    fn w52_same_key_queue_reorder_reveals_the_new_content_band_after_contact() {
        let scope = Id::new("owner-login-visit");
        let row = TransferRow { app: 17, key: Id::new("queue-17"), place: TransferPlace::Pending };
        let other = TransferRow { app: 99, key: Id::new("queue-99"), place: TransferPlace::Pending };
        let bounds = |y, height| egui::Rect::from_min_size(egui::pos2(0.0, y), egui::vec2(20.0, height));
        let old_band = TransferBand::from_paint(bounds(186.0, 80.0), -14.0);
        let old = TransferSelection { scope, frame: 8, row, waiting_since: None,
            band: old_band, deferred_reveal: false };
        let neutral = Id::new("during-publication");
        // Camera movement alone changes screen coordinates, not content.
        let scrolled = TransferBand::from_paint(bounds(146.0, 80.0), -54.0);
        assert_eq!(old_band, scrolled);
        assert!(!transfer_reveal_pending(old, scrolled, false));

        // Queue B swaps ahead of A. A's stable key and role do not change.
        assert_eq!(transfer_successor(row, [other, row].into_iter()), Some(row));
        assert_eq!(transfer_successor(row, [other].into_iter()), None);
        assert_eq!(transfer_successor(row, [row, other, row].into_iter()), None);
        let reordered = TransferBand::from_paint(bounds(668.0, 80.0), -54.0);
        assert!(selection_continues(old, scope, 9, Some(row.key), neutral, false));
        assert!(transfer_reveal_pending(old, reordered, false));
        assert!(reordered.unwrap().outside(54.0, 480.0));

        // Publication races with touch release. Save focus by identity and
        // defer until the next quiet paint, unless the user navigates away.
        let held = TransferSelection { frame: 9, band: reordered, deferred_reveal: true, ..old };
        assert!(selection_continues(held, scope, 10, Some(row.key), neutral, false));
        assert!(transfer_reveal_pending(held, reordered, false));
        assert!(!selection_continues(held, scope, 10, Some(other.key), neutral, false));
        assert!(!selection_continues(held, scope, 10, Some(row.key), neutral, true));

        // A large row is revealable by aligning its top, not by chasing its
        // permanently clipped bottom. Empty/invalid geometry has no band.
        let big = TransferBand::from_paint(bounds(14.0, 700.0), -54.0).unwrap();
        assert!(!big.outside(68.0, 480.0));
        assert!(big.outside(80.0, 480.0));
        assert_eq!(TransferBand::from_paint(bounds(14.0, 0.0), -54.0), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn w53_dl_order_real_page_retains_original_across_publication_contact() {
        use super::super::{
            Command, Re5DownloadActionContact, Re5DownloadUpdate, Tab, reset_screen_replay_state, steam_downloads,
            with_screen_fixture, with_screen_replay_app,
        };
        use crate::bigpicture::{
            steam_skin_switch::{ActiveSkin, publish_active_skin},
            system::accessibility::AccessibilityConfig,
        };
        use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
        use model::{DownloadPhase, DownloadStatus};

        // Match the existing screen replay isolation. The application constructor
        // gets a disposable preview profile; only a fake client receives commands.
        const CHILD: &str = "AURORA_M43B_DL_ORDER_FIXTURE_CHILD";
        const OK: &str = "M43B_DL_ORDER_FIXTURE_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_dl_order_real_page_retains_original_across_publication_contact");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"]
            {
                child.env(key, home.path());
            }
            let output = child.output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains(OK),
                "{output:?}");
            return;
        }

        let profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        with_screen_replay_app(Context::default(), |app| {
            assert!(app.demo);
            let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            let owner = 76561197960349943_u64;
            reset_screen_replay_state(app);
            app.state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
            app.state.apply(&client::Event::LaunchEpoch { owner, epoch: 4 });
            app.state.apply(&client::Event::Link(client::Link::Online));
            app.local.steam_root = profile.path().to_path_buf();
            app.registry = extensions::Registry::default();
            app.prefs = crate::app::Prefs::default();
            app.demo = false;

            let app_id = 17_u32;
            let active = |app_id, paused| DownloadStatus {
                app_id, paused, phase: DownloadPhase::Downloading,
                downloaded: 32, download_total: 256, ..Default::default()
            };
            let original = active(app_id, false);
            let paused = active(app_id, true);
            let done = DownloadStatus { phase: DownloadPhase::Done, ..original.clone() };
            let others = [active(98, false), active(99, false)];
            let queue: Vec<AppId> = (40..52).collect();
            let reversed: Vec<AppId> = queue.iter().rev().copied().collect();
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            publish_active_skin(&ctx, ActiveSkin::SteamGameMode);
            ui::install_fonts_with(&ctx, false);
            let mut textures = crate::test_textures::FrameTextures::default();
            with_screen_fixture(BigPicture::default, |bp| {
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.tab = Tab::Downloads;
                bp.stack.clear();
                bp.settings.set_accessibility_for_test(AccessibilityConfig {
                    ui_text_scale_pct: 150, ..Default::default()
                });
                let hero = Id::unique(("bp-re5-dl-hero", owner, app_id));
                let history = Id::unique(("bp-re5-dl-result", owner, app_id, None::<(Id, usize, bool)>));
                bp.focus.current = Some(hero);
                let fallback = pending_row_key(owner, queue[0]);
                let view = Rect::from_min_size(Pos2::ZERO, vec2(1220.0, 648.0));
                let mut render = |bp: &mut BigPicture, running: &[DownloadStatus], queued: &[AppId],
                                  done: &[DownloadStatus], updates: &[Re5DownloadUpdate],
                                  events: Vec<Event>, press: bool| {
                    app.state.downloads = running.iter().chain(done).map(|v| (v.app_id, v.clone())).collect();
                    app.state.download_queue = queued.to_vec();
                    let mut actions = Vec::new();
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 30.0;
                    let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), time: Some(now),
                        events, focused: true, ..Default::default() }, |ui| {
                        ui.set_clip_rect(view);
                        bp.preferred = None;
                        bp.focus.begin(ui, None, press);
                        bp.recording_fresh_a = press;
                        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s: 1.5, view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        steam_downloads(bp, ui, &mut f, 0.0, running, queued, updates, done, (None, vec![]));
                        bp.focus.end(&bp.preferred.into_iter().collect::<Vec<_>>(), fallback);
                    });
                    textures.finish(&mut out);
                    assert!(actions.is_empty());
                };
                render(bp, &[original.clone()], &queue, &[], &[], vec![], false);
                render(bp, &[original], &queue, &[], &[], vec![], true);
                assert!(matches!(commands.try_recv(), Ok(Command::PauseDownload { app_id: 17 })));
                render(bp, &[paused.clone()], &queue, &[], &[], vec![], false);
                render(bp, &[paused.clone()], &queue, &[], &[], vec![], true);
                assert!(matches!(commands.try_recv(), Ok(Command::ResumeDownload { app_id: 17 })));

                // Seed an actual rendered action plate, not an arbitrary row body.
                render(bp, &[paused.clone()], &queue, &[], &[], vec![], false);
                let contact = Id::unique(("bp-download-contact", ctx.viewport_id(), hero));
                let p = ctx.data(|d| d.get_temp::<Re5DownloadActionContact>(contact)).unwrap().stamp.rect.center();
                let pointer = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary,
                    pressed, modifiers: Modifiers::NONE };
                render(bp, &[paused], &queue, &[], &[], vec![Event::PointerMoved(p), pointer(true)], false);
                assert!(ctx.data(|d| d.get_temp::<Re5DownloadActionContact>(contact))
                    .is_some_and(|proof| proof.down.is_some()));
                render(bp, &others, &reversed, &[], &[], vec![], false);
                let slot = Id::unique(("bp-download-browse-selection", ctx.viewport_id()));
                let waiting = ctx.data(|d| d.get_temp::<TransferSelection>(slot)).unwrap();
                assert_eq!(waiting.row.app, app_id);
                assert!(waiting.waiting_since.is_some());
                assert_eq!(bp.scroller("page").target, 0.0);

                // A definite successor can paint before the previous app's completion.
                // A new update can also coexist with that app's retained history.
                let updates = [(app_id, "New release".to_owned(), 512, "fixture/game".into(), true)];
                render(bp, &others[..1], &reversed, &[], &updates, vec![], false);
                let gap = ctx.data(|d| d.get_temp::<TransferSelection>(slot)).unwrap();
                assert_eq!(gap.waiting_since, waiting.waiting_since);
                assert_eq!(bp.focus.current, Some(slot.with(("unpublished", gap.scope, app_id))));

                render(bp, &others[..1], &reversed, &[done.clone()], &updates, vec![pointer(false)], false);
                assert_eq!(bp.focus.current, Some(history));
                assert_eq!(bp.scroller("page").target, 0.0, "old up may not scroll");
                render(bp, &others[..1], &reversed, &[done], &updates, vec![], false);
                assert!(bp.scroller("page").target > 0.0, "next quiet paint reveals the original row");
                assert!(commands.try_recv().is_err());
                assert_eq!(app.state.download_queue, reversed);
                assert_eq!(app.state.downloads.len(), 2, "old up cannot clear completion");
            });
        });
        println!("{OK}");
    }

    #[test]
    fn w52_only_new_input_on_the_current_transfer_can_activate() {
        assert!(transfer_activation(true,true,true,false,true,false));
        assert!(!transfer_activation(true,true,false,false,true,false)); // repeat or queued hint
        assert!(!transfer_activation(false,true,true,false,true,false)); // action changed
        assert!(!transfer_activation(true,true,true,true,true,false)); // mixed input
        assert!(!transfer_activation(true,false,true,false,true,false));
        assert!(transfer_activation(true,false,false,true,true,true)); // proved contact
        assert!(!transfer_activation(true,false,false,true,true,false)); // stale release
    }

    #[test]
    fn w52_pending_body_contact_retires_across_promotion_pause_and_reorder() {
        use super::super::{Re5DownloadAction, Re5DownloadActionContact, Re5DownloadActionStamp};
        let rect = egui::Rect::from_min_max(egui::pos2(1.0,1.0),egui::pos2(41.0,41.0));
        let stamp = Re5DownloadActionStamp {scope:Id::new("visit/queue-7"),row:Id::new("pending app"),
            app:Some(17),primary:None,options:Vec::new(),rect,clip:rect};
        let old = Re5DownloadActionContact {stamp:stamp.clone(),frame:5,down:None};
        assert!(old.continues(&stamp,6));
        let mut changed=stamp.clone();
        changed.scope=Id::new("visit/queue-8");
        assert!(!old.continues(&changed,6)); // release after reorder
        changed=stamp.clone(); changed.rect=rect.shrink(3.0);
        assert!(!old.continues(&changed,6)); // pending list -> same pending Hero ID
        changed=stamp.clone(); changed.app=Some(19);
        assert!(!old.continues(&changed,6)); // replacement in same slot
        changed=stamp.clone(); changed.primary=Some((Re5DownloadAction::Pause(17),String::new()));
        assert!(!old.continues(&changed,6));
        let paused=Re5DownloadActionStamp { primary:Some((Re5DownloadAction::Resume(17),String::new())), ..changed.clone() };
        let active=Re5DownloadActionContact {stamp:changed,frame:9,down:None};
        assert!(!active.continues(&paused,10)); // same job, opposite direction
        assert!(!old.continues(&stamp,7)); // missing paint
    }


    #[test]
    fn w53_queue_empty_repopulation_never_adopts_old_ordinal_or_action() {
        use TransferPlace::*;
        let a = TransferRow { app:17, key:Id::new("a-worker-1"), place:Worker };
        let b = TransferRow { app:24, key:Id::new("b-worker-2"), place:Worker };
        let pending = TransferRow { app:17, key:Id::new("a-pending"), place:Pending };
        let failed = TransferRow { app:17, key:Id::new("a-failed"), place:History };
        let scope = Id::new("visit");
        let neutral = Id::new("neutral");
        let saved = TransferSelection { scope, frame:7, row:a, waiting_since:None,
            band:None,deferred_reveal:false };
        assert_eq!(transfer_successor(a, [].into_iter()), None);
        assert_eq!(transfer_successor(a, [b].into_iter()), None);
        assert!(!selection_continues(saved,scope,9,Some(b.key),neutral,false));
        assert!(!transfer_activation(false,true,false,false,true,false));
        assert!(!transfer_activation(false,false,false,true,true,false));
        assert_eq!(transfer_successor(a,[b,pending].into_iter()),Some(pending));
        assert_eq!(transfer_successor(a,[failed,b].into_iter()),Some(failed));
        assert_eq!(transfer_successor(a,[pending,failed,b].into_iter()),None);
        assert_eq!(transfer_successor(failed,[b,pending].into_iter()),None);
        assert!(transfer_activation(true,true,true,false,true,false));
    }

    #[test]
    fn w52_touch_down_before_queue_change_cannot_release_a_new_action() {
        use super::super::{Re5DownloadActionContact, Re5DownloadActionStamp};
        use crate::bigpicture::recording_contact_edges;
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let rect = egui::Rect::from_min_max(egui::pos2(0.0,0.0),egui::pos2(48.0,48.0));
        let event = |phase| Event::Touch { device_id:TouchDeviceId(1), id:TouchId(7), phase,
            pos:rect.center(), force:None };
        let stamp = Re5DownloadActionStamp {scope:Id::new("queue A,B"),row:Id::new("B"),
            app:Some(2),primary:None,options:Vec::new(),rect,clip:rect};
        let (down, immediate) = recording_contact_edges(&[event(TouchPhase::Start)],rect,None,true);
        assert!(down.is_some() && !immediate);
        let prior = Re5DownloadActionContact {stamp:stamp.clone(),frame:10,down};
        let release = |next: &Re5DownloadActionStamp| {
            let same = prior.continues(next,11);
            recording_contact_edges(&[event(TouchPhase::End)],next.rect,prior.down.filter(|_| same),same).1
        };
        assert!(release(&stamp));
        let moved = Re5DownloadActionStamp {scope:Id::new("queue B,A"),..stamp.clone()};
        assert!(!release(&moved));
        let replacement = Re5DownloadActionStamp {app:Some(3),..stamp};
        assert!(!release(&replacement));
    }

    #[test]
    fn update_heading_and_first_button_fit_above_and_below_the_clip() {
        use super::super::{DOWNLOADS_INSET, heading_text_top, update_section_target};

        for (height, s) in [(1080.0, 0.5), (1080.0, 1.0), (1080.0, 1.5), (720.0, 0.75), (900.0, 2.0)] {
            let clip_top = 98.0 * s;
            let visible_height = height - clip_top - 70.0 * s;
            // Plain page and page with a preceding throughput graph.
            for lead in [DOWNLOADS_INSET * s, 400.0 * s] {
                let section_top = lead + DOWNLOADS_INSET * s;
                let mut cursor = section_top;
                let heading = heading_text_top(&mut cursor, s);
                assert_eq!(heading, section_top + 4.0 * s);
                assert_eq!(cursor, section_top + 58.0 * s);
                // Update all, a lone game's button, first game after Update all.
                for offset in [0.0, 18.0, 106.0] {
                    let button_bottom = cursor + (offset + 72.0) * s;
                    for initial in [0.0, heading, heading + 900.0] {
                        let scroll = update_section_target(initial, heading, button_bottom, visible_height, s);
                        let title_screen_top = clip_top + heading - scroll;
                        assert!(title_screen_top >= clip_top + 4.0);
                        assert!(clip_top + button_bottom - scroll <= clip_top + visible_height);
                    }
                }
            }
        }
    }

    #[test]
    fn update_heading_reveal_does_not_move_an_already_visible_or_unfittable_group() {
        use super::super::update_section_target;
        assert_eq!(update_section_target(200.0, 300.0, 510.0, 400.0, 1.0), 200.0);
        assert_eq!(update_section_target(480.0, 300.0, 510.0, 120.0, 1.0), 480.0);
    }

    native_download_items! {
    use model::DownloadPhase as Phase;

    fn active_review_fixture() -> Review {
        Review {
            owner: 7,
            login_epoch: 3,
            id: 42,
            target: Target::Active { job: 12, paused: false },
            held_pause: None,
            online: true,
            stamp: None,
            expired: false,
        }
    }

    #[test]
    fn m56c_cancel_review_uses_only_consistent_axis_amounts_across_pause_and_promotion() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer, NativeTransferResult};

        let mut old = active_review_fixture();
        let mut raw = DownloadStatus {
            app_id: old.id, phase: Phase::Downloading, downloaded: 101, download_total: 100,
            disk_done: 19, disk_total: 50, speed: 2048, disk_speed: 256,
            ..Default::default()
        };
        let frame_for = |review: Review, status: &DownloadStatus, online: bool| {
            let Target::Active { job, .. } = review.target else { unreachable!() };
            let live = NativeTransfer {
                owner: review.owner, login_epoch: review.login_epoch, app: status.app_id, job,
                metrics: client::download::transfer_readback(status, online, review.held_pause),
                cancellable: true, pausable: true, resumable: status.paused,
            };
            NativeQueueFrame { worker: Some((live.app, live.job)), current: Some(live),
                upcoming: vec![17, 91], queue_published: true, catalog_ready: true, last_result: None }
        };
        let view = |review, frame: &NativeQueueFrame, d: &DownloadStatus, state| {
            current_review_metrics(d.app_id, active_review_sample(review, Some(frame)).unwrap(),
                Some(d), state, Some("fixture-wire"), Some("fixture-disk"))
        };
        let active = frame_for(old, &raw, true);
        let malformed = view(old, &active, &raw, QueueVisualState::Active);
        assert!(!malformed.known_total && malformed.bytes_line.is_empty());
        assert!(malformed.rate_eta_line.contains("fixture-wire")); // fresh rates are separate evidence
        assert!(malformed.rate_eta_line.contains("fixture-disk"));

        // A genuine zero-denominator wire observation is not a torn total.
        raw.download_total = 0;
        let unknown = view(old, &frame_for(old, &raw, true), &raw, QueueVisualState::Active);
        assert_eq!(unknown.bytes_line, format!("{} {}", t!("Network"), ui::bytes(101)));
        assert!(unknown.rate_eta_line.contains("fixture-wire"));

        let mut disk_only = raw.clone();
        disk_only.downloaded = 0;
        disk_only.speed = 0;
        disk_only.disk_done = 51;
        let malformed_disk = view(old, &frame_for(old, &disk_only, true), &disk_only, QueueVisualState::Active);
        assert!(malformed_disk.bytes_line.is_empty() && !malformed_disk.known_total);
        assert!(malformed_disk.rate_eta_line.contains("fixture-disk"));
        disk_only.disk_total = 0;
        let unknown_disk = view(old, &frame_for(old, &disk_only, true), &disk_only, QueueVisualState::Active);
        assert_eq!(unknown_disk.bytes_line, format!("{} {}", t!("Disk"), ui::bytes(51)));

        // After link loss the old contact is dead. A new explicitly paused
        // review may still inspect only the independently valid disk axis.
        old.observe(&client::Event::Link(client::Link::Offline));
        old.send(None, |_| panic!("old reviewed operation must not dispatch"));
        raw.paused = true;
        raw.download_total = 100;
        let paused = Review { expired: false, online: false, target: Target::Active { job: 12, paused: true }, ..old };
        let frame = frame_for(paused, &raw, false);
        let cached = view(paused, &frame, &raw, QueueVisualState::Paused);
        assert!(cached.known_total && cached.bytes_line.starts_with(t!("Disk")));
        assert!(cached.bytes_line.contains("38%") && cached.rate_eta_line.is_empty());

        let mut completed = paused;
        completed.observe(&client::Event::DownloadFinished { app_id: raw.app_id, notice: None,
            result: Ok("synthetic-success".into()) });
        let result = NativeTransferResult { owner: old.owner, login_epoch: old.login_epoch,
            app: raw.app_id, job: 12, outcome: NativeTransferOutcome::Completed };
        let next = NativeQueueFrame { worker: None, current: None, upcoming: vec![91, 17],
            last_result: Some(result), ..frame };
        assert!(!review_evidence(completed, Some(&next)).0);
        completed.send(None, |_| panic!("terminal work must not dispatch cancellation"));
        assert!(!published_pending_target(&next, raw.app_id));
        assert_eq!(published_cancel_neighbors(&next, &[91, 17], 91).as_deref(), Some(&[17][..]));
    }

    #[test]
    fn w53_detail_pause_cancel_and_new_head_do_not_inherit_a_held_confirm() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer, NativeTransferOutcome, NativeTransferResult};
        use egui::{Context, Event, Key, Modifiers, RawInput};

        let old = active_review_fixture();
        let paused = Review {
            target: Target::Active { job: 12, paused: true },
            held_pause: Some(TransferPause::Unspecified),
            ..old
        };
        let next = Review { id: 91, target: Target::Active { job: 13, paused: false }, ..old };
        let publish = |app, job, done, speed, paused| NativeTransfer {
            owner: old.owner, login_epoch: old.login_epoch, app, job,
            metrics: client::download::transfer_readback(&DownloadStatus {
                app_id: app, paused, phase: Phase::Downloading, downloaded: done,
                download_total: 400, speed, ..Default::default()
            }, true, None),
            cancellable: true, pausable: !paused, resumable: paused,
        };
        let a = publish(old.id, 12, 200, 20, false);
        let a_paused = publish(old.id, 12, 200, 20, true);
        let b = publish(next.id, 13, 40, 40, false);
        let frame = |worker, current, upcoming, last_result| NativeQueueFrame {
            worker, current, upcoming, last_result, queue_published: true, catalog_ready: true,
        };
        let first = frame(Some((a.app, a.job)), Some(a), vec![b.app], None);
        let held = frame(Some((a.app, a.job)), Some(a_paused), vec![b.app], None);
        let finished = NativeTransferResult {
            owner: a.owner, login_epoch: a.login_epoch, app: a.app, job: a.job,
            outcome: NativeTransferOutcome::Cancelled,
        };
        let pending = frame(None, None, vec![b.app], Some(finished));
        let replacement = frame(Some((b.app, b.job)), Some(b), vec![], Some(finished));

        let rates = Some((a.metrics.network_bps, a.metrics.disk_bps));
        let (live, drawn) = qualify_top_rates(active_review_sample(old, Some(&first)).unwrap(), rates);
        assert_eq!((live.network.done, drawn, live.eta_seconds), (200, rates, Some(10)));
        assert!(active_review_sample(old, Some(&held)).is_none());
        let (held_sample, drawn) = qualify_top_rates(active_review_sample(paused, Some(&held)).unwrap(), rates);
        assert_eq!(held_sample.phase, TransferActivity::Paused(TransferPause::Unspecified));
        assert_eq!((held_sample.network.done, drawn, held_sample.eta_seconds), (200, None, None));
        for after_cancel in [&pending, &replacement] {
            assert!(active_review_sample(old, Some(after_cancel)).is_none());
            assert!(active_review_sample(paused, Some(after_cancel)).is_none());
        }
        assert!(active_review_sample(next, Some(&pending)).is_none());
        let b_sample = active_review_sample(next, Some(&replacement)).unwrap();
        let (sample_without_rates, drawn) = qualify_top_rates(b_sample, rates);
        assert_eq!((sample_without_rates.network.done, drawn, sample_without_rates.eta_seconds), (40, None, None));
        let b_rates = Some((b.metrics.network_bps, b.metrics.disk_bps));
        let (sample, drawn) = qualify_top_rates(b_sample, b_rates);
        assert_eq!((sample.network.done, drawn, sample.eta_seconds), (40, b_rates, Some(9)));

        let row = |app, job, place| TransferRow { app, key: Id::unique((app, job)), place };
        let focused_a = row(a.app, a.job, TransferPlace::Worker);
        let head_b = row(b.app, 0, TransferPlace::PendingHero);
        let focused_b = row(b.app, b.job, TransferPlace::Worker);
        let cancelled_a = row(a.app, a.job + 1, TransferPlace::History);
        assert_eq!(transfer_successor(focused_a, [head_b].into_iter()), None);
        assert_eq!(transfer_successor(focused_a, [focused_b, cancelled_a].into_iter()), Some(cancelled_a));

        let ctx = Context::default();
        let mut bp = BigPicture::default();
        let enter = |pressed| Event::Key {
            key: Key::Enter, physical_key: Some(Key::Enter), pressed, repeat: false,
            modifiers: Modifiers::NONE,
        };
        let mut replay = |candidate, stable, edge: Option<bool>| {
            // A key-down repeated without an intervening key-up is marked repeat
            // by egui. Feed even a competing fresh-controller candidate to prove
            // the real boundary rejects it when the new action is already stable.
            bp.recording_fresh_a = candidate;
            let mut allowed = false;
            let mut out = ctx.run_ui(RawInput {
                focused: true, events: edge.into_iter().map(enter).collect(), ..Default::default()
            }, |ui| {
                let fresh = fresh_transfer_press(&bp, ui);
                allowed = transfer_activation(stable, true, fresh, false, true, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            allowed
        };
        assert!(replay(true, true, Some(true)), "fresh confirm can pause A");
        assert!(!replay(false, true, None), "held A cannot resume the newly paused control");
        assert!(!replay(false, false, None), "no primary action in the cancellation gap");
        assert!(!replay(false, false, None), "first paint of B is not settled");
        assert!(!replay(true, true, Some(true)), "repeat cannot activate a settled B");
        assert!(!replay(false, true, Some(false)), "release does not activate B");
        assert!(replay(true, true, Some(true)), "only a new press can activate the settled B");
    }

    #[test]
    fn w43_review_focus_uses_only_published_pending_neighbors_after_promotion() {
        use crate::builtin::downloads::NativeQueueFrame;
        let mut frame = NativeQueueFrame {
            worker: Some((42, 12)), current: None, upcoming: vec![17, 25, 99],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        assert_eq!(published_cancel_neighbors(&frame, &frame.upcoming, 17).as_deref(), Some(&[25,99][..]));
        frame.worker = Some((25, 13)); // 25 became the active hero; not a pending focus key
        frame.upcoming = vec![17, 99];
        assert_eq!(published_cancel_neighbors(&frame, &[17,25,99], 17).as_deref(), Some(&[99][..]));
        frame.worker = Some((17, 14)); // the reviewed pending job itself was promoted
        frame.upcoming = vec![99];
        assert!(published_cancel_neighbors(&frame, &[17,99], 17).is_none());
        frame.upcoming = vec![17, 99]; // stale raw order, not an admitted publication
        frame.queue_published = false;
        assert!(published_cancel_neighbors(&frame, &frame.upcoming, 17).is_none());
    }

    #[test]
    fn w52_cancel_return_requires_actual_new_queue_absence_and_same_pending_neighbor() {
        use crate::builtin::downloads::NativeQueueFrame;
        use CancelFocusResult::*;
        let expected=Target::Queued{revision:91};
        let ticket=CancelFocus{owner:7,login:3,original:17,expected,neighbors:vec![25].into(),
            page_epoch:2,armed_at:1.,online:true,modal_paint:None};
        let result = |current, raw: &[AppId], held, frame: Option<&NativeQueueFrame>| {
            cancel_focus_result(&ticket, current, raw, held, frame, |_| true)
        };
        let before=NativeQueueFrame{worker:Some((42,12)),current:None,upcoming:vec![17,25,99],
            queue_published:true,catalog_ready:true,last_result:None};
        assert_eq!(result(Some(expected),&[17,25,99],false,Some(&before)),Wait);
        let next=Some(Target::Queued{revision:92});
        assert_eq!(result(next,&[17,25,99],false,Some(&before)),Retire);
        let after=NativeQueueFrame{upcoming:vec![99,25],..before.clone()};
        assert_eq!(result(Some(expected),&[99,25],false,Some(&after)),Wait);
        assert_eq!(result(next,&[17,99,25],false,Some(&after)),Retire);
        assert_eq!(result(next,&[99,25],false,Some(&after)),Focus(25));
        assert_eq!(result(next,&[99,25],true,Some(&after)),Retire);
        let promoted=NativeQueueFrame{worker:Some((17,13)),..after.clone()};
        assert_eq!(result(next,&[99,25],false,Some(&promoted)),Retire);
        let ambiguous=NativeQueueFrame{upcoming:vec![25,25,99],..after.clone()};
        assert_eq!(result(next,&[25,25,99],false,Some(&ambiguous)),Retire);
        let unpublished=NativeQueueFrame{queue_published:false,..after};
        assert_eq!(result(next,&[99,25],false,Some(&unpublished)),Wait);
    }

    #[test]
    fn w52_cancel_return_skips_retired_successors_without_adopting_new_queue_rows() {
        use crate::builtin::downloads::NativeQueueFrame;
        use CancelFocusResult::*;
        let opened = NativeQueueFrame { worker: Some((42, 12)), current: None,
            upcoming: vec![11, 17, 25, 32, 99], queue_published: true, catalog_ready: true,
            last_result: None };
        let expected = Target::Queued { revision: 91 };
        let ticket = CancelFocus { owner: 7, login: 3, original: 17, expected,
            neighbors: published_cancel_neighbors(&opened, &opened.upcoming, 17).unwrap(),
            page_epoch: 2, armed_at: 1., online: true, modal_paint: None };
        assert_eq!(&*ticket.neighbors, &[25, 32, 99, 11]);
        let latest = NativeQueueFrame { worker: Some((25, 14)), upcoming: vec![82, 99, 32, 11], ..opened };
        let next = Some(Target::Queued { revision: 92 });
        // A promotion, insertion at the removed row, and reorder in the same
        // published frame cannot replace the frozen following AppId chain.
        assert_eq!(cancel_focus_result(&ticket, next, &[82, 99, 32, 11], false, Some(&latest), |_| true), Focus(32));
        // The provider can deduplicate 32 for display; raw ambiguity wins.
        assert_eq!(cancel_focus_result(&ticket, next, &[82, 99, 32, 11, 32], false, Some(&latest), |_| true), Focus(99));
        assert_eq!(cancel_focus_result(&ticket, next, &[82, 99, 32, 11], false, Some(&latest), |id| id == 11), Focus(11));
        assert_eq!(cancel_focus_result(&ticket, next, &[82, 99, 32, 11], false, Some(&latest), |id| id == 82), Retire);
    }

    #[test]
    fn w53_m42d_cancel_returns_to_a_painted_original_neighbor_at_100_and_150() {
        use crate::bigpicture::focus::{Focus as PageFocus, Place};
        use crate::builtin::downloads::NativeQueueFrame;
        use CancelFocusResult::*;
        let mut review = Review {
            id: 17, target: Target::Queued { revision: 91 }, ..active_review_fixture()
        };
        let before = NativeQueueFrame {
            worker: Some((42, 12)), current: None, upcoming: vec![11, 17, 25, 32],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        let after = NativeQueueFrame {
            // 82 occupies the old slot, and the first original successor has
            // become the worker. The later original pending row is still valid.
            worker: Some((25, 13)), upcoming: vec![82, 32, 11], ..before.clone()
        };
        review.observe(&client::Event::DownloadQueue(after.upcoming.clone()));
        assert!(review.expired);
        review.send(None, |_| panic!("retired modal cannot send a cancel"));
        let opened = Review { expired: false, ..review };
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let view = egui::Rect::from_min_size(pos2(0., 0.), egui::vec2(1200., 850.));
            let raw = || egui::RawInput { screen_rect: Some(view), ..Default::default() };
            let mut painted = false;
            let mut out = ctx.run_ui(raw(), |ui| {
                let card = d01_cancel_modal_rect(view, scale, false);
                if let Some((placement, _, _)) = fitted_cancel_warning(
                    ui.painter(), card, scale, QueueVisualState::Queued, "Remove this item?",
                ) {
                    painted = cancel_buttons_visible(placement.keep, placement.stop, card);
                    if painted {
                        remember_painted_queued_review(ui, 8, 1., opened,
                            published_cancel_neighbors(&before, &before.upcoming, opened.id));
                    }
                }
            });
            textures.finish(&mut out);
            assert!(painted);
            let mut focus = PageFocus::default();
            let mut result = None;
            let mut out = ctx.run_ui(raw(), |ui| {
                focus.begin(ui, None, false);
                let row = egui::Rect::from_min_size(pos2(24., 100.), egui::vec2(300., 56. * scale));
                for (i, &id) in after.upcoming.iter().enumerate() {
                    focus.item(ui, pending_row_key(opened.owner, id),
                        row.translate(egui::vec2(0., 100. * i as f32)), view, Place::Page);
                }
                let key = cancel_focus_key(ui);
                result = ctx.data(|d| d.get_temp::<CancelFocus>(key)).map(|ticket| {
                    let current = Some(Target::Queued { revision: 92 });
                    let empty = NativeQueueFrame { upcoming: Vec::new(), ..after.clone() };
                    (
                        ticket.page_epoch,
                        cancel_focus_result(&ticket, current, &after.upcoming, false, Some(&after),
                            |id| focus.exists(pending_row_key(opened.owner, id))),
                        cancel_focus_result(&ticket, current, &[], false, Some(&empty), |_| true),
                        cancel_focus_result(&ticket, Some(opened.target), &after.upcoming,
                            false, Some(&after), |_| true),
                    )
                });
            });
            textures.finish(&mut out);
            assert_eq!(result, Some((8, Focus(32), Retire, Wait)));
        }
    }

    #[test]
    fn w52_queued_review_requires_a_current_published_pending_target() {
        use crate::builtin::downloads::NativeQueueFrame;
        const REVIEWED: AppId = 17;
        let current = NativeQueueFrame {
            worker: Some((42, 12)), current: None, upcoming: vec![25, REVIEWED, 99],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        let review = Review {
            id: REVIEWED, target: Target::Queued { revision: 91 }, ..active_review_fixture()
        };
        let (admitted, sample) = review_evidence(review, Some(&current));
        assert!(admitted && sample.is_none());
        assert!(!review_evidence(review, None).0);
        assert!(!review_evidence(Review { expired: true, ..review }, Some(&current)).0);
        assert_eq!(published_cancel_neighbors(&current, &current.upcoming, REVIEWED).as_deref(), Some(&[99,25][..]));
        let duplicate_neighbor=NativeQueueFrame{upcoming:vec![25,REVIEWED,99,99],..current.clone()};
        assert_eq!(published_cancel_neighbors(&duplicate_neighbor,&duplicate_neighbor.upcoming,REVIEWED).as_deref(),Some(&[25][..]));
        assert_eq!(published_cancel_neighbors(&current,&[25,REVIEWED,99,99],REVIEWED).as_deref(),Some(&[25][..]));
        assert!(published_cancel_neighbors(&current,&[25,REVIEWED,REVIEWED,99],REVIEWED).is_none());
        assert!(!review_evidence(Review{login_epoch:0,..review},Some(&current)).0);
        let mut dispatched=false;
        Review{login_epoch:0,..review}.send(None,|_|dispatched=true);
        assert!(!dispatched);

        for unavailable in [
            NativeQueueFrame { queue_published: false, ..current.clone() },
            NativeQueueFrame { catalog_ready: false, ..current.clone() },
            NativeQueueFrame { worker: Some((REVIEWED, 13)), ..current.clone() },
            NativeQueueFrame { upcoming: vec![25, 99], ..current.clone() },
            NativeQueueFrame { upcoming: vec![25, REVIEWED, REVIEWED, 99], ..current.clone() },
        ] {
            assert!(!review_evidence(review, Some(&unavailable)).0);
            assert!(published_cancel_neighbors(&unavailable, &unavailable.upcoming, REVIEWED).is_none());
        }
        assert!(!published_pending_target(&current, 0));
    }

    fn reviewed_transfer_metrics(
        sample: TransferReadback, state: QueueVisualState, network_rate: Option<&str>,
    ) -> TransferMetrics {
        reviewed_transfer_metrics_with_units(sample, state, network_rate, None)
    }

    #[test]
    fn w52_download_wave_review_uses_current_units_without_resurrecting_a_rate() {
        let mut raw = DownloadStatus {
            app_id: 42, phase: Phase::Downloading, downloaded: 20, download_total: 1_000_000,
            disk_done: 20, disk_total: 2_000_000, speed: 1_024, disk_speed: 125_000,
            ..Default::default()
        };
        let show = |sample, rates, state, bits| {
            let (sample, drawn) = qualify_top_rates(sample, rates);
            let (wire, disk) = observed_review_rates(sample, bits);
            let metrics = reviewed_transfer_metrics_with_units(
                sample, state, wire.as_deref(), disk.as_deref(),
            );
            (sample, drawn, metrics.rate_eta_line)
        };
        let read = client::download::transfer_readback;
        let active = read(&raw, true, None);
        let fresh = Some((1_024, 125_000));
        let (_, drawn, text) = show(active, fresh, QueueVisualState::Active, true);
        assert_eq!(drawn, fresh);
        assert!(text.contains("8.2 Kbps") && text.contains("1.0 Mbps"));
        assert!(text.contains(&t!("{time} left", time = ui::playtime(17))));
        let (_, _, text) = show(active, fresh, QueueVisualState::Active, false);
        assert!(text.contains("1.0 KB/s"));
        assert!(text.contains("125.0 KB/s"));

        for _ in 0..2 {
            let held = read(&raw, true, Some(TransferPause::Storage));
            assert!(show(held, Some((0, 0)), QueueVisualState::Paused, true).2.is_empty());
            assert!(show(active, None, QueueVisualState::Active, true).2.is_empty());
            assert_eq!(show(active, fresh, QueueVisualState::Active, true).1, fresh);
        }
        let offline = read(&raw, false, None);
        assert!(show(offline, fresh, QueueVisualState::OfflineRetry, true).2.is_empty());
        let (_, drawn, local) = show(offline, Some((0, 125_000)), QueueVisualState::OfflineRetry, true);
        assert_eq!(drawn, Some((0, 125_000)));
        assert_eq!(local, t!("disk {rate}", rate = "1.0 Mbps"));
        raw.app_id = 99;
        raw.phase = Phase::Checking;
        raw.downloaded = 0;
        raw.disk_done = 1;
        raw.disk_speed = 5_000_000;
        let first = read(&raw, true, None);
        let (first_without_receipt, drawn, empty) = show(first, fresh, QueueVisualState::Active, true);
        assert_eq!(first_without_receipt.disk.done, 1);
        assert_eq!(drawn, None);
        assert!(empty.is_empty());
        let (first, drawn, local) = show(first, Some((0, 5_000_000)), QueueVisualState::Active, true);
        assert_eq!(drawn, Some((0, 5_000_000)));
        assert_eq!(first.eta_seconds, None);
        assert_eq!(local, t!("disk {rate}", rate = "40.0 Mbps"));
    }

    #[test]
    fn w43_review_metrics_never_reuse_wire_time_or_announce_completion_after_pause() {
        let mut raw = DownloadStatus {
            app_id: 42, phase: Phase::Downloading, downloaded: 1_049_999, download_total: 1_050_000,
            speed: 1_024, disk_speed: 256, disk_done: 20, disk_total: 100, ..Default::default()
        };
        // Keep each fixture sample borrow independent across the mutations below.
        let status = client::download::transfer_readback;
        let active = reviewed_transfer_metrics(status(&raw, true, None), QueueVisualState::Active, Some("fixture-bits/s"));
        assert!(active.bytes_line.starts_with(t!("Network")) && active.bytes_line.contains("99%"));
        assert!(!active.bytes_line.contains("100%"));
        assert!(active.rate_eta_line.contains("fixture-bits/s") &&
            active.rate_eta_line.contains(&t!("{time} left", time = ui::playtime(1))));
        let paused = reviewed_transfer_metrics(status(&raw, true, Some(TransferPause::Storage)),
            QueueVisualState::Paused, Some("fixture-bits/s"));
        assert_eq!(paused.bytes_line, active.bytes_line);
        assert!(paused.rate_eta_line.is_empty()); // one badge, no hot throughput or ETA
        let offline = reviewed_transfer_metrics(status(&raw, false, None),
            QueueVisualState::OfflineRetry, Some("fixture-bits/s"));
        assert!(!offline.rate_eta_line.contains("fixture-bits/s") &&
            !offline.rate_eta_line.contains(&t!("{time} left", time = ui::playtime(1))));
        assert!(offline.rate_eta_line.contains(&format!("{}/s", ui::bytes(256))));
        raw.downloaded = raw.download_total;
        // Wire equality retires the old network window, but disk is still writing.
        let writing_sample = status(&raw, true, None);
        assert_eq!(writing_sample.phase, TransferActivity::DiskWrite);
        assert_eq!(
            (writing_sample.network_bps, writing_sample.disk_bps, writing_sample.eta_seconds),
            (0, 256, None),
        );
        let writing = reviewed_transfer_metrics(
            writing_sample, QueueVisualState::Active, Some("fixture-bits/s"),
        );
        assert!(writing.bytes_line.starts_with(&format!("{} 20%  ·  ", t!("Disk"))));
        assert_eq!(writing.rate_eta_line, transfer_rate_eta_line(0, 256, None, None, None));

        // With no live disk rate either, the same wire count is waiting, not done.
        let waiting_raw = DownloadStatus { disk_speed: 0, ..raw.clone() };
        let waiting_sample = status(&waiting_raw, true, None);
        assert_eq!(waiting_sample.phase, TransferActivity::Waiting);
        assert_eq!(
            (waiting_sample.network_bps, waiting_sample.disk_bps, waiting_sample.eta_seconds),
            (0, 0, None),
        );
        let held_disk = reviewed_transfer_metrics(
            waiting_sample, QueueVisualState::Active, Some("fixture-bits/s"),
        );
        assert_eq!(held_disk.bytes_line, writing.bytes_line);
        assert_eq!(held_disk.fraction, writing.fraction);
        assert!(held_disk.has_inflight_bar());
        assert!(held_disk.rate_eta_line.is_empty());

        // Without measured disk progress, the settled wire count is informational:
        // it must not paint a complete bar, a stale rate, or a stale ETA.
        let wire_only_raw = DownloadStatus { disk_done: 0, disk_total: 0, ..waiting_raw };
        let wire_only_sample = status(&wire_only_raw, true, None);
        assert_eq!(wire_only_sample.phase, TransferActivity::Waiting);
        assert_eq!(
            (wire_only_sample.network_bps, wire_only_sample.disk_bps, wire_only_sample.eta_seconds),
            (0, 0, None),
        );
        let settling = reviewed_transfer_metrics(
            wire_only_sample, QueueVisualState::Active, Some("fixture-bits/s"),
        );
        assert!(settling.bytes_line.starts_with(t!("Network")) && !settling.bytes_line.contains('%'));
        assert!(settling.rate_eta_line.is_empty());
        assert!(settling.known_total && !settling.has_inflight_bar());

        raw.downloaded = 0;
        raw.download_total = 0;
        // An actual local reuse witness is what retires the old wire rate in
        // the producer; unknown wire size by itself is not disk reuse.
        raw.reused = 20;
        let disk_sample = status(&raw, true, None);
        assert_eq!(disk_sample.phase, TransferActivity::DiskReuse);
        let disk_only = reviewed_transfer_metrics(disk_sample,
            QueueVisualState::Active, Some("retired-wire"));
        assert!(disk_only.bytes_line.starts_with(t!("Disk")) && disk_only.bytes_line.contains("20%"));
        assert!(!disk_only.rate_eta_line.contains("retired-wire"));
    }

    #[test]
    fn w52_dl_shape_review_requires_a_fresh_exact_rate_window() {
        let raw = DownloadStatus {
            app_id: 42, phase: Phase::Downloading, downloaded: 25, download_total: 100,
            disk_done: 25, disk_total: 200, speed: 12, disk_speed: 5, ..Default::default()
        };
        let active = client::download::transfer_readback(&raw, true, None);
        let fresh = qualify_transfer_rates(active, Some((12, 5)));
        let fresh_metrics = reviewed_transfer_metrics(fresh, QueueVisualState::Active, Some("wire-live"));
        assert!(fresh_metrics.rate_eta_line.contains("wire-live"));
        assert!(review_progress_animates(QueueVisualState::Active, Some(fresh)));
        for rates in [None, Some((12, 4))] {
            let stale = qualify_transfer_rates(active, rates);
            assert_eq!((stale.network_bps, stale.disk_bps, stale.eta_seconds), (0, 0, None));
            let stale_metrics = reviewed_transfer_metrics(stale, QueueVisualState::Active, Some("wire-old"));
            assert!(stale_metrics.rate_eta_line.is_empty());
            assert_eq!(stale_metrics.bytes_line, fresh_metrics.bytes_line);
            assert!(!review_progress_animates(QueueVisualState::Active, Some(stale)));
        }
        let offline = client::download::transfer_readback(&raw, false, None);
        let stale = qualify_transfer_rates(offline, None);
        assert_eq!(stale.disk_bps, 0);
        assert_eq!(stale.disk.done, offline.disk.done);
        let local = qualify_transfer_rates(offline, Some((0, 5)));
        assert_eq!((local.network_bps, local.disk_bps, local.eta_seconds), (0, 5, None));
        let paused = client::download::transfer_readback(&raw, true, Some(TransferPause::Storage));
        let paused = qualify_transfer_rates(paused, Some((12, 5)));
        assert_eq!((paused.network_bps, paused.disk_bps, paused.eta_seconds), (0, 0, None));
    }

    #[test]
    fn w52_resume_review_retains_disk_progress_without_old_network_rate_or_eta() {
        let raw = DownloadStatus { app_id: 42, phase: Phase::Downloading,
            downloaded: 100, download_total: 100, disk_done: 25, disk_total: 200,
            speed: 12, disk_speed: 5, ..Default::default() };
        let read = client::download::transfer_readback;
        let writing = read(&raw, true, None);
        let live = qualify_transfer_rates(writing, Some((0, 5)));
        let before = reviewed_transfer_metrics(live, QueueVisualState::Active, None);
        assert!(before.bytes_line.starts_with(t!("Disk")));
        assert_eq!(before.fraction, 0.125);
        let paused = read(&raw, true, Some(TransferPause::Storage));
        let paused = qualify_transfer_rates(paused, Some((0, 0)));
        let held = reviewed_transfer_metrics(paused, QueueVisualState::Paused, Some("old"));
        assert_eq!(held.bytes_line, before.bytes_line);
        assert_eq!(held.fraction, before.fraction);
        assert!(held.rate_eta_line.is_empty());
        assert!(!review_progress_animates(QueueVisualState::Active, Some(paused)));
        let offline = read(&raw, false, None);
        let without_sample = qualify_transfer_rates(offline, None);
        let retry = reviewed_transfer_metrics(without_sample, QueueVisualState::OfflineRetry, Some("old"));
        assert_eq!(retry.bytes_line, before.bytes_line);
        assert!(retry.rate_eta_line.is_empty());
        let fresh_local = qualify_transfer_rates(offline, Some((0, 5)));
        let retry = reviewed_transfer_metrics(fresh_local, QueueVisualState::OfflineRetry, None);
        assert_eq!(retry.rate_eta_line, transfer_rate_eta_line(0, 5, None, None, None));

        let resumed = read(&raw, true, None);
        let (old_rate, old_drawn) = qualify_top_rates(resumed, None);
        assert_eq!(old_drawn, None);
        assert_eq!(old_rate.disk.done, 25);
        assert_eq!((old_rate.network_bps, old_rate.disk_bps, old_rate.eta_seconds), (0, 0, None));
        assert!(!review_progress_animates(QueueVisualState::Active, Some(old_rate)));
        let (fresh, fresh_drawn) = qualify_top_rates(resumed, Some((0, 5)));
        assert_eq!(fresh_drawn, Some((0, 5)));
        assert!(review_progress_animates(QueueVisualState::Active, Some(fresh)));
        assert_eq!(qualify_top_rates(paused, Some((0, 0))).1, Some((0, 0)));
        assert_eq!(qualify_top_rates(resumed, Some((0, 0))).1, None);

        // Even an inconsistent matched input tuple cannot authorize wire I/O
        // after a confirmed hold or disconnected transition.
        let stale_offline = TransferReadback { network_bps: 12, eta_seconds: Some(9), ..offline };
        let guarded = qualify_transfer_rates(stale_offline, Some((12, 5)));
        assert_eq!((guarded.network_bps, guarded.disk_bps, guarded.eta_seconds), (0, 5, None));
        let stale_pause = TransferReadback { network_bps: 12, disk_bps: 5, eta_seconds: Some(9), ..paused };
        let guarded = qualify_transfer_rates(stale_pause, Some((12, 5)));
        assert_eq!((guarded.network_bps, guarded.disk_bps, guarded.eta_seconds), (0, 0, None));
        assert_eq!(guarded.disk.done, 25);
    }

    #[test]
    fn w52_dl_shape_positive_published_cap_keeps_its_bits_unit() {
        assert_eq!(throttle_rate_text(1024, true), "8.2 Kbps");
        assert_eq!(throttle_rate_text(1024, false), "1 KiB/s");
        assert_eq!(throttle_rate_text(128 * 1024, true), "1.0 Mbps");
    }

    #[test]
    fn w52_verify_transition_review_does_not_revive_repair_bytes_on_paused_check() {
        let mut d = DownloadStatus { app_id: 42, phase: Phase::Downloading,
            downloaded: 70, download_total: 100, disk_done: 9, disk_total: 40,
            speed: 10, disk_speed: 2, ..Default::default() };
        let render = |d: &DownloadStatus, state, rates| {
            let sampled = client::download::transfer_readback(d, true, None);
            let sample = qualify_transfer_rates(sampled, rates);
            current_review_metrics(42, sample, Some(d), state, Some("wire"), Some("disk"))
        };
        let wire = render(&d, QueueVisualState::Active, Some((10, 2)));
        assert!(wire.bytes_line.starts_with(t!("Network")) && wire.rate_eta_line.contains("wire"));
        d.phase = Phase::Checking;
        let check = render(&d, QueueVisualState::Active, Some((0, 2)));
        assert_eq!(check.bytes_line, format!("{} {}", t!("Disk"), ui::bytes(9)));
        assert!(!check.known_total && !check.rate_eta_line.contains("wire"));
        d.paused = true;
        let held = render(&d, QueueVisualState::Paused, Some((10, 2)));
        assert_eq!(held.bytes_line, check.bytes_line);
        assert!(held.rate_eta_line.is_empty() && !held.known_total);
        d.paused = false;
        let resumed = render(&d, QueueVisualState::Active, None);
        assert_eq!(resumed.bytes_line, held.bytes_line);
        assert!(resumed.rate_eta_line.is_empty());
    }

    #[test]
    fn w52_review_near_full_download_switches_axes_without_stale_speed() {
        let mut raw = DownloadStatus { app_id: 42, phase: Phase::Downloading,
            downloaded: u64::MAX - 1, download_total: u64::MAX, speed: 1,
            disk_done: 13, disk_total: 100, ..Default::default() };
        let readback = client::download::transfer_readback;
        let live = qualify_transfer_rates(readback(&raw, true, None), Some((1, 0)));
        let shown = reviewed_transfer_metrics(live, QueueVisualState::Active, Some("wire-live"));
        assert!(shown.known_total && shown.fraction < 1.0 && shown.bytes_line.contains("99%"));
        assert!(shown.rate_eta_line.contains("wire-live"));

        let paused = qualify_transfer_rates(readback(&raw, true, Some(TransferPause::Storage)), Some((1, 0)));
        let shown = reviewed_transfer_metrics(paused, QueueVisualState::Paused, Some("wire-old"));
        assert!(shown.fraction < 1.0 && shown.rate_eta_line.is_empty());

        let reconnected = qualify_transfer_rates(readback(&raw, true, None), None);
        let shown = reviewed_transfer_metrics(reconnected, QueueVisualState::Active, Some("wire-old"));
        assert!(shown.fraction < 1.0 && shown.rate_eta_line.is_empty());

        raw.downloaded = 9;
        raw.download_total = 0;
        let unknown = qualify_transfer_rates(readback(&raw, true, None), Some((1, 0)));
        let shown = reviewed_transfer_metrics(unknown, QueueVisualState::Active, None);
        assert!(!shown.known_total && shown.fraction == 0.0 && unknown.eta_seconds.is_none());

        raw.phase = Phase::Verifying;
        let validating = qualify_transfer_rates(readback(&raw, true, None), Some((0, 0)));
        let shown = reviewed_transfer_metrics(validating, QueueVisualState::Active, Some("wire-old"));
        assert!(shown.bytes_line.starts_with(t!("Disk")) && shown.bytes_line.contains("13%"));
        assert_eq!(shown.fraction, 0.13);
        assert!(shown.rate_eta_line.is_empty());
    }

    #[test]
    fn w52_cancel_review_uses_disk_progress_during_the_same_jobs_local_work() {
        let mut raw = DownloadStatus {
            app_id: 42, phase: Phase::Downloading, downloaded: 90, download_total: 100,
            disk_done: 25, disk_total: 200, speed: 10, disk_speed: 5, ..Default::default()
        };
        let readback = client::download::transfer_readback;
        let wire = reviewed_transfer_metrics(
            readback(&raw, true, None), QueueVisualState::Active, Some("wire-live"),
        );
        assert!(wire.bytes_line.starts_with(t!("Network")) && wire.bytes_line.contains("90%"));
        assert!(wire.rate_eta_line.contains("wire-live"));

        raw.phase = Phase::Checking;
        let check = readback(&raw, true, None);
        assert_eq!(check.phase, TransferActivity::Checking);
        let check = reviewed_transfer_metrics(check, QueueVisualState::Active, Some("wire-old"));
        assert_eq!(check.bytes_line, format!("{} {}", t!("Disk"), ui::bytes(25)));
        assert!(!check.known_total && check.fraction == 0.0);
        assert_eq!(check.rate_eta_line, transfer_rate_eta_line(0, 5, None, None, None));

        raw.phase = Phase::Downloading;
        raw.speed = 0;
        let write = readback(&raw, true, None);
        assert_eq!(write.phase, TransferActivity::DiskWrite);
        let write = reviewed_transfer_metrics(write, QueueVisualState::Active, Some("wire-old"));
        assert!(write.bytes_line.starts_with(t!("Disk")) && write.bytes_line.contains("12%"));
        assert!(write.known_total && write.fraction == 0.125);
        assert_eq!(write.rate_eta_line, check.rate_eta_line);

        raw.phase = Phase::Finishing;
        raw.disk_done = 0;
        raw.disk_total = 0;
        raw.disk_speed = 0;
        let finishing = reviewed_transfer_metrics(
            readback(&raw, true, None), QueueVisualState::Active, Some("wire-old"),
        );
        assert!(!finishing.known_total && finishing.bytes_line.is_empty());
        assert!(finishing.rate_eta_line.is_empty());

        raw.phase = Phase::Downloading;
        raw.speed = 10;
        let paused = reviewed_transfer_metrics(
            readback(&raw, true, Some(TransferPause::Storage)), QueueVisualState::Paused, Some("wire-old"),
        );
        assert_eq!(paused.bytes_line, wire.bytes_line);
        assert!(paused.rate_eta_line.is_empty());
    }

    #[test]
    fn w44_unknown_wire_size_never_borrows_known_disk_percentage_or_eta() {
        let mut raw = DownloadStatus {
            app_id: 42, phase: Phase::Downloading, download_total: 0, downloaded: 9,
            disk_done: 20, disk_total: 100, speed: 60, disk_speed: 5, reused: 56,
            ..Default::default()
        };
        let sample = |raw: &DownloadStatus| client::download::transfer_readback(raw, true, None);
        let first = sample(&raw);
        assert_eq!((first.phase, first.network.total, first.disk.total, first.eta_seconds),
            (TransferActivity::Downloading, None, Some(100), None));
        let metrics = reviewed_transfer_metrics(first, QueueVisualState::Active, Some("wire-live"));
        assert_eq!(metrics.bytes_line, format!("{} {}", t!("Network"), ui::bytes(9)));
        assert!(!metrics.known_total && metrics.fraction == 0.0);
        assert!(metrics.rate_eta_line.contains("wire-live"));
        assert!(!metrics.rate_eta_line.contains(&t!("{time} left", time = ui::playtime(1))));
        let paused = client::download::transfer_readback(&raw, true, Some(TransferPause::Storage));
        let paused_metrics = reviewed_transfer_metrics(paused, QueueVisualState::Paused, Some("wire-old"));
        assert_eq!(paused_metrics.bytes_line, metrics.bytes_line);
        assert!(paused_metrics.rate_eta_line.is_empty());
        raw.download_total = 69;
        raw.speed = 1;
        assert_eq!(sample(&raw).eta_seconds, Some(60));
        let known = reviewed_transfer_metrics(sample(&raw), QueueVisualState::Active, Some("wire-slow"));
        assert!(known.known_total && known.rate_eta_line.contains("wire-slow"));
        assert!(known.rate_eta_line.contains(&t!("{time} left", time = ui::playtime(1))));
        raw.speed = 0;
        let stalled = sample(&raw);
        assert_eq!((stalled.phase, stalled.eta_seconds), (TransferActivity::DiskWrite, None));
        let metrics = reviewed_transfer_metrics(stalled, QueueVisualState::Active, Some("wire-old"));
        assert!(!metrics.rate_eta_line.contains("wire-old"));
        assert!(!metrics.rate_eta_line.contains(&t!("{time} left", time = ui::playtime(1))));
        // A zero-received wire sample without reuse may still have a real rate.
        raw.downloaded = 0;
        raw.download_total = 0;
        raw.reused = 0;
        raw.speed = 300;
        let beginning = sample(&raw);
        assert_eq!(beginning.phase, TransferActivity::Downloading);
        let metrics = reviewed_transfer_metrics(beginning, QueueVisualState::Active, Some("wire-new"));
        assert!(!metrics.known_total && metrics.bytes_line.is_empty());
        assert!(metrics.rate_eta_line.contains("wire-new"));
    }

    #[test]
    fn w52_review_handoffs_draw_only_the_current_incomplete_phase() {
        let mut raw = DownloadStatus { app_id: 42, phase: Phase::Downloading,
            downloaded: 30, download_total: 90, speed: 10, disk_done: 10,
            disk_total: 40, disk_speed: 2, ..Default::default() };
        let show = |d: &DownloadStatus, rates| {
            let sample = qualify_transfer_rates(client::download::transfer_readback(d, true, None), rates);
            (sample.phase, reviewed_transfer_metrics(sample, QueueVisualState::Active, Some("wire")))
        };
        let (phase, network) = show(&raw, Some((10, 2)));
        assert_eq!(phase, TransferActivity::Downloading);
        assert!(network.has_inflight_bar() && network.rate_eta_line.contains("wire"));

        raw.downloaded = 90;
        raw.speed = 10; // old rate must not survive Preparing or Checking
        raw.phase = Phase::Preparing;
        let (phase, preparing) = show(&raw, Some((10, 2)));
        assert_eq!(phase, TransferActivity::Preparing);
        assert!(!preparing.has_inflight_bar() && preparing.bytes_line.is_empty());
        assert!(preparing.rate_eta_line.is_empty());

        raw.phase = Phase::Checking;
        let (phase, checking) = show(&raw, Some((10, 2)));
        assert_eq!(phase, TransferActivity::Checking);
        assert!(checking.bytes_line.starts_with(t!("Disk")));
        assert!(!checking.has_inflight_bar() && checking.rate_eta_line.is_empty());

        raw.phase = Phase::Downloading;
        raw.disk_speed = 0;
        let (phase, waiting) = show(&raw, Some((10, 2)));
        assert_eq!(phase, TransferActivity::Waiting);
        assert!(waiting.has_inflight_bar() && waiting.bytes_line.starts_with(t!("Disk")));
        assert_eq!(waiting.fraction, 0.25);
        assert!(waiting.rate_eta_line.is_empty());

        raw.disk_done = 40;
        let (_, settling) = show(&raw, Some((10, 2)));
        assert!(settling.known_total && !settling.has_inflight_bar());
        assert!(!settling.bytes_line.contains("100%") && settling.rate_eta_line.is_empty());

        raw.downloaded = 2;
        raw.download_total = 10;
        raw.disk_done = 3;
        raw.disk_total = 20;
        raw.speed = 6;
        let (_, new) = show(&raw, Some((6, 0)));
        assert!(new.has_inflight_bar() && new.rate_eta_line.contains("wire"));
        assert_eq!(new.fraction, 0.2);
    }

    #[test]
    fn w44_review_shine_retires_when_waiting_paused_finishing_or_replaced() {
        let mut raw = DownloadStatus { app_id: 42, phase: Phase::Downloading,
            downloaded: 9, download_total: 100, speed: 10, disk_done: 4, disk_total: 100,
            disk_speed: 2, ..Default::default() };
        let sample = |raw: &DownloadStatus| client::download::transfer_readback(raw, true, None);
        assert!(review_progress_animates(QueueVisualState::Active, Some(sample(&raw))));
        let paused = client::download::transfer_readback(&raw, true, Some(TransferPause::Storage));
        assert!(!review_progress_animates(QueueVisualState::Paused, Some(paused)));
        assert!(!review_progress_animates(QueueVisualState::Active, Some(paused)));
        raw.speed = 0;
        assert!(review_progress_animates(QueueVisualState::Active, Some(sample(&raw))));
        raw.disk_speed = 0;
        let waiting = sample(&raw);
        assert_eq!(waiting.phase, TransferActivity::Waiting);
        assert!(!review_progress_animates(QueueVisualState::Active, Some(waiting)));
        raw.phase = Phase::Finishing;
        raw.disk_speed = 9;
        assert!(!review_progress_animates(QueueVisualState::Active, Some(sample(&raw))));
        assert!(active_target(42, Some((42, 12)), Some(&raw)).is_none());
        assert!(!review_progress_animates(QueueVisualState::Active, None));
    }

    #[test]
    fn w44_failed_history_reports_exact_bytes_not_early_completion() {
        let mut raw = DownloadStatus { app_id: 42, phase: Phase::Failed,
            downloaded: 1_049_999, download_total: 1_050_000,
            error: Some("fixture producer failed".into()), ..Default::default() };
        let metrics = transfer_metrics(&raw, false, QueueVisualState::Error);
        assert!(metrics.bytes_line.starts_with("99%"));
        assert!(!failed_detail(&raw).contains("100%"));
        assert!(metrics.rate_eta_line.is_empty());
        raw.downloaded = raw.download_total;
        let full_bytes = transfer_metrics(&raw, false, QueueVisualState::Error);
        assert!(!full_bytes.bytes_line.contains('%'));
        assert!(failed_detail(&raw).ends_with(&full_bytes.bytes_line));
        assert_eq!(outcome(&raw), Outcome::Failed);
    }

    #[test]
    fn w40_cancel_review_needs_an_exact_sample_for_the_same_worker() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};

        let review = active_review_fixture();
        let status = DownloadStatus {
            app_id: review.id, phase: Phase::Downloading, downloaded: 80,
            download_total: 100, speed: 7000, ..Default::default()
        };
        let mut frame = NativeQueueFrame {
            worker: Some((review.id, 12)), current: None, upcoming: vec![],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        // Raw AppId-keyed bytes still look actionable, even before a new job ticks.
        assert_eq!(active_target(review.id, frame.worker, Some(&status)), Some(review.target));
        assert!(!review_evidence(review, Some(&frame)).0);
        let live = NativeTransfer {
            owner: review.owner, login_epoch: review.login_epoch, app: review.id, job: 12,
            metrics: client::download::transfer_readback(&status, true, None),
            cancellable: true, pausable: true, resumable: false,
        };
        for invalid in [
            NativeTransfer { job: 11, ..live },
            NativeTransfer { app: 99, ..live },
            NativeTransfer { login_epoch: 2, ..live },
            NativeTransfer { owner: 6, ..live },
            NativeTransfer { cancellable: false, ..live },
        ] {
            frame.current = Some(invalid);
            assert!(!review_evidence(review, Some(&frame)).0);
        }
        frame.current = Some(live);
        assert!(review_evidence(review, Some(&frame)).0);
        frame.worker = Some((review.id, 13));
        assert!(!review_evidence(review, Some(&frame)).0);
        assert!(!review_evidence(review, None).0);
        assert!(!review_evidence(Review { target: Target::Queued { revision: 8 }, ..review }, None).0);
    }

    #[test]
    fn w41_cancel_uses_one_native_sample_and_requires_new_intent_after_held_pause() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let first = active_review_fixture();
        let mut raw = DownloadStatus { app_id: first.id, phase: Phase::Downloading,
            downloaded: 30, download_total: 100, speed: 9000, disk_speed: 400,
            ..Default::default() };
        let live = NativeTransfer {
            owner: first.owner, login_epoch: first.login_epoch, app: first.id, job: 12,
            metrics: client::download::transfer_readback(&raw, true, None),
            cancellable: true, pausable: true, resumable: false,
        };
        let mut frame = NativeQueueFrame { worker: Some((first.id, live.job)),
            current: Some(live), upcoming: vec![], queue_published: true, catalog_ready: true,
            last_result: None };
        let before = active_review_sample(first, Some(&frame)).unwrap();
        assert_eq!((before.network_bps, before.disk_bps, before.eta_seconds), (9000, 400, Some(1)));
        assert_eq!(reviewed_transfer_metrics(before, QueueVisualState::Active, None).fraction, 0.3);

        let paused = client::download::transfer_readback(&raw, true, Some(TransferPause::Gameplay));
        assert!(!raw.paused); // native held pause precedes the status bit
        frame.current = Some(NativeTransfer { metrics: paused, ..live });
        assert!(active_review_sample(first, Some(&frame)).is_none());
        let fresh = Review { held_pause: Some(TransferPause::Gameplay), ..first };
        let sample = active_review_sample(fresh, Some(&frame)).unwrap();
        let state = review_visual_state(QueueVisualState::Active, Some(sample));
        assert_eq!(state, QueueVisualState::AutoPausedForGameplay);
        assert!(reviewed_transfer_metrics(sample, state, None).rate_eta_line.is_empty());

        raw.speed = 100;
        let resumed = client::download::transfer_readback(&raw, true, None);
        frame.current = Some(NativeTransfer { metrics: resumed, ..live });
        assert!(active_review_sample(fresh, Some(&frame)).is_none());
        let mut retired = first;
        retired.observe(&client::Event::Download(DownloadStatus { paused: true, ..raw.clone() }));
        assert!(active_review_sample(retired, Some(&frame)).is_none());
        // A fresh review after resume sees only this job's new current sample.
        assert_eq!(active_review_sample(first, Some(&frame)).unwrap().network_bps, 100);

        let different_job = Review { target: Target::Active { job: 13, paused: false }, ..first };
        assert_ne!(first.control_key(), different_job.control_key());
        frame.worker = Some((first.id, 13));
        frame.current = None;
        assert!(active_review_sample(first, Some(&frame)).is_none());
        assert!(active_review_sample(different_job, Some(&frame)).is_none());

        let mut expired = first;
        expired.observe(&client::Event::LaunchEpoch { owner: first.owner, epoch: first.login_epoch + 1 });
        assert!(expired.expired);
        expired.send(None, |_| panic!("old login must not cancel"));
    }

    #[test]
    fn w40_cancel_review_never_rearms_after_a_same_app_pause_round_trip() {
        let mut review = active_review_fixture();
        let mut status = DownloadStatus { app_id: 99, phase: Phase::Downloading, paused: true, ..Default::default() };
        review.observe(&client::Event::Download(status.clone()));
        assert!(!review.expired);
        status.app_id = review.id;
        status.paused = false;
        review.observe(&client::Event::Download(status.clone()));
        assert!(!review.expired);
        status.paused = true;
        review.observe(&client::Event::Download(status.clone()));
        status.paused = false;
        review.observe(&client::Event::Download(status));
        assert!(review.expired);
        review.send(None, |_| panic!("same-app pause cycle must not dispatch the old review"));
    }

    #[test]
    fn w40_cancel_contact_expires_on_relayout_or_a_missing_paint() {
        let view = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1080.0, 650.0));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let card = d01_cancel_modal_rect(view, scale, true);
            let layout = steam_cancel_layout(card, scale, QueueVisualState::Active).unwrap();
            let prior = StopContact { frame: 12, rect: layout.stop, clip: card, down: None };
            assert!(prior.continues(13, layout.stop, card));
            assert!(!prior.continues(12, layout.stop, card));
            assert!(!prior.continues(14, layout.stop, card));
            assert!(!prior.continues(13, layout.stop.translate(egui::vec2(0.0, 2.0)), card));
            assert!(!prior.continues(13, layout.stop, card.shrink(1.0)));
        }
    }

    #[test]
    fn progress_preserves_review_but_pause_replacement_and_publication_do_not() {
        let mut d = DownloadStatus { app_id: 17, phase: Phase::Downloading, ..Default::default() };
        let worker = Some((17, 20));
        let active = active_target(17, worker, Some(&d));
        assert_eq!(active, Some(Target::Active { job: 20, paused: false }));
        d.downloaded = 123;
        assert_eq!(active_target(17, worker, Some(&d)), active);
        assert_ne!(active_target(17, Some((17, 21)), Some(&d)), active);
        d.paused = true;
        assert_ne!(active_target(17, worker, Some(&d)), active);
        assert_eq!(active_target(17, None, Some(&d)), None);
        assert_eq!(active_target(17, Some((17, 0)), Some(&d)), None);
        d.error = Some("late failure".into());
        assert_eq!(active_target(17, worker, Some(&d)), None);
        d.error = None;
        for phase in [Phase::Verifying, Phase::Finishing, Phase::Done, Phase::Failed, Phase::Queued] {
            d.phase = phase;
            assert_eq!(active_target(17, worker, Some(&d)), None);
        }
    }

    #[test]
    fn no_confirm_on_open_direction_change_or_unfocused_press() {
        assert!(!deliberate(true, false, true, true, true));
        assert!(!deliberate(false, true, true, true, false));
        assert!(!deliberate(false, false, true, false, false));
        assert!(!deliberate(false, false, false, true, false));
        assert!(deliberate(false, false, true, true, false));
        assert!(deliberate(false, false, true, false, true));
    }

    #[test]
    fn disconnect_identical_requeue_and_wake_revoke_pending_cancel() {
        use crate::odin_resume::Action;
        let (input, change) = Input::test_pair();
        let target = Target::Queued { revision: 91 };
        let review = Review { owner: 9, login_epoch: 1, id: 17, target, held_pause: None, online: true, stamp: Some(input.stamp()), expired: false };
        let mut sent = Vec::new();
        let mut enqueue = |cmd| sent.push(cmd);
        let mut disconnected = review;
        disconnected.observe(&client::Event::Link(client::Link::Offline));
        disconnected.observe(&client::Event::Link(client::Link::Online));
        disconnected.send(Some(&input), &mut enqueue);
        let mut replaced = review;
        replaced.observe(&client::Event::DownloadQueue(vec![17]));
        replaced.send(Some(&input), &mut enqueue);
        change(Action::PrepareForSleep);
        change(Action::Resume);
        review.send(Some(&input), &mut enqueue);
        assert!(sent.is_empty());
        Review { stamp: Some(input.stamp()), ..review }.send(Some(&input), |cmd| sent.push(cmd));
        assert!(matches!(sent.as_slice(), [Command::CancelReviewedDownload {
            owner: 9, app_id: 17, expected, online: true,
        }] if *expected == target));
    }

    #[test]
    fn w52_cancel_review_does_not_survive_an_offline_reconnect_round_trip() {
        use client::Link::{Offline, Reconnecting};
        let retry = Reconnecting { attempt: 1, retry_in: 0 };
        let active = active_review_fixture();
        for target in [
            Target::Active { job: 12, paused: true },
            Target::Queued { revision: 91 },
        ] {
            let mut review = Review { target, online: false, ..active };
            review.observe(&client::Event::Link(Offline));
            assert!(!review.expired, "stable offline mode permits a new local review");
            review.observe(&client::Event::Link(retry));
            review.observe(&client::Event::Link(Offline));
            assert!(review.expired);
            review.send(None, |_| panic!("old offline contact must not dispatch"));
        }
    }

    #[test]
    fn forbidden_is_distinct_from_connection_loss_with_or_without_a_legacy_url() {
        let status = "download failed: HTTP status client error (403 Forbidden)";
        let legacy = format!("{status} for url (https://cdn.invalid/depot/1/manifest/2/5/private)");
        let denied = detail(status);
        assert_eq!(denied, t!("The download server refused access (HTTP {code}). Retry later from Downloads.", code = 403));
        assert_eq!(denied, detail(&legacy));
        let network = detail("download failed: error sending request");
        assert_ne!(denied, network);
        assert!(!network.contains("403"));
    }

    #[test]
    fn offline_forbidden_gameplay_and_manual_pause_preserve_the_last_snapshot() {
        let active = Target::Active { job: 27, paused: false };
        let mut d = DownloadStatus { app_id: 17, phase: Phase::Downloading,
            downloaded: 13, download_total: 41, speed: 90, disk_speed: 120, ..Default::default() };
        let snapshot = transfer_metrics(&d, true, QueueVisualState::Active).bytes_line;
        assert_eq!(transfer_state(active, Some(&d), false, false), QueueVisualState::OfflineRetry);
        d.paused = true;
        assert_eq!(transfer_state(active, Some(&d), false, true), QueueVisualState::AutoPausedForGameplay);
        for online in [true, false] {
            assert_eq!(transfer_state(active, Some(&d), online, false), QueueVisualState::Paused);
        }
        d.phase = Phase::Failed;
        d.error = Some("download failed: HTTP status client error (403 Forbidden)".into());
        assert_eq!(transfer_state(active, Some(&d), false, true), QueueVisualState::Forbidden);
        let denied = failed_detail(&d);
        d.error = Some("download failed: request timed out".into());
        assert_eq!(transfer_state(active, Some(&d), true, false), QueueVisualState::OfflineRetry);
        let network = failed_detail(&d);
        assert_ne!(denied, network);
        for text in [denied, network] { assert!(text.ends_with(&snapshot)); }
        for state in [QueueVisualState::OfflineRetry, QueueVisualState::Forbidden, QueueVisualState::AutoPausedForGameplay] {
            let metrics = transfer_metrics(&d, true, state);
            assert_eq!(metrics.bytes_line, snapshot);
            assert!(metrics.rate_eta_line.is_empty());
        }
        d.error = Some("disk path /tmp/403".into());
        assert_eq!(transfer_state(active, Some(&d), false, false), QueueVisualState::Error);
        d.download_total = 0;
        let unknown = transfer_metrics(&d, false, QueueVisualState::Error);
        assert_eq!(unknown.bytes_line, ui::bytes(13));
        assert_eq!(unknown.fraction, 0.0);
        assert!(!unknown.known_total);
        d.downloaded = 0;
        d.download_total = 3;
        d.disk_done = 4;
        d.disk_total = 8;
        let local = transfer_metrics(&d, false, QueueVisualState::Error);
        assert_eq!(local.fraction, 0.5);
        assert!(local.bytes_line.starts_with("50%"));
        assert!(failed_detail(&d).ends_with(&local.bytes_line));
    }

    #[test]
    fn wave33_disconnect_cannot_promote_paused_failures_or_revive_cancel() {
        let mut d = DownloadStatus { app_id: 17, phase: Phase::Failed, ..Default::default() };
        d.error = Some("download failed: request timed out".into());
        assert_eq!(transfer_state(Target::Active { job: 9, paused: true }, Some(&d), false, false),
            QueueVisualState::PausedFailure);
        d.error = Some("HTTP 401 Unauthorized".into());
        assert_eq!(transfer_state(Target::Active { job: 9, paused: false }, Some(&d), true, false),
            QueueVisualState::Forbidden);
        assert_eq!(cancel_decision(true, false, false, true, true, false), None);
        assert_eq!(cancel_decision(false, false, true, true, true, true), Some(CancelDecision::Dismiss));
    }

    #[test]
    fn default_cancel_dismisses_even_if_a_stale_stop_arrives_on_the_same_frame() {
        assert_eq!(cancel_decision(true,false,true,true,true,true),Some(CancelDecision::Dismiss));
        assert_eq!(cancel_decision(true,false,false,true,true,true),None);
        assert_eq!(cancel_decision(false,true,false,true,true,false),None);
        assert_eq!(cancel_decision(false,false,false,true,true,false),Some(CancelDecision::StopTransfer));
    }

    #[test]
    fn live_queue_and_detail_share_wire_progress_without_counting_reused_disk_bytes() {
        let mut d = DownloadStatus { app_id:42, phase:Phase::Downloading, downloaded:0, download_total:20,
            disk_done:9, disk_total:10, speed:3, disk_speed:7, ..Default::default() };
        for n in [0, 5, 20] {
            d.downloaded = n;
            let (done,total,wire,disk) = transfer_sample(&d,true,QueueVisualState::Active);
            assert_eq!((done,total), d.shown());
            assert_eq!((wire,disk), (d.speed,d.disk_speed));
            assert_eq!(transfer_metrics(&d,true,QueueVisualState::Active).fraction,d.fraction());
        }
    }

    #[test]
    fn w20_offline_part_check_has_no_wire_eta_and_resume_keeps_distinct_rates() {
        let mut d = DownloadStatus { app_id: 42, phase: Phase::Checking, downloaded: 0, download_total: 12,
            disk_done: 8, disk_total: 16, speed: 300, disk_speed: 700, ..Default::default() };
        for online in [false, true] {
            assert_eq!(transfer_rates(&d, online, QueueVisualState::Active), (0, 700));
            let m = transfer_metrics(&d, online, QueueVisualState::Active);
            assert_eq!(m.fraction, 0.5);
            assert_eq!(m.rate_eta_line, t!("disk {rate}", rate = format!("{}/s", ui::bytes(700))));
        }
        d.phase = Phase::Downloading;
        assert_eq!(transfer_rates(&d, true, QueueVisualState::Active), (300, 700));
        assert_eq!(transfer_rates(&d, false, QueueVisualState::Active), (0, 700));
        assert_eq!(transfer_rates(&d, true, QueueVisualState::OfflineRetry), (0, 0));
        assert_eq!(transfer_rates(&d, false, QueueVisualState::OfflineRetry), (0, 700));
        assert_eq!(transfer_metrics(&d, false, QueueVisualState::OfflineRetry).rate_eta_line,
            t!("disk {rate}", rate = format!("{}/s", ui::bytes(700))));
        d.phase = Phase::Finishing;
        assert_eq!(transfer_rates(&d, true, QueueVisualState::Active), (0, 700));
        d.paused = true;
        assert_eq!(transfer_rates(&d, true, QueueVisualState::Active), (0, 0));
    }

    #[test]
    fn failures_survive_the_eight_result_limit_and_cancel_is_not_failure() {
        let mut rows: Vec<_> = (1..=11).map(|app_id| DownloadStatus {
            app_id, phase: Phase::Done, ..Default::default()
        }).collect();
        rows[8].phase = Phase::Failed;
        rows[8].error = Some(" Cancelled ".into());
        rows[9].error = Some("timeout".into());
        rows[10].phase = Phase::Failed;
        let mut history: Vec<_> = rows.iter().collect();
        select_results(&mut history);
        assert_eq!(history.iter().map(|d| d.app_id).collect::<Vec<_>>(), [10, 11, 9, 1, 2, 3, 4, 5]);
        assert_eq!(outcome(history[2]), Outcome::Canceled);
        assert_eq!(detail(" "), t!("The last download did not finish."));
    }

    #[test]
    fn w29_compact_queue_metrics_fit_both_skins_at_equivalent_scales() {
        for (width, scale) in [(720.0, 1.0), (1080.0, 1.5)] {
            let compact = confirm_layout(0.0, 0.0, width, scale, QueueVisualState::Active, true);
            assert_eq!(compact.bytes_w, compact.text_w);
            assert_eq!(compact.rate_w, compact.text_w);
            assert!(compact.rate_pos.y >= compact.bytes_pos.y + 20.0 * scale);
            assert!(compact.rate_pos.y + 20.0 * scale <= compact.card.bottom());
            let default = confirm_layout(0.0, 0.0, width, scale, QueueVisualState::Active, false);
            assert_eq!(default.card.height(), 148.0 * scale);
            assert_eq!(default.rate_pos.y, default.bytes_pos.y);
            assert!(default.bytes_w + default.rate_w < default.text_w);
        }
    }

    #[test]
    fn w3_steam_and_default_confirm_share_in_bounds_metrics_at_extreme_widths() {
        for scale in [0.5, 1.0, 2.0, 3.0] {
            for width in [24.0, 64.0, 210.0, 900.0] {
                for state in [QueueVisualState::Active, QueueVisualState::Paused, QueueVisualState::Queued] {
                    // Both skin painters consume this placement before selecting colors.
                    let layout = confirm_layout(12.0, 20.0, width, scale, state, false);
                    assert!(layout.button_min_w <= width);
                    if let Some(bar) = layout.bar {
                        assert!(bar.left() >= layout.card.left() && bar.right() <= layout.card.right());
                    }
                }
            }
        }
    }

    #[test]
    fn confirm_layout_is_jitter_free_across_empty_queued_paused_and_active_states() {
        assert_eq!(display_title(42, Some("Hades II")), "Hades II  ·  #42");
        assert_eq!(display_title(42, Some("   ")), "#42");
        assert_eq!(display_title(42, None), "#42");

        let active_target = Target::Active { job: 1, paused: false };
        let paused_target = Target::Active { job: 1, paused: true };
        let queued_target = Target::Queued { revision: 3 };

        assert_eq!(transfer_state(active_target, None, true, false), QueueVisualState::Empty);
        assert_eq!(transfer_state(queued_target, None, true, false), QueueVisualState::Queued);

        let mut d = DownloadStatus {
            app_id: 42,
            phase: Phase::Downloading,
            downloaded: 500_000_000,
            download_total: 1_000_000_000,
            speed: 10_000_000,
            ..Default::default()
        };
        assert_eq!(transfer_state(active_target, Some(&d), true, false), QueueVisualState::Active);
        let active_metrics = transfer_metrics(&d, true, QueueVisualState::Active);
        assert!((active_metrics.fraction - 0.5).abs() < 0.001);
        assert!(active_metrics.bytes_line.starts_with("50%"));
        assert!(!active_metrics.rate_eta_line.is_empty());

        // Fluctuating speed (including 0 B/s stalls) never alters layout geometry.
        d.speed = 0;
        let stalled_metrics = transfer_metrics(&d, true, QueueVisualState::Active);
        assert!(stalled_metrics.rate_eta_line.is_empty());
        d.disk_speed = 16384;
        d.speed = 32000; // stale pre-disconnect sample
        assert_eq!(transfer_metrics(&d, false, QueueVisualState::Active).rate_eta_line,
            t!("disk {rate}", rate = format!("{}/s", ui::bytes(d.disk_speed))));
        let active_layout = confirm_layout(40.0, 100.0, 900.0, 1.0, QueueVisualState::Active, false);
        let paused_layout = confirm_layout(40.0, 100.0, 900.0, 1.0, QueueVisualState::Paused, false);
        assert_eq!(active_layout, paused_layout);
        assert!(active_layout.bar.is_some());
        assert_eq!(active_layout.button_min_w, 260.0);

        d.paused = true;
        assert_eq!(transfer_state(paused_target, Some(&d), true, false), QueueVisualState::Paused);
        assert_eq!(transfer_metrics(&d, true, QueueVisualState::Paused).rate_eta_line, t!("Paused"));

        d.phase = Phase::Failed;
        assert_eq!(transfer_state(active_target, Some(&d), true, false), QueueVisualState::Error);

        let queued_layout = confirm_layout(40.0, 100.0, 900.0, 1.0, QueueVisualState::Queued, false);
        let empty_layout = confirm_layout(40.0, 100.0, 900.0, 1.0, QueueVisualState::Empty, false);
        assert!(queued_layout.bar.is_none());
        assert_eq!(queued_layout.card.height(), empty_layout.card.height());

        // Narrow viewports clamp button minimum width so hit targets never overflow.
        let narrow = confirm_layout(10.0, 50.0, 200.0, 1.0, QueueVisualState::Active, false);
        assert_eq!(narrow.button_min_w, 200.0);
    }

    #[test]
    fn hit_targets_enforce_44px_floor_and_paused_failure_badge_is_distinct() {
        for scale in [0.5_f32, 0.67, 1.0, 1.5, f32::NAN, -1.0, f32::INFINITY] {
            assert!(min_button_height(scale) >= MIN_HIT_TARGET_PX);
            assert!(min_row_height(scale) >= MIN_HIT_TARGET_PX);
            let layout = confirm_layout(0.0, 0.0, 800.0, scale, QueueVisualState::PausedFailure, false);
            assert!(layout.card.height().is_finite() && layout.card.height() > 0.0);
            assert!(layout.button_step >= min_button_height(scale));
        }

        let state = client::State::default();
        let paused_target = Target::Active { job: 3, paused: true };
        let active_target = Target::Active { job: 3, paused: false };
        assert!(!has_paused_failure(&state, 42));
        assert_eq!(transfer_state_for_app(&state, 42, active_target, None), QueueVisualState::Empty);
        assert_eq!(transfer_state_for_app(&state, 42, paused_target, None), QueueVisualState::Paused);
        assert_eq!(transfer_state(paused_target, None, true, true), QueueVisualState::AutoPausedForGameplay);
        assert_eq!(transfer_state(paused_target, None, true, false), QueueVisualState::Paused);

        // Non-destructive Back default focus: when focus is not on accept (`focused == false`),
        // gamepad activation never confirms cancellation.
        assert!(!deliberate(false, false, true, false, false));
        assert!(!deliberate(true, false, true, true, false));
    }

    #[test]
    fn review_identity_keeps_exact_app_id_visible_when_title_is_elided() {
        let paint_title = |id: AppId, name: Option<&str>, width: f32, scale: f32| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let default = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(w::font_bold(26.0).family, default);
            ctx.set_fonts(fonts);
            let clip = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(width, 200.0));
            let layout = confirm_layout(0.0, 0.0, width, scale, QueueVisualState::Queued, false);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                let painter = ui.painter().with_clip_rect(clip);
                paint_review_identity(&painter, &layout, id, name, scale, egui::Color32::WHITE);
            });
            textures.finish(&mut output);
            output.shapes.into_iter().filter_map(|shape| {
                if let egui::Shape::Text(t) = shape.shape {
                    let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                    Some((t.galley.job.text.clone(), t.galley.elided, rect, shape.clip_rect))
                } else {
                    None
                }
            }).collect::<Vec<_>>()
        };
        let normal = paint_title(42, Some("Hades II"), 360.0, 1.0);
        assert_eq!(normal.len(), 1);
        assert_eq!(normal[0].0, "Hades II  ·  #42");
        assert!(!normal[0].1);
        let unnamed = paint_title(42, None, 360.0, 1.0);
        assert_eq!(unnamed.len(), 1);
        assert_eq!(unnamed[0].0, "#42");
        assert!(!unnamed[0].1);
        let first = "A very long game title with the same prefix ".repeat(8) + "One";
        let second = "A very long game title with the same prefix ".repeat(8) + "Two";
        for (id, name, expected) in [
            (4_294_967_295, first.as_str(), "#4294967295"),
            (4_294_967_294, second.as_str(), "#4294967294"),
        ] {
            for (width, scale) in [(300.0, 1.0), (200.0, 1.25), (122.0, 1.5)] {
                let shapes = paint_title(id, Some(name), width, scale);
                let id_shape = shapes.iter().find(|shape| shape.0 == expected).expect("separate AppId");
                assert!(!id_shape.1, "AppId was elided");
                assert!(id_shape.3.contains_rect(id_shape.2), "AppId was clipped");
                assert!(id_shape.2.right() <= width - 20.0 * scale + 0.01);
                if width == 300.0 {
                    assert!(shapes.iter().any(|shape| shape.0 == name && shape.1), "keep the visible name prefix when there is room");
                }
                for title in shapes.iter().filter(|shape| shape.0 != expected) {
                    assert!(title.1);
                    assert!(title.2.right() < id_shape.2.left());
                }
            }
        }
    }

    #[test]
    fn detail_renders_distinct_root_causes_for_no_servers_mrc_denied_and_terminal_403() {
        let no_servers = detail(
            "No eligible Steam content servers available for download region (cell 47, 12 returned).",
        );
        let mrc_denied = detail(
            "Steam denied manifest access for depot 553421 (EResult 15).",
        );
        let terminal_403 = detail(
            "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready.",
        );
        let network = detail("download failed: error sending request");

        assert_ne!(no_servers, network);
        assert_ne!(mrc_denied, network);
        assert_ne!(terminal_403, network);
        assert_ne!(no_servers, terminal_403);
        assert_ne!(mrc_denied, terminal_403);
        assert!(!terminal_403.contains("Retrying on another server"));
    }

    #[test]
    fn confirm_buttons_suppress_outer_ring_only_in_steam_skin_when_focused() {
        use crate::bigpicture::focus::{Focus, Place};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use crate::bigpicture::steam_skin_views::{STEAM_BORDER_SUBTLE, STEAM_SURFACE_ELEVATED};
        use egui::{Rect, vec2};

        let (foc_fill, foc_fg, foc_bw, foc_bc) = steam_cancel_button_style(true);
        assert_eq!(foc_fill, SpPalette::DANGER);
        assert_eq!(foc_fg, SpPalette::HIGH_EMPHASIS);
        assert_eq!(foc_bw, 2.0);
        assert_eq!(foc_bc, SpPalette::FOCUS_BG);

        let (unfoc_fill, unfoc_fg, unfoc_bw, unfoc_bc) = steam_cancel_button_style(false);
        assert_eq!(unfoc_fill, STEAM_SURFACE_ELEVATED);
        assert_eq!(unfoc_fg, egui::Color32::from_rgb(0xe9, 0x6b, 0x6b));
        assert_eq!(unfoc_bw, 1.0);
        assert_eq!(unfoc_bc, STEAM_BORDER_SUBTLE);

        let count_ring_shapes = |steam_skin: bool, focused_btn: Option<usize>| -> usize {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(640.0, 320.0));
            let back_id = Id::unique("bp-dl-confirm-back-test");
            let cancel_id = Id::unique("bp-dl-confirm-cancel-test");
            let other_id = Id::unique("bp-dl-confirm-other-test");
            let back_rect = Rect::from_min_size(pos2(24.0, 60.0), vec2(260.0, 56.0));
            let cancel_rect = Rect::from_min_size(pos2(24.0, 140.0), vec2(260.0, 56.0));
            let other_rect = Rect::from_min_size(pos2(320.0, 60.0), vec2(200.0, 56.0));
            let mut focus = Focus::default();
            focus.current = Some(match focused_btn {
                Some(0) => back_id,
                Some(1) => cancel_id,
                _ => other_id,
            });
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let back_hit = focus.item(ui, back_id, back_rect, screen, Place::Page);
                    suppress_confirm_ring(&mut focus, steam_skin, back_hit.focused);
                    let cancel_hit = focus.item(ui, cancel_id, cancel_rect, screen, Place::Page);
                    suppress_confirm_ring(&mut focus, steam_skin, cancel_hit.focused);
                    focus.item(ui, other_id, other_rect, screen, Place::Page);
                    focus.paint_ring(ui, &ui::Theme::default(), 1.0, 4.0, screen);
                },
            );
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, Some(0)), 0);
        assert_eq!(count_ring_shapes(true, Some(1)), 0);
        assert!(count_ring_shapes(true, None) > 0);
        assert!(count_ring_shapes(false, Some(0)) > 0);
        assert!(count_ring_shapes(false, Some(1)) > 0);
    }

    #[test]
    fn w36_cancel_geometry_keeps_warning_and_two_complete_hit_targets() {
        for (w, h) in [(1920.0, 900.0), (1280.0, 590.0), (852.0, 480.0), (500.0, 320.0)] {
            let view = egui::Rect::from_min_size(pos2(11.0, 27.0), egui::vec2(w, h));
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for state in [QueueVisualState::Empty, QueueVisualState::Queued, QueueVisualState::Active,
                    QueueVisualState::Paused, QueueVisualState::OfflineRetry] {
                    let card = d01_cancel_modal_rect(view, scale, has_transfer_metrics(state));
                    let layout = steam_cancel_layout(card, scale, state).unwrap();
                    assert!(view.contains_rect(card));
                    assert!(card.contains_rect(layout.metrics.card) && card.contains_rect(layout.warning));
                    assert!(layout.metrics.card.bottom() < layout.warning.top());
                    assert!(layout.warning.bottom() < layout.stop.top());
                    assert!(layout.keep.width() >= 43.99 && layout.stop.height() >= 43.99);
                    assert!(cancel_buttons_visible(layout.keep, layout.stop, card));
                    let clipped = egui::Rect::from_min_max(card.min, pos2(card.right(), layout.stop.bottom() - 1.0));
                    assert!(!cancel_buttons_visible(layout.keep, layout.stop, clipped));
                }
            }
        }
        let tiny = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(90.0, 80.0));
        assert!(steam_cancel_layout(tiny, 1.5, QueueVisualState::Active).is_none());
    }

    #[test]
    fn w51_cancel_warning_is_measured_in_full_before_destructive_action() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=egui::Rect::from_min_size(pos2(0.0,0.0),egui::vec2(1280.0,720.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()}, |ui| {
            let text="Synthetic notice line one.\nSynthetic notice line two.\nSynthetic notice line three.\nSynthetic notice line four.";
            for (w,h) in [(1280.0,720.0),(852.0,480.0),(500.0,320.0)] {
                let view=egui::Rect::from_min_size(pos2(0.0,0.0),egui::vec2(w,h));
                for scale in [1.0,1.25,1.42,1.5] {
                    let card=d01_cancel_modal_rect(view,scale,true);
                    let p=ui.painter().with_clip_rect(view);
                    let (layout,left,galley)=fitted_cancel_warning(&p,card,scale,QueueVisualState::Active,text)
                        .expect("full four-line warning fits the supported viewport");
                    assert!(!galley.elided && galley.rows.len() >= 4);
                    let r=egui::Align2::LEFT_CENTER.anchor_size(pos2(left,layout.warning.center().y),galley.size());
                    assert!(layout.warning.contains_rect(r) && layout.warning.bottom() < layout.stop.top());
                }
            }
            let tiny=egui::Rect::from_min_size(pos2(0.0,0.0),egui::vec2(90.0,80.0));
            assert!(fitted_cancel_warning(ui.painter(),tiny,1.5,QueueVisualState::Active,text).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_storage_result_receipt_cannot_cross_new_task_or_destination() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.steam_id = 7;
        state.launch_epoch = 3;
        let d = DownloadStatus { app_id: 17, phase: model::DownloadPhase::Failed,
            error: Some("No space available on the selected drive".into()),
            install_dir: Some("fixture/volume-a/game".into()), ..Default::default() };
        state.downloads.insert(17,d.clone());
        let r = NativeTransferResult { owner:7, login_epoch:3, app:17, job:12, outcome:NativeTransferOutcome::Failed };
        let issue = Some(StorageIssue::Full);
        assert_eq!(current_terminal_receipt(&state,&d,Some(r)),Some(r));
        assert_eq!(current_terminal_receipt(&state,&d,Some(NativeTransferResult{login_epoch:2,..r})),None);
        assert_eq!(current_terminal_receipt(&state,&d,Some(NativeTransferResult{outcome:NativeTransferOutcome::Completed,..r})),None);
        let base=result_focus_key(7,3,17,Outcome::Failed,false);
        let key=result_task_key(base,r,issue,&d);
        assert_eq!(key,result_task_key(base,r,issue,&d));
        assert_ne!(key,result_task_key(base,NativeTransferResult{job:13,..r},issue,&d));
        assert_ne!(key,result_task_key(base,r,Some(StorageIssue::Unavailable),&d));
        let mut replacement=d.clone(); replacement.install_dir=Some("fixture/volume-b/game".into());
        assert_ne!(key,result_task_key(base,r,issue,&replacement));
        assert_eq!(current_terminal_receipt(&state,&replacement,Some(r)),None);
        state.download_queue.push(17);
        assert_eq!(current_terminal_receipt(&state,&d,Some(r)),None);
        state.download_queue.clear();
        state.downloads.insert(17, DownloadStatus { app_id:17, phase:model::DownloadPhase::Downloading, ..Default::default() });
        assert_eq!(current_terminal_receipt(&state,&d,Some(r)),None);
    }


    #[test]
    fn w53_terminal_result_rejects_stale_hint_after_empty_and_keeps_fresh_input() {
        use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Sense, vec2};
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let view = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0));
        let rect = Rect::from_min_size(egui::pos2(32.0, 40.0), vec2(180.0, 48.0));
        let a = result_contact_key(result_focus_key(7, 4, 17, Outcome::Failed, true), 11);
        let b = result_contact_key(result_focus_key(7, 4, 24, Outcome::Failed, true), 11);
        let again = result_contact_key(result_focus_key(7, 4, 24, Outcome::Failed, true), 12);
        let render = |key: Option<Id>, events: Vec<Event>, controller: bool, fresh: bool| {
            let mut activated = false;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), events, focused: true,
                ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                if let Some(key) = key {
                    let response = ui.interact(rect, key, Sense::click());
                    let hit = super::super::Hit { focused: controller, activated: controller || response.clicked(),
                        glow: 0.0, response: Some(response) };
                    activated = terminal_result_input(ui,key,rect,view,false,controller,fresh,&hit);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            activated
        };
        let pointer = |pressed| Event::PointerButton { pos: rect.center(), button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        assert!(!render(Some(a), vec![], false, false));
        assert!(!render(Some(a), vec![Event::PointerMoved(rect.center()),pointer(true)], false, false));
        assert!(!render(None, vec![], false, false)); // all results empty
        assert!(!render(Some(b), vec![pointer(false)], false, false)); // old A up cannot open B
        assert!(!render(Some(b), vec![], false, false));
        // Stable B is now the ordinary fallback focus. A synthesized footer
        // hint / repeated Enter is a Focus press but not a fresh controller edge.
        assert!(!render(Some(b), vec![], true, false), "stale activation may not open the replacement app");
        assert!(render(Some(b), vec![], true, true));
        // After Back a new visit must first register the actual contact.
        assert!(!render(Some(again), vec![], true, true));
        assert!(!render(Some(again), vec![], false, false));
        assert!(!render(Some(again), vec![Event::PointerMoved(rect.center()),pointer(true)], false, false));
        assert!(render(Some(again), vec![pointer(false)], false, false), "same-row fresh touch/pointer remains valid");
    }

    #[test]
    fn w51_result_focus_cannot_cross_login_visit_or_terminal_state() {
        let id=result_focus_key(2,3,17,Outcome::Completed,false);
        assert_ne!(result_contact_key(id,4),result_contact_key(id,6));
        assert_eq!(id,result_focus_key(2,3,17,Outcome::Completed,false));
        for other in [result_focus_key(2,5,17,Outcome::Completed,false),
            result_focus_key(2,3,17,Outcome::Canceled,false),
            result_focus_key(2,3,17,Outcome::Failed,true),
            result_focus_key(3,3,17,Outcome::Completed,false)] {
            assert_ne!(id,other);
        }
    }

    #[test]
    fn w36_cancel_open_does_not_let_stale_a_dismiss_default_focus() {
        assert!(!keep_requested(true, false, true, false, false));
        assert!(!keep_requested(false, true, true, false, false));
        assert!(keep_requested(false, false, true, false, false));
        assert!(keep_requested(true, true, false, true, false));
        assert!(keep_requested(true, true, false, false, true));
        assert_eq!(cancel_decision(false, false, true, true, true, true), Some(CancelDecision::Dismiss));
    }

    #[test]
    fn w36_queue_cancel_prefers_next_surviving_identity_then_previous() {
        let queue = [12, 17, 0, 17, 22, 25];
        assert_eq!(queued_cancel_neighbors(&queue, 17).collect::<Vec<_>>(), vec![22,25,12]);
        assert_eq!(queued_cancel_neighbors(&queue, 17).find(|&id| id != 22), Some(25));
        assert_eq!(queued_cancel_neighbors(&queue, 17).find(|&id| id < 20), Some(12));
        assert_eq!(queued_cancel_neighbors(&[17], 17).next(), None);
        assert_eq!(queued_cancel_neighbors(&queue, 8).next(), None);
    }

    #[test]
    fn sh5_d01_cancel_modal_rect_centers_and_clamps_across_viewports() {
        for (w, h, s) in [(1920.0, 1080.0, 1.5), (1280.0, 720.0, 1.0), (500.0, 320.0, 1.0)] {
            let view = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(w, h));
            for has_bar in [false, true] {
                let card = d01_cancel_modal_rect(view, s, has_bar);
                assert!(view.contains_rect(card), "card {card:?} must fit inside {view:?}");
                assert!((card.center().x - view.center().x).abs() < 0.5);
                assert!((card.center().y - view.center().y).abs() < 0.5);
                assert!(card.width() > 0.0 && card.height() > 0.0);
            }
        }
    }
    } // native-only test fixtures
}
