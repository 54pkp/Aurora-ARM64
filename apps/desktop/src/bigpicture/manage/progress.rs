//! Transfer summary. Only Downloads owns download recovery and queue actions.
use client::download::{TransferActivity, TransferPause, TransferReadback, held::Reason};
use crate::builtin::downloads::{NativeQueueFrame, NativeTransferOutcome};
use model::{DownloadPhase, DownloadStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TransferLifecycle {
    #[default]
    Idle,
    Queued,
    Active,
    Paused,
    Finishing,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferEvent {
    Enqueue,
    Start,
    Pause,
    Resume,
    BeginFinishing,
    Complete,
    Cancel,
    Fail,
    Clear,
}

impl TransferLifecycle {
    fn transition(self, event: TransferEvent) -> Self {
        match (self, event) {
            (_, TransferEvent::Clear) => Self::Idle,
            (Self::Idle | Self::Completed | Self::Cancelled | Self::Failed, TransferEvent::Enqueue) => Self::Queued,
            (Self::Idle | Self::Queued | Self::Completed | Self::Cancelled | Self::Failed, TransferEvent::Start) => Self::Active,
            (Self::Active, TransferEvent::Pause) => Self::Paused,
            (Self::Paused, TransferEvent::Resume) => Self::Active,
            (Self::Active, TransferEvent::BeginFinishing) => Self::Finishing,
            (Self::Active | Self::Finishing, TransferEvent::Complete) => Self::Completed,
            (Self::Queued | Self::Active | Self::Paused, TransferEvent::Cancel) => Self::Cancelled,
            (Self::Active | Self::Paused | Self::Finishing, TransferEvent::Fail) => Self::Failed,
            // Finishing cannot be paused or cancelled; invalid transitions keep current state.
            (state, _) => state,
        }
    }

    fn shows_progress_bar(self) -> bool {
        matches!(self, Self::Active | Self::Paused | Self::Finishing)
    }
}

pub(super) fn is_cancelled_error(error: Option<&str>) -> bool {
    error.map(str::trim).is_some_and(|s| {
        s.eq_ignore_ascii_case("cancelled")
            || s.eq_ignore_ascii_case("canceled")
            || s.eq_ignore_ascii_case("download canceled.")
            || s.eq_ignore_ascii_case("download cancelled.")
            || s.trim_end_matches('.').eq_ignore_ascii_case("operation cancelled")
            || s.trim_end_matches('.').eq_ignore_ascii_case("operation canceled")
    })
}

fn is_active_download(d: &DownloadStatus) -> bool {
    !matches!(
        d.phase,
        DownloadPhase::Queued | DownloadPhase::Done | DownloadPhase::Failed
    )
}

// A verify is a separate operation; a pause receipt for this AppId only
// describes its download worker, not verification or publication.
fn is_paused_download(status: &DownloadStatus) -> bool {
    status.paused && matches!(
        status.phase,
        DownloadPhase::Preparing | DownloadPhase::Checking | DownloadPhase::Downloading
    )
}

fn transfer_activity(activity: TransferActivity) -> &'static str {
    use TransferActivity::*;
    match activity {
        Preparing => "Preparing…",
        Checking => "Checking existing files…",
        Downloading => "Downloading",
        DiskWrite | DiskReuse => "Writing to disk",
        Waiting => "Waiting for content servers…",
        Paused(TransferPause::Gameplay) => "Downloads paused while you play",
        Paused(_) => "Paused",
        Offline => "Offline",
        Finishing => "Finishing…",
        LocalVerify => "Verifying files…",
        Failed => "The last download did not finish.",
        Queued => "Queued",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferPresentation {
    Observed(TransferReadback),
    Pending(TransferActivity),
}

// Match the current job admitted by Downloads, not an AppId-only historical
// DownloadStatus. A worker may legitimately have no first admitted sample.
fn scoped_worker_transfer(
    owner: model::SteamId, epoch: u64, id: model::AppId,
    worker: Option<(model::AppId, u64)>, frame: Option<&NativeQueueFrame>,
    online: bool, pause: Option<TransferPause>,
) -> Option<TransferPresentation> {
    let (app, job) = worker?;
    if owner == 0 || epoch == 0 || id == 0 || app != id || job == 0 { return None; }
    // A terminal result is independently scoped to the exact same job, not
    // an error from the previous worker for this AppId.
    if let Some(result) = frame.and_then(|frame| frame.last_result)
        .filter(|result| (result.owner, result.login_epoch, result.app, result.job)
            == (owner, epoch, app, job))
    {
        return Some(TransferPresentation::Pending(match result.outcome {
            NativeTransferOutcome::Completed => TransferActivity::Finishing,
            NativeTransferOutcome::Cancelled | NativeTransferOutcome::Failed => TransferActivity::Failed,
        }));
    }
    if let Some(metrics) = frame.filter(|frame| frame.worker == Some((app, job)))
        .and_then(|frame| frame.current)
        .filter(|sample| (sample.owner, sample.login_epoch, sample.app, sample.job)
            == (owner, epoch, app, job))
        .map(|sample| sample.metrics)
    {
        return Some(TransferPresentation::Observed(metrics));
    }
    // Hold may precede the first progress receipt. It is a current worker
    // condition, not a licence to borrow the previous worker's byte counters.
    Some(TransferPresentation::Pending(if let Some(reason) = pause {
        TransferActivity::Paused(reason)
    } else if !online {
        TransferActivity::Offline
    } else {
        TransferActivity::Preparing
    }))
}

fn property_worker_pause(gameplay: bool, storage: bool) -> Option<TransferPause> {
    match (gameplay, storage) {
        (true, false) => Some(TransferPause::Gameplay),
        (false, true) => Some(TransferPause::Storage),
        (true, true) => Some(TransferPause::Unspecified),
        (false, false) => None,
    }
}

/// The queue/held row or a worker can take ownership before the new job's
/// first progress tick. A verification is independent of the download queue.
pub(super) fn current_download(
    download: Option<&DownloadStatus>,
    queued: bool,
    held: bool,
    worker: bool,
) -> Option<&DownloadStatus> {
    download.filter(|status| {
        status.verifying()
            || if queued || held {
                worker && is_active_download(status)
            } else {
                !worker || is_active_download(status)
            }
    })
}

pub(super) fn lifecycle_from_status(
    download: Option<&DownloadStatus>,
    queued: bool,
    worker: bool,
) -> TransferLifecycle {
    if let Some(d) = download {
        return match d.phase {
            DownloadPhase::Verifying => TransferLifecycle::Active,
            DownloadPhase::Finishing => TransferLifecycle::Finishing,
            DownloadPhase::Preparing | DownloadPhase::Checking | DownloadPhase::Downloading => {
                if is_paused_download(d) {
                    TransferLifecycle::Paused
                } else {
                    TransferLifecycle::Active
                }
            }
            DownloadPhase::Queued => {
                if worker {
                    TransferLifecycle::Active
                } else if queued {
                    TransferLifecycle::Queued
                } else if is_cancelled_error(d.error.as_deref()) {
                    TransferLifecycle::Cancelled
                } else if d.error.is_some() {
                    TransferLifecycle::Failed
                } else {
                    TransferLifecycle::Idle
                }
            }
            DownloadPhase::Done => {
                if d.error.is_none() {
                    TransferLifecycle::Completed
                } else if is_cancelled_error(d.error.as_deref()) {
                    TransferLifecycle::Cancelled
                } else {
                    TransferLifecycle::Failed
                }
            }
            DownloadPhase::Failed => {
                if is_cancelled_error(d.error.as_deref()) {
                    TransferLifecycle::Cancelled
                } else {
                    TransferLifecycle::Failed
                }
            }
        };
    }
    if worker {
        TransferLifecycle::Active
    } else if queued {
        TransferLifecycle::Queued
    } else {
        TransferLifecycle::Idle
    }
}

fn reconcile_lifecycle(previous: TransferLifecycle, observed: TransferLifecycle) -> TransferLifecycle {
    if previous == observed {
        return previous;
    }
    let event = match observed {
        TransferLifecycle::Idle => TransferEvent::Clear,
        TransferLifecycle::Queued => TransferEvent::Enqueue,
        TransferLifecycle::Active => {
            if previous == TransferLifecycle::Paused {
                TransferEvent::Resume
            } else {
                TransferEvent::Start
            }
        }
        TransferLifecycle::Paused => TransferEvent::Pause,
        TransferLifecycle::Finishing => TransferEvent::BeginFinishing,
        TransferLifecycle::Completed => TransferEvent::Complete,
        TransferLifecycle::Cancelled => TransferEvent::Cancel,
        TransferLifecycle::Failed => TransferEvent::Fail,
    };
    let stepped = previous.transition(event);
    if stepped == observed {
        stepped
    } else {
        // Engine snapshot is authoritative when the page opens mid-transfer or skips intermediate phases.
        observed
    }
}

fn observe_lifecycle(
    ctx: &egui::Context,
    owner: model::SteamId,
    id: model::AppId,
    download: Option<&DownloadStatus>,
    queued: bool,
    worker: bool,
) -> TransferLifecycle {
    let observed = lifecycle_from_status(download, queued, worker);
    let key = egui::Id::unique(("bp-manage-progress-lifecycle", owner, id));
    ctx.data_mut(|data| {
        let previous = data.get_temp::<TransferLifecycle>(key).unwrap_or_default();
        let next = reconcile_lifecycle(previous, observed);
        if next == TransferLifecycle::Idle {
            data.remove::<TransferLifecycle>(key);
        } else {
            data.insert_temp(key, next);
        }
        next
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Summary {
    Moving((u64, u64)),
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    MoveAwaitingStorage,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveTerminal(local::manage::MovePhase, Option<local::odin_storage::StorageError>),
    BackingUp((u64, u64)),
    Restoring((u64, u64)),
    Transfer(&'static str, (u64, u64)),
    TransferReceived(&'static str, u64),
    PendingTransfer(&'static str),
    Queued(usize),
    Paused,
    PausedFailure,
    Waiting,
    Unverified,
    Review,
    Incomplete,
}

impl Summary {
    fn storage(state: &client::State, id: model::AppId) -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scoped = accepted_move(state, id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(p) = scoped.filter(|p| !p.phase.is_terminal()) {
            return Some(Self::Moving((p.done_bytes, p.total_bytes)));
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let use_legacy = true;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let use_legacy = scoped.is_none();
        if let Some(p) = state.moving.get(&id).filter(|_| use_legacy) {
            return Some(Self::Moving((p.done_bytes, p.total_bytes)));
        }
        if let Some(p) = state.backing_up.get(&id) {
            return Some(Self::BackingUp((p.done_bytes, p.total_bytes)));
        }
        state.restoring.as_ref().filter(|p| p.app_id == id)
            .map(|p| Self::Restoring((p.done_bytes, p.total_bytes)))
    }

    fn read(
        storage: Option<Self>,
        download: Option<&DownloadStatus>,
        held: Option<(&Reason, bool)>,
        queue_index: Option<usize>,
        transfer: Option<TransferPresentation>,
    ) -> Option<Self> {
        if storage.is_some() {
            return storage;
        }
        // Local verification is independent of the network-worker queue and
        // must not inherit its pause, offline state, or wire denominator.
        if let Some(d) = download.filter(|d| d.verifying()) {
            return Some(Self::Transfer("Verifying files…", (d.disk_done, d.disk_total)));
        }
        if let Some(TransferPresentation::Observed(metrics)) = transfer {
            let label = transfer_activity(metrics.phase);
            return Some(match metrics.phase {
                TransferActivity::Failed => Self::Incomplete,
                TransferActivity::LocalVerify => Self::Transfer(label, (metrics.disk.done, metrics.disk.total.unwrap_or(0))),
                _ => match metrics.network.total {
                    Some(total) => Self::Transfer(label, (metrics.network.done, total)),
                    None => Self::TransferReceived(label, metrics.network.done),
                },
            });
        }
        // A saved/queued request supersedes the previous session result.
        if let Some((reason, has_target)) = held {
            return Some(match reason {
                Reason::PausedFailure(_) => Self::PausedFailure,
                Reason::Paused => Self::Paused,
                Reason::Legacy => Self::Unverified,
                _ if !has_target => Self::Unverified,
                Reason::Saved => Self::Waiting,
                _ => Self::Review,
            });
        }
        if let Some(index) = queue_index {
            return Some(Self::Queued(index + 1));
        }
        if let Some(TransferPresentation::Pending(activity)) = transfer {
            return Some(Self::PendingTransfer(transfer_activity(activity)));
        }
        // Cancellation also reports Failed. Neither this phase nor an error
        // string proves the old request can be retried.
        download
            .filter(|d| d.phase == DownloadPhase::Failed || d.error.is_some())
            .map(|_| Self::Incomplete)
    }

    fn bytes(self) -> Option<(u64, u64)> {
        match self {
            Self::Moving((done, total)) | Self::BackingUp((done, total))
            | Self::Restoring((done, total)) | Self::Transfer(_, (done, total)) if total > 0 => Some((done.min(total), total)),
            _ => None,
        }
    }

    fn received_bytes(self) -> Option<u64> {
        match self {
            Self::TransferReceived(_, done) => Some(done),
            _ => None,
        }
    }

    fn progress_fraction(self) -> Option<f32> {
        let (done, total) = self.bytes()?;
        let frac = (done as f64 / total as f64) as f32;
        Some(if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 })
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn with_move_storage(self, verified: bool) -> Self {
        if matches!(self, Self::Moving(_)) && !verified { Self::MoveAwaitingStorage } else { self }
    }

    fn opens_downloads(self) -> bool {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if matches!(self, Self::MoveAwaitingStorage) { return false; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(self, Self::MoveTerminal(..)) { return false; }
        !matches!(self, Self::Moving(_) | Self::BackingUp(_) | Self::Restoring(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiptLocation<'a> {
    CurrentOrAppWide,
    Other(&'a std::path::Path),
    Unknown,
}

// Downloads are keyed by AppId. With an exact copy selected, a receipt
// without its destination is not proof that the bytes belong to that copy.
fn receipt_location<'a>(
    selected: Option<&std::path::Path>,
    selection_unavailable: bool,
    target: Option<&'a std::path::Path>,
) -> ReceiptLocation<'a> {
    if selected.is_none() && !selection_unavailable {
        return ReceiptLocation::CurrentOrAppWide;
    }
    match target {
        Some(target) if Some(target) == selected => ReceiptLocation::CurrentOrAppWide,
        Some(target) => ReceiptLocation::Other(target),
        None => ReceiptLocation::Unknown,
    }
}

fn transfer_receipt_label(location: ReceiptLocation<'_>, label: String, known_app_phase: bool) -> String {
    use i18n::t;

    let scope = match location {
        ReceiptLocation::CurrentOrAppWide => return label,
        ReceiptLocation::Other(path) => {
            t!("Another installation has a task in Downloads: {path}", path = path.display())
        }
        ReceiptLocation::Unknown => {
            t!("Open Downloads to check which installation this task belongs to.").to_owned()
        }
    };
    if known_app_phase {
        // Scope stays explicit, but don't erase an independently verified
        // local verify or app-wide pending-worker phase. Copy-specific byte
        // counters remain suppressed.
        format!("{scope}\n{label}")
    } else {
        scope
    }
}

// A worker can own the app after dequeue but before its first progress event.
pub(super) fn worker_active(state: &client::State, id: model::AppId) -> bool {
    Summary::storage(state, id).is_some()
        || crate::builtin::downloads::held_ui::worker_active(state, id)
}

fn needs_storage(reason: Option<&Reason>, paused_on_drive: bool) -> bool {
    paused_on_drive || matches!(reason, Some(Reason::Storage(_) | Reason::PausedFailure(Some(_))))
}

fn can_act(bp: &super::BigPicture, ui: &egui::Ui, f: &super::Frame, id: model::AppId) -> bool {
    can_act_in(bp, ui, f, super::super::Page::GameManage(id))
}

fn can_act_in(
    bp: &super::BigPicture, ui: &egui::Ui, f: &super::Frame, page: super::super::Page,
) -> bool {
    ui.is_enabled()
        && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard()
        && !bp.focus.moved
        && !f.app.exiting
        && bp.page() == page
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx())
}

/// Navigate only. The existing Storage page owns probing and refresh.
pub(super) fn storage_row(
    bp: &mut super::BigPicture,
    ui: &egui::Ui,
    f: &super::Frame,
    id: model::AppId,
    y: &mut f32,
    width: f32,
) -> bool {
    storage_row_from(bp, ui, f, id, y, width, false)
}

pub(super) fn install_storage_row(
    bp: &mut super::BigPicture, ui: &egui::Ui, f: &super::Frame, id: model::AppId,
    y: &mut f32, width: f32,
) -> bool {
    storage_row_from(bp, ui, f, id, y, width, true)
}

fn storage_row_from(
    bp: &mut super::BigPicture, ui: &egui::Ui, f: &super::Frame, id: model::AppId,
    y: &mut f32, width: f32, install: bool,
) -> bool {
    use super::super::Page;
    use super::icons;
    use egui::{Id, Rect, pos2, vec2};
    use i18n::t;

    let state = &f.app.state;
    if state.steam_id == 0 || state.phase != client::state::Phase::LoggedIn || f.app.demo || f.app.exiting {
        return false;
    }
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, (58.0 * f.s).max(44.0)));
    let (page, key) = if install {
        (Page::Install(id), Id::unique(("install-recovery-storage", state.steam_id, id,
            state.launch_epoch, bp.page_focus_epoch)))
    } else {
        (Page::GameManage(id), Id::unique(("manage-recovery-storage", state.steam_id, id)))
    };
    let hit = super::steam_or_aurora_row(
        bp, ui, f, key, rect, icons::DRIVES, t!("Open storage settings"), "", false, false,
    );
    *y = rect.bottom() + 14.0 * f.s;
    if !transfer_row_activated(hit.activated, ui.clip_rect().intersect(f.view), rect)
        || !can_act_in(bp, ui, f, page)
    {
        return false;
    }
    let depth = bp.stack.len();
    bp.focus.pause_frame();
    bp.open_settings_at(super::super::settings::STORAGE, f.now);
    bp.stack.len() > depth && bp.page() == Page::Settings
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn accepted_move(state: &client::State, id: model::AppId) -> Option<&client::odin_storage::MoveSnapshot> {
    state.move_status(id).filter(|snapshot| {
        snapshot.ticket.app() == id && snapshot.ticket.matches_session(state.steam_id, state.launch_epoch)
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_phase_label(phase: local::manage::MovePhase) -> &'static str {
    use i18n::t;
    use local::manage::MovePhase::*;
    match phase {
        Preparing => t!("Preparing move…"),
        Copying => t!("Moving game…"),
        CopiedSourceRetained => t!("Verifying moved files…"),
        Publishing | Committing => t!("Finishing move…"),
        StopRequested => t!("Stopping move…"),
        Cancelled => t!("Move canceled."),
        CancelledSourceRetained => t!("Move canceled after copying. Check both libraries before trying again."),
        Completed => t!("Move complete."),
        Failed => t!("Move did not finish. Check both libraries before trying again."),
    }
}

#[cfg(test)]
#[test]
fn move_status_distinguishes_stopping_publishing_and_terminal_outcomes() {
    use local::manage::MovePhase::*;
    assert_ne!(move_phase_label(StopRequested), move_phase_label(Publishing));
    assert_ne!(move_phase_label(Cancelled), move_phase_label(CancelledSourceRetained));
    assert_ne!(move_phase_label(Completed), move_phase_label(Failed));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn move_terminal_label(
    phase: local::manage::MovePhase,
    failure: Option<local::odin_storage::StorageError>,
) -> String {
    use i18n::t;
    use local::{manage::MovePhase, odin_storage::StorageError};

    if phase == MovePhase::Failed {
        match failure {
            Some(StorageError::Insufficient { required, available }) => {
                return t!("Not enough space: need {need}, {free} free",
                    need = super::install::capacity_bound(required, true),
                    free = super::install::capacity_bound(available, false));
            }
            Some(error) => return crate::builtin::library::install_storage::message(error).to_owned(),
            None => {}
        }
    }
    move_phase_label(phase).to_owned()
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn ui_w38_move_terminal_uses_the_typed_reason_only_for_failed() {
    use i18n::t;
    use local::{manage::MovePhase::*, odin_storage::StorageError};

    let required = 80 * 1024 * 1024;
    let available = required - 1;
    let space = StorageError::Insufficient { required, available };
    assert_eq!(
        move_terminal_label(Failed, Some(space)),
        t!(
            "Not enough space: need {need}, {free} free",
            need = format!("80.0 {}", t!("MB")),
            free = format!("79.9 {}", t!("MB"))
        ),
    );
    assert_eq!(
        move_terminal_label(Failed, Some(StorageError::Unavailable)),
        crate::builtin::library::install_storage::message(StorageError::Unavailable),
    );
    assert_eq!(move_terminal_label(Failed, None), move_phase_label(Failed));
    for phase in [StopRequested, Publishing, Cancelled, CancelledSourceRetained, Completed] {
        assert_eq!(move_terminal_label(phase, Some(space)), move_phase_label(phase));
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn move_status_for_copy(
    label: String, source: &std::path::Path, destination: &std::path::Path,
) -> String {
    use i18n::t;
    // Both directions belong to the accepted ticket, independent of the
    // currently selected copy or discovery state. This is presentation only.
    let from = t!("Move from {path}", path = source.display());
    let to = source.file_name().map(|folder| destination.join("steamapps/common").join(folder));
    let to = to.as_deref().unwrap_or(destination);
    format!("{label}\n{from}\n{}", t!("Move to {path}", path = to.display()))
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w47_move_status_keeps_a_long_original_copy_distinct() {
    use i18n::t;
    use std::path::Path;
    let source = Path::new("/fixture/removable/long_original_library_name/steamapps/common/FakeGame");
    let destination = Path::new("/fixture/other/really_long_accepted_destination_library");
    let target = destination.join("steamapps/common/FakeGame");
    let text = t!("Moving game…").to_string();
    assert_eq!(
        move_status_for_copy(text.clone(), source, destination),
        format!("{text}\n{}\n{}", t!("Move from {path}", path = source.display()),
            t!("Move to {path}", path = target.display())),
    );
}

fn transfer_status_galley(p: &egui::Painter, text: &str, font: egui::FontId, width: f32)
    -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font,
        egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

fn transfer_row_activated(activated: bool, clip: egui::Rect, rect: egui::Rect) -> bool {
    // Focus registers offscreen/partially visible items for scrolling. Neither
    // a button press nor a touch on a sliver can open a transfer review there.
    activated && rect.is_positive() && clip.contains_rect(rect)
}

pub(super) fn downloads_recovery_id(
    owner: model::SteamId,
    epoch: u64,
    id: model::AppId,
) -> egui::Id {
    egui::Id::unique(("bp-manage-downloads", owner, epoch, id))
}

fn open_downloads_recovery(bp: &mut super::BigPicture, now: f64) -> bool {
    use super::super::{Page, Tab, tab_id};

    let depth = bp.stack.len();
    // A nested visit preserves the exact parent and resets old action
    // geometry. Enter without inheriting any remembered transfer action.
    bp.focus.pause_frame();
    bp.open(Page::Tab(Tab::Downloads), now);
    if bp.stack.len() <= depth || bp.page() != Page::Tab(Tab::Downloads) {
        return false;
    }
    bp.focus.current = Some(tab_id(Tab::Downloads));
    true
}

/// Return true when opening a review or leaving Manage so the old page stops registering actions.
pub(super) fn show(
    bp: &mut super::BigPicture,
    ui: &egui::Ui,
    f: &super::Frame,
    id: model::AppId,
    y: &mut f32,
    width: f32,
) -> bool {
    use super::{icons, paint, w};
    use egui::{Rect, pos2, vec2};
    use i18n::t;

    // Query only the already published native readback. This closure sends
    // no command and reads no new worker data; Downloads owns the same-job
    // admission and the transfer_readback online/game/storage pause logic.
    let native = if f.app.state.held.worker().is_some_and(|(app, _)| app == id) {
        let app = &mut *f.app;
        let env = extensions::Env {
            state: &app.state, local: &app.local, theme: &app.prefs.theme,
            zoom: app.prefs.zoom, client: &app.client, actions: &mut *f.actions,
        };
        app.registry.with_ext::<crate::builtin::downloads::Downloads, _>(
            "downloads", env, |downloads, cx| downloads.native_queue_frame(cx.state),
        ).flatten()
    } else { None };
    let state = &f.app.state;
    let held = state.held.rows.iter().find(|row| row.request.app_id == id);
    let storage = Summary::storage(state, id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scoped_move = accepted_move(state, id);
    let queue_index = state.download_queue.iter().position(|app| *app == id);
    let worker = crate::builtin::downloads::held_ui::worker_active(state, id);
    let download = current_download(state.downloads.get(&id), queue_index.is_some(), held.is_some(), worker);
    let lifecycle = observe_lifecycle(ui.ctx(), state.steam_id, id, download, queue_index.is_some(), worker);
    let pause = property_worker_pause(state.held.paused_for_game(id),
        state.held.paused.as_ref().is_some_and(|(app, _)| *app == id));
    let transfer = (state.phase == client::state::Phase::LoggedIn && state.account != "demo"
        && !f.app.demo && !state.download_held(id) && queue_index.is_none())
        .then(|| scoped_worker_transfer(state.steam_id, state.launch_epoch, id,
            state.held.worker(), native.as_ref(), state.online(), pause)).flatten();
    let summary = Summary::read(
        storage,
        download,
        held.map(|row| (&row.reason, row.request.target.is_some())),
        queue_index,
        transfer,
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let summary = summary.or_else(|| {
        let snapshot = scoped_move?;
        snapshot.phase.is_terminal().then(|| Summary::MoveTerminal(snapshot.phase, snapshot.storage_failure()))
    });
    let Some(summary) = summary else {
        return false;
    };
    // Keep the underlying worker busy. Uncertain discovery only withdraws
    // its displayed bytes and Stop affordance; it is not a worker failure,
    // a cancelled move, or permission to offer a new install.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let summary = summary.with_move_storage(scoped_move.is_none_or(|snapshot|
        snapshot.phase.is_terminal() || super::move_ui::move_mounts_observed(f, &snapshot.ticket)));

    let selected_copy = bp.installation(f.app, id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let missing_choice = bp.slot.active(id) && selected_copy.is_none();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let missing_choice = false;
    let location = match summary {
        Summary::Transfer(..) | Summary::TransferReceived(..) | Summary::Incomplete => receipt_location(
            selected_copy.map(|game| game.install_dir.as_path()),
            missing_choice,
            download.and_then(|status| status.install_dir.as_deref()),
        ),
        Summary::PendingTransfer(_) => receipt_location(
            selected_copy.map(|game| game.install_dir.as_path()), missing_choice, None),
        Summary::Paused | Summary::PausedFailure | Summary::Waiting | Summary::Review | Summary::Unverified => {
            receipt_location(
                selected_copy.map(|game| game.library.as_path()),
                missing_choice,
                held.filter(|row| row.request.target.is_some()).map(|row| row.request.library.as_path()),
            )
        }
        _ => ReceiptLocation::CurrentOrAppWide,
    };
    let same_copy = location == ReceiptLocation::CurrentOrAppWide;
    let mut text = match summary {
        Summary::BackingUp(_) => t!("Backing up game files…").to_owned(),
        Summary::Restoring(_) => t!("Restoring game files…").to_owned(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Summary::Moving(_) => scoped_move.map(|snapshot| move_phase_label(snapshot.phase))
            .unwrap_or_else(|| t!("Moving game…")).to_owned(),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Summary::Moving(_) => t!("Moving game…").to_owned(),
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Summary::MoveAwaitingStorage => t!("Move status pending. Check both libraries.").to_owned(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Summary::MoveTerminal(phase, failure) => move_terminal_label(phase, failure),
        Summary::Transfer(key, _) | Summary::TransferReceived(key, _) | Summary::PendingTransfer(key) => {
            let storage_pause = match transfer {
                Some(TransferPresentation::Observed(metrics)) => metrics.phase == TransferActivity::Paused(TransferPause::Storage),
                Some(TransferPresentation::Pending(activity)) => activity == TransferActivity::Paused(TransferPause::Storage),
                None => false,
            };
            // The shared readback deliberately treats simultaneous storage and
            // gameplay markers as Unspecified, not a single inferred cause.
            if storage_pause && !download.is_some_and(DownloadStatus::verifying) {
                crate::builtin::downloads::held_ui::pause_error(&state.held, id)
                    .unwrap_or_else(|| i18n::tr(key).to_owned())
            } else {
                i18n::tr(key).to_owned()
            }
        },
        Summary::Queued(n) => t!("Queued · position {n}", n = n),
        Summary::Paused => t!("Paused").to_owned(),
        Summary::PausedFailure => {
            let detail = held.map(|row| crate::builtin::downloads::held_ui::hold_reason(&row.reason));
            match detail {
                Some(msg) if !msg.trim().is_empty() => format!(
                    "{}  ·  {}",
                    t!("Download paused after an error. Resume or review in Downloads."),
                    msg
                ),
                _ => t!("Download paused after an error. Resume or review in Downloads.").to_owned(),
            }
        }
        Summary::Review => held
            .map(|row| crate::builtin::downloads::held_ui::hold_reason(&row.reason))
            .unwrap_or_else(|| t!("Review the pending task in Downloads first.").to_owned()),
        Summary::Waiting => t!("Waiting for the library or automatic downloads").to_owned(),
        Summary::Unverified => t!("The original download location could not be verified.").to_owned(),
        Summary::Incomplete => download
            .and_then(|d| d.error.as_deref())
            .map(crate::builtin::downloads::held_ui::failure_detail)
            .unwrap_or_else(|| t!("The last download did not finish.").to_owned()),
    };
    let verifying = matches!(summary, Summary::Transfer(..))
        && download.is_some_and(DownloadStatus::verifying);
    text = transfer_receipt_label(location, text, verifying || matches!(summary, Summary::PendingTransfer(_)));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(snapshot) = scoped_move {
        let ticket = &snapshot.ticket;
        let destination = ticket.selection().destination_requested();
        if matches!(summary, Summary::Moving(_) | Summary::MoveAwaitingStorage) {
            text = move_status_for_copy(text, ticket.source_path(), destination);
        } else if snapshot.phase.is_terminal() {
            let phase = move_phase_label(snapshot.phase);
            let detail = move_terminal_label(snapshot.phase, snapshot.storage_failure());
            let label = if detail == phase { detail } else { format!("{phase}\n{detail}") };
            let result = move_status_for_copy(label, ticket.source_path(), destination);
            if matches!(summary, Summary::MoveTerminal(..)) {
                text = result;
            } else if matches!(summary, Summary::Incomplete) && same_copy {
                // A retained failure belongs to Downloads, not the newer or
                // separately scoped Move receipt. Keep both reasons visible.
                text = format!("{result}\n{}\n{text}", t!("The last download did not finish."));
            }
        }
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let show_bar = same_copy && (storage.is_some() || lifecycle.shows_progress_bar());
    let bytes = show_bar.then(|| summary.bytes()).flatten();
    let fraction = show_bar.then(|| summary.progress_fraction()).flatten();
    if let Some((done, total)) = bytes {
        text.push_str(&format!("  ·  {} / {}", ui::bytes(done), ui::bytes(total)));
    } else if same_copy && let Some(done) = summary.received_bytes() {
        text.push_str(&format!("  ·  {}", t!("{size} downloaded", size = ui::bytes(done))));
    }
    let steam_skin = f.is_steam_skin();
    let c_text = if steam_skin {
        crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS
    } else {
        f.t.text
    };
    // Reasons and the original-copy path can be unbroken strings. Lay out
    // the full text within the actual body width before registering the next
    // progress/Stop/storage row; no horizontal overflow or clipped suffix.
    let galley = transfer_status_galley(ui.painter(), &text, w::font_medium(21.0 * s), width);
    *y = paint::line_galley(ui.painter(), pos2(left, *y), egui::Align2::LEFT_TOP,
        &text, galley, c_text).bottom() + 12.0 * s;
    if let Some(frac) = fraction {
        let bar = Rect::from_min_size(pos2(left, *y), vec2(width, 9.0 * s));
        if steam_skin {
            crate::bigpicture::steam_ui::modals::zoo::paint_zoo_progress_bar(
                ui.painter(), bar, Some(frac), 0.0, s,
            );
        } else {
            paint::bar(ui, &f.t, bar, frac, false);
        }
        *y = bar.bottom() + 12.0 * s;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(summary, Summary::Moving(_))
        && let Some(snapshot) = super::move_ui::stoppable_move(bp, ui, f, id)
    {
        let row = Rect::from_min_size(pos2(left, *y), vec2(width, (58.0 * s).max(44.0)));
        let hit = super::steam_or_aurora_row(
            bp, ui, f, super::move_ui::stop_row_id(&snapshot.ticket), row,
            icons::X, t!("Stop move"), "", false, false,
        );
        *y = row.bottom() + 14.0 * s;
        if transfer_row_activated(hit.activated, ui.clip_rect().intersect(f.view), row)
            && can_act(bp, ui, f, id)
            && super::move_ui::open_stop_review(bp, ui, f, id)
        {
            return true;
        }
    }
    if !summary.opens_downloads() {
        return false;
    }
    let row = Rect::from_min_size(pos2(left, *y), vec2(width, (58.0 * s).max(44.0)));
    let hit = super::steam_or_aurora_row(
        bp,
        ui,
        f,
        downloads_recovery_id(state.steam_id, state.launch_epoch, id),
        row,
        icons::DOWNLOAD,
        t!("Open Downloads"),
        "",
        false,
        false,
    );
    *y = row.bottom() + 14.0 * s;
    if transfer_row_activated(hit.activated, ui.clip_rect().intersect(f.view), row)
        && can_act(bp, ui, f, id)
        && open_downloads_recovery(bp, f.now)
    {
        return true;
    }
    let reason = held.filter(|_| matches!(summary, Summary::Review | Summary::PausedFailure))
        .map(|row| &row.reason);
    let paused_on_drive = download.is_some_and(is_paused_download)
        && state.held.paused.is_some_and(|(app, _)| app == id);
    // Storage is a navigation-only escape for a real drive issue, even if
    // the affected copy disappeared while paused.
    needs_storage(reason, paused_on_drive) && storage_row(bp, ui, f, id, y, width)
}

#[cfg(test)]
#[test]
fn storage_route_requires_a_real_storage_problem() {
    assert!(needs_storage(Some(&Reason::Storage("offline".into())), false));
    assert!(needs_storage(Some(&Reason::PausedFailure(Some("full".into()))), false));
    assert!(needs_storage(None, true));
    assert!(!needs_storage(Some(&Reason::PausedFailure(None)), false));
    assert!(!needs_storage(Some(&Reason::NotReady), false));
    assert!(!needs_storage(Some(&Reason::Paused), false));
    assert!(!needs_storage(None, false));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_manage_failure_returns_to_selected_game() {
        use crate::bigpicture::{BigPicture, Page, Tab, focus::Place};
        use client::{Event, State};
        use egui::{Id, Rect, pos2, vec2};

        // Real navigation retires old geometry. First register and choose
        // the opener, then reveal it on a distinct neutral frame before a
        // fresh A may activate. Never bypass Focus's restored-page fence.
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let activate = |bp: &mut BigPicture, key: Id| {
            let rect = Rect::from_min_size(pos2(12.0, 12.0), vec2(120.0, 48.0));
            let mut activated = 0;
            for press in [false, false, true] {
                let _ = ctx.run_ui(Default::default(), |ui| {
                    bp.focus.begin(ui, None, press);
                    let other = rect.translate(vec2(0.0, 64.0));
                    assert!(!bp.focus.item(ui, key.with("other"), other, ui.clip_rect(), Place::Page).activated);
                    let hit = bp.focus.item(ui, key, rect, ui.clip_rect(), Place::Page);
                    assert_eq!(hit.activated, press);
                    activated += usize::from(hit.activated);
                    bp.focus.end(&[key], key);
                    assert!(bp.focus.exists(key));
                    assert_eq!(bp.focus.current, Some(key));
                });
            }
            assert_eq!(activated, 1, "one fresh press after actual opener reveal");
        };
        let mut bp = BigPicture { active: true, ..Default::default() };
        let mut state = State::default();
        let id = 71u32;
        let tile = Id::unique(("bp-lib", id));
        let manage = Id::unique(("bp-game-manage", id));
        assert!(bp.navigate(&ctx, "library", None));
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        activate(&mut bp, tile);
        bp.open(Page::Game(id), 1.0);
        assert_eq!(bp.page(), Page::Game(id));
        activate(&mut bp, manage);
        bp.open(Page::GameManage(id), 2.0);
        let Page::GameManage(selected) = bp.page() else { panic!("expected Manage") };
        bp.manage.refresh_if_needed(selected, None, &[], false);
        assert_eq!(bp.manage.app_id, Some(id));

        // No move or held request. A failure belongs only to its own game.
        let summary = |s: &State| {
            let index = s.download_queue.iter().position(|app| *app == selected);
            Summary::read(None, s.downloads.get(&selected), None, index, None)
        };
        let failed = |app_id| Event::Download(DownloadStatus {
            app_id,
            phase: DownloadPhase::Failed,
            ..Default::default()
        });
        state.apply(&failed(72));
        assert_eq!(summary(&state), None);
        state.apply(&Event::DownloadQueue(vec![72, id]));
        assert_eq!(summary(&state), Some(Summary::Queued(2)));
        state.apply(&Event::DownloadQueue(vec![72]));
        state.apply(&failed(id));
        assert_eq!(summary(&state), Some(Summary::Incomplete));
        assert!(summary(&state).unwrap().opens_downloads());
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(id));
        assert_eq!(bp.focus.current, Some(manage));
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(tile));
    }

    #[test]
    fn move_precedes_old_results_and_never_offers_download_actions() {
        let old = DownloadStatus {
            phase: DownloadPhase::Failed,
            ..Default::default()
        };
        let moving = Summary::read(Some(Summary::Moving((12, 10))), Some(&old), None, None, None).unwrap();
        assert!(!moving.opens_downloads());
        assert_eq!(moving.bytes(), Some((10, 10)));
        assert_eq!(Summary::Moving((1, 0)).bytes(), None);
    }

    #[test]
    fn w52_cross_device_move_withdraws_old_bytes_without_revealing_download_actions() {
        let download = DownloadStatus { phase: DownloadPhase::Failed, ..Default::default() };
        let active = Summary::Moving((16, 64));
        assert_eq!(active.with_move_storage(true).bytes(), Some((16, 64)));
        let pending = Summary::read(Some(active), Some(&download), None, None, None)
            .unwrap().with_move_storage(false);
        assert_eq!(pending, Summary::MoveAwaitingStorage);
        assert_eq!(pending.bytes(), None);
        assert_eq!(pending.progress_fraction(), None);
        assert!(!pending.opens_downloads());
        assert_eq!(Summary::Paused.with_move_storage(false), Summary::Paused);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        for phase in [local::manage::MovePhase::Cancelled, local::manage::MovePhase::Failed] {
            let result = Summary::MoveTerminal(phase, None);
            assert_eq!(result.with_move_storage(false), result);
            assert!(!result.opens_downloads());
        }
    }

    #[test]
    fn verification_uses_disk_counters_even_with_a_held_download() {
        let d = DownloadStatus {
            phase: DownloadPhase::Verifying,
            downloaded: 12,
            download_total: 23,
            disk_done: 3,
            disk_total: 7,
            ..Default::default()
        };
        let summary = Summary::read(None, Some(&d), Some((&Reason::Paused, true)), None, None).unwrap();
        assert_eq!(summary, Summary::Transfer("Verifying files…", (3, 7)));
        assert!(summary.opens_downloads());
    }

    #[test]
    fn paused_worker_stays_paused_and_unknown_size_has_no_bar() {
        let mut d = DownloadStatus {
            phase: DownloadPhase::Downloading,
            paused: true,
            ..Default::default()
        };
        assert_eq!(Summary::read(None, Some(&d), None, None, Some(TransferPresentation::Observed(client::download::transfer_readback(&d, true, None)))).unwrap().bytes(), None);
        d.downloaded = 6;
        d.download_total = 12;
        assert_eq!(
            Summary::read(None, Some(&d), None, None, Some(TransferPresentation::Observed(client::download::transfer_readback(&d, true, None)))),
            Some(Summary::Transfer("Paused", (6, 12)))
        );
        assert!(d.paused);
    }

    #[test]
    fn w52_property_transfer_readback_preserves_wire_unknown_and_real_pause() {
        let mut d = DownloadStatus {
            app_id: 42, phase: DownloadPhase::Downloading,
            downloaded: 10, download_total: 100, speed: 1024,
            disk_done: 80, disk_total: 100, disk_speed: 5,
            ..Default::default()
        };
        let observed = |d: &DownloadStatus, online, pause| Summary::read(
            None, Some(d), None, None,
            Some(TransferPresentation::Observed(client::download::transfer_readback(d, online, pause))),
        ).unwrap();
        assert_eq!(observed(&d, true, None), Summary::Transfer("Downloading", (10, 100)));
        assert_eq!(observed(&d, false, None), Summary::Transfer("Offline", (10, 100)));
        assert_eq!(observed(&d, true, property_worker_pause(true, false)),
            Summary::Transfer("Downloads paused while you play", (10, 100)));
        assert_eq!(observed(&d, false, property_worker_pause(false, true)),
            Summary::Transfer("Paused", (10, 100)));
        assert_eq!(observed(&d, true, property_worker_pause(true, true)),
            Summary::Transfer("Paused", (10, 100)));
        // A measured 80% local disk counter must not substitute for the wire total.
        d.download_total = 0;
        let unknown = observed(&d, true, None);
        assert_eq!(unknown, Summary::TransferReceived("Downloading", 10));
        assert_eq!(unknown.received_bytes(), Some(10));
        assert_eq!(unknown.bytes(), None);
        assert_eq!(unknown.progress_fraction(), None);
        d.downloaded = 0;
        d.disk_done = 0;
        d.disk_total = 0;
        d.disk_speed = 0;
        d.speed = 0;
        let unknown = observed(&d, true, None);
        assert_eq!(unknown, Summary::TransferReceived("Waiting for content servers…", 0));
        assert_eq!(unknown.progress_fraction(), None);
        // A raw active row without any admitted transfer must not regain bytes.
        assert_eq!(Summary::read(None, Some(&d), None, None, None), None);
    }

    #[test]
    fn w52_property_transfer_requires_current_worker_and_pause_before_first_sample() {
        use crate::builtin::downloads::{NativeTransfer, NativeTransferResult};
        let id = 42;
        let owner = 7;
        let epoch = 11;
        let worker = Some((id, 9));
        let d = DownloadStatus {
            app_id: id, phase: DownloadPhase::Downloading,
            downloaded: 10, download_total: 100, speed: 1024,
            ..Default::default()
        };
        let metrics = client::download::transfer_readback(&d, true, None);
        let sample = NativeTransfer { owner, login_epoch: epoch, app: id, job: 9, metrics,
            cancellable: false, pausable: false, resumable: false };
        let mut frame = NativeQueueFrame {
            worker, current: Some(sample), upcoming: Vec::new(),
            queue_published: true, catalog_ready: true, last_result: None,
        };
        assert_eq!(scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None),
            Some(TransferPresentation::Observed(metrics)));
        for stale in [
            NativeTransfer { job: 8, ..sample },
            NativeTransfer { owner: 8, ..sample },
            NativeTransfer { login_epoch: 10, ..sample },
            NativeTransfer { app: id + 1, ..sample },
        ] {
            frame.current = Some(stale);
            let pending = scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None);
            assert_eq!(pending, Some(TransferPresentation::Pending(TransferActivity::Preparing)));
            let summary = Summary::read(None, Some(&d), None, None, pending).unwrap();
            assert_eq!(summary, Summary::PendingTransfer("Preparing…"));
            assert_eq!(summary.bytes(), None);
            assert_eq!(summary.received_bytes(), None);
        }
        frame.current = Some(sample);
        frame.worker = Some((id, 8));
        assert_eq!(scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None),
            Some(TransferPresentation::Pending(TransferActivity::Preparing)));
        assert_eq!(scoped_worker_transfer(owner, epoch, id, Some((id+1, 9)), Some(&frame), true, None), None);
        assert_eq!(scoped_worker_transfer(owner, 0, id, worker, Some(&frame), true, None), None);
        let before = scoped_worker_transfer(owner, epoch, id, worker, None, false, property_worker_pause(true, false));
        assert_eq!(Summary::read(None, None, None, None, before), Some(Summary::PendingTransfer("Downloads paused while you play")));
        let scope = i18n::t!("Open Downloads to check which installation this task belongs to.");
        let label = i18n::t!("Downloads paused while you play");
        assert_eq!(transfer_receipt_label(ReceiptLocation::Unknown, label.to_owned(), true),
            format!("{scope}\n{label}"));
        let offline = scoped_worker_transfer(owner, epoch, id, worker, None, false, None);
        assert_eq!(Summary::read(None, None, None, None, offline), Some(Summary::PendingTransfer("Offline")));
        let paused = scoped_worker_transfer(owner, epoch, id, worker, None, true, property_worker_pause(false, true));
        assert_eq!(Summary::read(None, Some(&d), None, None, paused).unwrap().progress_fraction(), None);
        frame.worker = worker;
        frame.current = None;
        frame.last_result = Some(NativeTransferResult { owner, login_epoch: epoch, app: id, job: 9,
            outcome: NativeTransferOutcome::Failed });
        let failed = scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None);
        assert_eq!(Summary::read(None, None, None, None, failed), Some(Summary::PendingTransfer("The last download did not finish.")));
        frame.last_result = Some(NativeTransferResult { job: 8, ..frame.last_result.unwrap() });
        assert_eq!(scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None),
            Some(TransferPresentation::Pending(TransferActivity::Preparing)));
    }

    #[test]
    fn held_and_queued_rows_supersede_a_failed_attempt() {
        let old = DownloadStatus {
            phase: DownloadPhase::Failed,
            paused: true,
            ..Default::default()
        };
        let row = |reason: &Reason, target| Summary::read(None, Some(&old), Some((reason, target)), None, None);
        assert_eq!(row(&Reason::PausedFailure(None), true), Some(Summary::PausedFailure));
        assert_eq!(row(&Reason::Paused, true), Some(Summary::Paused));
        assert_eq!(row(&Reason::Saved, true), Some(Summary::Waiting));
        assert_eq!(row(&Reason::Storage("offline".into()), true), Some(Summary::Review));
        assert_eq!(row(&Reason::NotReady, false), Some(Summary::Unverified));
        assert_eq!(Summary::read(None, Some(&old), None, Some(2), None), Some(Summary::Queued(3)));
    }

    #[test]
    fn failure_and_cancellation_offer_navigation_only() {
        for message in ["cancelled", "offline"] {
            let d = DownloadStatus {
                phase: DownloadPhase::Failed,
                error: Some(message.into()),
                ..Default::default()
            };
            let summary = Summary::read(None, Some(&d), None, None, None).unwrap();
            assert_eq!(summary, Summary::Incomplete);
            assert!(summary.opens_downloads());
            assert_eq!(summary.bytes(), None);
        }
    }

    #[test]
    fn idle_and_finished_work_leave_no_stale_controls() {
        let done = DownloadStatus {
            phase: DownloadPhase::Done,
            ..Default::default()
        };
        assert_eq!(Summary::read(None, Some(&done), None, None, None), None);
        assert_eq!(Summary::read(None, None, None, None, None), None);
    }
}

#[cfg(test)]
#[test]
fn w52_move_queue_receipt_only_belongs_to_the_exact_selected_copy() {
    let sd = std::path::Path::new("/fixture/sd/steamapps/common/Game");
    let internal = std::path::Path::new("/fixture/internal/steamapps/common/Game");
    assert_eq!(receipt_location(Some(sd), false, Some(internal)), ReceiptLocation::Other(internal));
    assert_eq!(receipt_location(Some(internal), false, Some(internal)), ReceiptLocation::CurrentOrAppWide);
    assert_eq!(receipt_location(Some(sd), false, None), ReceiptLocation::Unknown);
    assert_eq!(receipt_location(None, true, Some(internal)), ReceiptLocation::Other(internal));
    assert_eq!(receipt_location(None, true, None), ReceiptLocation::Unknown);
    assert_eq!(receipt_location(None, false, None), ReceiptLocation::CurrentOrAppWide);
}

#[cfg(test)]
#[test]
fn w52_move_queue_ignores_retired_results_before_the_first_worker_tick() {
    for phase in [DownloadPhase::Failed, DownloadPhase::Done, DownloadPhase::Queued] {
        let old = DownloadStatus {
            phase,
            downloaded: 9,
            download_total: 10,
            error: Some("old fixture".into()),
            ..Default::default()
        };
        for (queued, held, worker) in [(true, false, false), (false, true, false), (false, false, true)] {
            let download = current_download(Some(&old), queued, held, worker);
            assert!(download.is_none());
            assert_eq!(
                lifecycle_from_status(download, queued || held, worker),
                if worker { TransferLifecycle::Active } else { TransferLifecycle::Queued }
            );
        }
    }

    let mut active = DownloadStatus {
        phase: DownloadPhase::Downloading,
        paused: true,
        ..Default::default()
    };
    assert!(current_download(Some(&active), true, false, false).is_none());
    assert!(current_download(Some(&active), false, true, false).is_none());
    assert_eq!(
        lifecycle_from_status(current_download(Some(&active), false, false, true), false, true),
        TransferLifecycle::Paused
    );
    active.phase = DownloadPhase::Verifying;
    assert!(current_download(Some(&active), true, true, false).is_some());
}

#[cfg(test)]
#[test]
fn w52_move_queue_downloads_back_restores_the_exact_manage_origin() {
    use crate::bigpicture::{BigPicture, Page, Tab, tab_id};
    let id = 72;
    let mut bp = BigPicture { active: true, ..Default::default() };
    bp.tab = Tab::Library;
    bp.open(Page::Game(id), 1.0);
    bp.open(Page::GameManage(id), 2.0);
    let opener = downloads_recovery_id(8, 4, id);
    bp.focus.current = Some(opener);

    assert!(open_downloads_recovery(&mut bp, 3.0));
    assert_eq!(bp.page(), Page::Tab(Tab::Downloads));
    assert_eq!(bp.focus.current, Some(tab_id(Tab::Downloads)));
    assert_eq!(bp.stack.len(), 3);

    bp.back(4.0);
    assert_eq!(bp.page(), Page::GameManage(id));
    assert_eq!(bp.focus.current, Some(opener));
    bp.back(5.0);
    assert_eq!(bp.page(), Page::Game(id));
}

#[cfg(test)]
#[test]
fn local_storage_progress_supersedes_previous_download_failure() {
    let mut state = client::State::default();
    state.apply(&client::Event::BackupProgress { app_id: 1, done_bytes: 3, total_bytes: 6 });
    state.apply(&client::Event::RestoreProgress { app_id: 2, name: "Demo".into(), done_bytes: 4, total_bytes: 7 });
    let failed = DownloadStatus { phase: DownloadPhase::Failed, ..Default::default() };
    let current = |id| Summary::read(Summary::storage(&state, id), Some(&failed), None, None, None).unwrap();
    assert_eq!(current(1), Summary::BackingUp((3, 6)));
    assert_eq!(current(2), Summary::Restoring((4, 7)));
    assert!(!current(2).opens_downloads());
    assert_eq!(current(3), Summary::Incomplete);
}

#[cfg(test)]
#[test]
fn queued_phase_shows_queue_position_without_stale_progress_bar() {
    let queued = DownloadStatus {
        app_id: 77,
        phase: DownloadPhase::Queued,
        downloaded: 500,
        download_total: 1000,
        ..Default::default()
    };
    let summary = Summary::read(None, Some(&queued), None, Some(1), None).expect("queued summary");
    assert_eq!(summary, Summary::Queued(2));
    assert_eq!(summary.bytes(), None);
    assert_eq!(summary.progress_fraction(), None);

    // A dequeued/cancelled Queued status with no error leaves nothing stale behind.
    assert_eq!(Summary::read(None, Some(&queued), None, None, None), None);
    assert_eq!(lifecycle_from_status(Some(&queued), true, false), TransferLifecycle::Queued);
    assert!(!TransferLifecycle::Queued.shows_progress_bar());
    assert_eq!(lifecycle_from_status(Some(&queued), false, false), TransferLifecycle::Idle);
}

#[cfg(test)]
#[test]
fn cancel_resume_and_completion_transitions_leave_zero_stale_bars() {
    // Pause -> Resume -> Finishing -> Completed lifecycle.
    let mut state = TransferLifecycle::Idle;
    state = state.transition(TransferEvent::Enqueue);
    assert_eq!(state, TransferLifecycle::Queued);
    assert!(!state.shows_progress_bar());

    state = state.transition(TransferEvent::Start);
    assert_eq!(state, TransferLifecycle::Active);
    assert!(state.shows_progress_bar());

    state = state.transition(TransferEvent::Pause);
    assert_eq!(state, TransferLifecycle::Paused);
    assert!(state.shows_progress_bar());

    state = state.transition(TransferEvent::Resume);
    assert_eq!(state, TransferLifecycle::Active);
    assert!(state.shows_progress_bar());

    state = state.transition(TransferEvent::BeginFinishing);
    assert_eq!(state, TransferLifecycle::Finishing);
    assert!(state.shows_progress_bar());
    // Finishing refuses pause and cancel transitions.
    assert_eq!(state.transition(TransferEvent::Pause), TransferLifecycle::Finishing);
    assert_eq!(state.transition(TransferEvent::Cancel), TransferLifecycle::Finishing);

    state = state.transition(TransferEvent::Complete);
    assert_eq!(state, TransferLifecycle::Completed);
    assert!(!state.shows_progress_bar());

    // Active -> Cancel leaves zero progress bar, and can cleanly restart later.
    let cancelled = TransferLifecycle::Active.transition(TransferEvent::Cancel);
    assert_eq!(cancelled, TransferLifecycle::Cancelled);
    assert!(!cancelled.shows_progress_bar());
    assert_eq!(cancelled.transition(TransferEvent::Enqueue), TransferLifecycle::Queued);
    assert_eq!(cancelled.transition(TransferEvent::Start), TransferLifecycle::Active);

    // Paused -> Cancel also transitions cleanly to Cancelled.
    assert_eq!(
        TransferLifecycle::Paused.transition(TransferEvent::Cancel),
        TransferLifecycle::Cancelled
    );

    // Reconciling live status snapshots tracks cancellation and completion cleanly.
    let active_dl = DownloadStatus {
        phase: DownloadPhase::Downloading,
        downloaded: 40,
        download_total: 100,
        ..Default::default()
    };
    let paused_dl = DownloadStatus { paused: true, ..active_dl.clone() };
    let cancelled_dl = DownloadStatus {
        phase: DownloadPhase::Failed,
        error: Some("cancelled".into()),
        downloaded: 40,
        download_total: 100,
        ..Default::default()
    };
    let done_dl = DownloadStatus {
        phase: DownloadPhase::Done,
        downloaded: 100,
        download_total: 100,
        ..Default::default()
    };

    let s1 = reconcile_lifecycle(TransferLifecycle::Idle, lifecycle_from_status(Some(&active_dl), false, true));
    assert_eq!(s1, TransferLifecycle::Active);
    let s2 = reconcile_lifecycle(s1, lifecycle_from_status(Some(&paused_dl), false, true));
    assert_eq!(s2, TransferLifecycle::Paused);
    let s3 = reconcile_lifecycle(s2, lifecycle_from_status(Some(&active_dl), false, true));
    assert_eq!(s3, TransferLifecycle::Active);
    let s4 = reconcile_lifecycle(s3, lifecycle_from_status(Some(&cancelled_dl), false, false));
    assert_eq!(s4, TransferLifecycle::Cancelled);
    assert!(!s4.shows_progress_bar());
    let s5 = reconcile_lifecycle(TransferLifecycle::Finishing, lifecycle_from_status(Some(&done_dl), false, false));
    assert_eq!(s5, TransferLifecycle::Completed);
    assert!(!s5.shows_progress_bar());
}

#[cfg(test)]
#[test]
fn progress_fraction_clamps_and_handles_large_transfers() {
    let huge = 64 * 1024 * 1024 * 1024u64;
    assert_eq!(Summary::Moving((huge / 2, huge)).progress_fraction(), Some(0.5));
    assert_eq!(Summary::Moving((huge + 50, huge)).progress_fraction(), Some(1.0));
    assert_eq!(Summary::Moving((0, 0)).progress_fraction(), None);
    assert_eq!(Summary::Incomplete.progress_fraction(), None);
    assert_eq!(Summary::Queued(1).progress_fraction(), None);
}

#[cfg(test)]
#[test]
fn progress_fraction_clamps_extreme_u64_and_paused_failure_hides_bar() {
    assert_eq!(Summary::Transfer("Downloading", (u64::MAX, u64::MAX)).progress_fraction(), Some(1.0));
    assert_eq!(Summary::Transfer("Downloading", (u64::MAX, 100)).progress_fraction(), Some(1.0));
    assert_eq!(Summary::Transfer("Downloading", (0, u64::MAX)).progress_fraction(), Some(0.0));
    assert_eq!(Summary::PausedFailure.progress_fraction(), None);
    assert_eq!(Summary::PausedFailure.bytes(), None);
    assert!(Summary::PausedFailure.opens_downloads());
}


#[cfg(test)]
#[test]
fn installed_file_conflicts_follow_real_storage_work_not_download_history() {
    let mut state = client::State::default();
    state.apply(&client::Event::BackupProgress { app_id: 1, done_bytes: 0, total_bytes: 8 });
    state.apply(&client::Event::RestoreProgress { app_id: 2, name: "Fixture".into(), done_bytes: 0, total_bytes: 8 });
    assert!(worker_active(&state, 1));
    assert!(worker_active(&state, 2));
    assert!(!worker_active(&state, 3));
}

#[cfg(test)]
#[test]
fn w50_transfer_failure_unbroken_reason_wraps_before_the_next_action() {
    let ctx = egui::Context::default();
    let reason = format!("{}\n{}", "longsyntheticfailure".repeat(25), "exact original copy");
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for s in [1.0, 1.42, 1.5] {
            let width = 250.0;
            let galley = transfer_status_galley(ui.painter(), &reason, egui::FontId::proportional(21.0*s), width);
            assert!(!galley.elided && galley.rows.len() > 3);
            assert!(galley.size().x <= width + 0.1);
            assert!(galley.size().y > 3.0 * 21.0 * s);
        }
    });
    out.textures_delta.clear();
}

#[cfg(test)]
#[test]
fn w52_move_verify_keeps_its_phase_beside_an_unscoped_receipt() {
    use i18n::t;

    let mut status = DownloadStatus {
        phase: DownloadPhase::Verifying,
        paused: true,
        downloaded: 35,
        download_total: 100,
        disk_done: 60,
        disk_total: 200,
        ..Default::default()
    };
    assert!(!is_paused_download(&status));
    assert_eq!(
        Summary::read(None, Some(&status), Some((&Reason::Paused, true)), None, None),
        Some(Summary::Transfer("Verifying files…", (60, 200))),
    );
    assert_eq!(lifecycle_from_status(Some(&status), true, false), TransferLifecycle::Active);

    let selected = std::path::Path::new("/fixture/chosen/steamapps/common/Game");
    let unknown = receipt_location(Some(selected), false, None);
    let scope = t!("Open Downloads to check which installation this task belongs to.");
    let phase = t!("Verifying files…");
    assert_eq!(transfer_receipt_label(unknown, phase.to_owned(), true), format!("{scope}\n{phase}"));
    assert_eq!(transfer_receipt_label(unknown, "fixture download error".to_owned(), false), scope);

    status.phase = DownloadPhase::Finishing;
    assert!(!is_paused_download(&status));
    assert_eq!(transfer_activity(client::download::transfer_readback(&status, true, None).phase), "Finishing…");
    status.phase = DownloadPhase::Downloading;
    assert!(is_paused_download(&status));
    assert_eq!(transfer_activity(client::download::transfer_readback(&status, true, None).phase), "Paused");
}

#[cfg(test)]
#[test]
fn w52_move_transfer_actions_wait_for_a_full_row_after_long_text() {
    use egui::{Align2, FontId, Rect, pos2, vec2};

    let context = egui::Context::default();
    let path = format!("/fixture/{}/{}", "selected-volume".repeat(24), u64::MAX);
    let label = format!("Moving game…\n{path}\n{} / {}", u64::MAX - 1, u64::MAX);
    let mut frame = context.run_ui(Default::default(), |ui| {
        for scale in [1.0, 1.42, 1.5] {
            let width = 248.0;
            let origin = pos2(10.0, 20.0);
            let text = transfer_status_galley(ui.painter(), &label, FontId::proportional(21.0 * scale), width);
            assert!(!text.elided && text.rows.len() > 3);
            let row_top = Align2::LEFT_TOP.anchor_size(origin, text.size()).bottom() + 33.0 * scale;
            let row = Rect::from_min_size(pos2(origin.x, row_top), vec2(width, (58.0 * scale).max(44.0)));
            let clip = Rect::from_min_max(pos2(origin.x, row.top() - 100.0), pos2(row.right(), row.center().y));
            assert!(clip.intersects(row));
            assert!(!transfer_row_activated(true, clip, row));
            let revealed = row.translate(vec2(0.0, -row.height()));
            assert!(transfer_row_activated(true, clip, revealed));
            assert!(!transfer_row_activated(false, clip, revealed));
        }
    });
    frame.textures_delta.clear();
}
