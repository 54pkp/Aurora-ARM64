//! Transfer summary. Only Downloads owns download recovery and queue actions.
use client::download::{TransferActivity, TransferPause, TransferReadback, held::{PausedFailureCause, Reason}};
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
    super::is_cancelled_transfer_error(error)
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
    epoch: u64,
    id: model::AppId,
    download: Option<&DownloadStatus>,
    queued: bool,
    worker: bool,
) -> TransferLifecycle {
    let observed = lifecycle_from_status(download, queued, worker);
    let key = egui::Id::unique(("bp-manage-progress-lifecycle", owner, epoch, id));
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

// One display watermark per proven job and destination, never per AppId alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeterAxis {
    Payload,
    Disk,
    PostWireDisk,
}

type BytePair = (u64, u64);

#[derive(Clone, Copy)]
struct ReceiptSample {
    stage: u8,
    label: &'static str,
    meter: Option<(MeterAxis, BytePair)>,
    received: Option<u64>,
}

#[derive(Clone, Copy)]
struct ReceiptReadout {
    label: &'static str,
    bytes: Option<BytePair>,
    received: Option<u64>,
    stale_stage: bool,
}

#[derive(Clone, Default)]
struct ReceiptWatermark {
    job: u64,
    target: Option<std::path::PathBuf>,
    stage: u8,
    label: &'static str,
    last: [Option<BytePair>; 3],
    last_received: Option<u64>,
}

impl ReceiptWatermark {
    fn observe(
        &mut self,
        job: u64,
        target: Option<&std::path::Path>,
        sample: ReceiptSample,
    ) -> ReceiptReadout {
        if self.job != job || self.target.as_deref() != target {
            *self = Self {
                job,
                target: target.map(std::path::Path::to_path_buf),
                ..Self::default()
            };
        } else if sample.stage < self.stage {
            return ReceiptReadout { label: self.label, bytes: None, received: None, stale_stage: true };
        }
        if sample.stage != self.stage {
            self.last = [None; 3];
            self.last_received = None;
        }
        self.stage = sample.stage;
        self.label = sample.label;
        let bytes = sample.meter.and_then(|(axis, (done, total))| {
            // Zero is unknown. Once payload is measured in this phase, a
            // missing payload observation cannot select the unrelated disk meter.
            if total == 0 || done > total || (axis == MeterAxis::Disk && self.last_received.is_some()) {
                // An impossible observation is not a full meter or a floor
                // for a later valid estimate.
                return None;
            }
            if (axis == MeterAxis::Payload && self.last_received.is_some_and(|old| done < old))
                || (axis == MeterAxis::PostWireDisk
                    && sample.received.zip(self.last_received).is_some_and(|(wire, old)| wire < old))
            {
                return None;
            }
            let last = &mut self.last[axis as usize];
            if last.is_some_and(|(old_done, old_total)|
                done < old_done || u128::from(done) * u128::from(old_total)
                    < u128::from(old_done) * u128::from(total))
            {
                // Don't substitute the older byte pair for a current receipt.
                return None;
            }
            *last = Some((done, total));
            if axis == MeterAxis::Payload {
                self.last_received = Some(done);
            }
            Some((done, total))
        });
        let received = sample.received.filter(|&done| self.last_received.is_none_or(|old| done >= old));
        if let Some(done) = received {
            self.last_received = Some(done);
        }
        ReceiptReadout { label: sample.label, bytes, received, stale_stage: false }
    }
}

fn observe_job_receipt(
    ctx: &egui::Context,
    key: egui::Id,
    job: u64,
    target: Option<&std::path::Path>,
    sample: ReceiptSample,
) -> ReceiptReadout {
    ctx.data_mut(|data| {
        let mut watermark = data.get_temp::<ReceiptWatermark>(key).unwrap_or_default();
        let readout = watermark.observe(job, target, sample);
        data.insert_temp(key, watermark);
        readout
    })
}

// A move is not a download job or an AppId meter. Keep the exact admitted
// source/target/device ticket across reopening a Properties view. A new
// ticket starts a new watermark even if its numerical job matches.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
struct MoveReceiptWatermark {
    ticket: client::odin_storage::MoveTicket,
    receipt: ReceiptWatermark,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn move_receipt_key(ticket: &client::odin_storage::MoveTicket) -> egui::Id {
    egui::Id::unique(("bp-manage-move-receipt", ticket.owner(), ticket.login_epoch(), ticket.app()))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observe_move_receipt(ctx: &egui::Context, key: egui::Id,
    ticket: &client::odin_storage::MoveTicket, sample: ReceiptSample) -> ReceiptReadout {
    ctx.data_mut(|data| {
        let mut entry = data.get_temp::<MoveReceiptWatermark>(key)
            .filter(|old| old.ticket == *ticket)
            .unwrap_or_else(|| MoveReceiptWatermark { ticket: ticket.clone(), receipt: ReceiptWatermark::default() });
        let result = entry.receipt.observe(ticket.job(), Some(ticket.selection().destination()), sample);
        data.insert_temp(key, entry);
        result
    })
}

// The wire total can be complete while the same job is still writing files.
// Use its separately measured disk counter, not a completed wire progress
// bar. A zero instantaneous speed does not erase known unfinished disk work.
fn post_wire_disk(metrics: TransferReadback) -> Option<(&'static str, Option<BytePair>)> {
    if metrics.network.remaining() != Some(0) {
        return None;
    }
    let label = match metrics.phase {
        TransferActivity::DiskWrite => transfer_activity(metrics.phase),
        TransferActivity::Paused(_) | TransferActivity::Offline
            if metrics.disk.remaining().is_some_and(|left| left > 0) =>
        {
            transfer_activity(metrics.phase)
        }
        TransferActivity::Waiting if metrics.disk.remaining().is_some_and(|left| left > 0) => {
            transfer_activity(TransferActivity::Finishing)
        }
        _ => return None,
    };
    Some((label, metrics.disk.total.map(|total| (metrics.disk.done, total))))
}

// Only called with the already admitted NativeQueueFrame observation.
// The underlying phase orders the job even when the readback shows a real
// pause or offline overlay. Its byte meter never substitutes disk for wire.
fn managed_download_sample(status: &DownloadStatus, observed: TransferReadback) -> Option<ReceiptSample> {
    use DownloadPhase::*;
    if status.phase == Downloading
        && let Some((label, disk)) = post_wire_disk(observed)
    {
        return Some(ReceiptSample {
            stage: 3,
            label,
            meter: disk.map(|bytes| (MeterAxis::PostWireDisk, bytes)),
            received: Some(observed.network.done),
        });
    }
    let payload = observed.network.total.map(|total| (MeterAxis::Payload, (observed.network.done, total)));
    let disk = observed.disk.total.map(|total| (MeterAxis::Disk, (observed.disk.done, total)));
    let reuse_only = payload.is_none() && observed.network.done == 0 && observed.reused_bytes > 0;
    let (stage, meter, received) = match status.phase {
        Preparing => (1, None, None),
        // An already admitted, local checking meter has its own denominator.
        Checking => (2, disk, None),
        Downloading if payload.is_some() => (3, payload, None),
        Downloading if reuse_only => (3, disk, None),
        Downloading => (3, None, Some(observed.network.done)),
        Finishing => (4, None, None),
        // Verification is independent. Terminal results come from the actor.
        Verifying | Done | Failed | Queued => return None,
    };
    Some(ReceiptSample { stage, label: transfer_activity(observed.phase), meter, received })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveReceiptStage {
    Active,
    AwaitingTerminal,
    Terminal,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_receipt_stage(phase: local::manage::MovePhase, in_flight: bool) -> MoveReceiptStage {
    // A periodic tick can sample terminal phase before MoveTerminal. Only
    // applying that terminal receipt retires the matching in-flight entry.
    match (phase.is_terminal(), in_flight) {
        (false, true) => MoveReceiptStage::Active,
        (true, false) => MoveReceiptStage::Terminal,
        _ => MoveReceiptStage::AwaitingTerminal,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_stop_phase_current(phase: local::manage::MovePhase, in_flight: bool, prior_stage: Option<u8>) -> bool {
    phase.can_cancel() && move_receipt_stage(phase, in_flight) == MoveReceiptStage::Active
        && move_sample(phase, MoveReceiptStage::Active, (0, 0))
            .is_some_and(|sample| prior_stage.is_none_or(|old| sample.stage >= old))
}

// The Stop review must use the same current-ticket phase watermark as its
// source row. A raw cancellable phase after the active marker retired is an
// unresolved receipt, not fresh cancellation authority.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn move_stop_current(ctx: &egui::Context, snapshot: &client::odin_storage::MoveSnapshot,
    in_flight: bool) -> bool {
    let ticket = &snapshot.ticket;
    let key = move_receipt_key(ticket);
    // The review can be the only surface painted when the phase changes.
    // Keep its non-cancellable observation before the review closes, so a
    // delayed Copying tick cannot reopen Stop on the return frame.
    if !snapshot.phase.can_cancel() && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && let Some(sample) = move_sample(snapshot.phase, move_receipt_stage(snapshot.phase, in_flight), (0, 0))
    {
        observe_move_receipt(ctx, key, ticket, sample);
        return false;
    }
    let prior = ctx.data(|data| data.get_temp::<MoveReceiptWatermark>(key))
        .filter(|old| old.ticket == *ticket).map(|old| old.receipt.stage);
    move_stop_phase_current(snapshot.phase, in_flight, prior)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn move_stop_pending(ctx: &egui::Context, snapshot: &client::odin_storage::MoveSnapshot,
    in_flight: bool) -> bool {
    move_stop_current(ctx, snapshot, in_flight)
        && super::move_ui::stop_already_sent(ctx, &snapshot.ticket)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_inspection_needed(
    phase: local::manage::MovePhase, in_flight: bool, original_source: bool, original_target: bool,
) -> bool {
    use local::manage::MovePhase::*;
    original_source && match move_receipt_stage(phase, in_flight) {
        MoveReceiptStage::Active => !original_target,
        MoveReceiptStage::AwaitingTerminal => true,
        MoveReceiptStage::Terminal => matches!(phase, Failed | CancelledSourceRetained)
            || (phase == Cancelled && !original_target),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_sample(
    phase: local::manage::MovePhase,
    state: MoveReceiptStage,
    bytes: BytePair,
) -> Option<ReceiptSample> {
    use local::manage::MovePhase::*;
    let (stage, label, meter) = match state {
        MoveReceiptStage::Terminal => return None,
        MoveReceiptStage::AwaitingTerminal => {
            let pending = if matches!(phase, Cancelled | CancelledSourceRetained) {
                StopRequested
            } else {
                Committing
            };
            (6, move_phase_label(pending), None)
        }
        MoveReceiptStage::Active => {
            let (stage, meter) = match phase {
                Preparing => (0, None),
                // The walked estimate can be exceeded while copying a
                // changing source before the worker's length check fails.
                // Do not clamp that contradictory observation to a full
                // meter or store it as the floor for a revised estimate.
                Copying => (1, (bytes.0 <= bytes.1).then_some((MeterAxis::Disk, bytes))),
                Publishing => (2, None),
                CopiedSourceRetained => (3, None),
                Committing => (4, None),
                StopRequested => (5, None),
                _ => return None,
            };
            (stage, move_phase_label(phase), meter)
        }
    };
    Some(ReceiptSample { stage, label, meter, received: None })
}

fn readout_fraction((done, total): BytePair) -> f32 {
    // A nearly full u64 pair can round to 1.0 when cast. Keep a full bar
    // reserved for exactly equal byte counts; it still isn't a terminal receipt.
    if done == total {
        1.0
    } else {
        ((done as f64 / total as f64) as f32).min(f32::from_bits(1.0f32.to_bits() - 1))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Summary {
    Moving((u64, u64)),
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    MoveAwaitingStorage,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    MoveAwaitingReceipt,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveTerminal(local::manage::MovePhase, Option<local::odin_storage::StorageError>),
    ArchiveBusy,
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

// Validate raw producer pairs at the presentation admission boundary.
// An active operation with unknown/inconsistent amounts stays active, but
// must not be submitted to the historical saturating formatting helper.
fn observed_progress_pair(done: u64, total: u64) -> BytePair {
    if total > 0 && done <= total { (done, total) } else { (0, 0) }
}

impl Summary {
    fn storage(state: &client::State, id: model::AppId) -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scoped = accepted_move(state, id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(p) = scoped {
            match move_receipt_stage(p.phase, state.moving.contains_key(&id)) {
                MoveReceiptStage::Active => return Some(Self::Moving(observed_progress_pair(p.done_bytes, p.total_bytes))),
                MoveReceiptStage::AwaitingTerminal => return Some(Self::MoveAwaitingReceipt),
                MoveReceiptStage::Terminal => {}
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if scoped.is_none() && state.moving.contains_key(&id) {
            // An AppId-only busy marker can prevent a second operation, but
            // cannot identify the original owner/copy/volume or its bytes.
            return Some(Self::MoveAwaitingStorage);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if let Some(p) = state.moving.get(&id) {
            return Some(Self::Moving(observed_progress_pair(p.done_bytes, p.total_bytes)));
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
        if let Some(d) = download.filter(|d| d.verifying() && d.error.is_none()) {
            return Some(Self::Transfer("Verifying files…", observed_progress_pair(d.disk_done, d.disk_total)));
        }
        if let Some(TransferPresentation::Observed(metrics)) = transfer {
            if let Some((label, disk)) = post_wire_disk(metrics) {
                return Some(Self::Transfer(label, disk.unwrap_or((0, 0))));
            }
            let label = transfer_activity(metrics.phase);
            return Some(match metrics.phase {
                TransferActivity::Failed => Self::Incomplete,
                TransferActivity::LocalVerify | TransferActivity::Checking | TransferActivity::DiskReuse => {
                    Self::Transfer(label, (metrics.disk.done, metrics.disk.total.unwrap_or(0)))
                }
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
        self.bytes().map(readout_fraction)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn with_move_storage(self, verified: bool) -> Self {
        if matches!(self, Self::Moving(_)) && !verified { Self::MoveAwaitingStorage } else { self }
    }

    fn for_archive_copy(self, verified: bool) -> Self {
        if !verified && matches!(self, Self::BackingUp(_) | Self::Restoring(_)) { Self::ArchiveBusy } else { self }
    }

    fn opens_downloads(self) -> bool {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if matches!(self, Self::MoveAwaitingStorage | Self::MoveAwaitingReceipt) { return false; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(self, Self::MoveTerminal(..)) { return false; }
        !matches!(self, Self::Moving(_) | Self::ArchiveBusy | Self::BackingUp(_) | Self::Restoring(_))
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn archive_projection(row: Summary, state: &client::State, id: model::AppId, selected: Option<&model::InstalledGame>,
    installations: &[model::InstalledGame], live: bool, volume_current: impl FnOnce(&local::odin_storage::LibraryId) -> bool) -> Summary {
    if !matches!(row, Summary::BackingUp(_) | Summary::Restoring(_)) { return row; }
    let verified = live && state.phase == client::state::Phase::LoggedIn && state.account != "demo"
        && state.archive_ticket(id, matches!(row, Summary::Restoring(_))).is_some_and(|t|
            t.proves_copy(state.steam_id, state.launch_epoch, selected, installations, volume_current));
    row.for_archive_copy(verified)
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

fn needs_storage(
    reason: Option<&Reason>,
    paused_failure_cause: Option<PausedFailureCause>,
    paused_on_drive: bool,
) -> bool {
    paused_on_drive
        || match reason {
            Some(Reason::Storage(_)) => true,
            Some(Reason::PausedFailure(_)) => paused_failure_cause == Some(PausedFailureCause::Storage),
            _ => false,
        }
}

fn storage_recovery_needed(
    summary: Summary,
    held: Option<(&Reason, Option<PausedFailureCause>)>,
    download: Option<&DownloadStatus>,
    paused: Option<(model::AppId, local::odin_storage::StorageError)>,
    id: model::AppId,
) -> bool {
    let held_for_storage = held.filter(|_| matches!(summary, Summary::Review | Summary::PausedFailure));
    let reason = held_for_storage.map(|(reason, _)| reason);
    let paused_failure_cause = held_for_storage.and_then(|(_, cause)| cause);
    let paused_on_drive = download.is_some_and(is_paused_download)
        && paused.is_some_and(|(app, _)| app == id);
    needs_storage(reason, paused_failure_cause, paused_on_drive)
}

fn manage_storage_recovery_id(owner: model::SteamId, id: model::AppId) -> egui::Id {
    egui::Id::unique(("manage-recovery-storage", owner, id))
}

fn paused_failure_text(reason: Option<&Reason>) -> String {
    use i18n::t;
    let detail = reason.map(crate::builtin::downloads::held_ui::hold_reason);
    match detail {
        Some(msg) if !msg.trim().is_empty() => format!(
            "{}  ·  {}",
            t!("Download paused after an error. Resume or review in Downloads."),
            msg
        ),
        _ => t!("Download paused after an error. Resume or review in Downloads.").to_owned(),
    }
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
        (Page::GameManage(id), manage_storage_recovery_id(state.steam_id, id))
    };
    let returning = install && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
        && ui.is_visible() && ui.is_enabled()
        && bp.install_storage_return.as_ref().is_some_and(|origin|
            origin.matches_parent(bp,state.steam_id,state.launch_epoch,id));
    if returning {
        // This is the newly registered recovery row, never its previous
        // hit rectangle or a replayed A/touch. Reveal it and consume once.
        bp.install_storage_return=None;
        bp.focus.redirect_direction(key);
        if !ui.clip_rect().intersect(f.view).contains_rect(rect) {
            ui.scroll_to_rect(rect,None);
        }
    }
    let hit = super::steam_or_aurora_row(
        bp, ui, f, key, rect, icons::DRIVES, t!("Open storage settings"), "", false, false,
    );
    *y = rect.bottom() + 14.0 * f.s;
    if returning || !transfer_row_activated(hit.activated, ui.clip_rect().intersect(f.view), rect)
        || !can_act_in(bp, ui, f, page)
    {
        return false;
    }
    let depth = bp.stack.len();
    let parent = install.then(|| bp.stack.clone());
    let tab = bp.tab;
    bp.focus.pause_frame();
    bp.open_settings_at(super::super::settings::STORAGE, f.now);
    let opened=bp.stack.len()==depth+1 && bp.page()==Page::Settings;
    if opened && let Some(parent)=parent
        && state.launch_epoch!=0 && bp.stack[..depth]==parent[..]
        && bp.settings.is_section(super::super::settings::STORAGE) {
        bp.install_storage_return=Some(super::super::InstallStorageReturn {
            owner:state.steam_id,login:state.launch_epoch,app:id,parent,tab,origin:key,
            child_visit:bp.page_focus_epoch,returned_visit:None,
        });
    }
    opened
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn accepted_move(state: &client::State, id: model::AppId) -> Option<&client::odin_storage::MoveSnapshot> {
    if state.phase != client::state::Phase::LoggedIn || state.account == "demo" { return None; }
    state.move_status(id).filter(|snapshot| {
        snapshot.ticket.app() == id && snapshot.ticket.matches_session(state.steam_id, state.launch_epoch)
    })
}

// A scoped move can still be an app-wide busy status on a different
// Properties copy. Only the exact selected original, on its known unique
// row and verified mounts, may own its numeric progress or Stop affordance.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn move_selected_source(ticket: &client::odin_storage::MoveTicket,
    selected: Option<&model::InstalledGame>, installations: &[model::InstalledGame]) -> bool {
    let mut at_source = installations.iter().filter(|game| game.install_dir.as_path() == ticket.source_path());
    selected.is_some_and(|game| ticket.matches_source(game))
        && at_source.next().is_some_and(|game| ticket.matches_source(game))
        && at_source.next().is_none()
}

// Scope the safe Storage navigation to the exact source copy and ticket.
// Missing mounts make inspection useful but do not authorise a new move.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn move_inspection_target(bp: &super::BigPicture, f: &super::Frame, id: model::AppId,
    ticket: &client::odin_storage::MoveTicket) -> Option<egui::Id> {
    if f.app.demo || f.app.exiting || bp.page() != super::super::Page::GameManage(id) {
        return None;
    }
    let state = &f.app.state;
    let snapshot = accepted_move(state, id).filter(|snapshot| snapshot.ticket == *ticket)?;
    let mounts = ticket.observed_mounts(&f.app.local.libraries, &f.app.local.incomplete_scans);
    let original_source = mounts.source
        && move_selected_source(ticket, bp.installation(f.app, id), &f.app.local.installations);
    move_inspection_needed(snapshot.phase, state.moving.contains_key(&id),
        original_source, mounts.destination).then(|| manage_storage_recovery_id(state.steam_id, id))
}

// The worker's busy bit is app-wide, but its presentation belongs only to
// the original copy that admitted the ticket. Missing mounts keep only the
// navigation-safe check-location state, not a claimed source or destination.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveActiveScope {
    OtherCopy,
    CheckLocations,
    Original,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_active_scope(source_copy: bool, source_mount: bool, destination_mount: bool) -> MoveActiveScope {
    // A retained inventory row can still identify the original selection even
    // when its mount proof was withdrawn. This yields pending locations only;
    // neither the meter nor Stop/Storage admission uses that identity alone.
    match (source_copy, source_mount && destination_mount) {
        (false, _) => MoveActiveScope::OtherCopy,
        (true, false) => MoveActiveScope::CheckLocations,
        (true, true) => MoveActiveScope::Original,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_active_text(
    scope: MoveActiveScope,
    label: String,
    paths: Option<(&std::path::Path, &std::path::Path)>,
) -> String {
    use i18n::t;
    match (scope, paths) {
        (MoveActiveScope::Original, Some((source, destination))) =>
            move_status_for_copy(label, source, destination),
        (MoveActiveScope::OtherCopy, _) =>
            t!("Another operation is in progress. Please wait.").to_owned(),
        _ => t!("Move status pending. Check both libraries.").to_owned(),
    }
}

// A terminal receipt is historical; completion belongs to its exact
// installed destination, failure/cancellation to its exact original source.
// A missing/replaced mount can offer inspection, not current success.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveTerminalScope { Hidden, Current, CheckOriginal }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn terminal_move_scope(
    phase: local::manage::MovePhase, in_flight: bool, source_copy: bool, destination_copy: bool,
    source_mount: bool, destination_mount: bool,
) -> MoveTerminalScope {
    use local::manage::MovePhase::*;
    if move_receipt_stage(phase, in_flight) != MoveReceiptStage::Terminal {
        return MoveTerminalScope::Hidden;
    }
    match phase {
        Completed if destination_copy && source_mount && destination_mount => MoveTerminalScope::Current,
        Failed | Cancelled | CancelledSourceRetained if source_copy && source_mount => {
            if destination_mount { MoveTerminalScope::Current } else { MoveTerminalScope::CheckOriginal }
        }
        _ => MoveTerminalScope::Hidden,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_terminal_text(
    scope: MoveTerminalScope, phase: &str, detail: String,
    source: &std::path::Path, destination: &std::path::Path,
) -> Option<String> {
    if scope == MoveTerminalScope::Hidden { return None; }
    let label = if detail == phase { detail } else { format!("{phase}\n{detail}") };
    Some(match scope {
        MoveTerminalScope::Current => move_status_for_copy(label, source, destination),
        // Historical, actor-confirmed outcome. No location, implied current
        // target or "pending" status; the separate Storage row is navigation only.
        _ => label,
    })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn move_selected_destination(ticket: &client::odin_storage::MoveTicket,
    selected: Option<&model::InstalledGame>, installations: &[model::InstalledGame]) -> bool {
    selected.is_some_and(|game| ticket.matches_destination(game))
        && ticket.scanned_destination(installations).is_some()
}

#[cfg(test)]
#[test]
fn w52_m26s_move_phase_and_paths_require_the_original_copy_and_live_mounts() {
    use local::manage::MovePhase::*;
    use std::path::Path;

    let source = Path::new("/fixture/old-volume/steamapps/common/SameGame");
    let target = Path::new("/fixture/other-volume");
    let paths = Some((source, target));
    let mut receipt = ReceiptWatermark::default();
    for (phase, source_is_selected, both_mounts, expected_scope) in [
        (Preparing, true, true, MoveActiveScope::Original),
        (Copying, true, true, MoveActiveScope::Original),
        (Copying, false, true, MoveActiveScope::OtherCopy),
        (Copying, true, false, MoveActiveScope::CheckLocations),
        (Publishing, true, true, MoveActiveScope::Original),
        (Copying, true, true, MoveActiveScope::Original),
    ] {
        let scope = move_active_scope(source_is_selected, true, both_mounts);
        assert_eq!(scope, expected_scope);
        let mut sample = move_sample(phase, MoveReceiptStage::Active, (3, 8)).unwrap();
        if scope != MoveActiveScope::Original {
            sample.meter = None;
        }
        let read = receipt.observe(9, Some(target), sample);
        let text = move_active_text(scope, read.label.to_owned(), paths);
        let exact = scope == MoveActiveScope::Original;
        assert_eq!(text.contains("old-volume"), exact);
        assert_eq!(text.contains("other-volume"), exact);
        if !exact {
            assert!(!text.contains(read.label));
            assert!(read.bytes.is_none());
        }
        if phase == Publishing || read.stale_stage {
            assert!(!move_stop_phase_current(phase, true, Some(receipt.stage)));
            assert!(read.bytes.is_none());
        }
    }
    assert_eq!(move_active_scope(false, false, false), MoveActiveScope::OtherCopy);
    assert!(!move_active_text(MoveActiveScope::Original, "unproved".into(), None).contains("unproved"));
    // A fresh visit never revives a terminal ticket's byte meter or Stop.
    assert!(move_sample(Completed, MoveReceiptStage::Terminal, (8, 8)).is_none());
    assert!(!move_stop_phase_current(Completed, false, Some(receipt.stage)));
}

#[cfg(test)]
#[test]
fn w52_move_terminal_only_current_target_can_show_success_or_prior_failure() {
    use local::manage::MovePhase::*;
    use MoveTerminalScope::*;
    assert_eq!(terminal_move_scope(Completed, false, false, true, true, true), Current);
    assert_eq!(terminal_move_scope(Completed, false, true, false, true, true), Hidden);
    assert_eq!(terminal_move_scope(Completed, false, false, true, false, true), Hidden);
    assert_eq!(terminal_move_scope(Completed, false, false, true, true, false), Hidden);
    assert_eq!(terminal_move_scope(Failed, false, true, false, true, true), Current);
    assert_eq!(terminal_move_scope(Failed, false, true, false, true, false), CheckOriginal);
    assert_eq!(terminal_move_scope(Failed, false, false, true, true, true), Hidden);
    assert_eq!(terminal_move_scope(Failed, false, true, false, false, true), Hidden);
    assert_eq!(terminal_move_scope(CancelledSourceRetained, false, true, false, true, false), CheckOriginal);
    assert_eq!(terminal_move_scope(Copying, true, true, true, true, true), Hidden);
}

#[cfg(test)]
#[test]
fn w53_move_terminal_reentry_distinguishes_missing_target_from_replaced_source() {
    use local::manage::MovePhase::*;
    use std::path::Path;
    use MoveTerminalScope::*;

    let source = Path::new("/fixture/original/steamapps/common/SameGame");
    let destination = Path::new("/fixture/target");
    let cancelled = move_phase_label(Cancelled);
    for (in_flight, source_mount, target_mount, expected, inspect) in [
        (true, true, false, Hidden, true), // A periodic sample is not a terminal receipt.
        (false, true, true, Current, false),
        (false, true, false, CheckOriginal, true), // Same original, target unplugged/replaced.
        (false, false, false, Hidden, false), // New source disk, identical path and copy metadata.
        (false, false, true, Hidden, false),
    ] {
        let shown = terminal_move_scope(Cancelled, in_flight, true, false, source_mount, target_mount);
        assert_eq!(shown, expected);
        let text = move_terminal_text(shown, cancelled, cancelled.into(), source, destination);
        if shown == CheckOriginal {
            assert_eq!(text.as_deref(), Some(cancelled)); // No target path, bytes or pending label.
        } else {
            assert_eq!(text.is_some(), shown == Current);
        }
        assert_eq!(move_inspection_needed(Cancelled, in_flight, source_mount, target_mount), inspect);
        assert!(!move_stop_phase_current(Cancelled, in_flight, None));
    }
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

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn move_status_for_copy(
    label: String, source: &std::path::Path, destination: &std::path::Path,
) -> String {
    use i18n::t;
    // The caller proves that both directions belong to the selected copy.
    // Paths come from the accepted ticket, never the mutable library picker.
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

pub(super) fn transfer_status_galley(p: &egui::Painter, text: &str, font: egui::FontId, width: f32)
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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn release_vanished_stop_focus(
    bp: &mut super::BigPicture,
    ctx: &egui::Context,
    ticket: &client::odin_storage::MoveTicket,
) -> bool {
    let stop_id = super::move_ui::stop_row_id(ticket);
    if bp.focus.current != Some(stop_id)
        || ctx.current_pass_index() != 0
        || ctx.will_discard()
    {
        return false;
    }
    if bp.preferred == Some(stop_id) {
        bp.preferred = None;
    }
    bp.focus.current = None;
    bp.focus.take_press();
    bp.focus.pause_frame();
    ctx.request_repaint();
    true
}

/// Return true when opening a review or leaving Manage so the old page stops registering actions.
pub(super) fn show(
    bp: &mut super::BigPicture,
    ui: &egui::Ui,
    f: &mut super::Frame,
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
    let scoped_move = (!f.app.demo && !f.app.exiting).then(|| accepted_move(state, id)).flatten();
    let queue_index = state.download_queue.iter().position(|app| *app == id);
    let worker = crate::builtin::downloads::held_ui::worker_active(state, id);
    let download = current_download(state.downloads.get(&id).filter(|d| d.app_id == id),
        queue_index.is_some(), held.is_some(), worker);
    let lifecycle = observe_lifecycle(ui.ctx(), state.steam_id, state.launch_epoch, id,
        download, queue_index.is_some(), worker);
    let pause = property_worker_pause(state.held.paused_for_game(id),
        state.held.paused.as_ref().is_some_and(|(app, _)| *app == id));
    let transfer = (state.phase == client::state::Phase::LoggedIn && state.account != "demo"
        && !f.app.demo && !state.download_held(id) && queue_index.is_none())
        .then(|| scoped_worker_transfer(state.steam_id, state.launch_epoch, id,
            state.held.worker(), native.as_ref(), state.online(), pause)).flatten();
    let selected_copy = bp.installation(f.app, id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let storage = storage.map(|row| archive_projection(row, state, id, selected_copy, &f.app.local.installations,
        !f.app.demo && !f.app.exiting, |volume| {
            let local = &f.app.local;
            let root = volume.root();
            local.libraries.iter().any(|p| p == root)
                && !local.incomplete_scans.iter().any(|p| p == root || p == volume.canonical_root())
                && local.scanned_library(root).is_ok_and(|id| volume.check(root, &id).is_ok())
        }));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let storage = storage.map(|row| row.for_archive_copy(false));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let move_mounts = scoped_move.map(|snapshot| {
        if snapshot.phase == local::manage::MovePhase::Completed {
            // As with the global notice, successful current installation
            // presentation needs the volume identities paired with inventory.
            snapshot.ticket.observed_mounts_for_local(&f.app.local)
        } else {
            snapshot.ticket.observed_mounts(&f.app.local.libraries, &f.app.local.incomplete_scans)
        }
    }).unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let selected_move_source = scoped_move.is_some_and(|snapshot|
        move_selected_source(&snapshot.ticket, selected_copy, &f.app.local.installations));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let original_move_source = selected_move_source && move_mounts.source;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let terminal_scope = scoped_move.map_or(MoveTerminalScope::Hidden, |snapshot| {
        terminal_move_scope(snapshot.phase, state.moving.contains_key(&id), selected_move_source,
            snapshot.phase == local::manage::MovePhase::Completed
                && move_selected_destination(&snapshot.ticket, selected_copy, &f.app.local.installations),
            move_mounts.source, move_mounts.destination)
    });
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
        (terminal_scope != MoveTerminalScope::Hidden)
            .then(|| Summary::MoveTerminal(snapshot.phase, snapshot.storage_failure()))
    });
    let Some(summary) = summary else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(snapshot) = scoped_move {
            release_vanished_stop_focus(bp, ui.ctx(), &snapshot.ticket);
        }
        return false;
    };
    // Keep the underlying worker busy. Uncertain discovery only withdraws
    // its displayed bytes and Stop affordance; it is not a worker failure,
    // a cancelled move, or permission to offer a new install.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let move_mounts_verified = matches!(summary,
        Summary::Moving(_) | Summary::MoveAwaitingStorage | Summary::MoveAwaitingReceipt)
        && move_mounts.source && move_mounts.destination;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let summary = summary.with_move_storage(move_mounts_verified);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let active_move_scope = move_active_scope(
        selected_move_source, move_mounts.source, move_mounts.destination,
    );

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
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let same_copy = same_copy && (!matches!(summary,
        Summary::Moving(_) | Summary::MoveAwaitingStorage | Summary::MoveAwaitingReceipt)
        || active_move_scope == MoveActiveScope::Original);
    let receipt = if matches!(summary, Summary::Transfer(..) | Summary::TransferReceived(..)) {
        state.held.worker().filter(|&(app, job)| app == id && job != 0).and_then(|(_, job)| {
            let Some(TransferPresentation::Observed(observed)) = transfer else { return None; };
            let status = download.filter(|status| status.app_id == id)?;
            let sample = managed_download_sample(status, observed)?;
            let key = egui::Id::unique(("bp-manage-download-receipt", state.steam_id, state.launch_epoch, id));
            Some(observe_job_receipt(ui.ctx(), key, job, status.install_dir.as_deref(), sample))
        })
    } else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            scoped_move.filter(|_| matches!(summary, Summary::Moving(_) | Summary::MoveAwaitingStorage | Summary::MoveAwaitingReceipt))
                .and_then(|snapshot| {
                    let stage = move_receipt_stage(snapshot.phase, state.moving.contains_key(&id));
                    let mut sample = move_sample(snapshot.phase, stage, (snapshot.done_bytes, snapshot.total_bytes))?;
                    // Keep the phase watermark app-wide, but never admit bytes
                    // while we are viewing another copy or an unavailable mount.
                    if active_move_scope != MoveActiveScope::Original { sample.meter = None; }
                    Some(observe_move_receipt(ui.ctx(), move_receipt_key(&snapshot.ticket), &snapshot.ticket, sample))
                })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { None }
    };
    let mut text = match summary {
        Summary::ArchiveBusy => t!("Busy").to_owned(),
        Summary::BackingUp(_) => t!("Backing up game files…").to_owned(),
        Summary::Restoring(_) => t!("Restoring game files…").to_owned(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Summary::Moving(_) => {
            let pending = same_copy
                && receipt.is_some_and(|r| !r.stale_stage)
                && scoped_move.is_some_and(|snapshot| {
                    move_stop_pending(ui.ctx(), snapshot, state.moving.contains_key(&id))
                });
            if pending {
                super::move_ui::stop_pending_label(i18n::language()).to_owned()
            } else {
                receipt.map_or_else(|| t!("Moving game…"), |r| r.label).to_owned()
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Summary::Moving(_) => t!("Moving game…").to_owned(),
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Summary::MoveAwaitingStorage => t!("Move status pending. Check both libraries.").to_owned(),
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Summary::MoveAwaitingReceipt => receipt.map_or_else(|| t!("Finishing move…"), |r| r.label).to_owned(),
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
            if let Some(readout) = receipt.filter(|r| r.stale_stage) {
                i18n::tr(readout.label).to_owned()
            } else if storage_pause && !download.is_some_and(DownloadStatus::verifying) {
                crate::builtin::downloads::held_ui::pause_error(&state.held, id)
                    .unwrap_or_else(|| i18n::tr(key).to_owned())
            } else {
                i18n::tr(key).to_owned()
            }
        },
        Summary::Queued(n) => t!("Queued · position {n}", n = n),
        Summary::Paused => t!("Paused").to_owned(),
        Summary::PausedFailure => paused_failure_text(held.map(|row| &row.reason)),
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
    if matches!(summary, Summary::Moving(_) | Summary::MoveAwaitingStorage | Summary::MoveAwaitingReceipt) {
        let paths = scoped_move.map(|snapshot| {
            let ticket = &snapshot.ticket;
            (ticket.source_path(), ticket.selection().destination_requested())
        });
        text = move_active_text(active_move_scope, text, paths);
    } else if let Some(snapshot) = scoped_move.filter(|_| matches!(summary, Summary::MoveTerminal(..))) {
        let ticket = &snapshot.ticket;
        text = move_terminal_text(
            terminal_scope, move_phase_label(snapshot.phase), text,
            ticket.source_path(), ticket.selection().destination_requested(),
        ).unwrap_or_default();
    }
    // A new download/verify failure owns its own summary, never old move details.
    let s = f.s;
    let left = f.view.left() + f.pad;
    let show_bar = same_copy && (storage.is_some() || lifecycle.shows_progress_bar());
    let (bytes, fraction) = if !show_bar {
        (None, None)
    } else if let Some(readout) = receipt {
        (readout.bytes, readout.bytes.map(readout_fraction))
    } else {
        (summary.bytes(), summary.progress_fraction())
    };
    if let Some((done, total)) = bytes {
        text.push_str(&format!("  ·  {} / {}", ui::bytes(done), ui::bytes(total)));
    } else if same_copy && let Some(done) = receipt.map_or_else(|| summary.received_bytes(), |r| r.received) {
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
    let mut stop_row_drawn = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(summary, Summary::Moving(_))
        && same_copy
        && receipt.is_some_and(|r| !r.stale_stage)
        && let Some(snapshot) = super::move_ui::stoppable_move(bp, ui, f, id)
    {
        stop_row_drawn = true;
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
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(summary, Summary::MoveTerminal(..) | Summary::MoveAwaitingStorage | Summary::MoveAwaitingReceipt)
        && scoped_move.is_some_and(|snapshot| move_inspection_needed(
            snapshot.phase, state.moving.contains_key(&id), original_move_source, move_mounts.destination,
        ))
    {
        // Missing storage or an unresolved terminal publication can remove
        // Stop without ending the worker. Offer inspection only for its
        // exact source, never a new move or automatic retry. Transfer focus
        // from the exact vanished Stop row, consuming its old press.
        if let Some(snapshot) = scoped_move
            && bp.focus.current == Some(super::move_ui::stop_row_id(&snapshot.ticket))
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && can_act(bp, ui, f, id)
        {
            let key = manage_storage_recovery_id(state.steam_id, id);
            bp.preferred = Some(key);
            bp.focus.redirect_direction(key);
            bp.focus.take_press();
            bp.focus.pause_frame();
            ui.scroll_to_rect(Rect::from_min_size(pos2(left, *y), vec2(width, (58.0 * s).max(44.0))), None);
            ui.ctx().request_repaint();
        }
        return storage_row(bp, ui, f, id, y, width);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !stop_row_drawn
        && let Some(snapshot) = scoped_move
    {
        release_vanished_stop_focus(bp, ui.ctx(), &snapshot.ticket);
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
    // Storage is a navigation-only escape for a real drive issue, even if
    // the affected copy disappeared while paused.
    storage_recovery_needed(
        summary,
        held.map(|row| (&row.reason, row.paused_failure_cause())),
        download,
        state.held.paused,
        id,
    ) && storage_row(bp, ui, f, id, y, width)
}

#[cfg(test)]
#[test]
fn storage_route_requires_a_real_storage_problem() {
    let full = local::odin_storage::StorageError::Full.to_string();
    let proxy_407 = "Proxy authentication required (HTTP 407). Check your proxy settings and retry.";

    // Real storage causes and active drive pauses allow the storage settings shortcut.
    assert!(needs_storage(Some(&Reason::Storage("offline".into())), None, false));
    assert!(needs_storage(
        Some(&Reason::PausedFailure(Some(full.clone()))),
        Some(PausedFailureCause::Storage),
        false,
    ));
    assert!(needs_storage(None, None, true));
    assert!(needs_storage(
        Some(&Reason::PausedFailure(Some("connection reset by peer".into()))),
        Some(PausedFailureCause::Transfer),
        true,
    ));

    // Network, proxy 407, unknown, and legacy untyped paused failures stay Downloads-only.
    assert!(!needs_storage(
        Some(&Reason::PausedFailure(Some("connection reset by peer".into()))),
        Some(PausedFailureCause::Transfer),
        false,
    ));
    assert!(!needs_storage(
        Some(&Reason::PausedFailure(Some(proxy_407.into()))),
        Some(PausedFailureCause::Transfer),
        false,
    ));
    assert!(!needs_storage(
        Some(&Reason::PausedFailure(Some(full.clone()))),
        Some(PausedFailureCause::Unknown),
        false,
    ));
    assert!(!needs_storage(
        Some(&Reason::PausedFailure(Some(full))),
        None,
        false,
    ));
    assert!(!needs_storage(
        Some(&Reason::PausedFailure(None)),
        Some(PausedFailureCause::Unknown),
        false,
    ));
    assert!(!needs_storage(Some(&Reason::Transfer(proxy_407.into())), None, false));
    assert!(!needs_storage(Some(&Reason::NotReady), None, false));
    assert!(!needs_storage(Some(&Reason::Paused), None, false));
    assert!(!needs_storage(None, None, false));
}

#[cfg(test)]
#[test]
fn w53_m29s_pause_recovery_route_synthetic_network_407_full_unknown_and_reopen() {
    use crate::bigpicture::{BigPicture, Page, Tab, focus::Place, tab_id};
    use egui::{FontId, Rect, pos2, vec2};
    use local::odin_storage::StorageError;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let owner = 77u64;
    let epoch = 3u64;
    let id = 42u32;
    let dl_key = downloads_recovery_id(owner, epoch, id);
    let storage_key = manage_storage_recovery_id(owner, id);
    let proxy_407 = "Proxy authentication required (HTTP 407). Check your proxy settings and retry.";
    let full_msg = StorageError::Full.to_string();

    let cases: [(&str, Reason, Option<PausedFailureCause>, bool); 5] = [
        (
            "network",
            Reason::PausedFailure(Some("connection reset by peer".into())),
            Some(PausedFailureCause::Transfer),
            false,
        ),
        (
            "proxy_407",
            Reason::PausedFailure(Some(proxy_407.into())),
            Some(PausedFailureCause::Transfer),
            false,
        ),
        (
            "full_disk",
            Reason::PausedFailure(Some(full_msg.clone())),
            Some(PausedFailureCause::Storage),
            true,
        ),
        (
            "legacy_unknown_with_text",
            Reason::PausedFailure(Some(full_msg)),
            Some(PausedFailureCause::Unknown),
            false,
        ),
        (
            "unknown_empty",
            Reason::PausedFailure(None),
            Some(PausedFailureCause::Unknown),
            false,
        ),
    ];

    crate::builtin::with_language(i18n::Lang::English, || {
        for (case_name, reason, cause, expect_storage) in &cases {
            let summary = Summary::read(None, None, Some((reason, true)), None, None)
                .expect("paused failure summary");
            assert_eq!(summary, Summary::PausedFailure, "{case_name}");
            assert!(summary.opens_downloads(), "{case_name}");
            assert_eq!(summary.progress_fraction(), None, "{case_name}");
            assert_eq!(
                storage_recovery_needed(summary, Some((reason, *cause)), None, None, id),
                *expect_storage,
                "{case_name}",
            );

            let text = paused_failure_text(Some(reason));
            assert!(
                text.contains("Download paused after an error. Resume or review in Downloads."),
                "{case_name}: {text}"
            );
            if *case_name == "proxy_407" {
                assert!(text.contains("407"), "{case_name}: {text}");
            }

            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.tab = Tab::Library;
            bp.open(Page::Game(id), 1.0);
            bp.open(Page::GameManage(id), 2.0);

            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for scale in [1.0, 1.42, 1.5] {
                    let width = 320.0;
                    let galley = transfer_status_galley(ui.painter(), &text, FontId::proportional(21.0 * scale), width);
                    assert!(!galley.elided, "{case_name}@{scale}");
                    assert!(galley.size().x <= width + 0.1, "{case_name}@{scale}");
                }
                bp.focus.begin(ui, None, false);
                let dl_rect = Rect::from_min_size(pos2(24.0, 120.0), vec2(320.0, 58.0));
                let _ = bp.focus.item(ui, dl_key, dl_rect, ui.clip_rect(), Place::Page);
                if *expect_storage {
                    let storage_rect = dl_rect.translate(vec2(0.0, 72.0));
                    let _ = bp.focus.item(ui, storage_key, storage_rect, ui.clip_rect(), Place::Page);
                }
                bp.focus.end(&[dl_key], dl_key);
            });
            textures.finish(&mut out);

            assert!(bp.focus.exists(dl_key), "{case_name}: downloads row missing");
            assert_eq!(bp.focus.exists(storage_key), *expect_storage, "{case_name}: storage row mismatch");
            assert_eq!(bp.focus.current, Some(dl_key), "{case_name}: initial focus target");

            // Open Downloads and reopen Manage page: exact focus target is restored, no auto-resume.
            assert!(open_downloads_recovery(&mut bp, 3.0), "{case_name}");
            assert_eq!(bp.page(), Page::Tab(Tab::Downloads), "{case_name}");
            assert_eq!(bp.focus.current, Some(tab_id(Tab::Downloads)), "{case_name}");
            bp.back(4.0);
            assert_eq!(bp.page(), Page::GameManage(id), "{case_name}");
            assert_eq!(bp.focus.current, Some(dl_key), "{case_name}: reopen focus target");

            // Only explicit storage cases can navigate to Storage settings and return to storage_key.
            if *expect_storage {
                bp.focus.current = Some(storage_key);
                let depth = bp.stack.len();
                bp.open_settings_at(super::super::settings::STORAGE, 5.0);
                assert_eq!(bp.stack.len(), depth + 1, "{case_name}");
                assert_eq!(bp.page(), Page::Settings, "{case_name}");
                assert!(bp.settings.is_section(super::super::settings::STORAGE), "{case_name}");
                bp.back(6.0);
                assert_eq!(bp.page(), Page::GameManage(id), "{case_name}");
                assert_eq!(bp.focus.current, Some(storage_key), "{case_name}: reopen storage focus target");
            }
        }

        // Active drive pause still exposes the storage settings entry even alongside a transfer pause reason.
        let paused_dl = DownloadStatus {
            app_id: id,
            phase: DownloadPhase::Downloading,
            paused: true,
            ..Default::default()
        };
        assert!(storage_recovery_needed(
            Summary::PausedFailure,
            Some((
                &Reason::PausedFailure(Some("connection reset by peer".into())),
                Some(PausedFailureCause::Transfer),
            )),
            Some(&paused_dl),
            Some((id, StorageError::Full)),
            id,
        ));
    });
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
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut activate = |bp: &mut BigPicture, key: Id| {
            let rect = Rect::from_min_size(pos2(12.0, 12.0), vec2(120.0, 48.0));
            let mut activated = 0;
            for press in [false, false, true] {
                let mut out = ctx.run_ui(Default::default(), |ui| {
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
                textures.finish(&mut out);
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
    fn m26a_move_stop_requires_live_marker_and_nonregressing_ticket_phase() {
        use local::manage::MovePhase::*;
        for phase in [Preparing, Copying, CopiedSourceRetained, Publishing, Committing, StopRequested,
            Completed, Cancelled, CancelledSourceRetained, Failed] {
            assert!(!move_stop_phase_current(phase, false, None));
            assert_eq!(move_stop_phase_current(phase, true, None), phase.can_cancel());
        }
        assert!(move_stop_phase_current(Copying, true, Some(1)));
        assert!(!move_stop_phase_current(Copying, true, Some(3)));
        assert!(!move_stop_phase_current(Copying, true, Some(6)));
        assert!(move_stop_phase_current(CopiedSourceRetained, true, Some(2)));
        assert!(!move_stop_phase_current(CopiedSourceRetained, true, Some(5)));
        assert!(!move_inspection_needed(Copying, true, true, true));
        assert!(move_inspection_needed(Copying, true, true, false)); // target lost, worker still busy
        assert!(move_inspection_needed(Copying, false, true, true)); // split publication only
        assert!(move_inspection_needed(Completed, true, true, true)); // terminal ahead of retirement
        assert!(!move_inspection_needed(Completed, false, true, true));
        assert!(!move_inspection_needed(Cancelled, false, true, true));
        assert!(move_inspection_needed(Failed, false, true, false));
        assert!(move_inspection_needed(CancelledSourceRetained, false, true, true));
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
    let mut textures = crate::test_textures::FrameTextures::default();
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
    textures.finish(&mut out);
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
    let mut textures = crate::test_textures::FrameTextures::default();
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
            // The same production galley also lays out long failed move
            // source/target descriptions and Retry's unbroken selected path.
            let error = format!("{}\n{path}\n{}", move_terminal_label(
                local::manage::MovePhase::Failed, Some(local::odin_storage::StorageError::Insufficient {
                    required: u64::MAX, available: 1,
                })), path.repeat(2));
            let failure = transfer_status_galley(ui.painter(), &error, FontId::proportional(21.0 * scale), width);
            let retry = transfer_status_galley(ui.painter(), &path, FontId::proportional(18.0 * scale), width);
            assert!(!failure.elided && failure.rows.len() > text.rows.len());
            assert!(!retry.elided && retry.rows.len() > 1);
            let failure_row = Rect::from_min_size(pos2(origin.x,
                origin.y + failure.size().y + 12.0 * scale), row.size());
            assert!(failure_row.top() >= origin.y + failure.size().y);
            let partial = Rect::from_min_max(failure_row.min, pos2(failure_row.right(), failure_row.center().y));
            assert!(!transfer_row_activated(true, partial, failure_row));
        }
    });
    textures.finish(&mut frame);
}

#[cfg(test)]
mod w52_receipt_tests {
    use super::*;

    #[test]
    fn periodic_move_terminal_phases_wait_for_the_actor_receipt() {
        use local::manage::MovePhase::*;
        for phase in [Completed, Cancelled, CancelledSourceRetained, Failed] {
            let pending = move_receipt_stage(phase, true);
            assert_eq!(pending, MoveReceiptStage::AwaitingTerminal);
            let sample = move_sample(phase, pending, (100, 100)).unwrap();
            let label = if matches!(phase, Cancelled | CancelledSourceRetained) {
                move_phase_label(StopRequested)
            } else {
                move_phase_label(Committing)
            };
            assert_eq!(sample.label, label);
            assert_eq!(sample.meter, None);
            assert_eq!(move_receipt_stage(phase, false), MoveReceiptStage::Terminal);
            assert!(move_sample(phase, MoveReceiptStage::Terminal, (100, 100)).is_none());
        }
        let active = DownloadStatus { phase: DownloadPhase::Downloading, ..Default::default() };
        let pending = Summary::read(Some(Summary::MoveAwaitingReceipt), Some(&active), None, Some(1), None).unwrap();
        assert_eq!(pending, Summary::MoveAwaitingReceipt);
        assert_eq!(pending.bytes(), None);
        assert!(!pending.opens_downloads());
    }

    #[test]
    fn late_move_keeps_stage_and_does_not_reopen_stop_or_reuse_old_job_bytes() {
        use local::manage::MovePhase::*;
        let mut floor = ReceiptWatermark::default();
        let tick = |phase, bytes| move_sample(phase, MoveReceiptStage::Active, bytes).unwrap();
        assert_eq!(floor.observe(3, None, tick(Copying, (8, 10))).bytes, Some((8, 10)));
        assert_eq!(floor.observe(3, None, tick(Copying, (7, 10))).bytes, None);
        assert_eq!(floor.observe(3, None, tick(Copying, (9, 20))).bytes, None);
        assert_eq!(floor.observe(3, None, tick(Copying, (9, 10))).bytes, Some((9, 10)));
        assert_eq!(floor.observe(3, None, tick(StopRequested, (9, 10))).bytes, None);
        let stale = floor.observe(3, None, tick(CopiedSourceRetained, (10, 10)));
        assert!(stale.stale_stage);
        assert_eq!(stale.label, move_phase_label(StopRequested));
        assert_eq!(stale.bytes, None);
        let pending = move_sample(Cancelled, MoveReceiptStage::AwaitingTerminal, (9, 10)).unwrap();
        assert!(!floor.observe(3, None, pending).stale_stage);
        assert!(floor.observe(3, None, tick(Copying, (9, 10))).stale_stage);
        let next = floor.observe(4, None, tick(Copying, (1, 100)));
        assert!(!next.stale_stage);
        assert_eq!(next.bytes, Some((1, 100)));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_move_reentry_requires_exact_copy_and_whole_ticket_not_app_or_job_alone() {
        use client::odin_storage::{MoveTicket, MoveSnapshot, Selection};
        use local::odin_storage::LibraryId;
        use local::manage::MovePhase::*;
        fn volume(root: &str, mount: u64) -> LibraryId {
            serde_json::from_value(serde_json::json!({
                "root":root, "canonical":root, "boot":"fixture-boot",
                "mount":mount, "unique_mount":mount, "mount_point":"/fixture",
                "device":mount, "root_inode":1, "apps_inode":2, "apps_device":mount
            })).unwrap()
        }
        let source=model::InstalledGame {
            app_id:42,name:"Fixture".into(),library:"/fixture/source".into(),
            install_dir:"/fixture/source/steamapps/common/Title".into(),size_on_disk:32,last_updated:Some(1),
            last_update_bytes:None,last_played:None,playtime_minutes:None,state:model::InstallState::Installed,
        };
        let other=model::InstalledGame {
            library:"/fixture/other".into(), install_dir:"/fixture/other/steamapps/common/Title".into(), ..source.clone()
        };
        let changed=model::InstalledGame {last_updated:Some(2),..source.clone()};
        let selection=Selection::selected(volume("/fixture/source",10),volume("/fixture/target",20)).unwrap();
        let ticket=MoveTicket::new(10,3,42,9,selection,&source);
        let same_path_new_device=Selection::selected(volume("/fixture/source",10),volume("/fixture/target",21)).unwrap();
        let replaced=MoveTicket::new(10,3,42,9,same_path_new_device,&source);
        let rows=[source.clone(),other.clone()];
        let destination = model::InstalledGame {
            library: "/fixture/target".into(),
            install_dir: "/fixture/target/steamapps/common/Title".into(),
            ..source.clone()
        };
        let changed_destination = model::InstalledGame {last_updated:Some(2), ..destination.clone()};
        let published = [destination.clone(), other.clone()];
        assert!(move_selected_destination(&ticket, Some(&destination), &published));
        assert!(!move_selected_destination(&ticket, Some(&other), &published));
        assert!(!move_selected_destination(&ticket, Some(&source), &published));
        assert!(!move_selected_destination(&ticket, Some(&destination), &[destination.clone(), destination.clone()]));
        assert!(!move_selected_destination(&ticket, Some(&changed_destination), &[changed_destination.clone()]));
        assert!(!move_selected_destination(&ticket, Some(&destination), &[changed_destination]));
        assert!(move_selected_source(&ticket,Some(&source),&rows));
        assert!(!move_selected_source(&ticket,Some(&other),&rows));
        assert!(!move_selected_source(&ticket,None,&rows));
        assert!(!move_selected_source(&ticket,Some(&changed),&rows));
        assert!(!move_selected_source(&ticket,Some(&source),&[source.clone(),source.clone()]));
        assert!(!move_selected_source(&ticket,Some(&source),&[changed]));
        let mut state=client::State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.account="fixture".into(); state.steam_id=10; state.launch_epoch=3;
        state.moving.insert(42,client::state::TransferProgress {done_bytes:8,total_bytes:32});
        assert_eq!(Summary::storage(&state,42),Some(Summary::MoveAwaitingStorage));
        assert!(!Summary::storage(&state,42).unwrap().opens_downloads());
        let mut accepted=MoveSnapshot::read(ticket.clone(),&local::manage::Progress::default());
        accepted.phase=Copying; accepted.done_bytes=8; accepted.total_bytes=32;
        state.move_snapshots.insert(42,accepted.clone());
        assert_eq!(Summary::storage(&state,42),Some(Summary::Moving((8,32))));
        state.launch_epoch=4;
        assert!(accepted_move(&state,42).is_none());
        assert_eq!(Summary::storage(&state,42),Some(Summary::MoveAwaitingStorage));
        state.launch_epoch=3;
        assert!(accepted_move(&state,42).is_some());
        let ctx=egui::Context::default();
        let key=egui::Id::new("synthetic-move-reentry");
        let tick=|phase, bytes| move_sample(phase,MoveReceiptStage::Active,bytes).unwrap();
        assert_eq!(observe_move_receipt(&ctx,key,&ticket,tick(Copying,(8,32))).bytes,Some((8,32)));
        // Reopen same job: a lower/older phase never revives copying/Stop.
        let mut pending=tick(StopRequested,(8,32));
        pending.meter=None;
        assert_eq!(observe_move_receipt(&ctx,key,&ticket,pending).bytes,None);
        let stale=observe_move_receipt(&ctx,key,&ticket,tick(Copying,(9,32)));
        assert!(stale.stale_stage);
        assert_eq!(stale.label,move_phase_label(StopRequested));
        assert_eq!(stale.bytes,None);
        // Admitted, truly different physical target must reset its watermark
        // even at the same pathname and numeric job in this synthetic case.
        let successor=observe_move_receipt(&ctx,key,&replaced,tick(Copying,(1,32)));
        assert!(!successor.stale_stage);
        assert_eq!(successor.bytes,Some((1,32)));
        accepted.phase=Failed;
        state.move_snapshots.insert(42,accepted);
        assert_eq!(Summary::storage(&state,42),Some(Summary::MoveAwaitingReceipt));
        state.moving.remove(&42);
        assert_eq!(Summary::storage(&state,42),None);
        assert_eq!(accepted_move(&state,42).unwrap().phase,Failed);
        assert!(move_sample(Failed,MoveReceiptStage::Terminal,(32,32)).is_none());

        // Feed the same exact ticket through the real actor-event reducer.
        // A periodic terminal sample has no terminal publication authority.
        let snapshot = |ticket, phase| {
            let mut s = MoveSnapshot::read(ticket, &local::manage::Progress::default());
            s.phase = phase;
            s
        };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.steam_id = 10;
        state.launch_epoch = 3;
        state.apply(&client::Event::MoveAccepted(snapshot(ticket.clone(), Preparing)));
        state.apply(&client::Event::MoveProgressScoped(snapshot(ticket.clone(), Cancelled)));
        let projection = |state: &client::State, source_mount, destination_mount| {
            let s = accepted_move(state, 42).unwrap();
            terminal_move_scope(s.phase, state.moving.contains_key(&42),
                move_selected_source(&s.ticket, Some(&source), &rows), false, source_mount, destination_mount)
        };
        assert_eq!(projection(&state, true, false), MoveTerminalScope::Hidden);
        state.apply(&client::Event::MoveTerminal {
            snapshot: snapshot(ticket.clone(), Cancelled),
            result: Err("fixture: stopped".into()),
        });
        assert_eq!(projection(&state, true, false), MoveTerminalScope::CheckOriginal);
        assert_eq!(projection(&state, false, true), MoveTerminalScope::Hidden);
        let newer = MoveTicket::new(10, 3, 42, 10, ticket.selection().clone(), &source);
        state.apply(&client::Event::MoveAccepted(snapshot(newer.clone(), Preparing)));
        state.apply(&client::Event::MoveTerminal {
            snapshot: snapshot(ticket, Failed),
            result: Err("fixture: late".into()),
        });
        assert_eq!(accepted_move(&state, 42).unwrap().ticket, newer);
        assert_eq!(projection(&state, true, false), MoveTerminalScope::Hidden);
    }

    #[test]
    fn matched_download_progress_does_not_borrow_the_verify_or_disk_meter() {
        use DownloadPhase::*;
        use std::path::Path;
        let sample = |d: &DownloadStatus| {
            managed_download_sample(d, client::download::transfer_readback(d, true, None))
        };
        let mut floor = ReceiptWatermark::default();
        let target = Some(Path::new("/fixture/a"));
        let mut d = DownloadStatus {
            phase: Checking, downloaded: 8, download_total: 10, disk_done: 1, disk_total: 99,
            ..Default::default()
        };
        let mut checking = client::download::transfer_readback(&d, true, None);
        assert_eq!(sample(&d).unwrap().meter, None, "an unknown admitted total must not use the raw total");
        checking.disk.total = Some(99);
        assert_eq!(floor.observe(5, target, managed_download_sample(&d, checking).unwrap()).bytes, Some((1, 99)));
        d.phase = Downloading;
        d.downloaded = u64::MAX - 1;
        d.download_total = u64::MAX;
        assert_eq!(floor.observe(5, target, sample(&d).unwrap()).bytes, Some((u64::MAX - 1, u64::MAX)));
        assert!(readout_fraction((u64::MAX - 1, u64::MAX)) < 1.0);
        assert_eq!(readout_fraction((u64::MAX, u64::MAX)), 1.0);
        d.downloaded = u64::MAX - 2;
        assert_eq!(floor.observe(5, target, sample(&d).unwrap()).bytes, None);
        d.downloaded = 0;
        d.download_total = 0;
        d.reused = 6;
        assert_eq!(floor.observe(5, target, sample(&d).unwrap()).bytes, None);
        d.phase = Verifying;
        assert!(sample(&d).is_none());
        assert_eq!(Summary::read(None, Some(&d), None, None, None).unwrap().bytes(), Some((1, 99)));
        d.phase = Finishing;
        assert_eq!(floor.observe(5, target, sample(&d).unwrap()).bytes, None);
        d.phase = Downloading;
        assert!(floor.observe(5, target, sample(&d).unwrap()).stale_stage);
        assert_eq!(floor.observe(6, target, sample(&d).unwrap()).bytes, Some((1, 99)));
        d.disk_total = 0;
        assert_eq!(floor.observe(6, target, sample(&d).unwrap()).bytes, None);
        d.disk_done = 0;
        d.disk_total = 100;
        let other = Some(Path::new("/fixture/b"));
        assert_eq!(floor.observe(7, other, sample(&d).unwrap()).bytes, Some((0, 100)));
        d.phase = Done;
        assert!(sample(&d).is_none());
    }
    #[test]
    fn m31w_post_wire_paused_and_offline_keep_disk_axis_not_full_wire() {
        let mut d = DownloadStatus {
            phase: DownloadPhase::Downloading,
            downloaded: 100, download_total: 100,
            disk_done: 200, disk_total: 400, disk_speed: 5,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut layouts = Vec::new();
        for (online, pause, phase) in [
            (true, None, TransferActivity::Paused(TransferPause::Unspecified)),
            (true, Some(TransferPause::Gameplay), TransferActivity::Paused(TransferPause::Gameplay)),
            (true, Some(TransferPause::Storage), TransferActivity::Paused(TransferPause::Storage)),
            (false, None, TransferActivity::Offline),
        ] {
            // The native projection encodes manual user pause as a raw paused
            // worker with no separate reason (Unspecified).
            d.paused = phase == TransferActivity::Paused(TransferPause::Unspecified);
            let observed = client::download::transfer_readback(&d, online, pause);
            assert_eq!(observed.phase, phase);
            let sample = managed_download_sample(&d, observed).unwrap();
            assert_eq!(sample.label, transfer_activity(phase));
            assert_eq!(sample.meter, Some((MeterAxis::PostWireDisk, (200, 400))));
            let summary = Summary::read(None, Some(&d), None, None,
                Some(TransferPresentation::Observed(observed))).unwrap();
            assert_eq!(summary, Summary::Transfer(transfer_activity(phase), (200, 400)));
            assert_eq!(summary.progress_fraction(), Some(0.5));
            let mut out = ctx.run_ui(Default::default(), |ui| {
                for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                    for scale in [1.0, 1.42, 1.5] {
                        let label = format!("{}  ·  200 / 400", i18n::tr_for_language(lang, sample.label));
                        let galley = transfer_status_galley(ui.painter(), &label,
                            egui::FontId::proportional(21.0 * scale), 220.0);
                        layouts.push(!galley.elided && galley.size().x <= 221.0);
                    }
                }
            });
            textures.finish(&mut out);
        }
        assert_eq!(layouts.len(), 24);
        assert!(layouts.into_iter().all(|fits| fits));

        let mut observed = client::download::transfer_readback(&d, false, None);
        observed.disk.total = None;
        assert_eq!(post_wire_disk(observed), None);
        observed.disk.total = Some(observed.disk.done);
        assert_eq!(post_wire_disk(observed), None);

        d.phase = DownloadPhase::Checking;
        d.disk_total = 999;
        let mut checking = client::download::transfer_readback(&d, true, None);
        assert_eq!(managed_download_sample(&d, checking).unwrap().meter, None);
        checking.disk.total = Some(400);
        assert_eq!(managed_download_sample(&d, checking).unwrap().meter,
            Some((MeterAxis::Disk, (200, 400))));
        assert_eq!(Summary::read(None, Some(&d), None, None,
            Some(TransferPresentation::Observed(checking))).unwrap().bytes(), Some((200, 400)));

        d.phase = DownloadPhase::Downloading;
        d.downloaded = 0;
        d.download_total = 0;
        d.reused = 128;
        d.disk_total = 400;
        let reuse = client::download::transfer_readback(&d, true, None);
        assert_eq!(reuse.phase, TransferActivity::DiskReuse);
        assert_eq!(managed_download_sample(&d, reuse).unwrap().meter,
            Some((MeterAxis::Disk, (200, 400))));
        assert_eq!(Summary::read(None, Some(&d), None, None,
            Some(TransferPresentation::Observed(reuse))).unwrap().bytes(), Some((200, 400)));
    }

    #[test]
    fn w52_m28j_finished_wire_does_not_hide_unfinished_disk() {
        use std::path::Path;
        let target = Some(Path::new("/fixture/game"));
        let mut floor = ReceiptWatermark::default();
        let mut d = DownloadStatus {
            phase: DownloadPhase::Downloading,
            downloaded: 90, download_total: 100, speed: 9,
            disk_done: 200, disk_total: 400, disk_speed: 5,
            ..Default::default()
        };
        let read = |d: &DownloadStatus, online| client::download::transfer_readback(d, online, None);
        let sample = |d: &DownloadStatus| managed_download_sample(d, read(d, true)).unwrap();
        assert_eq!(floor.observe(17, target, sample(&d)).bytes, Some((90, 100)));

        d.downloaded = 100;
        let current = floor.observe(17, target, sample(&d));
        assert_eq!(current.label, "Writing to disk");
        assert_eq!(current.bytes, Some((200, 400)));
        let summary = Summary::read(None, Some(&d), None, None,
            Some(TransferPresentation::Observed(read(&d, true)))).unwrap();
        assert_eq!(summary.progress_fraction(), Some(0.5));

        d.disk_speed = 0;
        d.disk_done = 250;
        let stalled = floor.observe(17, target, sample(&d));
        assert_eq!(stalled.label, transfer_activity(TransferActivity::Finishing));
        assert_eq!(stalled.bytes, Some((250, 400)));
        assert_eq!(post_wire_disk(read(&d, false)),
            Some((transfer_activity(TransferActivity::Offline), Some((250, 400)))));

        d.disk_total = 0;
        d.disk_speed = 5;
        let unknown_disk = floor.observe(17, target, sample(&d));
        assert_eq!(unknown_disk.bytes, None);
        assert_eq!(unknown_disk.received, Some(100));
        d.phase = DownloadPhase::Finishing;
        assert_eq!(floor.observe(17, target, sample(&d)).bytes, None);
    }

    #[test]
    fn w52_m16b_unknown_wire_and_real_pause_keep_the_same_job_watermark() {
        use std::path::Path;
        let mut floor = ReceiptWatermark::default();
        let a = Some(Path::new("/fixture/a"));
        let b = Some(Path::new("/fixture/b"));
        let mut d = DownloadStatus { phase: DownloadPhase::Downloading, downloaded: 8,
            download_total: 10, disk_done: 90, disk_total: 100, speed: 8, ..Default::default() };
        let sample = |d: &DownloadStatus, pause| managed_download_sample(
            d, client::download::transfer_readback(d, true, pause),
        ).unwrap();
        assert_eq!(floor.observe(5, a, sample(&d, None)).bytes, Some((8, 10)));
        d.download_total = 0;
        d.downloaded = 7;
        let late = floor.observe(5, a, sample(&d, Some(TransferPause::Gameplay)));
        assert_eq!((late.label, late.bytes, late.received), ("Downloads paused while you play", None, None));
        d.downloaded = 9;
        let current = floor.observe(5, a, sample(&d, Some(TransferPause::Storage)));
        assert_eq!((current.label, current.bytes, current.received), ("Paused", None, Some(9)));
        d.download_total = 12;
        d.downloaded = 8;
        assert_eq!(floor.observe(5, a, sample(&d, None)).bytes, None);
        assert_eq!(floor.observe(6, a, sample(&d, None)).bytes, Some((8, 12)));
        d.download_total = 0;
        d.downloaded = 2;
        assert_eq!(floor.observe(6, b, sample(&d, None)).received, Some(2));
        d.phase = DownloadPhase::Finishing;
        assert!(floor.observe(6, b, sample(&d, None)).received.is_none());
        d.phase = DownloadPhase::Downloading;
        let stale = floor.observe(6, b, sample(&d, None));
        assert!(stale.stale_stage && stale.received.is_none());
    }
}


#[cfg(test)]
#[test]
fn w52_m16l_retired_transfer_readout_does_not_follow_another_copy() {
    use std::path::Path;

    let original = Path::new("/fixture/internal/steamapps/common/SameTitle");
    let replacement = Path::new("/fixture/sd/steamapps/common/SameTitle");
    let ctx = egui::Context::default();
    let key = egui::Id::unique(("bp-manage-download-receipt", 17u64, 4u64, 91u32));
    // Intentionally reuse the app, job and context key. Only the exact copy
    // differs. No native queue, service or on-disk library is required.
    let observe = |target: &Path, phase, downloaded, download_total| {
        let status = DownloadStatus {
            app_id: 91,
            install_dir: Some(target.to_owned()),
            phase,
            downloaded,
            download_total,
            ..Default::default()
        };
        let readback = client::download::transfer_readback(&status, true, None);
        managed_download_sample(&status, readback).map(|sample| {
            observe_job_receipt(&ctx, key, 9, status.install_dir.as_deref(), sample)
        })
    };
    assert_eq!(
        observe(original, DownloadPhase::Downloading, 80, 100).unwrap().bytes,
        Some((80, 100)),
    );
    let finishing = observe(original, DownloadPhase::Finishing, 100, 100).unwrap();
    assert_eq!((finishing.bytes, finishing.received, finishing.stale_stage), (None, None, false));
    let late = observe(original, DownloadPhase::Downloading, 90, 100).unwrap();
    assert_eq!((late.bytes, late.received, late.stale_stage), (None, None, true));
    assert_eq!(late.label, finishing.label);
    assert!(observe(original, DownloadPhase::Done, 100, 100).is_none());

    assert_eq!(receipt_location(Some(replacement), false, Some(original)), ReceiptLocation::Other(original));
    assert_eq!(receipt_location(Some(replacement), false, None), ReceiptLocation::Unknown);
    let first_new = observe(replacement, DownloadPhase::Downloading, 2, 0).unwrap();
    assert_eq!((first_new.bytes, first_new.received, first_new.stale_stage), (None, Some(2), false));
    assert_ne!(first_new.label, finishing.label);
    assert_eq!(
        observe(replacement, DownloadPhase::Downloading, 3, 60).unwrap().bytes,
        Some((3, 60)),
    );
    assert_eq!(receipt_location(Some(original), false, Some(replacement)), ReceiptLocation::Other(replacement));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
fn move_progress_test_ticket(job: u64) -> client::odin_storage::MoveTicket {
    use client::odin_storage::{MoveTicket, Selection};
    use local::odin_storage::LibraryId;

    let volume = |root: &str, mount: u64| -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": root, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": "/fixture",
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    };
    let source = model::InstalledGame {
        app_id: 42,
        name: "Fixture".into(),
        library: "/fixture/source".into(),
        install_dir: "/fixture/source/steamapps/common/Title".into(),
        size_on_disk: 32,
        last_updated: Some(1),
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let selection = Selection::selected(
        volume("/fixture/source", 10),
        volume("/fixture/target", 20),
    ).unwrap();
    MoveTicket::new(10, 3, 42, job, selection, &source)
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w53_m42d_stop_review_keeps_phase_floor_until_return_and_forgets_it_for_successor() {
    use client::Event;
    use client::odin_storage::{MoveSnapshot, MoveTicket};
    use local::manage::{MovePhase::*, Progress};

    let ticket = move_progress_test_ticket(9);
    let successor = move_progress_test_ticket(10);
    let snapshot = |ticket: &MoveTicket, phase, done_bytes| {
        let mut snapshot = MoveSnapshot::read(ticket.clone(), &Progress::default());
        snapshot.phase = phase;
        snapshot.done_bytes = done_bytes;
        snapshot.total_bytes = 32;
        snapshot
    };
    let mut state = client::State::default();
    state.steam_id = ticket.owner();
    state.launch_epoch = ticket.login_epoch();
    state.phase = client::state::Phase::LoggedIn;
    state.account = "fixture".into();
    let app = ticket.app();
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();

    // The modal reads Stop before the Properties body paints. Omitting the
    // body on this frame is essential to reproduce the lost observation.
    let mut frame = |state: &client::State, body: bool| {
        let observed = state.move_status(app).unwrap();
        let active = state.moving.contains_key(&app);
        let mut allowed = false;
        let mut readout = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            allowed = move_stop_current(ui.ctx(), observed, active);
            if body {
                readout = move_sample(
                    observed.phase,
                    move_receipt_stage(observed.phase, active),
                    (observed.done_bytes, observed.total_bytes),
                ).map(|sample| observe_move_receipt(
                    ui.ctx(), move_receipt_key(&observed.ticket), &observed.ticket, sample,
                ));
            }
        });
        textures.finish(&mut out);
        (allowed, readout)
    };

    state.apply(&Event::MoveAccepted(snapshot(&ticket, Preparing, 0)));
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, Copying, 8)));
    let (allowed, readout) = frame(&state, true);
    assert!(allowed);
    assert_eq!(readout.unwrap().bytes, Some((8, 32)));

    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, Publishing, 32)));
    assert!(!frame(&state, false).0, "the review withdraws Stop during publishing");
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, Copying, 12)));
    assert_eq!(state.move_status(app).unwrap().phase, Copying, "the actor still has a delayed same-ticket tick");
    let (allowed, readout) = frame(&state, true);
    assert!(!allowed, "the return frame must not restore the old Stop action");
    let readout = readout.unwrap();
    assert!(readout.stale_stage);
    assert_eq!(readout.label, move_phase_label(Publishing));
    assert_eq!(readout.bytes, None);

    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, CopiedSourceRetained, 32)));
    assert!(frame(&state, true).0, "the next genuinely cancellable phase is not blocked");
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, StopRequested, 32)));
    assert!(!frame(&state, false).0);
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, CopiedSourceRetained, 32)));
    let (allowed, readout) = frame(&state, true);
    assert!(!allowed, "a duplicate confirmation after acceptance cannot reopen Stop");
    let readout = readout.unwrap();
    assert!(readout.stale_stage);
    assert_eq!(readout.label, move_phase_label(StopRequested));
    assert_eq!(readout.bytes, None);
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, Cancelled, 32)));
    assert_eq!(Summary::storage(&state, app), Some(Summary::MoveAwaitingReceipt));
    let (allowed, readout) = frame(&state, true);
    assert!(!allowed);
    let readout = readout.unwrap();
    assert_eq!(readout.label, move_phase_label(StopRequested));
    assert_eq!(readout.bytes, None);
    state.apply(&Event::MoveTerminal { snapshot: snapshot(&ticket, Cancelled, 32), result: Err("fixture stop".into()) });
    assert!(!state.moving.contains_key(&app));

    state.apply(&Event::MoveAccepted(snapshot(&successor, Preparing, 0)));
    state.apply(&Event::MoveProgressScoped(snapshot(&successor, Copying, 1)));
    state.apply(&Event::MoveTerminal {
        snapshot: snapshot(&ticket, Completed, 32),
        result: Ok(local::manage::MoveReport {
            app_id: app,
            from_library: ticket.source_library().to_path_buf(),
            to_library: ticket.selection().destination().to_path_buf(),
            new_install_dir: "/fixture/target/steamapps/common/Title".into(),
            bytes_moved: 32,
            files_moved: 1,
            workshop_moved: false,
            used_rename: false,
        }),
    });
    state.apply(&Event::MoveProgressScoped(snapshot(&ticket, StopRequested, 32)));
    assert_eq!(state.move_status(app).unwrap().ticket, successor);
    let (allowed, readout) = frame(&state, true);
    assert!(allowed, "same AppId does not share the old ticket's Stop phase floor");
    assert_eq!(readout.unwrap().bytes, Some((1, 32)));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w53_m30w_noncancellable_move_phase_releases_focused_stop_row() {
    use crate::bigpicture::{BigPicture, focus::Place};
    use egui::{Rect, pos2, vec2};
    use local::manage::MovePhase;

    let ticket = move_progress_test_ticket(9);
    let stop_id = super::move_ui::stop_row_id(&ticket);

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let stop_rect = Rect::from_min_size(pos2(24.0, 120.0), vec2(320.0, 58.0));
    let trailing_rect = Rect::from_min_size(pos2(24.0, 192.0), vec2(320.0, 58.0));

    for phase in [
        MovePhase::Publishing,
        MovePhase::Committing,
        MovePhase::StopRequested,
        MovePhase::Completed,
    ] {
        let in_flight = phase != MovePhase::Completed;
        let mut observation = client::odin_storage::MoveSnapshot::read(
            ticket.clone(), &local::manage::Progress::default());
        observation.phase = phase;
        assert!(!move_stop_current(&ctx, &observation, in_flight));
        assert!(!move_stop_pending(&ctx, &observation, in_flight));
        assert!(!phase.can_cancel(), "{phase:?} must be non-cancellable");
        assert!(
            !move_inspection_needed(phase, in_flight, true, true),
            "{phase:?} with both healthy mounts must not trigger inspection redirect"
        );

        let mut bp = BigPicture::default();
        let trailing_id = egui::Id::unique(("bp-manage-after-stop", phase as u8));
        bp.preferred = Some(stop_id);
        bp.focus.current = Some(stop_id);

        // Frame 1 (Copying): Stop move row is drawn and holds controller focus.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let stop_hit = bp.focus.item(ui, stop_id, stop_rect, screen, Place::Page);
            let _ = bp.focus.item(ui, trailing_id, trailing_rect, screen, Place::Page);
            assert!(stop_hit.focused);
            bp.focus.end(&[stop_id, trailing_id], stop_id);
        });
        textures.finish(&mut out);
        assert_eq!(bp.focus.current, Some(stop_id));

        // Frame 2 (non-cancellable phase with residual A press): Stop move row is
        // not drawn; focus is cleared, press is consumed, repaint is requested,
        // and the trailing action row cannot misfire.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            assert!(release_vanished_stop_focus(&mut bp, ui.ctx(), &ticket));
            assert_eq!(bp.focus.current, None);
            assert_eq!(bp.preferred, None);
            assert!(!bp.focus.take_press(), "residual A press must be consumed");
            let trailing = bp.focus.item(ui, trailing_id, trailing_rect, screen, Place::Page);
            assert!(!trailing.activated, "trailing row must not fire after Stop row vanishes");
        });
        textures.finish(&mut out);
        assert_eq!(
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "vanished Stop row focus release must request repaint"
        );

        // Reconcile the next real paint instead of assigning a fallback in
        // the fixture. The trailing control is accessible but cannot replay A.
        let mut activated = false;
        let mut accessible = None;
        let mut unrelated_released = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            activated = bp.focus.item(ui, trailing_id, trailing_rect, screen, Place::Page).activated;
            bp.focus.end(&[trailing_id], trailing_id);
            unrelated_released = release_vanished_stop_focus(&mut bp, ui.ctx(), &ticket);
            accessible = bp.focus.reader_visible_focus(ui.ctx());
        });
        textures.finish(&mut out);
        assert!(!unrelated_released, "the real fallback is not the retired Stop row");
        assert_eq!(bp.focus.current, Some(trailing_id));
        assert_eq!(accessible, Some(trailing_id));
        assert!(!activated);

        // Focus::end selected the fallback after its row was registered.
        // The host repaints the new selection; the first registration while
        // focused is its reveal, and cannot activate it.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let trailing = bp.focus.item(ui, trailing_id, trailing_rect, screen, Place::Page);
            assert!(trailing.focused, "the repaint must reveal the selected fallback");
            assert!(!trailing.activated, "revealing the fallback must not replay confirmation");
            assert_eq!(bp.focus.reader_visible_focus(ui.ctx()), Some(trailing_id));
        });
        textures.finish(&mut out);

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            activated = bp.focus.item(ui, trailing_id, trailing_rect, screen, Place::Page).activated;
        });
        textures.finish(&mut out);
        assert!(activated, "a new confirmation can operate the accessible fallback");
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod m44z_archive_progress_tests {
    use super::{archive_projection, Summary};
    use client::{ArchiveTicket, ArchiveUpdate, Event, State};
    use local::odin_storage::LibraryId;
    use model::{InstalledGame, InstallState};
    use std::{path::{Path, PathBuf}, sync::Arc};

    fn volume(root: &Path, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root":root, "canonical":root, "boot":"fixture", "mount":mount, "unique_mount":mount,
            "mount_point":root, "device":mount, "root_inode":10, "apps_inode":11, "apps_device":mount
        })).unwrap()
    }

    fn game(root: &str) -> InstalledGame {
        let library = PathBuf::from(root);
        InstalledGame { app_id: 42, name: "Fixture".into(), install_dir: library.join("steamapps/common/Game"),
            library, last_updated: Some(7), size_on_disk: 9, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: InstallState::Installed }
    }

    fn state() -> State {
        let mut s = State::default();
        s.phase = client::state::Phase::LoggedIn;
        s.steam_id = 12;
        s.launch_epoch = 13;
        s
    }

    fn project(s: &State, selected: Option<&InstalledGame>, rows: &[InstalledGame], current: Option<&LibraryId>) -> Summary {
        let row = Summary::storage(s, 42).expect("storage remains globally busy");
        let visible = archive_projection(row, s, 42, selected, rows, true,
            |v| current.is_some_and(|id| v.check(v.root(), id).is_ok()));
        assert!(!visible.opens_downloads(), "neither a verified meter nor a busy hint owns a recovery action");
        visible
    }

    #[test]
    fn m44z_backup_bytes_require_accepted_source_unique_row_and_current_volume() {
        let a = game("/fixture/A"); let b = game("/fixture/B");
        let rows = [a.clone(), b.clone()]; let vol = volume(&a.library, 7);
        let mut s = state();
        s.apply(&Event::BackupProgress { app_id: 42, done_bytes: 90, total_bytes: 100 });
        assert_eq!(project(&s, Some(&a), &rows, Some(&vol)), Summary::ArchiveBusy);
        let job = Arc::new(ArchiveTicket::backup(3, 12, 13, &a, vol.clone()));
        s.apply(&Event::ArchiveReadback(job.clone(), ArchiveUpdate::Accepted(6)));
        s.apply(&Event::ArchiveReadback(job.clone(), ArchiveUpdate::Bytes(3, 6)));
        s.apply(&Event::BackupProgress { app_id: 42, done_bytes: 90, total_bytes: 100 });
        s.apply(&Event::BackupFinished { app_id: 42, result: Err("old".into()) });
        assert_eq!(project(&s, Some(&a), &rows, Some(&vol)).bytes(), Some((3, 6)));
        let changed = InstalledGame { last_updated: Some(8), ..a.clone() };
        for (selected, published, current) in [
            (Some(&b), &rows[..], Some(&vol)), (None, &rows, Some(&vol)), (Some(&a), &rows, None),
            (Some(&a), &rows, Some(&volume(&a.library, 8))), (Some(&a), &[a.clone(), a.clone()], Some(&vol)),
            (Some(&changed), &[changed.clone()], Some(&vol)),
        ] {
            let other = project(&s, selected, published, current);
            assert_eq!(other, Summary::ArchiveBusy); assert_eq!(other.bytes(), None);
        }
        s.launch_epoch += 1;
        assert_eq!(project(&s, Some(&a), &rows, Some(&vol)), Summary::ArchiveBusy);
        s.launch_epoch -= 1;
        assert_eq!(project(&s, Some(&a), &rows, Some(&vol)).bytes(), Some((3, 6)));
        s.apply(&Event::ArchiveReadback(job, ArchiveUpdate::Finished));
        assert!(!s.backing_up.contains_key(&42));
    }

    #[test]
    fn m44z_restore_target_and_job_retirement_do_not_borrow_an_old_sample() {
        let a = game("/fixture/A"); let b = game("/fixture/B"); let rows = [a.clone(), b.clone()];
        let va = volume(&a.library, 7); let vb = volume(&b.library, 9);
        let mut s = state();
        let make = |serial, app: &InstalledGame, vol: LibraryId| Arc::new(ArchiveTicket::restore(
            serial, 12, 13, 42, "Game".into(), app.library.clone(), "Game", vol));
        let first = make(3,&a,va.clone()); let next = make(4,&b,vb.clone());
        s.apply(&Event::ArchiveReadback(first.clone(), ArchiveUpdate::Accepted(7)));
        s.apply(&Event::ArchiveReadback(first.clone(), ArchiveUpdate::Bytes(4,7)));
        assert_eq!(project(&s,Some(&a),&rows,Some(&va)).bytes(),Some((4,7)));
        assert_eq!(project(&s,Some(&b),&rows,Some(&vb)),Summary::ArchiveBusy);
        s.apply(&Event::ArchiveReadback(first.clone(), ArchiveUpdate::Finished));
        s.apply(&Event::ArchiveReadback(next.clone(), ArchiveUpdate::Accepted(12)));
        s.apply(&Event::ArchiveReadback(next.clone(), ArchiveUpdate::Bytes(1,12)));
        for old in [ArchiveUpdate::Bytes(7,7),ArchiveUpdate::Finished,ArchiveUpdate::Accepted(7)] {
            s.apply(&Event::ArchiveReadback(first.clone(), old));
        }
        s.apply(&Event::RestoreProgress { app_id: 42, name: "old".into(), done_bytes: 7, total_bytes: 7 });
        s.apply(&Event::RestoreFinished { result: Err("old".into()) });
        assert_eq!(project(&s,Some(&a),&rows,Some(&va)),Summary::ArchiveBusy);
        assert_eq!(project(&s,Some(&b),&rows,Some(&vb)).bytes(),Some((1,12)));
        s.apply(&Event::ArchiveReadback(next.clone(), ArchiveUpdate::Finished));
        s.apply(&Event::ArchiveReadback(next, ArchiveUpdate::Bytes(11,12)));
        assert!(s.restoring.is_none());
    }

    #[test]
    fn m44z_new_archive_kind_for_same_app_retires_old_readout_not_new_busy_lock() {
        let a = game("/fixture/A"); let b = game("/fixture/B"); let rows = [a.clone(), b.clone()];
        let va = volume(&a.library, 7); let vb = volume(&b.library, 9);
        let old = Arc::new(ArchiveTicket::backup(4, 12, 13, &a, va.clone()));
        let new = Arc::new(ArchiveTicket::restore(5, 12, 13, 42, "Game".into(), b.library.clone(), "Game", vb.clone()));
        let last = Arc::new(ArchiveTicket::backup(6, 12, 13, &a, va.clone()));
        let mut s = state();
        s.apply(&Event::ArchiveReadback(old.clone(), ArchiveUpdate::Accepted(6)));
        s.apply(&Event::ArchiveReadback(new.clone(), ArchiveUpdate::Accepted(7)));
        s.apply(&Event::ArchiveReadback(new.clone(), ArchiveUpdate::Bytes(4, 7)));
        s.apply(&Event::ArchiveReadback(old.clone(), ArchiveUpdate::Bytes(6, 6)));
        assert!(!s.backing_up.contains_key(&42));
        assert_eq!(project(&s, Some(&b), &rows, Some(&vb)).bytes(), Some((4, 7)));
        s.apply(&Event::ArchiveReadback(old.clone(), ArchiveUpdate::Finished));
        s.apply(&Event::ArchiveReadback(last.clone(), ArchiveUpdate::Accepted(15)));
        s.apply(&Event::ArchiveReadback(last.clone(), ArchiveUpdate::Bytes(2, 15)));
        for stale in [ArchiveUpdate::Accepted(7), ArchiveUpdate::Bytes(7, 7), ArchiveUpdate::Finished] {
            s.apply(&Event::ArchiveReadback(new.clone(), stale));
        }
        assert!(s.restoring.is_none());
        assert_eq!(project(&s, Some(&a), &rows, Some(&va)).bytes(), Some((2, 15)));
        s.apply(&Event::ArchiveReadback(last, ArchiveUpdate::Finished));
        s.apply(&Event::ArchiveReadback(old, ArchiveUpdate::Accepted(6)));
        assert!(s.restoring.is_none() && !s.backing_up.contains_key(&42));
    }
}

#[cfg(test)]
#[test]
fn w53_m46q_download_readout_keeps_success_zero_and_unknown_separate_across_games() {
    use crate::builtin::downloads::{NativeTransfer, NativeTransferResult};
    use std::path::Path;

    let (owner, epoch, a, b, job) = (71u64, 4u64, 41u32, 42u32, 9u64);
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let target = Path::new("/fixture/shared/display-name");
    let status = |id, phase, downloaded, download_total| DownloadStatus {
        app_id: id, phase, downloaded, download_total,
        install_dir: Some(target.to_owned()),
        ..Default::default()
    };
    let complete = NativeTransferResult {
        owner, login_epoch: epoch, app: a, job, outcome: NativeTransferOutcome::Completed,
    };
    let mut tick = |id, d: &DownloadStatus, admitted: bool, last_result: Option<NativeTransferResult>| {
        let worker = Some((id, job));
        let metrics = client::download::transfer_readback(d, true, None);
        let frame = NativeQueueFrame {
            worker,
            current: admitted.then_some(NativeTransfer {
                owner, login_epoch: epoch, app: id, job, metrics,
                cancellable: false, pausable: false, resumable: false,
            }),
            upcoming: Vec::new(), queue_published: true, catalog_ready: true, last_result,
        };
        let download = current_download(Some(d).filter(|status| status.app_id == id), false, false, true);
        let transfer = scoped_worker_transfer(owner, epoch, id, worker, Some(&frame), true, None);
        let summary = Summary::read(None, download, None, None, transfer);
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let lifecycle = observe_lifecycle(ui.ctx(), owner, epoch, id, download, false, true);
            let readout = match transfer {
                Some(TransferPresentation::Observed(metrics)) => download
                    .and_then(|d| managed_download_sample(d, metrics))
                    .map(|sample| observe_job_receipt(
                        ui.ctx(),
                        egui::Id::unique(("bp-manage-download-receipt", owner, epoch, id)),
                        job, download.and_then(|d| d.install_dir.as_deref()), sample,
                    )),
                _ => None,
            };
            let bytes = if lifecycle.shows_progress_bar() {
                readout.map_or_else(|| summary.and_then(Summary::bytes), |r| r.bytes)
            } else {
                None
            };
            let received = readout.map_or_else(|| summary.and_then(Summary::received_bytes), |r| r.received);
            result = Some((summary, bytes, bytes.map(readout_fraction), received));
        });
        textures.finish(&mut out);
        result.unwrap()
    };

    let a_active = status(a, DownloadPhase::Downloading, 24, 32);
    assert_eq!(tick(a, &a_active, true, None).1, Some((24, 32)));
    let a_done = status(a, DownloadPhase::Done, 32, 32);
    let (summary, bytes, fraction, received) = tick(a, &a_done, false, Some(complete));
    assert_eq!(summary, Some(Summary::PendingTransfer("Finishing…")));
    assert_eq!((bytes, fraction, received), (None, None, None));

    // B has the same synthetic path and numerical job to isolate AppId; an
    // old terminal receipt neither grants B a result nor hides its fresh zeros.
    let (summary, bytes, _, received) = tick(b, &a_done, false, Some(complete));
    assert_eq!(summary, Some(Summary::PendingTransfer("Preparing…")));
    assert_eq!((bytes, received), (None, None));
    let b_unknown = status(b, DownloadPhase::Downloading, 0, 0);
    let (summary, bytes, fraction, received) = tick(b, &b_unknown, true, Some(complete));
    assert!(matches!(summary, Some(Summary::TransferReceived(_, 0))));
    assert_eq!((bytes, fraction, received), (None, None, Some(0)));
    let b_zero = status(b, DownloadPhase::Downloading, 0, 64);
    let (_, bytes, fraction, _) = tick(b, &b_zero, true, Some(complete));
    assert_eq!((bytes, fraction), (Some((0, 64)), Some(0.0)));
    let b_active = status(b, DownloadPhase::Downloading, 16, 64);
    assert_eq!(tick(b, &b_active, true, Some(complete)).2, Some(0.25));
}

#[cfg(test)]
#[test]
fn w53_m46q_move_keeps_missing_total_distinct_from_a_fresh_zero() {
    use local::manage::MovePhase::{Completed, Copying};
    use std::path::Path;

    let dst = Some(Path::new("/fixture/destination"));
    let mut a = ReceiptWatermark::default();
    let mut b = ReceiptWatermark::default();
    let active = |pair| move_sample(Copying, MoveReceiptStage::Active, pair).unwrap();
    assert_eq!(a.observe(9, dst, active((15, 20))).bytes, Some((15, 20)));
    let awaiting = move_sample(Completed, move_receipt_stage(Completed, true), (20, 20)).unwrap();
    assert_eq!(a.observe(9, dst, awaiting).bytes, None);
    assert!(move_sample(Completed, move_receipt_stage(Completed, false), (20, 20)).is_none());

    let unknown = b.observe(9, dst, active((0, 0)));
    assert_eq!((unknown.bytes, unknown.received, unknown.stale_stage), (None, None, false));
    let known_zero = b.observe(9, dst, active((0, 64)));
    assert_eq!(known_zero.bytes, Some((0, 64)));
    assert_eq!(known_zero.bytes.map(readout_fraction), Some(0.0));
    assert!(a.observe(9, dst, active((16, 20))).stale_stage);
    assert_eq!(b.observe(9, dst, active((8, 64))).bytes, Some((8, 64)));
}

#[cfg(test)]
#[test]
fn w53_m46q_back_from_downloads_never_restores_the_previous_game_opener() {
    use crate::bigpicture::{BigPicture, Page, Tab, tab_id};

    let (owner, epoch, a, b) = (71, 4, 41, 42);
    let mut bp = BigPicture { active: true, ..Default::default() };
    bp.tab = Tab::Library;
    for (i, id) in [a, b].into_iter().enumerate() {
        let t = (i + 1) as f64 * 10.0;
        let opener = downloads_recovery_id(owner, epoch, id);
        bp.open(Page::Game(id), t);
        bp.open(Page::GameManage(id), t + 1.0);
        bp.focus.current = Some(opener);

        assert!(open_downloads_recovery(&mut bp, t + 2.0));
        assert_eq!(bp.page(), Page::Tab(Tab::Downloads));
        assert_eq!(bp.focus.current, Some(tab_id(Tab::Downloads)));
        bp.back(t + 3.0);
        assert_eq!(bp.page(), Page::GameManage(id));
        assert_eq!(bp.focus.current, Some(opener));
        if id == b {
            assert_ne!(bp.focus.current, Some(downloads_recovery_id(owner, epoch, a)));
        }
        bp.back(t + 4.0);
        assert_eq!(bp.page(), Page::Game(id));
        bp.back(t + 5.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
    }
}

#[cfg(test)]
#[test]
fn m52h_move_overrun_never_admits_false_full_or_poisons_reestimated_total() {
    use local::manage::MovePhase::*;
    use std::path::Path;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let key = egui::Id::unique(("bp-manage-move-receipt", 71u64, 4u64, 41u32));
    let dest = Some(Path::new("/fixture/dest"));
    let mut tick = |job, phase, in_flight, pair| {
        let mut readback = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            readback = move_sample(phase, move_receipt_stage(phase, in_flight), pair)
                .map(|sample| observe_job_receipt(ui.ctx(), key, job, dest, sample));
        });
        textures.finish(&mut out);
        readback
    };
    assert_eq!(tick(11, Copying, true, (80, 100)).unwrap().bytes, Some((80, 100)));
    // The copy loop can increment bytes beyond the walked estimate before
    // its final length check fails. This is an invalid meter, not 100%.
    let over = tick(11, Copying, true, (108, 100)).unwrap();
    assert_eq!(over.label, move_phase_label(Copying));
    assert_eq!((over.bytes, over.received, over.stale_stage), (None, None, false));
    assert_eq!(over.bytes.map(readout_fraction), None);
    // Do not cache the clamped false full value. If the next estimate is
    // valid and does not regress the last admitted fraction it is displayable.
    let revised = tick(11, Copying, true, (110, 130)).unwrap();
    assert_eq!(revised.bytes, Some((110, 130)));
    assert!(revised.bytes.map(readout_fraction).unwrap() < 1.0);
    assert_eq!(tick(11, Copying, true, (130, 130)).unwrap().bytes.map(readout_fraction), Some(1.0));
    assert_eq!(move_receipt_stage(Copying, true), MoveReceiptStage::Active);
    // During verification/publish, zero counters are not a new zero bar.
    let verify = tick(11, CopiedSourceRetained, true, (0, 0)).unwrap();
    assert_eq!(verify.label, move_phase_label(CopiedSourceRetained));
    assert!(verify.bytes.is_none());
    assert!(tick(11, Copying, true, (130, 130)).unwrap().stale_stage);
    assert!(tick(11, StopRequested, true, (0, 0)).unwrap().bytes.is_none());
    assert!(tick(11, Cancelled, true, (130, 130)).unwrap().bytes.is_none());
    assert!(tick(11, Cancelled, false, (130, 130)).is_none());
    assert!(tick(11, Copying, true, (130, 130)).unwrap().stale_stage);

    // A genuinely admitted successor on the same app/destination resets
    // the floor. An unmeasured pair is different from measured zero.
    let unknown = tick(12, Copying, true, (0, 0)).unwrap();
    assert_eq!((unknown.bytes, unknown.stale_stage), (None, false));
    assert_eq!(tick(12, Copying, true, (0, 200)).unwrap().bytes.map(readout_fraction), Some(0.0));
    assert_eq!(tick(12, Copying, true, (10, 200)).unwrap().bytes, Some((10, 200)));
    let first_bad = tick(13, Copying, true, (u64::MAX, u64::MAX-1)).unwrap();
    assert_eq!((first_bad.bytes, first_bad.stale_stage), (None, false));
    assert!(tick(13, Copying, true, (u64::MAX-1, u64::MAX)).unwrap()
        .bytes.map(readout_fraction).unwrap() < 1.0);
}

#[cfg(test)]
#[test]
fn m52h_move_download_handoff_keeps_same_app_successor_and_verification_separate() {
    use crate::builtin::downloads::{NativeTransfer, NativeTransferResult};
    use local::manage::MovePhase::*;
    use std::path::Path;
    let (owner, epoch, id) = (71, 4, 41);
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let old_dir = Path::new("/fixture/old/Title");
    let new_dir = Path::new("/fixture/new/Title");
    let terminal = NativeTransferResult {
        owner, login_epoch: epoch, app: id, job: 9, outcome: NativeTransferOutcome::Cancelled,
    };
    let old = DownloadStatus { app_id:id, phase:DownloadPhase::Failed, downloaded:100,
        download_total:100, error:Some("synthetic failure".into()), install_dir:Some(old_dir.to_owned()), ..Default::default() };
    let next = DownloadStatus { app_id:id, phase:DownloadPhase::Downloading, downloaded:0,
        download_total:64, install_dir:Some(new_dir.to_owned()), ..Default::default() };
    let frame = |status: Option<&DownloadStatus>| NativeQueueFrame {
        worker:Some((id,10)),current:status.map(|d| NativeTransfer {
            owner,login_epoch:epoch,app:id,job:10,
            metrics:client::download::transfer_readback(d,true,None),
            cancellable:false,pausable:false,resumable:false,
        }),upcoming:Vec::new(),queue_published:true,catalog_ready:true,last_result:Some(terminal),
    };
    let dt = current_download(Some(&old),false,false,true);
    assert!(dt.is_none());
    let preparing = scoped_worker_transfer(owner,epoch,id,Some((id,10)),Some(&frame(None)),true,None);
    assert_eq!(Summary::read(None,dt,None,None,preparing),Some(Summary::PendingTransfer("Preparing…")));
    let movement = Summary::Moving((8,32));
    assert_eq!(Summary::read(Some(movement),dt,None,None,preparing),Some(movement));
    assert!(!movement.opens_downloads());

    let read = |d: &DownloadStatus| {
        let mut result = None;
        let out=ctx.run_ui(egui::RawInput::default(),|ui| {
            let f=frame(Some(d));
            let transfer=scoped_worker_transfer(owner,epoch,id,Some((id,10)),Some(&f),true,None);
            let download=current_download(Some(d),false,false,true);
            let summary=Summary::read(None,download,None,None,transfer).unwrap();
            let lifecycle=observe_lifecycle(ui.ctx(),owner,epoch,id,download,false,true);
            let readout = match transfer {
                Some(TransferPresentation::Observed(metrics)) => download
                    .and_then(|status| managed_download_sample(status,metrics))
                    .map(|sample| observe_job_receipt(ui.ctx(),
                        egui::Id::unique(("bp-manage-download-receipt",owner,epoch,id)),
                        10,d.install_dir.as_deref(),sample)),
                _=>None,
            };
            let bytes = if lifecycle.shows_progress_bar() {
                readout.map_or_else(|| summary.bytes(),|r|r.bytes)
            } else {None};
            result=Some((summary,bytes,bytes.map(readout_fraction)));
        });
        result.map(|v|(v,out))
    };
    let ((_,bytes,fraction),mut out)=read(&next).unwrap();
    textures.finish(&mut out);
    assert_eq!((bytes,fraction),(Some((0,64)),Some(0.0)));
    let verification=DownloadStatus { phase:DownloadPhase::Verifying, disk_done:0,disk_total:0,
        downloaded:64,download_total:64,..next.clone() };
    let ((summary,bytes,fraction),mut out)=read(&verification).unwrap();
    textures.finish(&mut out);
    assert!(matches!(summary,Summary::Transfer("Verifying files…",_)));
    assert_eq!((bytes,fraction),(None,None));
    let known=DownloadStatus{disk_total:64,..verification};
    let ((_,bytes,fraction),mut out)=read(&known).unwrap();
    textures.finish(&mut out);
    assert_eq!((bytes,fraction),(Some((0,64)),Some(0.0)));

    // Failure is historical and copy-specific. No old location can attach to
    // the new installation; the user can navigate but not reuse old bytes.
    assert_eq!(terminal_move_scope(Failed,false,true,false,true,false),MoveTerminalScope::CheckOriginal);
    assert_eq!(terminal_move_scope(Failed,false,false,true,true,true),MoveTerminalScope::Hidden);
    let problem=move_terminal_text(MoveTerminalScope::CheckOriginal,move_phase_label(Failed),
        move_phase_label(Failed).to_owned(),old_dir,new_dir).unwrap();
    assert!(!problem.contains(old_dir.to_str().unwrap()) && !problem.contains(new_dir.to_str().unwrap()));
    assert_eq!(receipt_location(Some(new_dir),false,Some(old_dir)),ReceiptLocation::Other(old_dir));
    let failure=Summary::read(None,Some(&old),None,None,None).unwrap();
    assert_eq!(failure,Summary::Incomplete);
    assert!(failure.opens_downloads() && failure.bytes().is_none());
}

#[cfg(test)]
#[test]
fn m52h_failed_transfer_back_returns_to_same_app_then_fresh_move_restarts_meter() {
    use crate::bigpicture::{BigPicture, Page, Tab, tab_id};
    use local::manage::MovePhase::*;
    let id=41;
    let mut bp=BigPicture{active:true,..Default::default()};
    bp.tab=Tab::Library;
    bp.open(Page::Game(id),1.0);
    bp.open(Page::GameManage(id),2.0);
    let old=DownloadStatus{app_id:id,phase:DownloadPhase::Failed,error:Some("synthetic".into()),
        downloaded:100,download_total:100,..Default::default()};
    let failed=Summary::read(None,Some(&old),None,None,None).unwrap();
    assert!(failed.opens_downloads() && failed.bytes().is_none());
    let opener=downloads_recovery_id(71,4,id);
    bp.focus.current=Some(opener);
    assert!(open_downloads_recovery(&mut bp,3.0));
    assert_eq!(bp.page(),Page::Tab(Tab::Downloads));
    assert_eq!(bp.focus.current,Some(tab_id(Tab::Downloads)));
    bp.back(4.0);
    assert_eq!(bp.page(),Page::GameManage(id));
    assert_eq!(bp.focus.current,Some(opener));
    let mut water=ReceiptWatermark::default();
    let old_pending=move_sample(Failed, MoveReceiptStage::AwaitingTerminal,(100,100)).unwrap();
    assert!(water.observe(9,None,old_pending).bytes.is_none());
    let restart=move_sample(Copying,MoveReceiptStage::Active,(0,64)).unwrap();
    assert_eq!(water.observe(10,None,restart).bytes,Some((0,64)));
    bp.back(5.0);
    assert_eq!(bp.page(),Page::Game(id));
}

#[cfg(test)]
#[test]
fn m54l_detached_source_keeps_pending_locations_without_reviving_progress() {
    use local::manage::MovePhase::{Cancelled, Copying};
    use std::path::Path;

    let src = Path::new("/fixture/detached-source/steamapps/common/SameGame");
    let dst = Path::new("/fixture/other-volume");
    let paths = Some((src, dst));
    let mut receipt = ReceiptWatermark::default();
    let mut tick = |selected, from, to, bytes| {
        let scope = move_active_scope(selected, from, to);
        let mut sample = move_sample(Copying, MoveReceiptStage::Active, bytes).unwrap();
        if scope != MoveActiveScope::Original {
            sample.meter = None;
        }
        let read = receipt.observe(9, Some(dst), sample);
        (scope, move_active_text(scope, read.label.to_owned(), paths), read.bytes)
    };

    assert_eq!(tick(true, true, true, (20, 32)).2, Some((20, 32)));
    // Same selected installation retained in inventory, but its source proof
    // vanished before the worker returned. The identity does not admit paths or bytes.
    let detached = tick(true, false, true, (32, 32));
    assert_eq!(detached.0, MoveActiveScope::CheckLocations);
    assert_eq!(detached.1,
        move_active_text(MoveActiveScope::CheckLocations, "not visible".into(), None));
    assert!(!detached.1.contains("detached-source") && !detached.1.contains("other-volume"));
    assert_eq!(detached.2, None);
    assert_eq!(tick(false, false, true, (32, 32)).0, MoveActiveScope::OtherCopy);
    assert_eq!(tick(true, true, false, (32, 32)).0, MoveActiveScope::CheckLocations);
    // Missing and regressing samples cannot imply full or poison the next valid sample.
    assert_eq!(tick(true, true, true, (0, 0)).2, None);
    assert_eq!(tick(true, true, true, (19, 32)).2, None);
    assert_eq!(tick(true, true, true, (22, 32)).2, Some((22, 32)));
    let scope = terminal_move_scope(Cancelled, false, true, false, false, true);
    assert_eq!(scope, MoveTerminalScope::Hidden);
    assert!(!move_stop_phase_current(Cancelled, false, None));
    let recovered = terminal_move_scope(Cancelled, false, true, false, true, false);
    assert_eq!(recovered, MoveTerminalScope::CheckOriginal);
    let label = move_phase_label(Cancelled);
    assert_eq!(move_terminal_text(recovered, label, label.into(), src, dst).as_deref(), Some(label));
}

#[cfg(test)]
#[test]
fn m56i_raw_verification_and_move_amount_admission_does_not_create_full_meter() {
    let mut verify = DownloadStatus {
        app_id: 71, phase: DownloadPhase::Verifying,
        downloaded: 64, download_total: 64,
        disk_done: 32, disk_total: 64, ..Default::default()
    };
    let read = |d: &DownloadStatus| Summary::read(None, Some(d), None, None, None).unwrap();
    assert_eq!(read(&verify).progress_fraction(), Some(0.5));
    // A contradictory/torn disk denominator cannot borrow the old wire
    // total or become 100%; a later measured zero is a real zero.
    for (done,total) in [(33,32),(u64::MAX,u64::MAX-1),(5,0),(0,0)] {
        verify.disk_done=done;
        verify.disk_total=total;
        let row=read(&verify);
        assert!(matches!(row,Summary::Transfer("Verifying files…",_)));
        assert_eq!(row.bytes(),None);
        assert_eq!(row.progress_fraction(),None);
        assert_eq!(observed_progress_pair(done,total),(0,0));
    }
    verify.disk_done=0;
    verify.disk_total=64;
    assert_eq!(read(&verify).progress_fraction(),Some(0.0));
    verify.disk_done=u64::MAX-1;
    verify.disk_total=u64::MAX;
    assert!(read(&verify).progress_fraction().unwrap()<1.0);
    verify.disk_done=u64::MAX;
    assert_eq!(read(&verify).progress_fraction(),Some(1.0));
    verify.error=Some("operation cancelled.".into());
    let cancelled=read(&verify);
    assert_eq!(cancelled,Summary::Incomplete);
    assert_eq!(cancelled.progress_fraction(),None);
    // A cancelled verification removes its old status; no retained success.
    assert!(Summary::read(None,None,None,None,None).is_none());
}

#[cfg(test)]
#[test]
fn m56i_contradictory_receipt_does_not_pin_full_progress_or_stop_return() {
    let ctx=egui::Context::default();
    let mut textures=crate::test_textures::FrameTextures::default();
    let key=egui::Id::unique(("m56i-synthetic",7u64,4u64,71u32));
    let target=std::path::Path::new("/fixture/target");
    let mut step=|job,stage,label,pair:Option<BytePair>| {
        let mut readback=None;
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
            readback=Some(observe_job_receipt(ui.ctx(),key,job,Some(target),
                ReceiptSample {stage,label,meter:pair.map(|p|(MeterAxis::Disk,p)),received:None}));
        });
        textures.finish(&mut out);
        readback.unwrap()
    };
    assert_eq!(step(9,1,"Copying",Some((60,100))).bytes,Some((60,100)));
    assert_eq!(step(9,1,"Copying",Some((101,100))).bytes,None);
    assert_eq!(step(9,1,"Copying",Some((80,100))).bytes,Some((80,100)));
    let stopping=step(9,5,"Stopping",None);
    assert_eq!(stopping.bytes,None);
    let late=step(9,1,"Copying",Some((100,100)));
    assert!(late.stale_stage && late.bytes.is_none());
    assert_eq!(late.label,"Stopping");
    assert_eq!(step(10,1,"Copying",Some((0,200))).bytes,Some((0,200)));
}
