//! Account-scoped, read-only snapshot for native Settings → Downloads.
use super::{Downloads, Row};
use i18n::t;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use client::download::{TransferActivity, TransferAmount, TransferPause, TransferReadback, transfer_readback};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use model::{AppId, DownloadPhase as Phase, DownloadStatus};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::download_rate::qualify_transfer_rates;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::download_rate::observed_rate_label;

/// Bounded presentation classification of the existing StorageError wire
/// text. Nothing here grants review, retry, a live mount or a file operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) enum StorageIssue {
    Full,
    Unavailable,
    Insufficient { required: u64, available: u64 },
}

impl StorageIssue {
    pub(in crate::bigpicture) fn from_receipt(raw: &str) -> Option<Self> {
        // The typed disk producer emits StorageError::Display, sometimes
        // inside the exact "disk error: " envelope. Never search paths,
        // URLs, translated labels, or substrings for a storage reason.
        let raw = raw.trim();
        let raw = raw.strip_prefix("disk error: ").unwrap_or(raw);
        match raw {
            "No space available on the selected drive" => return Some(Self::Full),
            "The selected library is unavailable" => return Some(Self::Unavailable),
            _ => {}
        }
        let tail = raw.strip_prefix("Insufficient space: need ")?;
        let (need, free) = tail.strip_suffix(" available")?.split_once(" bytes, ")?;
        let required = need.parse::<u64>().ok()?;
        let available = free.parse::<u64>().ok()?;
        (required > available && required.to_string() == need && available.to_string() == free)
            .then_some(Self::Insufficient { required, available })
    }

    pub(in crate::bigpicture) fn label(self) -> String {
        match self {
            Self::Full => t!("This drive is full").to_owned(),
            Self::Unavailable => t!("This library is offline").to_owned(),
            Self::Insufficient { required, available } => format!("{}   {} / {}",
                t!("Not enough space for this installation"), ui::bytes(required), ui::bytes(available)),
        }
    }
}

/// Confirmed worker settings and real local policy readback are separate
/// from transfer state and from successful disk persistence.
pub(super) fn preferences(downloads: &Downloads, state: &client::State) -> Vec<Row> {
    let (region, limits, local) = downloads.tv_preference_readout(state);
    vec![
        info(t!("Download region request"), region.label()),
        info(t!("Limits request"), limits.label()),
        info(t!("Settings confirmation"), t!("Disk save and next transfer not confirmed here")),
        info(t!("Local throttle policy"), if local {
            t!("Matches current choice")
        } else {
            t!("Current choice not yet published")
        }),
    ]
}

pub(super) fn unavailable() -> Vec<Row> {
    summary(t!("Unavailable"))
}

pub(super) fn read(downloads: &Downloads, state: &client::State, demo: bool) -> Vec<Row> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // Only ARM retires queue/history on a direct account replacement.
        // The projection receives no Ctx, actions, or command sender.
        if demo { return unavailable(); }
        let frame = downloads.native_queue_frame(state);
        let held = &state.held;
        let show_bits = downloads.tv_settings().show_bits;
        let cancelled_history=downloads.native_cancelled_history(state);
        read_snapshot_with_cancelled_history(
            state,
            super::super::security::personal_scope(state).is_some(),
            frame.as_ref(),
            crate::builtin::downloads::held_ui::warning(held),
            || fold_holds(held.rows.iter().map(|row| (
                row.request.app_id,
                hold_tag_for_row(held, state.steam_id, state.launch_epoch, row),
            ))),
            |id| {
                let error = held.paused.as_ref().filter(|(app, _)| *app == id);
                let hint = PauseHint::from_snapshot(held.paused_for_game(id), error.is_some());
                // The numeric worker, not just a matching AppID, must be
                // the one in this exact native publication.
                let issue = error.filter(|_| frame.as_ref().and_then(|f| f.worker) == held.worker())
                    .and_then(|(_, error)| StorageIssue::from_receipt(&error.to_string()));
                hint.with_issue(issue)
            },
            |bytes| observed_rate_label(bytes, show_bits),
            |job| downloads.native_throughput(state, job).and_then(|view| view.rates),
            |app| downloads.native_queue_terminal_result(state, app),
            |app| held.free_tool_waiting_membership(state.steam_id, state.launch_epoch, app),
            &cancelled_history,
        )
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (downloads, state, demo);
        unavailable()
    }
}

// Also used by synthetic tests: without the current owner/epoch publication
// a raw State cache must not reveal held warnings, app rows, or completion.
#[cfg(test)]
fn read_snapshot(
    state: &client::State,
    account_confirmed: bool,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    warning: Option<&str>,
    held_rows: impl FnOnce() -> BTreeMap<AppId, HoldTag>,
    pause: impl FnOnce(AppId) -> PauseHint,
    rate: impl Fn(u64) -> String,
    fresh_rates: impl FnOnce(&crate::builtin::downloads::NativeTransfer) -> Option<(u64, u64)>,
) -> Vec<Row> {
    read_snapshot_with_results(state, account_confirmed, frame, warning, held_rows, pause, rate, fresh_rates,
        |app| frame.and_then(|f| f.last_result).filter(|r| r.app == app))
}

#[cfg(test)]
fn read_snapshot_with_results(
    state: &client::State,
    account_confirmed: bool,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    warning: Option<&str>,
    held_rows: impl FnOnce() -> BTreeMap<AppId, HoldTag>,
    pause: impl FnOnce(AppId) -> PauseHint,
    rate: impl Fn(u64) -> String,
    fresh_rates: impl FnOnce(&crate::builtin::downloads::NativeTransfer) -> Option<(u64, u64)>,
    receipt: impl Fn(AppId) -> Option<crate::builtin::downloads::NativeTransferResult>,
) -> Vec<Row> {
    read_snapshot_with_results_and_waiting(
        state,
        account_confirmed,
        frame,
        warning,
        held_rows,
        pause,
        rate,
        fresh_rates,
        receipt,
        |_| false,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn read_snapshot_with_results_and_waiting(
    state: &client::State,
    account_confirmed: bool,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    warning: Option<&str>,
    held_rows: impl FnOnce() -> BTreeMap<AppId, HoldTag>,
    pause: impl FnOnce(AppId) -> PauseHint,
    rate: impl Fn(u64) -> String,
    fresh_rates: impl FnOnce(&crate::builtin::downloads::NativeTransfer) -> Option<(u64, u64)>,
    receipt: impl Fn(AppId) -> Option<crate::builtin::downloads::NativeTransferResult>,
    waiting_membership: impl Fn(AppId) -> bool,
) -> Vec<Row> {
    read_snapshot_with_cancelled_history(state,account_confirmed,frame,warning,held_rows,
        pause,rate,fresh_rates,receipt,waiting_membership,&[])
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn read_snapshot_with_cancelled_history(
    state: &client::State,
    account_confirmed: bool,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    warning: Option<&str>,
    held_rows: impl FnOnce() -> BTreeMap<AppId, HoldTag>,
    pause: impl FnOnce(AppId) -> PauseHint,
    rate: impl Fn(u64) -> String,
    fresh_rates: impl FnOnce(&crate::builtin::downloads::NativeTransfer) -> Option<(u64, u64)>,
    receipt: impl Fn(AppId) -> Option<crate::builtin::downloads::NativeTransferResult>,
    waiting_membership: impl Fn(AppId) -> bool,
    cancelled_history: &[crate::builtin::downloads::NativeCancelledObservation],
) -> Vec<Row> {
    // A Held event carries an owner, not an authentication generation. Before
    // the new account receipt, it could be mistaken for the old same-owner
    // frame, even when Link has already gone Online.
    let frame = frame.filter(|_| account_confirmed);
    let mode = match snapshot_mode(state, frame.is_some_and(|frame| frame.catalog_ready)) {
        Ok(mode) => mode,
        Err(status) => return summary(status),
    };
    let Some(frame) = frame else {
        if mode == SnapshotMode::Reconnecting { return summary(t!("Reconnecting…")); }
        if state.online() { return summary(t!("Loading…")); }
        return summary(&uncertain_status(false));
    };
    if mode == SnapshotMode::Reconnecting {
        return disclose_warning(reconnecting_rows(state, Some(frame), &rate), warning, false, false);
    }
    let mode = if !frame.queue_published && mode == SnapshotMode::Ready && state.online() {
        SnapshotMode::CatalogPending
    } else { mode };
    let sampled = current_worker_readback(frame, state.steam_id, state.launch_epoch, mode, state.online(), fresh_rates);
    let worker = frame.worker.map(|(id, _)| WorkerView {
        id,
        sampled_this_job: sampled.is_some(),
        pause: pause(id).qualified(sampled),
    });
    let held = held_rows();
    let rows = project_with_cancelled_history(state, &held, worker, mode, &frame.upcoming, |d| {
        let r = receipt(d.app_id)?;
        if r.job == 0 || state.steam_id == 0 || state.launch_epoch == 0
            || (r.owner, r.login_epoch, r.app) != (state.steam_id, state.launch_epoch, d.app_id)
            || state.download_queue.contains(&r.app) || held.contains_key(&r.app)
            || frame.worker.is_some_and(|(app, job)| app == r.app && job != r.job)
            || !r.matches_terminal(d) {
            return None;
        }
        // Render from the admitted typed outcome, not ambiguous raw text.
        use crate::builtin::downloads::NativeTransferOutcome as Outcome;
        Some(match r.outcome {
            Outcome::Completed => t!("Completed").to_owned(),
            Outcome::Failed => d.error.as_deref().and_then(StorageIssue::from_receipt)
                .map_or_else(|| t!("The last download did not finish.").to_owned(), |issue|
                    format!("{} · {}", t!("The last download did not finish."), issue.label())),
            Outcome::Cancelled => t!("Download canceled.").to_owned(),
        })
    }, rate, sampled, waiting_membership, cancelled_history, frame.worker, frame.queue_published);
    disclose_warning(rows, warning, mode == SnapshotMode::Ready, state.online())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn exact_worker_readback(
    frame: &crate::builtin::downloads::NativeQueueFrame, owner: model::SteamId, epoch: u64,
) -> Option<TransferReadback> {
    let (app, job) = frame.worker?;
    let current = frame.current?;
    (app != 0 && job != 0 && owner != 0 && epoch != 0
        && (current.app, current.job, current.owner, current.login_epoch) == (app, job, owner, epoch))
        .then_some(current.metrics)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn current_worker_readback(
    frame: &crate::builtin::downloads::NativeQueueFrame,
    owner: model::SteamId,
    epoch: u64,
    mode: SnapshotMode,
    online: bool,
    fresh_rates: impl FnOnce(&crate::builtin::downloads::NativeTransfer) -> Option<(u64, u64)>,
) -> Option<TransferReadback> {
    let mut sample = exact_worker_readback(frame, owner, epoch)?;
    // A matching tuple still cannot keep an online phase alive after link
    // loss. Retain counters, but do not relabel that old tick as local I/O.
    if !online && matches!(sample.phase, TransferActivity::Downloading | TransferActivity::Waiting) {
        sample.phase = TransferActivity::Offline;
        return Some(qualify_transfer_rates(sample, None));
    }
    let expected = (sample.network_bps, sample.disk_bps);
    // Same-job cached amounts and a pause reason remain useful after the
    // graph's last real tick expires or the worker has not yet republished
    // after resume. Do not mistake its retained speed window for live I/O.
    let rates = if mode == SnapshotMode::Ready && expected != (0, 0)
        && !matches!(sample.phase, TransferActivity::Paused(_))
    {
        frame.current.as_ref().and_then(fresh_rates)
    } else {
        None
    };
    Some(qualify_transfer_rates(sample, rates))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const LIMIT: usize = 8;

fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn app_readout(state: &client::State, app: AppId, value: impl Into<String>) -> Row {
    Row::DownloadReadout {
        identity: super::super::DownloadReadoutKey {
            owner: state.steam_id,
            login_epoch: state.launch_epoch,
            app,
        },
        label: title(state, app),
        value: value.into(),
    }
}

fn summary(value: &str) -> Vec<Row> {
    vec![info(t!("Downloads"), value)]
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn owner_ready(state: &client::State) -> Result<(), &'static str> {
    use client::state::Phase::LoggedIn;
    if super::super::account::settings_authenticating(&state.phase) {
        return Err(t!("Signing in…"));
    }
    if state.phase != LoggedIn || state.steam_id == 0 || state.account == "demo" {
        return Err(t!("Unavailable"));
    }
    Ok(())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotMode {
    Ready,
    CatalogPending,
    Reconnecting,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn snapshot_mode(state: &client::State, catalog_ready: bool) -> Result<SnapshotMode, &'static str> {
    owner_ready(state)?;
    if matches!(state.link, client::Link::Reconnecting { .. }) {
        return Ok(SnapshotMode::Reconnecting);
    }
    // An online catalog refresh pauses dispatch/recovery, not necessarily
    // the already-running worker or verification. Retain only the observed
    // partial projection: no live rates, history result, or complete count.
    // A disconnect also publishes held before Link; the same policy covers
    // that transitional frame without pretending the transport is offline.
    if state.online() && !catalog_ready {
        return Ok(SnapshotMode::CatalogPending);
    }
    // Offline start publishes the current owner's held even without catalog.
    Ok(SnapshotMode::Ready)
}

/// During reconnect, retain only the exact paused worker's observed bytes.
/// A retained AppID, queue order or terminal row is not a fresh publication.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn reconnecting_rows(
    state: &client::State,
    frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    rate: &impl Fn(u64) -> String,
) -> Vec<Row> {
    let mut rows = summary(t!("Reconnecting…"));
    if let Some(frame) = frame
        && let Some((id, _)) = frame.worker
        && let Some(sample) = exact_worker_readback(frame, state.steam_id, state.launch_epoch)
        && matches!(sample.phase, TransferActivity::Paused(_))
        && !state.download_held(id)
        && !state.download_queue.contains(&id)
        && let Some(d) = state.downloads.get(&id).filter(|d| {
            d.app_id == id
                && d.error.is_none()
                && matches!(d.phase, Phase::Preparing | Phase::Checking | Phase::Downloading)
        })
    {
        rows.push(app_readout(
            state, id, format_observation(d, sample, SnapshotMode::Reconnecting, rate),
        ));
    }
    rows
}

// Persistence health and live observations are different evidence. A real
// warning makes the whole saved queue uncertain, but does not erase a valid
// owner-scoped observation. During reconnect, keep the transport status first.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn disclose_warning(
    mut rows: Vec<Row>, warning: Option<&str>, projected: bool, online: bool,
) -> Vec<Row> {
    if let Some(message) = warning {
        if projected {
            // Suppress the no-active assertion and complete-looking preview
            // count: the saved denominator cannot be established.
            rows[0] = info(t!("Downloads"), uncertain_status(online));
        }
        rows.insert(1, info(t!("Status"), message));
    }
    rows
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn uncertain_status(online: bool) -> String {
    if online { t!("Unknown").to_owned() }
    else { format!("{} · {}", t!("Offline"), t!("Unknown")) }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn title(state: &client::State, id: AppId) -> String {
    readout_title(id, state.app_name(id))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn readout_title(id: AppId, name: Option<&str>) -> String {
    // The reference readout caps the label galley. Keep the actual AppID
    // visible before a long/localized name rather than losing it to ellipsis.
    name.map(str::trim).filter(|name| !name.is_empty())
        .map_or_else(|| format!("#{id}"), |name| format!("#{id} · {name}"))
}

// Preserve typed held evidence without copying a path, URL, error body,
// request parameters, confirmation step, or control capability into Settings.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldTag {
    #[cfg(test)]
    Generic,
    Waiting, Paused, PausedFailure, PausedFailureStorage(StorageIssue), Failed, Storage,
    StorageKnown(StorageIssue), Legacy, NotReady,
    FreeToolLicense(client::download::FreeToolLicenseState),
    ReleaseChanged, Unknown,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn hold_tag_for_row(
    held: &client::download::held::Queue,
    owner: model::SteamId,
    epoch: u64,
    row: &client::download::held::Row,
) -> HoldTag {
    if let Some(state) = held.free_tool_hold_state(owner, epoch, row) {
        return HoldTag::FreeToolLicense(state);
    }
    hold_tag(&row.reason)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn hold_tag(reason: &client::download::held::Reason) -> HoldTag {
    use client::download::held::Reason;
    match reason {
        Reason::Saved => HoldTag::Waiting,
        Reason::Paused => HoldTag::Paused,
        Reason::PausedFailure(detail) => detail.as_deref().and_then(StorageIssue::from_receipt)
            .map_or(HoldTag::PausedFailure, HoldTag::PausedFailureStorage),
        // Storage may be merely a not-yet-confirmed target or a rejected
        // review before dispatch. It does not establish a failed download.
        Reason::Storage(raw) => StorageIssue::from_receipt(raw)
            .map_or(HoldTag::Storage, HoldTag::StorageKnown),
        Reason::Transfer(_) => HoldTag::Failed,
        Reason::Legacy => HoldTag::Legacy,
        Reason::NotReady => HoldTag::NotReady,
        Reason::ReleaseChanged => HoldTag::ReleaseChanged,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn free_tool_license_detail(
    state: client::download::FreeToolLicenseState,
    lang: i18n::Lang,
) -> &'static str {
    use client::download::FreeToolLicenseState as S;
    match (state, lang) {
        (S::AwaitingMembership, i18n::Lang::SimplifiedChinese) => {
            "正在等待独立的 Steam 许可收据（尚未确认拥有）。"
        }
        (S::AwaitingMembership, i18n::Lang::French) => {
            "En attente d’un reçu de licence Steam indépendant (possession non confirmée)."
        }
        (S::AwaitingMembership, i18n::Lang::Spanish) => {
            "Esperando un recibo independiente de licencia de Steam (propiedad no confirmada)."
        }
        (S::AwaitingMembership, i18n::Lang::Russian) => {
            "Ожидание независимого подтверждения лицензии Steam (владение не подтверждено)."
        }
        (S::AwaitingMembership, i18n::Lang::English) => {
            "Waiting for an independent Steam license receipt (ownership not confirmed)."
        }
        (S::Refused, i18n::Lang::SimplifiedChinese) => {
            "Steam 拒绝了免费工具许可请求（尚未拥有，不会自动重发请求）。"
        }
        (S::Refused, i18n::Lang::French) => {
            "Steam a refusé la demande de licence gratuite (non possédé ; aucune nouvelle tentative automatique)."
        }
        (S::Refused, i18n::Lang::Spanish) => {
            "Steam rechazó la solicitud de licencia gratuita (no en propiedad; sin reintento automático)."
        }
        (S::Refused, i18n::Lang::Russian) => {
            "Steam отклонил запрос бесплатной лицензии (не в библиотеке; повторный запрос не отправляется)."
        }
        (S::Refused, i18n::Lang::English) => {
            "Free license request was refused by Steam (not owned; no automatic retry)."
        }
        (S::TimedOut, i18n::Lang::SimplifiedChinese) => {
            "等待独立的 Steam 许可收据超时（尚未确认拥有，不会自动重发请求）。"
        }
        (S::TimedOut, i18n::Lang::French) => {
            "Délai dépassé en attendant le reçu de licence Steam (possession non confirmée ; aucune nouvelle tentative automatique)."
        }
        (S::TimedOut, i18n::Lang::Spanish) => {
            "Tiempo de espera agotado para el recibo de licencia de Steam (propiedad no confirmada; sin reintento automático)."
        }
        (S::TimedOut, i18n::Lang::Russian) => {
            "Истекло время ожидания подтверждения лицензии Steam (владение не подтверждено; повторный запрос не отправляется)."
        }
        (S::TimedOut, i18n::Lang::English) => {
            "Timed out waiting for a Steam license receipt (ownership not confirmed; no automatic retry)."
        }
        (S::Unknown, i18n::Lang::SimplifiedChinese) => {
            "免费工具许可请求结果未知（尚未确认拥有，不会自动重发请求）。"
        }
        (S::Unknown, i18n::Lang::French) => {
            "Résultat inconnu pour la demande de licence gratuite (possession non confirmée ; aucune nouvelle tentative automatique)."
        }
        (S::Unknown, i18n::Lang::Spanish) => {
            "Resultado desconocido de la solicitud de licencia gratuita (propiedad no confirmada; sin reintento automático)."
        }
        (S::Unknown, i18n::Lang::Russian) => {
            "Результат запроса бесплатной лицензии неизвестен (владение не подтверждено; повторный запрос не отправляется)."
        }
        (S::Unknown, i18n::Lang::English) => {
            "Free license request outcome is unknown (ownership not confirmed; no automatic retry)."
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn queued_free_tool_label(lang: i18n::Lang) -> String {
    format!(
        "{} · {}",
        t!("Queued"),
        free_tool_license_detail(client::download::FreeToolLicenseState::AwaitingMembership, lang),
    )
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl HoldTag {
    fn label(self) -> String {
        let reason = match self {
            #[cfg(test)]
            Self::Generic => return t!("On hold").to_owned(),
            Self::Waiting => t!("Waiting for the library or automatic downloads"),
            Self::Paused => t!("Paused"),
            Self::PausedFailure => t!("Download failed while paused. Review before resuming."),
            Self::PausedFailureStorage(issue) => return format!("{} · {} · {}",
                t!("On hold"), t!("Download failed while paused. Review before resuming."), issue.label()),
            Self::Failed => t!("The last download did not finish."),
            Self::Storage => return format!("{} · {} · {}", t!("On hold"), t!("Storage"), t!("Unknown")),
            Self::StorageKnown(issue) => return format!("{} · {} · {}", t!("On hold"), t!("Storage"), issue.label()),
            // These are the provider's existing typed status texts, not
            // new controls; never return raw storage or transfer strings.
            Self::Legacy => t!("Original location unverified. Remove this task and choose a library again."),
            Self::NotReady => t!("Check your connection, game access and pending file operations."),
            Self::FreeToolLicense(state) => free_tool_license_detail(state, i18n::language()),
            Self::ReleaseChanged => t!("Version changed or skipped. Check automatic updates or choose a new download."),
            Self::Unknown => t!("Unknown"),
        };
        format!("{} · {reason}", t!("On hold"))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn fold_holds(rows: impl IntoIterator<Item = (AppId, HoldTag)>) -> BTreeMap<AppId, HoldTag> {
    let mut out = BTreeMap::new();
    for (id, tag) in rows {
        out.entry(id).and_modify(|old| {
            if *old != tag { *old = HoldTag::Unknown; }
        }).or_insert(tag);
    }
    out
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseHint { None, Gameplay, Storage, StorageKnown(StorageIssue), Unknown }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PauseHint {
    fn from_snapshot(gameplay: bool, storage: bool) -> Self {
        match (gameplay, storage) {
            (false, false) => Self::None,
            (true, false) => Self::Gameplay,
            (false, true) => Self::Storage,
            (true, true) => Self::Unknown,
        }
    }

    fn with_issue(self, issue: Option<StorageIssue>) -> Self {
        if self == Self::Storage { issue.map_or(self, Self::StorageKnown) } else { self }
    }

    fn qualified(self, sample: Option<TransferReadback>) -> Self {
        if matches!(self, Self::StorageKnown(_))
            && !sample.is_some_and(|s| s.phase == TransferActivity::Paused(TransferPause::Storage)) {
            Self::Storage
        } else { self }
    }

    fn native(self) -> Option<TransferPause> {
        match self {
            Self::None => None,
            Self::Gameplay => Some(TransferPause::Gameplay),
            Self::Storage | Self::StorageKnown(_) => Some(TransferPause::Storage),
            // Both markers prove a pause, but do not identify one cause.
            Self::Unknown => Some(TransferPause::Unspecified),
        }
    }

    fn label(self) -> Option<&'static str> {
        self.native().map(pause_label)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn pause_label(reason: TransferPause) -> &'static str {
    match reason {
        TransferPause::Gameplay => t!("Downloads paused while you play"),
        TransferPause::Storage | TransferPause::Unspecified => t!("Paused"),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
struct WorkerView { id: AppId, pause: PauseHint, sampled_this_job: bool }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmountKind { Network, Disk }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedAmount { kind: AmountKind, done: u64, total: u64 }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observed_amounts(sample: &TransferReadback) -> [Option<ObservedAmount>; 2] {
    // The provider qualifies each denominator independently. A contradictory
    // error tick must not expose even a numerically valid amount.
    if sample.phase == TransferActivity::Failed {
        return [None, None];
    }
    [
        ObservedAmount::from_readback(AmountKind::Network, sample.network),
        ObservedAmount::from_readback(AmountKind::Disk, sample.disk),
    ]
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ObservedAmount {
    fn from_readback(kind: AmountKind, amount: TransferAmount) -> Option<Self> {
        amount.total.map(|total| Self { kind, done: amount.done, total })
    }

    fn label(self) -> String {
        let axis = match self.kind { AmountKind::Network => t!("Network"), AmountKind::Disk => t!("Disk") };
        let done = ui::bytes(self.done);
        let total = ui::bytes(self.total);
        let amounts = if self.done < self.total && done == total {
            // ui::bytes rounds to one decimal; unequal byte counts must not
            // silently become a visually complete transfer.
            format!("{} / {} {}", self.done, self.total, t!("B"))
        } else {
            format!("{done} / {total}")
        };
        if self.done == self.total {
            // Even exact equality of one nonterminal axis is not a published
            // install or successful verification. Retain bytes, not 100%.
            return format!("{axis} {amounts}");
        }
        let percent = u128::from(self.done) * 100 / u128::from(self.total);
        format!("{axis} {percent}% · {amounts}")
    }
}

#[cfg(test)]
fn terminal_label(d: &DownloadStatus) -> &'static str {
    match (d.phase, d.error.as_deref()) {
        (Phase::Done, None) => t!("Completed"),
        (Phase::Failed, Some(text)) if crate::builtin::downloads::cancelled_result(text) =>
            t!("Download canceled."),
        (Phase::Failed, _) => t!("The last download did not finish."),
        // Success and an error are contradictory snapshots; neither is
        // safe to assert. Raw text is never returned to the settings view.
        _ => t!("Unknown"),
    }
}

#[cfg(test)]
fn active_value(d: &DownloadStatus, online: bool, rate: &impl Fn(u64) -> String) -> String {
    active_with_hint(d, online, PauseHint::None, rate)
}

#[cfg(test)]
fn active_with_hint(d: &DownloadStatus, online: bool, hint: PauseHint, rate: &impl Fn(u64) -> String) -> String {
    active_observation(d, online, hint, SnapshotMode::Ready, rate)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn active_observation(
    d: &DownloadStatus, online: bool, hint: PauseHint, mode: SnapshotMode,
    rate: &impl Fn(u64) -> String,
) -> String {
    let observed = transfer_readback(d, online, hint.native());
    format_observation(d,without_residual_wire(d, observed), mode, rate)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn without_residual_wire(d: &DownloadStatus, mut observed: TransferReadback) -> TransferReadback {
    // Preserve the stricter read-only Settings check: a settled 0/0 wire axis
    // with known local work does not prove network traffic.
    let disk_only = d.phase == Phase::Downloading && d.downloaded == 0 && d.download_total == 0
        && (d.reused > 0 || (d.disk_total > 0 && d.disk_done <= d.disk_total));
    if disk_only && observed.phase == TransferActivity::Downloading {
        observed.network_bps = 0;
        observed.eta_seconds = None;
        observed.phase = if observed.reused_bytes > 0 { TransferActivity::DiskReuse }
            else if observed.disk_bps > 0 { TransferActivity::DiskWrite }
            else { TransferActivity::Waiting };
    }
    observed
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn unknown_amount_label(d:&DownloadStatus, observed:&TransferReadback, kind:AmountKind)->Option<String>{
    // The exact current actor can publish real bytes before the denominator
    // is known. A torn nonzero denominator or an unqualified planning/error
    // tick is different: do not turn that into an observed count.
    if matches!(observed.phase,TransferActivity::Failed|TransferActivity::Queued
        |TransferActivity::Preparing|TransferActivity::Checking|TransferActivity::Finishing){return None;}
    let (amount,done,total,valid,axis)=match kind {
        AmountKind::Network=>(observed.network,d.downloaded,d.download_total,d.phase==Phase::Downloading,t!("Network")),
        AmountKind::Disk=>(observed.disk,d.disk_done,d.disk_total,matches!(d.phase,Phase::Downloading|Phase::Verifying),t!("Disk")),
    };
    (valid&&total==0&&amount.total.is_none()&&amount.done>0&&amount.done==done)
        .then(||format!("{axis} {} / {}",ui::bytes(amount.done),t!("Unknown")))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn format_observation(
    d:&DownloadStatus, observed: TransferReadback, mode: SnapshotMode, rate: &impl Fn(u64) -> String,
) -> String {
    let ready = mode == SnapshotMode::Ready;
    use TransferActivity::*;
    let activity = match observed.phase {
        Failed | Queued => t!("Unknown").to_owned(),
        Finishing => t!("Finishing…").to_owned(),
        Preparing => t!("Preparing…").to_owned(),
        Checking => t!("Checking existing files…").to_owned(),
        LocalVerify => t!("Verifying files…").to_owned(),
        Paused(reason) => pause_label(reason).to_owned(),
        Offline => t!("Offline").to_owned(),
        Downloading | DiskWrite | DiskReuse | Waiting if !ready => t!("Unknown").to_owned(),
        Downloading if observed.network_bps == 0 => t!("Unknown").to_owned(),
        DiskWrite if observed.disk_bps == 0 => t!("Unknown").to_owned(),
        Downloading => t!("Downloading").to_owned(),
        DiskWrite => t!("Writing to disk").to_owned(),
        DiskReuse => t!("Verified and reused locally: {size}", size = ui::bytes(observed.reused_bytes)),
        Waiting => t!("Waiting for content servers…").to_owned(),
    };
    let [network_amount, disk_amount] = observed_amounts(&observed);
    let network_amount=network_amount.map(ObservedAmount::label)
        .or_else(||unknown_amount_label(d,&observed,AmountKind::Network));
    let disk_amount=disk_amount.map(ObservedAmount::label)
        .or_else(||unknown_amount_label(d,&observed,AmountKind::Disk));
    let progress = match (network_amount, disk_amount) {
        (Some(network), Some(disk)) => format!("{network}\n{disk}"),
        (Some(amount), None) | (None, Some(amount)) => amount,
        (None, None) => t!("Unknown").to_owned(),
    };
    let network = if ready && observed.phase == Downloading && observed.network_bps > 0 {
        rate(observed.network_bps)
    } else {
        t!("Unknown").to_owned()
    };
    let disk = if ready && observed.disk_bps > 0 {
        format!("{}/s", ui::bytes(observed.disk_bps))
    } else {
        t!("Unknown").to_owned()
    };
    // Preserve each actual axis/phase on its own line for the existing
    // wrapped readout. Never let a long title or the first axis stand in
    // for a different metric; leave the same Unknown/ETA admission above.
    let mut value = format!("{activity}\n{progress}\n{} {network}\n{} {disk}", t!("Network"), t!("Disk"));
    if let Some(seconds) = observed.eta_seconds.filter(|_| ready && observed.phase==TransferActivity::Downloading
        && observed.network_bps>0 && observed.network.remaining().is_some_and(|n|n>0)) {
        value.push_str(&format!("\n{}", t!("{time} left", time = ui::playtime(seconds.div_ceil(60)))));
    }
    value
}

#[cfg(test)]
fn project(
    state: &client::State, held: &BTreeSet<AppId>, worker: Option<AppId>,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    let held = fold_holds(held.iter().map(|&id| (id, HoldTag::Generic)));
    project_details(state, &held, worker.map(|id| WorkerView { id, pause: PauseHint::None, sampled_this_job: true }), rate)
}

#[cfg(test)]
fn project_details(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    project_with_mode(state, held, worker, SnapshotMode::Ready, rate)
}

#[cfg(test)]
fn project_with_mode(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    project_with_queue(state, held, worker, mode, &state.download_queue, |_| true, rate)
}

#[cfg(test)]
fn project_with_queue(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, queue_order: &[AppId], trusts_terminal: impl Fn(AppId) -> bool,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    project_with_receipt(state, held, worker, mode, queue_order, trusts_terminal, rate, None)
}

#[cfg(test)]
fn project_with_receipt(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, queue_order: &[AppId], trusts_terminal: impl Fn(AppId) -> bool,
    rate: impl Fn(u64) -> String, sampled: Option<TransferReadback>,
) -> Vec<Row> {
    project_with_terminal(state, held, worker, mode, queue_order,
        |d| trusts_terminal(d.app_id).then(|| terminal_label(d).to_owned()), rate, sampled)
}

#[cfg(test)]
fn project_with_terminal(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, queue_order: &[AppId], terminal: impl Fn(&DownloadStatus) -> Option<String>,
    rate: impl Fn(u64) -> String, sampled: Option<TransferReadback>,
) -> Vec<Row> {
    project_with_terminal_and_waiting(state, held, worker, mode, queue_order, terminal, rate, sampled, |_| false)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn project_with_terminal_and_waiting(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, queue_order: &[AppId], terminal: impl Fn(&DownloadStatus) -> Option<String>,
    rate: impl Fn(u64) -> String, sampled: Option<TransferReadback>,
    waiting_membership: impl Fn(AppId) -> bool,
) -> Vec<Row> {
    project_with_cancelled_history(state,held,worker,mode,queue_order,terminal,rate,sampled,
        waiting_membership,&[],None,true)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn unresolved_queue_ids(
    raw: &[AppId], visible: &BTreeSet<AppId>, mode: SnapshotMode, queue_published: bool,
) -> bool {
    raw.iter().any(|id| {
        // Before the new online queue has published, retained same-owner raw
        // IDs alone describe loading, not a contradiction in current data.
        // A published mismatch, an offline count, and an invalid zero ID
        // still fail closed; the independent row conflict checks are unchanged.
        *id == 0 || ((mode != SnapshotMode::CatalogPending || queue_published)
            && !visible.contains(id))
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
fn project_with_cancelled_history(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    mode: SnapshotMode, queue_order: &[AppId], terminal: impl Fn(&DownloadStatus) -> Option<String>,
    rate: impl Fn(u64) -> String, sampled: Option<TransferReadback>,
    waiting_membership: impl Fn(AppId) -> bool,
    cancelled_history: &[crate::builtin::downloads::NativeCancelledObservation],
    worker_ticket: Option<(AppId,u64)>,
    queue_published: bool,
) -> Vec<Row> {
    // Held wins the ordinary row's display precedence, not the authority to
    // claim a complete queue. Check both observed queue views before either
    // verifying or held rows are clipped to the preview.
    let mut snapshot_conflict = worker.is_some_and(|worker| worker.id == 0)
        || queue_order.iter().chain(state.download_queue.iter()).any(|id| held.contains_key(id));
    let worker = worker.filter(|worker| worker.id != 0);
    let mut visible = BTreeSet::from([0]);
    let mut out = summary(t!("Read-only"));

    // A local verification is independent of the single transfer worker.
    // A stale nonterminal record alone does not prove an active download.
    let mut verifying: Vec<_> = state.downloads.iter()
        .filter_map(|(&id, d)| (id != 0 && id == d.app_id && d.verifying()).then_some(d)).collect();
    verifying.sort_unstable_by_key(|d| d.app_id);
    if let Some(WorkerView { id, pause, sampled_this_job }) = worker {
        visible.insert(id);
        // The cache is keyed by AppID; until this exact job has published a
        // progress tick, do not borrow bytes, phase, or rates from an old run.
        let status = state.downloads.get(&id).filter(|_| sampled_this_job);
        let conflict = held.contains_key(&id) || state.download_queue.contains(&id)
            || status.is_some_and(|d| d.app_id != id || d.error.is_some()
                || matches!(d.phase, Phase::Queued | Phase::Done | Phase::Failed | Phase::Verifying));
        snapshot_conflict |= conflict;
        // A transient queue/held/worker disagreement cannot prove which
        // operation owns these counters. Do not guess, and emit one row.
        let mut value = if conflict {
            t!("Unknown").to_owned()
        } else {
            // Worker identity may precede progress. An observed pause
            // can be shown, but not invented bytes.
            status.map_or_else(
                || pause.label().map_or_else(|| t!("Unknown").to_owned(),
                    |reason| format!("{reason} · {}", t!("Unknown"))),
                |d| sampled.map_or_else(|| active_observation(d, state.online(), pause, mode, &rate),
                    |sample| format_observation(d,without_residual_wire(d, sample), mode, &rate)))
        };
        if !conflict && sampled_this_job
            && let PauseHint::StorageKnown(issue) = pause.qualified(sampled)
        {
            value.push_str(&format!("\n{} · {}", t!("Storage"), issue.label()));
        }
        out.push(app_readout(state, id, value));
    }
    // Reserve every id before truncating the display, so a ninth verifying
    // item cannot reappear as a lower-priority queued/held/history item.
    let verified: Vec<_> = verifying.into_iter().filter(|d| visible.insert(d.app_id)).collect();
    for (index, d) in verified.into_iter().enumerate() {
        // The client can accept an install while verification is in flight.
        // The pump defers that AppID, so retain both observations in one row.
        let queued = queue_order.contains(&d.app_id);
        let hold = held.get(&d.app_id);
        // Raw queue membership does not label unpublished work as queued,
        // but still makes this verification's transfer marker ambiguous.
        let ambiguous = hold.is_some() && (queued || state.download_queue.contains(&d.app_id));
        if index >= LIMIT { continue; }
        let mut value = active_observation(d, state.online(), PauseHint::None, mode, &rate);
        let transfer = if ambiguous {
            Some(t!("Unknown").to_owned())
        } else if let Some(tag) = hold {
            Some(tag.label())
        } else if queued {
            Some(if waiting_membership(d.app_id) {
                queued_free_tool_label(i18n::language())
            } else {
                t!("Queued").to_owned()
            })
        } else {
            None
        };
        if let Some(transfer) = transfer {
            value.push_str(&format!("\n{} · {transfer}", t!("Downloads")));
        }
        out.push(app_readout(state, d.app_id, value));
    }
    let queued: Vec<_> = queue_order.iter().copied().filter(|id| !held.contains_key(id))
        .filter(|&id| visible.insert(id)).collect();
    for id in queued.into_iter().take(LIMIT) {
        let label = if waiting_membership(id) {
            queued_free_tool_label(i18n::language())
        } else {
            t!("Queued").to_owned()
        };
        out.push(app_readout(state, id, label));
    }
    let suspended: Vec<_> = held.iter().map(|(&id, &tag)| (id, tag))
        .filter(|&(id, _)| visible.insert(id)).collect();
    for (id, tag) in suspended.into_iter().take(LIMIT) {
        out.push(app_readout(state, id, tag.label()));
    }
    // Current typed cancellation observations deliberately have no State
    // download row. Revalidate their scope, reserve only retired app IDs and
    // prefer one independent historical result to a compatible legacy row.
    let mut results: Vec<(AppId,String)> = cancelled_history.iter().filter_map(|h| {
        let app=h.receipt.app;
        (h.current_for(state,worker_ticket) && !held.contains_key(&app) && !queue_order.contains(&app)
            && visible.insert(app)).then(||(app,h.label()))
    }).collect();
    results.extend(state.downloads.iter().filter_map(|(&id,d)| {
        if id==0 || id!=d.app_id || !matches!(d.phase,Phase::Done | Phase::Failed) {return None;}
        let label=terminal(d)?;
        visible.insert(id).then_some((id,label))
    }));
    results.sort_unstable_by_key(|(id,_)|*id);
    // A history result is not needed to describe a pending catalog and
    // could look like a new success before current-session readiness.
    if mode == SnapshotMode::Ready {
        for (id,label) in results.into_iter().take(LIMIT) {
            // Never echo a provider's raw error, URL, install path, or notes.
            out.push(app_readout(state,id,label));
        }
    }
    let unresolved = snapshot_conflict || state.downloads.iter().any(|(&id, d)| {
        id == 0 || id != d.app_id || !visible.contains(&id)
            || (d.error.is_some() && d.phase != Phase::Failed)
    }) || held.contains_key(&0)
        || unresolved_queue_ids(&state.download_queue, &visible, mode, queue_published);
    let status = if mode == SnapshotMode::CatalogPending {
            if unresolved { format!("{} · {}", t!("Loading…"), t!("Unknown")) }
            else { t!("Loading…").to_owned() }
        }
        else if unresolved { uncertain_status(state.online()) }
        else if !state.online() { t!("Offline").to_owned() }
        else if visible.len() == 1 { t!("No active downloads").to_owned() }
        else { t!("Read-only").to_owned() };
    let shown = out.len() - 1;
    let total = visible.len() - 1;
    // An orphan or contradictory record prevents a complete denominator.
    // Retain known rows but do not advertise an apparently exhaustive count.
    let detail = if mode == SnapshotMode::Ready && !unresolved && shown < total {
        format!("{status} · {shown}/{total}")
    } else { status };
    out[0] = info(t!("Downloads"), detail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session() -> client::State {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 5;
        state
    }

    // The production readout requires both State and the Downloads extension
    // to observe the actor's publication. State::apply alone deliberately
    // cannot attest a current queue in the extension's owner/login scope.
    fn fixture_event(downloads: &mut Downloads, state: &mut client::State, event: client::Event) {
        state.apply(&event);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use extensions::Extension;
            // Normal Settings scope observes the same admitted synthetic event.
            crate::bigpicture::BigPicture::default().observe_settings_family(state, &event, None);
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            // No runtime, actor, network, or actual download: commands can
            // only enter this test's discarded in-memory channel.
            let client = client::Client::from_sender(tx);
            let local = local::LocalState::default();
            let theme = ui::Theme::default();
            let mut registry = extensions::Registry::default();
            let mut actions = Vec::new();
            let mut ctx = extensions::Ctx::new(
                state, &local, &theme, 1.0, &client, &mut registry, &mut actions,
            );
            downloads.on_event(&event, &mut ctx);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = downloads;
    }

    fn fixture_login(downloads: &mut Downloads, state: &mut client::State, owner: u64, epoch: u64) {
        // State keeps a monotonic epoch floor across direct owner replacement.
        // Invalid/stale receipts belong in explicit negative tests, not here.
        assert!(epoch > state.launch_epoch);
        fixture_event(downloads, state, client::Event::LoggedIn {
            steam_id: owner, account: "fixture".into(),
        });
        fixture_event(downloads, state, client::Event::LaunchEpoch { owner, epoch });
        assert_eq!((state.steam_id, state.launch_epoch), (owner, epoch));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn fixture_held(downloads: &mut Downloads, state: &mut client::State,
        catalog_ready: bool, unreadable: bool, unsaved: bool,
    ) {
        let mut held = state.held.clone();
        held.catalog_ready = catalog_ready;
        held.unreadable = unreadable;
        held.unsaved = unsaved;
        let owner = state.steam_id;
        fixture_event(downloads, state, client::Event::HeldDownloads { owner, state: held });
    }

    fn read(rows: &[Row]) -> Vec<(&str, &str)> {
        rows.iter().map(|row| match row {
            Row::Info { label, value } | Row::DownloadReadout { label, value, .. } =>
                (label.as_str(), value.as_str()),
            _ => panic!("queue snapshot emitted an action"),
        }).collect()
    }

    #[test]
    fn w50_app_readout_focus_is_bound_to_actual_owner_login_and_app() {
        let mut state = session();
        let mut downloads = Downloads::new(Default::default());
        fixture_login(&mut downloads, &mut state, 5, 17);
        let id = |row: Row| match row {
            Row::DownloadReadout { identity, .. } => identity.focus_id(),
            _ => panic!("admitted app row must carry its typed identity"),
        };
        let first = id(app_readout(&state, 41, t!("Queued")));
        assert_eq!(first, id(app_readout(&state, 41, t!("Unknown"))));
        assert_ne!(first, id(app_readout(&state, 42, t!("Queued"))));
        let projected = |state: &client::State| project(state, &BTreeSet::new(), None, |_| unreachable!())
            .into_iter().filter_map(|row| match row {
                Row::DownloadReadout { identity, .. } => Some(identity.focus_id()),
                Row::Info { .. } => None,
                _ => panic!("read-only projection manufactured an action"),
            }).collect::<Vec<_>>();
        state.download_queue = vec![41, 42];
        let second = id(app_readout(&state, 42, t!("Queued")));
        assert_eq!(projected(&state), vec![first, second]);
        state.download_queue = vec![42, 41];
        assert_eq!(projected(&state), vec![second, first]);
        state.download_queue = vec![42];
        assert_eq!(projected(&state), vec![second]);
        fixture_login(&mut downloads, &mut state, 5, 18);
        let relogin = id(app_readout(&state, 41, t!("Queued")));
        assert_ne!(first, relogin);
        for (owner, epoch) in [(5, 17), (5, 18), (6, 19)] {
            fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner, epoch });
            assert_eq!((state.steam_id, state.launch_epoch), (5, 18));
            assert_eq!(id(app_readout(&state, 41, t!("Queued"))), relogin);
        }

        // Hold app and numeric epoch equal in an independent, valid State:
        // the owner component of the actual focus ID must itself differ.
        let mut other = client::State::default();
        let mut other_downloads = Downloads::new(Default::default());
        fixture_login(&mut other_downloads, &mut other, 6, 17);
        assert_ne!(first, id(app_readout(&other, 41, t!("Queued"))));

        // Direct replacement in the live reducer does not rewind the epoch.
        fixture_event(&mut downloads, &mut state, client::Event::LoggedIn {
            steam_id: 6, account: "fixture".into(),
        });
        fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner: 6, epoch: 17 });
        assert_eq!((state.steam_id, state.launch_epoch), (6, 18));
        fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner: 6, epoch: 19 });
        assert_eq!((state.steam_id, state.launch_epoch), (6, 19));
        let replacement = id(app_readout(&state, 41, t!("Queued")));
        assert_ne!(first, replacement);
        assert_ne!(relogin, replacement);
        for (owner, epoch) in [(5, 20), (6, 18), (6, 19)] {
            fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner, epoch });
            assert_eq!((state.steam_id, state.launch_epoch), (6, 19));
            assert_eq!(id(app_readout(&state, 41, t!("Unknown"))), replacement);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w51_queue_readout_focus_waits_for_new_scope_publication_and_ignores_old_epoch() {
        let mut state = client::State::default();
        let mut downloads = Downloads::new(Default::default());
        let ids = |downloads: &Downloads, state: &client::State| {
            super::read(downloads, state, false).into_iter().filter_map(|row| match row {
                Row::DownloadReadout { identity, .. } => Some(identity.focus_id()),
                Row::Info { .. } => None,
                _ => panic!("native readout manufactured an action"),
            }).collect::<Vec<_>>()
        };
        fixture_login(&mut downloads, &mut state, 5, 17);
        fixture_held(&mut downloads, &mut state, true, false, false);
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![41, 42, 41]));
        let first = ids(&downloads, &state);
        assert_eq!(first.len(), 2);
        assert_ne!(first[0], first[1]);
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![42, 41]));
        assert_eq!(ids(&downloads, &state), vec![first[1], first[0]]);

        // Same account replacement retires the provider's evidence even
        // before the new epoch arrives, despite retained raw queue records.
        fixture_event(&mut downloads, &mut state, client::Event::LoggedIn {
            steam_id: 5, account: "fixture".into(),
        });
        assert!(ids(&downloads, &state).is_empty());
        for (owner, epoch) in [(5, 16), (5, 17), (6, 18)] {
            fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner, epoch });
            assert_eq!((state.steam_id, state.launch_epoch), (5, 17));
            assert!(ids(&downloads, &state).is_empty());
        }
        fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner: 5, epoch: 18 });
        assert_eq!((state.steam_id, state.launch_epoch), (5, 18));
        assert!(ids(&downloads, &state).is_empty());
        fixture_held(&mut downloads, &mut state, true, false, false);
        assert!(ids(&downloads, &state).is_empty());
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![41, 41]));
        let updated = ids(&downloads, &state);
        assert_eq!(updated.len(), 1);
        assert_ne!(updated[0], first[0]);
        for (owner, epoch) in [(5, 17), (5, 18), (6, 19)] {
            fixture_event(&mut downloads, &mut state, client::Event::LaunchEpoch { owner, epoch });
            assert_eq!((state.steam_id, state.launch_epoch), (5, 18));
            assert_eq!(ids(&downloads, &state), updated);
        }
    }

    #[test]
    fn unavailable_loading_reconnecting_and_persistence_warning_are_not_empty() {
        let mut state = session();
        state.steam_id = 0;
        assert_eq!(snapshot_mode(&state, true), Err(t!("Unavailable")));
        state.phase = client::state::Phase::Connecting;
        assert_eq!(snapshot_mode(&state, true), Err(t!("Signing in…")));
        state = session();
        assert_eq!(snapshot_mode(&state, false), Ok(SnapshotMode::CatalogPending));
        let rows = disclose_warning(summary(t!("No active downloads")), Some("fixture warning"), true, true);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown")), (t!("Status"), "fixture warning")]);
        state.account = "demo".to_owned();
        assert_eq!(snapshot_mode(&state, true), Err(t!("Unavailable")));
        state = session();
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 1 };
        assert_eq!(snapshot_mode(&state, true), Ok(SnapshotMode::Reconnecting));
        let reconnecting = reconnecting_rows(&state, None, &|_| unreachable!());
        assert_eq!(read(&reconnecting), vec![(t!("Downloads"), t!("Reconnecting…"))]);
        state.link = client::Link::Offline;
        assert_eq!(snapshot_mode(&state, false), Ok(SnapshotMode::Ready));
        assert_eq!(snapshot_mode(&state, true), Ok(SnapshotMode::Ready));
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Offline"))]);
        state.link = client::Link::Online;
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("No active downloads"))]);
    }

    #[test]
    fn real_worker_queue_held_and_terminal_are_distinct_and_read_only() {
        let mut state = session();
        state.download_queue = vec![0, 14, 11, 14, 20];
        for (id, phase) in [(9, Phase::Downloading), (11, Phase::Done), (12, Phase::Done),
            (13, Phase::Failed), (20, Phase::Done), (22, Phase::Downloading), (23, Phase::Verifying)]
        {
            state.downloads.insert(id, DownloadStatus { app_id: id, phase, downloaded: 40,
                download_total: 80, speed: 63_000, disk_speed: 400, disk_done: 3, disk_total: 12,
                error: (id == 13).then(|| "private/path".into()), ..Default::default() });
        }
        let before = state.download_queue.clone();
        let rows = project(&state, &BTreeSet::from([20]), Some(9), |n| format!("wire:{n}"));
        let rows = read(&rows);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![t!("Downloads"), "#9", "#23", "#14", "#11", "#20", "#12", "#13"]);
        assert!(rows[1].1.contains("50%") && rows[1].1.contains("wire:63000"));
        assert!(rows[2].1.contains("25%") && !rows[2].1.contains("wire:"));
        assert_eq!(rows[3].1, t!("Queued"));
        assert_eq!(rows[5].1, t!("On hold"));
        assert_eq!(rows[6].1, t!("Completed"));
        assert!(!rows[7].1.contains("private/path"));
        assert_eq!(state.download_queue, before);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn direct_account_replacement_retires_queue_and_history_before_new_readout() {
        let mut state = session();
        state.held.catalog_ready = true;
        state.apply(&client::Event::DownloadQueue(vec![51]));
        state.apply(&client::Event::Download(DownloadStatus {
            app_id: 52, phase: Phase::Done, ..Default::default()
        }));
        let old_rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&old_rows).len(), 3);
        state.apply(&client::Event::LoggedIn { steam_id: 6, account: "fixture".into() });
        assert_eq!(snapshot_mode(&state, state.held.catalog_ready), Ok(SnapshotMode::CatalogPending));
        assert!(state.download_queue.is_empty() && state.downloads.is_empty());
        let mode = snapshot_mode(&state, state.held.catalog_ready).unwrap();
        let rows = project_with_mode(&state, &BTreeMap::new(), None, mode, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…"))]);
    }

    #[test]
    fn stale_paused_and_offline_speed_never_become_wire_or_eta() {
        let mut d = DownloadStatus { phase: Phase::Downloading, speed: 1000, disk_speed: 500,
            ..Default::default() };
        let offline = active_value(&d, false, &|_| unreachable!());
        assert!(offline.contains(t!("Offline")) && offline.contains(t!("Unknown")));
        d.paused = true;
        let paused = active_value(&d, true, &|_| unreachable!());
        assert!(paused.contains(t!("Paused")) && paused.contains(t!("Unknown")));
        let state = session();
        let rows = project(&state, &BTreeSet::new(), Some(41), |_| unreachable!());
        assert_eq!(read(&rows)[1], ("#41", t!("Unknown")));
    }

    #[test]
    fn offline_published_hold_and_progress_do_not_require_online_catalog_or_invent_rate() {
        let mut state = session();
        state.link = client::Link::Offline;
        state.download_queue = vec![42];
        state.downloads.insert(41, DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 25, download_total: 100,
            speed: 50_000, disk_speed: 30_000, ..Default::default()
        });
        assert!(snapshot_mode(&state, false).is_ok());
        let rows = project(&state, &BTreeSet::from([43]), Some(41), |_| panic!("offline rate"));
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Offline")));
        assert_eq!(rows[1].0, "#41");
        assert!(rows[1].1.contains("25%") && rows[1].1.contains(t!("Unknown")));
        assert_eq!(rows[2], ("#42", t!("Queued")));
        assert_eq!(rows[3], ("#43", t!("On hold")));
    }

    #[test]
    fn unowned_nonterminal_snapshot_and_retired_worker_are_unknown_not_empty_or_preparing() {
        let mut state = session();
        state.downloads.insert(99, DownloadStatus {
            app_id: 99, phase: Phase::Downloading, ..Default::default()
        });
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown"))]);
        state.downloads.insert(99, DownloadStatus {
            app_id: 99, phase: Phase::Done, ..Default::default()
        });
        let rows = project(&state, &BTreeSet::new(), Some(99), |_| unreachable!());
        assert_eq!(read(&rows)[1], ("#99", t!("Unknown")));
    }

    #[test]
    fn display_limit_reserves_all_ids_and_reports_partial_count() {
        let mut state = session();
        for id in 1..=10 {
            state.downloads.insert(id, DownloadStatus {
                app_id: id, phase: Phase::Verifying, ..Default::default()
            });
        }
        state.download_queue = vec![9, 11, 12, 11];
        let rows = project(&state, &BTreeSet::from([10, 13]), None, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows[0].1, format!("{} · 11/13", t!("Read-only")));
        assert_eq!(rows.len(), 12);
        assert!(!rows.iter().any(|(label, _)| matches!(*label, "#9" | "#10")));
        assert_eq!(rows[9], ("#11", t!("Queued")));
        assert_eq!(rows[10], ("#12", t!("Queued")));
        assert_eq!(rows[11], ("#13", t!("On hold")));
    }


    #[test]
    fn production_adapter_uses_event_state_and_never_claims_an_absent_provider() {
        let mut downloads = Downloads::new(Default::default());
        let mut state = client::State::default();
        let rows = unavailable();
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        fixture_login(&mut downloads, &mut state, 5, 7);
        fixture_event(&mut downloads, &mut state, client::Event::Link(client::Link::Offline));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Genuine offline mode is known, but this login has not received
            // its Download publication: do not claim a queue or its status.
            let offline_unknown = uncertain_status(false);
            assert_eq!(read(&super::read(&downloads, &state, false)),
                vec![(t!("Downloads"), offline_unknown.as_str())]);
            fixture_held(&mut downloads, &mut state, false, false, false);
        }
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![71, 72]));
        let rows = super::read(&downloads, &state, false);
        if client::STANDALONE_ARM {
            assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Offline")),
                ("#71", t!("Queued")), ("#72", t!("Queued"))]);
        } else {
            assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        }
        let rows = super::read(&downloads, &state, true);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        assert_eq!(state.download_queue, vec![71, 72]);
    }


    #[test]
    fn w52_download_space_canonical_receipts_never_classify_paths_or_network() {
        let issue = StorageIssue::Insufficient { required: 1024, available: 31 };
        assert_eq!(StorageIssue::from_receipt("Insufficient space: need 1024 bytes, 31 available"), Some(issue));
        assert_eq!(StorageIssue::from_receipt("disk error: Insufficient space: need 1024 bytes, 31 available"), Some(issue));
        assert_eq!(StorageIssue::from_receipt("No space available on the selected drive"), Some(StorageIssue::Full));
        assert_eq!(StorageIssue::from_receipt("The selected library is unavailable"), Some(StorageIssue::Unavailable));
        for raw in ["private/path/No space available on the selected drive",
            "No space available on the selected drive private/path", "download failed: request timed out",
            "https://example.invalid/The selected library is unavailable",
            "Insufficient space: need 31 bytes, 1024 available",
            "Insufficient space: need 001024 bytes, 31 available",
            "Insufficient space: need 18446744073709551616 bytes, 0 available"] {
            assert_eq!(StorageIssue::from_receipt(raw), None, "{raw}");
        }
        let state = session();
        let held = fold_holds([(1, HoldTag::StorageKnown(issue)),
            (2, HoldTag::PausedFailureStorage(StorageIssue::Unavailable)),
            (3, HoldTag::StorageKnown(StorageIssue::Full)), (3, HoldTag::StorageKnown(StorageIssue::Unavailable))]);
        let rows = project_details(&state, &held, None, |_| unreachable!());
        let rows = read(&rows);
        assert!(rows[1].1.contains(&issue.label()));
        assert!(rows[2].1.contains(t!("This library is offline")));
        assert_eq!(rows[3].1, HoldTag::Unknown.label());
        assert!(!rows.iter().any(|(_, value)| value.contains(t!("Completed"))));
    }

    #[test]
    fn w52_download_space_readout_requires_exact_paused_worker_or_failed_terminal() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer, NativeTransferResult, NativeTransferOutcome as Outcome};
        let mut state = session();
        state.launch_epoch = 7;
        state.link = client::Link::Online;
        let raw = DownloadStatus { app_id: 17, phase: Phase::Downloading, downloaded: 10,
            download_total: 100, speed: 12345, paused: true, ..Default::default() };
        state.downloads.insert(17, raw.clone());
        let worker = NativeTransfer { owner: state.steam_id, login_epoch: 7, app: 17, job: 9,
            metrics: transfer_readback(&raw, true, Some(TransferPause::Storage)),
            cancellable: true, pausable: false, resumable: true };
        let mut frame = NativeQueueFrame { worker: Some((17,9)), current: Some(worker), upcoming: vec![],
            queue_published: true, catalog_ready: true,last_result:None };
        let read_worker = |state:&client::State, frame:&NativeQueueFrame| read_snapshot(
            state,true,Some(frame),None,BTreeMap::new,
            |_| PauseHint::StorageKnown(StorageIssue::Full), |_| panic!("paused wire"),
            |_| panic!("paused rate"));
        let rows = read_worker(&state,&frame);
        assert!(read(&rows)[1].1.contains(t!("This drive is full")));
        frame.worker = Some((17,10));
        let rows = read_worker(&state,&frame);
        assert!(!read(&rows).iter().any(|(_,value)|value.contains(t!("This drive is full"))));
        frame.worker = None;
        frame.current = None;
        let failure = state.downloads.get_mut(&17).unwrap();
        failure.phase = Phase::Failed;
        failure.error = Some("The selected library is unavailable".into());
        let mut receipt = NativeTransferResult { owner: state.steam_id, login_epoch: 7, app: 17, job: 10, outcome: Outcome::Failed };
        frame.last_result = Some(receipt);
        let read_result = |state:&client::State, frame:&NativeQueueFrame| read_snapshot(
            state,true,Some(frame),None,BTreeMap::new,
            |_| PauseHint::None, |_| panic!("terminal wire"), |_| panic!("terminal rate"));
        let rows = read_result(&state,&frame);
        assert!(read(&rows)[1].1.contains(t!("This library is offline")));
        assert!(!read(&rows).iter().any(|(_,value)|value.contains(t!("Completed"))));
        receipt.login_epoch = 6;
        frame.last_result = Some(receipt);
        let rows = read_result(&state,&frame);
        assert!(!read(&rows).iter().any(|(_,value)|value.contains(t!("This library is offline"))));
    }

    #[test]
    fn typed_held_rows_keep_pause_failure_and_conflict_without_raw_fields() {
        let state = session();
        let held = fold_holds([
            (1, HoldTag::Waiting), (2, HoldTag::Paused), (3, HoldTag::PausedFailure),
            (4, HoldTag::Failed), (5, HoldTag::Paused), (5, HoldTag::Waiting),
            (6, HoldTag::Paused), (6, HoldTag::Paused),
        ]);
        let rows = project_details(&state, &held, None, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[1].1, HoldTag::Waiting.label());
        assert_eq!(rows[2].1, HoldTag::Paused.label());
        assert_eq!(rows[3].1, HoldTag::PausedFailure.label());
        assert_eq!(rows[4].1, HoldTag::Failed.label());
        assert_eq!(rows[5].1, HoldTag::Unknown.label());
        assert_eq!(rows[6].1, HoldTag::Paused.label());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn real_held_reason_drops_sensitive_details() {
        use client::download::held::Reason;
        for reason in [Reason::Storage("private/path".into()), Reason::Transfer("private/path".into()),
            Reason::PausedFailure(Some("private/path".into()))]
        {
            let label = hold_tag(&reason).label();
            assert!(!label.contains("private/path"));
        }
        assert_eq!(hold_tag(&Reason::Saved), HoldTag::Waiting);
        assert_eq!(hold_tag(&Reason::Paused), HoldTag::Paused);
        assert_eq!(hold_tag(&Reason::NotReady), HoldTag::NotReady);
        let storage = hold_tag(&Reason::Storage("private/path".into()));
        assert_eq!(storage, HoldTag::Storage);
        assert!(!storage.label().contains(t!("The last download did not finish.")));
    }

    #[test]
    fn w41_worker_readout_follows_the_typed_pause_and_next_worker_not_the_raw_cache() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let mut state = session();
        state.steam_id = 7;
        state.launch_epoch = 12;
        let status = DownloadStatus { app_id: 41, phase: Phase::Downloading, downloaded: 30,
            download_total: 100, speed: 12_345, disk_speed: 734, ..Default::default() };
        state.downloads.insert(41, status.clone());
        let worker = NativeTransfer { owner: 7, login_epoch: 12, app: 41, job: 9,
            metrics: transfer_readback(&status, true, Some(TransferPause::Storage)),
            cancellable: true, pausable: false, resumable: true };
        let mut frame = NativeQueueFrame { worker: Some((41, 9)), current: Some(worker), upcoming: vec![],
            queue_published: true, catalog_ready: true, last_result: None };
        let typed = exact_worker_readback(&frame, 7, 12).unwrap();
        let rendered = project_with_receipt(&state, &BTreeMap::new(),
            Some(WorkerView { id: 41, pause: PauseHint::None, sampled_this_job: true }),
            SnapshotMode::Ready, &[], |_| false, |_| panic!("raw pre-pause speed leaked"), Some(typed));
        assert!(read(&rendered).iter().any(|(_, value)| value.starts_with(t!("Paused"))));
        assert!(exact_worker_readback(&frame, 8, 12).is_none());
        assert!(exact_worker_readback(&frame, 7, 13).is_none());
        frame.worker = Some((41, 10));
        assert!(exact_worker_readback(&frame, 7, 12).is_none());
        frame.worker = Some((42, 11));
        assert!(exact_worker_readback(&frame, 7, 12).is_none());
        let status = DownloadStatus { app_id: 42, speed: 27, ..status };
        frame.current = Some(NativeTransfer {
            app: 42, job: 11, metrics: transfer_readback(&status, true, None), ..worker
        });
        assert_eq!(exact_worker_readback(&frame, 7, 12).unwrap().network_bps, 27);
    }

    #[test]
    fn w52_settings_rates_require_fresh_current_worker_after_pause_and_keep_exact_amounts() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let status = DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 30, download_total: 100,
            disk_done: 20, disk_total: 100, speed: 123, disk_speed: 77, ..Default::default()
        };
        let active = transfer_readback(&status, true, None);
        let worker = NativeTransfer {
            owner: 7, login_epoch: 12, app: 41, job: 9, metrics: active,
            cancellable: true, pausable: true, resumable: false,
        };
        let mut frame = NativeQueueFrame { worker: Some((41, 9)), current: Some(worker),
            upcoming: vec![], queue_published: true, catalog_ready: true, last_result: None };
        let ready = SnapshotMode::Ready;
        for witness in [None, Some((123, 76)), Some((0, 0))] {
            let projected = current_worker_readback(&frame, 7, 12, ready, true, |_| witness).unwrap();
            assert_eq!((projected.network_bps, projected.disk_bps, projected.eta_seconds), (0, 0, None));
            assert_eq!((projected.network, projected.disk), (active.network, active.disk));
            let value = format_observation(&status, projected, ready, &|_| panic!("stale wire rate"));
            assert_eq!(value.lines().next(), Some(t!("Unknown")));
            assert!(value.contains("30%") && value.contains("20%"));
        }
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, true, |job| {
            assert_eq!((job.owner, job.login_epoch, job.app, job.job), (7, 12, 41, 9));
            Some((123, 77))
        }), Some(active));
        for phase in [TransferActivity::Downloading, TransferActivity::Waiting] {
            frame.current = Some(NativeTransfer { metrics: TransferReadback { phase, ..active }, ..worker });
            let offline = current_worker_readback(&frame, 7, 12, ready, false,
                |_| panic!("old online rate requested offline")).unwrap();
            assert_eq!(offline.phase, TransferActivity::Offline);
            assert_eq!((offline.network_bps, offline.disk_bps, offline.eta_seconds), (0, 0, None));
            assert_eq!((offline.network, offline.disk), (active.network, active.disk));
            let waiting = current_worker_readback(&frame, 7, 12, ready, true, |_| Some((123, 77))).unwrap();
            if phase == TransferActivity::Waiting {
                assert_eq!((waiting.network_bps, waiting.disk_bps, waiting.eta_seconds), (0, 0, None));
            }
        }
        // A fresh independent offline disk tick remains useful.
        let disk_only = TransferReadback { phase: TransferActivity::Offline, network_bps: 0,
            eta_seconds: None, ..active };
        frame.current = Some(NativeTransfer { metrics: disk_only, ..worker });
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, false, |_| Some((0, 77))), Some(disk_only));
        frame.current = Some(worker);
        let pending = current_worker_readback(&frame, 7, 12, SnapshotMode::CatalogPending, true,
            |_| panic!("pending catalog rate")).unwrap();
        assert_eq!((pending.network_bps, pending.disk_bps, pending.eta_seconds), (0, 0, None));
        for (owner, epoch) in [(8, 12), (7, 13)] {
            assert!(current_worker_readback(&frame, owner, epoch, ready, true, |_| panic!("old login rate")).is_none());
        }
        frame.worker = Some((41, 10));
        assert!(current_worker_readback(&frame, 7, 12, ready, true, |_| panic!("old job rate")).is_none());
        frame.worker = Some((41, 9));
        let paused = transfer_readback(&status, true, Some(TransferPause::Gameplay));
        frame.current = Some(NativeTransfer { metrics: paused, ..worker });
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, true, |_| panic!("paused rate sample")), Some(paused));
    }

    #[test]
    fn m49u_cancel_then_same_app_new_job_never_uses_retired_rate_witness() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};

        let status = DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 30, download_total: 100,
            disk_done: 20, disk_total: 100, speed: 123, disk_speed: 77, ..Default::default()
        };
        let old = NativeTransfer {
            owner: 7, login_epoch: 12, app: 41, job: 9,
            metrics: transfer_readback(&status, true, None),
            cancellable: true, pausable: true, resumable: false,
        };
        let mut frame = NativeQueueFrame {
            worker: Some((41, 9)), current: Some(old), upcoming: vec![],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        let ready = SnapshotMode::Ready;
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, true, |_| Some((123, 77))),
            Some(old.metrics));

        // Cancellation retires the worker. Its retained current publication
        // cannot consult throughput while idle or borrow a replacement ticket.
        frame.worker = None;
        assert!(current_worker_readback(&frame, 7, 12, ready, true,
            |_| panic!("idle consulted a retired throughput witness")).is_none());
        frame.worker = Some((41, 10));
        assert!(current_worker_readback(&frame, 7, 12, ready, true,
            |_| panic!("same AppID accepted the old job")).is_none());

        let status = DownloadStatus {
            downloaded: 11, disk_done: 2, speed: 211, disk_speed: 88, ..status
        };
        let new = NativeTransfer { job: 10, metrics: transfer_readback(&status, true, None), ..old };
        frame.current = Some(new);
        let stale = current_worker_readback(&frame, 7, 12, ready, true, |job| {
            assert_eq!(job.job, 10);
            Some((123, 77))
        }).unwrap();
        assert_eq!((stale.network_bps, stale.disk_bps, stale.eta_seconds), (0, 0, None));
        assert_eq!((stale.network, stale.disk), (new.metrics.network, new.metrics.disk));
        assert_ne!(stale.network, old.metrics.network);
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, true, |_| Some((211, 88))),
            Some(new.metrics));
    }

    #[test]
    fn m53h_paused_queue_handoff_same_tuple_requires_fresh_successor_eta() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        use super::super::download_rate::{observed_rate_label_in, cap_milli_per_kib};
        use i18n::Lang::{English, French};
        // A capped rate is deliberately identical on two different jobs.
        // Tuple inequality cannot be the only test of the job boundary.
        let speed = 256 * client::download::BYTES_PER_KIB;
        let first_status = DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 400_000,
            download_total: 924_288, disk_done: 40, disk_total: 200,
            speed, disk_speed: 7, ..Default::default()
        };
        let tuple = Some((speed, 7));
        let first = NativeTransfer {
            owner: 7, login_epoch: 12, app: 41, job: 9,
            metrics: transfer_readback(&first_status, true, None),
            cancellable: true, pausable: true, resumable: false,
        };
        let mut frame = NativeQueueFrame {
            worker: Some((41, 9)), current: Some(first), upcoming: vec![42],
            queue_published: true, catalog_ready: true, last_result: None,
        };
        let ready = SnapshotMode::Ready;
        assert_eq!(current_worker_readback(&frame, 7, 12, ready, true, |_| tuple)
            .unwrap().eta_seconds, Some(2));
        assert_eq!(cap_milli_per_kib(false) * 256, speed);
        assert_eq!(cap_milli_per_kib(true) * 256, speed * 8);
        assert_eq!(observed_rate_label_in(speed, false, English), "262.1 KB/s");
        assert_eq!(observed_rate_label_in(speed, true, English), "2.1 Mbps");
        assert_eq!(observed_rate_label_in(speed, true, French), "2,1 Mbps");

        let paused_status = DownloadStatus { paused: true, ..first_status.clone() };
        frame.current = Some(NativeTransfer {
            metrics: transfer_readback(&paused_status, true, None),
            pausable: false, resumable: true, ..first
        });
        let paused = current_worker_readback(&frame, 7, 12, ready, true,
            |_| panic!("paused worker requested a rate")).unwrap();
        assert_eq!((paused.network_bps, paused.disk_bps, paused.eta_seconds), (0, 0, None));
        assert_eq!(paused.network, first.metrics.network);

        // Scheduler switches before the successor's first publication.
        frame.worker = Some((42, 10));
        frame.upcoming.clear();
        assert!(current_worker_readback(&frame, 7, 12, ready, true,
            |_| panic!("torn handoff consulted old worker")).is_none());

        let mut second = DownloadStatus {
            app_id: 42, downloaded: 10, download_total: 1_048_586,
            disk_done: 2, disk_total: 300, ..first_status
        };
        let next = NativeTransfer {
            app: 42, job: 10, metrics: transfer_readback(&second, true, None), ..first
        };
        frame.current = Some(next);
        let read = |frame: &NativeQueueFrame, online, witness| {
            current_worker_readback(frame, 7, 12, ready, online, |job| {
                assert_eq!((job.owner, job.login_epoch, job.app, job.job), (7, 12, 42, 10));
                witness
            }).unwrap()
        };
        let unmeasured = read(&frame, true, None);
        assert_eq!((unmeasured.network_bps, unmeasured.disk_bps, unmeasured.eta_seconds), (0, 0, None));
        assert_eq!(unmeasured.network, next.metrics.network);
        let current = read(&frame, true, tuple);
        assert_eq!(current.eta_seconds, Some(4));
        assert_ne!(current.eta_seconds, first.metrics.eta_seconds);

        let offline = current_worker_readback(&frame, 7, 12, ready, false,
            |_| panic!("offline requested cached online throughput")).unwrap();
        assert_eq!(offline.phase, TransferActivity::Offline);
        assert_eq!((offline.network_bps, offline.disk_bps, offline.eta_seconds), (0, 0, None));
        assert_eq!(offline.network, next.metrics.network);
        assert_eq!(read(&frame, true, None).eta_seconds, None);

        // Rewind/replan while the numerical rate remains unchanged. A missing
        // receipt (including a retired clock era) cannot revive the ETA.
        second.downloaded = 2;
        second.download_total = 2 + speed * 8;
        second.disk_done = 1;
        frame.current = Some(NativeTransfer {
            metrics: transfer_readback(&second, true, None), ..next
        });
        for _ in 0..9 {
            let pending = read(&frame, true, None);
            assert_eq!((pending.network_bps, pending.disk_bps, pending.eta_seconds), (0, 0, None));
            assert_eq!(pending.network.done, 2);
            assert_eq!(pending.network.total, Some(2 + speed * 8));
        }
        let recovered = read(&frame, true, tuple);
        assert_eq!(recovered.eta_seconds, Some(8));
        assert_eq!(recovered.disk.done, 1);
        assert_eq!(observed_rate_label_in(recovered.network_bps, true, English), "2.1 Mbps");
        assert_eq!(observed_rate_label_in(recovered.network_bps, false, English), "262.1 KB/s");
    }

    #[test]
    fn w52_m12r_shared_rates_keep_paused_amounts_even_with_matching_stale_speeds() {
        let status = DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 30, download_total: 100,
            disk_done: 20, disk_total: 100, speed: 123, disk_speed: 77, ..Default::default()
        };
        let active = transfer_readback(&status, true, None);
        let rates = Some((123, 77));
        assert_eq!(qualify_transfer_rates(active, rates), active);
        let paused = TransferReadback { phase: TransferActivity::Paused(TransferPause::Storage), ..active };
        assert_eq!(
            qualify_transfer_rates(paused, rates),
            TransferReadback { network_bps: 0, disk_bps: 0, eta_seconds: None, ..paused },
        );
    }

    #[test]
    fn w52_settings_positive_slow_wire_never_rounds_to_zero_mbps() {
        use super::super::download_rate::observed_rate_label_in;
        use i18n::Lang::{English, French, Russian, SimplifiedChinese, Spanish};
        for (bytes, bits, byte_rate) in [(1, "8 bps", "1 B/s"), (124, "992 bps", "124 B/s"),
            (125, "1.0 Kbps", "125 B/s"), (6250, "50.0 Kbps", "6.3 KB/s"),
            (6251, "0.1 Mbps", "6.3 KB/s"), (1_000_000, "8.0 Mbps", "1.0 MB/s")] {
            for lang in [English, SimplifiedChinese] {
                assert_eq!(observed_rate_label_in(bytes, true, lang), bits);
                assert_eq!(observed_rate_label_in(bytes, false, lang), byte_rate);
            }
            for lang in [French, Russian, Spanish] {
                assert_eq!(observed_rate_label_in(bytes, true, lang), bits.replace('.', ","));
                assert_eq!(observed_rate_label_in(bytes, false, lang), byte_rate.replace('.', ","));
            }
        }
        assert_eq!(observed_rate_label_in(31_250, true, French), "0,3 Mbps");
        assert_eq!(observed_rate_label_in(u64::MAX, true, English), "147573952589676.4 Mbps");
        assert_eq!(observed_rate_label_in(u64::MAX, false, English), "18446744.1 TB/s");
    }

    #[test]
    fn authoritative_worker_pause_masks_stale_rate_and_eta_before_status_catches_up() {
        let d = DownloadStatus { app_id: 1, phase: Phase::Downloading, downloaded: 25,
            download_total: 100, speed: 63_000, disk_speed: 500, paused: false, ..Default::default() };
        for flags in [(true, false), (false, true), (true, true)] {
            let hint = PauseHint::from_snapshot(flags.0, flags.1);
            let value = active_with_hint(&d, true, hint, &|_| panic!("stale network rate"));
            assert!(value.contains(hint.label().unwrap()));
            assert!(value.contains("25%") && value.contains(t!("Unknown")));
            assert!(!value.contains("500"));
        }
        assert_eq!(PauseHint::from_snapshot(false, false), PauseHint::None);
        // The readout must also honor the marker before the first progress event.
        let rows = project_details(&session(), &BTreeMap::new(),
            Some(WorkerView { id: 1, pause: PauseHint::Gameplay, sampled_this_job: true }), |_| unreachable!());
        assert!(read(&rows)[1].1.contains(t!("Downloads paused while you play")));
    }

    #[test]
    fn worker_overlap_never_projects_other_operations_as_live_progress() {
        let mut state = session();
        state.downloads.insert(1, DownloadStatus { app_id: 1, phase: Phase::Downloading,
            downloaded: 10, download_total: 20, speed: 63_000, ..Default::default() });
        let worker = Some(WorkerView { id: 1, pause: PauseHint::None, sampled_this_job: true });
        state.download_queue = vec![1];
        let rows = project_details(&state, &BTreeMap::new(), worker, |_| panic!("conflicted queue"));
        assert_eq!(read(&rows)[0].1, t!("Unknown"));
        assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        state.download_queue.clear();
        let rows = project_details(&state, &fold_holds([(1, HoldTag::Paused)]), worker,
            |_| panic!("conflicted held"));
        assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        for phase in [Phase::Verifying, Phase::Done, Phase::Failed, Phase::Queued] {
            state.downloads.get_mut(&1).unwrap().phase = phase;
            let rows = project_details(&state, &BTreeMap::new(),
                Some(WorkerView { id: 1, pause: PauseHint::Gameplay, sampled_this_job: true }),
                |_| panic!("conflicted status"));
            assert_eq!(read(&rows)[0].1, t!("Unknown"));
            assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        }
    }


    #[test]
    fn observed_progress_keeps_axes_independent_and_rejects_torn_counters() {
        let mut d = DownloadStatus { phase: Phase::Downloading, downloaded: 51,
            download_total: 50, disk_done: 40, disk_total: 100, ..Default::default() };
        let amounts = |d: &DownloadStatus| observed_amounts(&transfer_readback(d, true, None));
        let disk = Some(ObservedAmount { kind: AmountKind::Disk, done: 40, total: 100 });
        assert_eq!(amounts(&d), [None, disk]); // torn wire does not make disk progress invalid
        d.disk_done = 101;
        assert_eq!(amounts(&d), [None, None]);
        d.disk_done = 40;
        d.downloaded = 50;
        d.download_total = 100;
        let [network, observed_disk] = amounts(&d);
        assert_eq!(observed_disk, disk);
        assert!(network.unwrap().label().contains(t!("Network"))
            && network.unwrap().label().contains("50%"));
        d.phase = Phase::Verifying;
        assert_eq!(amounts(&d), [None, disk]);
        for phase in [Phase::Preparing, Phase::Checking, Phase::Finishing, Phase::Done, Phase::Failed] {
            d.phase = phase;
            assert_eq!(amounts(&d), [None, None]);
        }
        d.phase = Phase::Verifying;
        d.error = Some("synthetic contradictory tick".into());
        assert_eq!(amounts(&d), [None, None]);
    }

    #[test]
    fn w52_unknown_denominator_preserves_exact_bytes_but_never_torn_or_planning_counts() {
        let mut d=DownloadStatus{phase:Phase::Downloading,downloaded:9,download_total:0,
            disk_done:20,disk_total:100,speed:60,disk_speed:5,..Default::default()};
        let rate=|_|"wire-live".to_owned();
        let value=active_value(&d,true,&rate);
        let unknown_wire=format!("{} {} / {}",t!("Network"),ui::bytes(9),t!("Unknown"));
        assert!(value.contains(&unknown_wire));
        assert!(value.contains("20%")&&!value.contains("100%"));
        assert!(!value.contains(&t!("{time} left",time=ui::playtime(1))));
        d.download_total=8; // torn measured denominator, not unknown planning size
        assert!(!active_value(&d,true,&rate).contains(&unknown_wire));
        d.download_total=30;d.downloaded=0;
        assert!(active_value(&d,true,&rate).contains("0%"));
        d.download_total=0;d.disk_total=0;d.disk_done=19;d.downloaded=0;
        let unknown_disk=format!("{} {} / {}",t!("Disk"),ui::bytes(19),t!("Unknown"));
        assert!(active_value(&d,true,&rate).contains(&unknown_disk));
        d.phase=Phase::Checking;
        assert!(!active_value(&d,true,&rate).contains(&unknown_disk));
        d.phase=Phase::Failed;
        assert!(!active_value(&d,true,&rate).contains(&unknown_disk));
    }

    #[test]
    fn publication_and_unknown_planning_do_not_report_live_eta_or_fake_completion() {
        let mut d = DownloadStatus { phase: Phase::Finishing, downloaded: 100,
            download_total: 100, disk_done: 100, disk_total: 100,
            speed: 999, disk_speed: 777, ..Default::default() };
        let finishing = active_with_hint(&d, true, PauseHint::None, &|_| panic!("stale rate"));
        assert!(finishing.contains(t!("Finishing…")) && finishing.contains(t!("Unknown")));
        assert!(!finishing.contains("100%") && !finishing.contains(t!("Completed")));
        assert!(finishing.contains(&format!("{}/s", ui::bytes(777)))); // actual publish-phase disk sample
        d.phase = Phase::Checking;
        let checking = active_with_hint(&d, true, PauseHint::None, &|_| panic!("checking wire"));
        assert!(checking.contains(t!("Checking existing files…")) && !checking.contains("100%"));
        assert!(checking.contains(&format!("{}/s", ui::bytes(777)))); // planning total is not final
        d.phase = Phase::Downloading;
        d.downloaded = 101;
        let invalid = active_with_hint(&d, true, PauseHint::None, &|_| "observed-wire-rate".into());
        assert!(invalid.contains(t!("Unknown")) && invalid.contains("observed-wire-rate"));
        assert!(!invalid.contains("100%"));
    }

    #[test]
    fn persistence_warning_retains_observed_tasks_but_never_claims_empty_or_complete_count() {
        let mut state = session();
        state.download_queue = (1..=10).collect();
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        let rows = disclose_warning(rows, Some("partial fixture"), true, true);
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Unknown")));
        assert_eq!(rows[1], (t!("Status"), "partial fixture"));
        assert_eq!(rows[2], ("#1", t!("Queued")));
        assert_eq!(rows.len(), 10);
        let rows = disclose_warning(summary(t!("Reconnecting…")), Some("partial fixture"), false, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Reconnecting…")), (t!("Status"), "partial fixture")]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn production_warning_is_owner_scoped_and_does_not_erase_live_rows() {
        let mut downloads = Downloads::new(Default::default());
        let mut state = client::State::default();
        fixture_login(&mut downloads, &mut state, 5, 7);
        fixture_held(&mut downloads, &mut state, true, true, false);
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![71]));
        let warning = crate::builtin::downloads::held_ui::warning(&state.held).unwrap();
        let rows = super::read(&downloads, &state, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown")), (t!("Status"), warning), ("#71", t!("Queued"))]);
        fixture_event(&mut downloads, &mut state, client::Event::Link(client::Link::Offline));
        let rows = super::read(&downloads, &state, false);
        let status = uncertain_status(false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), status.as_str()), (t!("Status"), warning), ("#71", t!("Queued"))]);
        state.steam_id = 0;
        let rows = super::read(&downloads, &state, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
    }


    #[test]
    fn equal_nonterminal_axis_retains_bytes_without_completion_or_old_wire_rate() {
        let mut d = DownloadStatus { app_id: 1, phase: Phase::Downloading,
            downloaded: 100, download_total: 100, disk_done: 90, disk_total: 100,
            speed: 63_000, disk_speed: 10, ..Default::default() };
        let observed = transfer_readback(&d, true, None);
        let [Some(network), _] = observed_amounts(&observed) else { panic!("missing measured wire axis") };
        assert!(!network.label().contains("100%"));
        assert_eq!(observed.eta_seconds, None);
        let active = active_with_hint(&d, true, PauseHint::None, &|_| panic!("old wire window"));
        assert!(active.contains(t!("Writing to disk")) && active.contains(t!("Network")));
        assert!(!active.contains("100%") && !active.contains(t!("Completed")));
        d.phase = Phase::Verifying;
        d.disk_done = d.disk_total;
        let verify = active_with_hint(&d, true, PauseHint::None, &|_| panic!("verification wire"));
        assert!(verify.contains(t!("Verifying files…")) && !verify.contains("100%"));
        let mut state = session();
        state.downloads.insert(1, DownloadStatus { app_id: 1, phase: Phase::Done, ..Default::default() });
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows)[1], ("#1", t!("Completed")));
    }

    #[test]
    fn rounded_equal_bytes_stay_visibly_distinct_and_percent_is_floored() {
        for total in [1_050_000, u64::MAX] {
            let amount = ObservedAmount { kind: AmountKind::Network, done: total - 1, total };
            assert_eq!(ui::bytes(amount.done), ui::bytes(amount.total)); // fixture exercises the rounding path
            let label = amount.label();
            assert!(label.contains("99%"));
            assert!(label.contains(&format!("{} / {} {}", amount.done, amount.total, t!("B"))));
            assert!(!label.contains("100%"));
        }
    }

    #[test]
    fn offline_uncertain_snapshot_keeps_known_rows_without_false_complete_count() {
        let mut state = session();
        state.link = client::Link::Offline;
        state.download_queue = (1..=12).collect();
        state.downloads.insert(99, DownloadStatus {
            app_id: 99, phase: Phase::Downloading, speed: 63_000, ..Default::default()
        });
        let rows = project(&state, &BTreeSet::new(), None, |_| panic!("offline wire"));
        assert_eq!(read(&rows)[0].1, uncertain_status(false));
        assert_eq!(read(&rows)[1], ("#1", t!("Queued")));
        assert_eq!(rows.len(), 9);
        state.downloads.clear();
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows)[0].1, format!("{} · 8/12", t!("Offline")));
        let rows = disclose_warning(rows, Some("partial fixture"), true, false);
        assert_eq!(read(&rows)[0].1, uncertain_status(false));
        assert_eq!(read(&rows)[1], (t!("Status"), "partial fixture"));
    }

    #[test]
    fn genuine_remaining_wire_and_disk_stay_visible_but_disk_only_masks_old_wire() {
        let mut d = DownloadStatus { phase: Phase::Downloading, downloaded: 25, download_total: 50,
            disk_done: 40, disk_total: 100, speed: 63_000, disk_speed: 257, ..Default::default() };
        let active = active_with_hint(&d, true, PauseHint::None, &|n| format!("sampled:{n}"));
        assert!(active.contains("sampled:63000") && active.contains("50%"));
        assert!(active.contains(&format!("{}/s", ui::bytes(257))));
        d.downloaded = 0;
        d.download_total = 0;
        let active = active_with_hint(&d, true, PauseHint::None, &|_| panic!("disk-only wire"));
        assert!(active.contains(t!("Writing to disk")) && active.contains("40%"));
        assert!(active.contains(&format!("{}/s", ui::bytes(257))));
        d.disk_done = d.disk_total;
        let active = active_with_hint(&d, true, PauseHint::None, &|_| panic!("finished disk-only wire"));
        assert!(!active.contains("100%") && !active.contains(&format!("{}/s", ui::bytes(257))));
    }


    #[test]
    fn w17_slow_current_worker_is_downloading_and_eta_comes_from_wire() {
        let mut state = session();
        state.downloads.insert(41, DownloadStatus { app_id: 41, phase: Phase::Downloading,
            downloaded: 800_000, download_total: 3_220_000, speed: 20_000,
            disk_done: 60, disk_total: 100, disk_speed: 500, ..Default::default() });
        let fresh = |sampled_this_job| Some(WorkerView { id: 41, pause: PauseHint::None, sampled_this_job });
        let rate = |n| format!("wire:{n}");
        let rows = project_details(&state, &BTreeMap::new(), fresh(true), rate);
        let value = read(&rows)[1].1;
        assert!(value.starts_with(t!("Downloading")));
        assert!(value.contains("wire:20000") && value.contains(&format!("{}/s", ui::bytes(500))));
        assert!(value.contains("24%") && value.contains("60%"));
        let eta = t!("{time} left", time = ui::playtime(3)); // signed 121 seconds rounds to 3 minutes
        assert!(value.ends_with(&eta));
        let rows = project_details(&state, &BTreeMap::new(), fresh(false), |_| panic!("retired worker's wire"));
        assert_eq!(read(&rows)[1], ("#41", t!("Unknown")));
        let rows = project_details(&state, &BTreeMap::new(),
            Some(WorkerView { id: 41, pause: PauseHint::Gameplay, sampled_this_job: true }),
            |_| panic!("paused worker's old wire"));
        let value = read(&rows)[1].1;
        assert!(value.starts_with(t!("Downloads paused while you play")));
        assert!(!value.ends_with(&eta) && !value.contains(&format!("{}/s", ui::bytes(500))));
    }

    #[test]
    fn w50_readout_long_title_keeps_actual_app_identity_and_independent_rate_lines() {
        let title = "Synthetic multilingual download name 合成长标题 ".repeat(32);
        let a = readout_title(41, Some(&title));
        let b = readout_title(42, Some(&title));
        assert!(a.starts_with("#41 · ") && b.starts_with("#42 · "));
        assert_ne!(a,b);
        assert_eq!(readout_title(41, Some("  ")), "#41");
        let d = DownloadStatus { phase: Phase::Downloading, downloaded: 25,
            download_total: 100, disk_done: 14, disk_total: 200, speed: 1000,
            disk_speed: 500, ..Default::default() };
        let value = active_value(&d, true, &|n| format!("{n}/s"));
        assert!(value.lines().any(|line| line.starts_with(t!("Network")) && line.contains("1000/s")));
        assert!(value.lines().any(|line| line.starts_with(t!("Disk")) && line.contains(&ui::bytes(500))));
        assert!(value.contains("25%") && value.contains("7%"));
    }

    #[test]
    fn w17_offline_verification_keeps_disk_rate_and_no_network_eta() {
        let mut state = session();
        state.link = client::Link::Offline;
        state.downloads.insert(18, DownloadStatus { app_id: 18, phase: Phase::Verifying,
            downloaded: 100, download_total: 200, speed: 999,
            disk_done: 25, disk_total: 100, disk_speed: 1024, ..Default::default() });
        let rows = project(&state, &BTreeSet::new(), None, |_| panic!("verification wire"));
        let value = read(&rows)[1].1;
        assert!(value.starts_with(t!("Verifying files…")) && value.contains("25%"));
        assert!(value.contains(&format!("{} {}", t!("Network"), t!("Unknown"))));
        assert!(value.ends_with(&format!("{} {}/s", t!("Disk"), ui::bytes(1024))));
    }

    #[test]
    fn w17_reuse_wait_and_publication_remain_distinct_from_success() {
        let d = DownloadStatus { phase: Phase::Downloading, speed: 80_000, reused: 42,
            disk_done: 42, disk_total: 100, disk_speed: 12, ..Default::default() };
        let value = active_value(&d, true, &|_| panic!("no wire for local reuse"));
        assert!(value.starts_with(&t!("Verified and reused locally: {size}", size = ui::bytes(42))));
        assert!(value.ends_with(&format!("{} {}/s", t!("Disk"), ui::bytes(12))));
        let d = DownloadStatus { reused: 0, disk_speed: 0, speed: 0, ..d };
        let value = active_value(&d, true, &|_| panic!("waiting wire"));
        assert!(value.starts_with(t!("Waiting for content servers…")));
        assert!(value.ends_with(&format!("{} {}", t!("Disk"), t!("Unknown"))));
        let value = active_value(&DownloadStatus { phase: Phase::Finishing, ..d }, true, &|_| unreachable!());
        assert!(value.starts_with(t!("Finishing…")) && !value.contains(t!("Completed")));
    }

    #[test]
    fn catalog_pending_preserves_observations_but_not_live_rate_history_or_count() {
        let mut state = session();
        state.download_queue = (20..=32).collect();
        state.downloads.insert(7, DownloadStatus { app_id: 7, phase: Phase::Downloading,
            downloaded: 20, download_total: 100, speed: 80_000, disk_speed: 500, ..Default::default() });
        state.downloads.insert(8, DownloadStatus { app_id: 8, phase: Phase::Verifying,
            disk_done: 30, disk_total: 100, disk_speed: 400, ..Default::default() });
        state.downloads.insert(9, DownloadStatus { app_id: 9, phase: Phase::Done, ..Default::default() });
        let mode = snapshot_mode(&state, false).unwrap();
        let held = fold_holds([(40, HoldTag::Paused)]);
        let worker = Some(WorkerView { id: 7, pause: PauseHint::None, sampled_this_job: true });
        let rows = project_with_mode(&state, &held, worker, mode, |_| panic!("pending catalog rate"));
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Loading…")));
        assert_eq!(rows[1].0, "#7");
        assert!(rows[1].1.contains("20%") && rows[1].1.contains(t!("Unknown")));
        assert_eq!(rows[2].0, "#8");
        assert!(rows[2].1.contains("30%"));
        assert!(rows.iter().any(|(label, _)| *label == "#40"));
        assert!(!rows.iter().any(|(label, value)| *label == "#9" || *value == t!("Completed")));
        assert_eq!(rows.len(), 12); // 1 summary, 1 worker, 1 verify, 8 queued, 1 hold
    }

    #[test]
    fn pending_catalog_never_claims_empty_and_cross_event_conflict_stays_unknown() {
        let mut state = session();
        let mode = snapshot_mode(&state, false).unwrap();
        let rows = project_with_mode(&state, &BTreeMap::new(), None, mode, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…"))]);
        state.download_queue = vec![7];
        let worker = Some(WorkerView { id: 7, pause: PauseHint::None, sampled_this_job: true });
        let rows = project_with_mode(&state, &BTreeMap::new(), worker, mode, |_| unreachable!());
        let status = format!("{} · {}", t!("Loading…"), t!("Unknown"));
        assert_eq!(read(&rows), vec![(t!("Downloads"), status.as_str()), ("#7", t!("Unknown"))]);
    }

    #[test]
    fn pending_snapshot_can_show_known_warning_and_paused_amount_without_rate() {
        let mut state = session();
        state.downloads.insert(7, DownloadStatus { app_id: 7, phase: Phase::Downloading,
            downloaded: 50, download_total: 100, speed: 80_000, ..Default::default() });
        let mode = snapshot_mode(&state, false).unwrap();
        let worker = Some(WorkerView { id: 7, pause: PauseHint::Gameplay, sampled_this_job: true });
        let rows = project_with_mode(&state, &BTreeMap::new(), worker, mode, |_| panic!("paused stale rate"));
        let rows = disclose_warning(rows, Some("fixture warning"), false, true);
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Loading…")));
        assert_eq!(rows[1], (t!("Status"), "fixture warning"));
        assert!(rows[2].1.contains("50%") && rows[2].1.contains(t!("Downloads paused while you play")));
    }


    #[test]
    fn w53_cancelled_observed_history_is_independent_of_the_live_row_and_read_only() {
        use crate::builtin::downloads::cancelled_observation_readout_fixture;
        let (mut state,mut frame,observations)=cancelled_observation_readout_fixture();
        assert_eq!(observations.len(),1);
        assert!(!state.downloads.contains_key(&91));
        assert_eq!(frame.current.unwrap().app,92);
        let render=|state:&client::State,frame:&crate::builtin::downloads::NativeQueueFrame,held| {
            read_snapshot_with_cancelled_history(state,true,Some(frame),None,||held,|_|PauseHint::None,
                |_|panic!("no observed history rate"), |_|None, |_|None, |_|false,&observations)
        };
        let rows=render(&state,&frame,BTreeMap::new());
        let values=read(&rows);
        assert_eq!(values.iter().filter(|(app,_)|*app=="#91").count(),1);
        let observed=observations[0].label();
        assert!(values.contains(&("#91",observed.as_str())));
        assert!(observed.contains(t!("Download canceled.")));
        assert!(observed.contains(ui::bytes(96).as_str()) && observed.contains(ui::bytes(32).as_str()));
        assert!(!observed.contains("/s") && !observed.contains('%'));
        let current=values.iter().find(|(app,_)|*app=="#92").unwrap().1;
        assert!(!current.contains(t!("Download canceled.")));
        assert!(current.contains(ui::bytes(11).as_str()) && current.contains(ui::bytes(2).as_str()),
            "B shows its own separately admitted network/disk amounts");
        assert!(rows.iter().any(|row|matches!(row,Row::DownloadReadout{identity,..}
            if identity.app==91 && identity.owner==state.steam_id && identity.login_epoch==state.launch_epoch)));
        // Defense at consumption too: the independently retained proof cannot
        // out-rank a real held/requeued/verify/live replacement observation.
        let held=render(&state,&frame,BTreeMap::from([(91,HoldTag::Generic)]));
        let held=read(&held);
        assert!(held.contains(&("#91",t!("On hold"))));
        assert!(!held.contains(&("#91",observed.as_str())));
        state.download_queue.push(91);
        frame.upcoming.push(91);
        let queued=render(&state,&frame,BTreeMap::new());
        assert!(read(&queued).contains(&("#91",t!("Queued"))));
        assert!(!read(&queued).contains(&("#91",observed.as_str())));
        state.download_queue.clear();
        frame.upcoming.clear();
        state.downloads.insert(91,DownloadStatus {app_id:91,phase:Phase::Verifying,..Default::default()});
        let verify=render(&state,&frame,BTreeMap::new());
        assert!(!read(&verify).contains(&("#91",observed.as_str())));
        state.downloads.remove(&91);
        state.launch_epoch+=1;
        let next_epoch=render(&state,&frame,BTreeMap::new());
        assert!(!read(&next_epoch).iter().any(|(app,_)|*app=="#91"));
    }


    #[test]
    fn w52_queue_readout_uses_each_typed_current_owner_terminal_receipt() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransferOutcome as Outcome, NativeTransferResult};
        let mut state = session();
        state.launch_epoch = 7;
        state.link = client::Link::Online;
        state.downloads.insert(71, DownloadStatus { app_id: 71, phase: Phase::Done, ..Default::default() });
        state.downloads.insert(72, DownloadStatus { app_id: 72, phase: Phase::Done, ..Default::default() });
        let receipt = |app, job| NativeTransferResult { owner: 5, login_epoch: 7, app, job, outcome: Outcome::Completed };
        let mut proofs = BTreeMap::from([(71, receipt(71, 8)), (72, receipt(72, 9))]);
        let mut frame = NativeQueueFrame { worker: None, current: None, upcoming: vec![],
            queue_published: true, catalog_ready: true, last_result: Some(proofs[&72]) };
        let render = |state: &client::State, frame: &NativeQueueFrame, proofs: &BTreeMap<AppId, NativeTransferResult>, held| {
            read_snapshot_with_results(state, true, Some(frame), None, || held,
                |_| PauseHint::None, |_| panic!("terminal rate"), |_| panic!("terminal worker"),
                |id| proofs.get(&id).copied())
        };
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Read-only")), ("#71", t!("Completed")), ("#72", t!("Completed"))]);
        let rows = render(&state, &frame, &proofs, BTreeMap::from([(71, HoldTag::Generic)]));
        assert!(read(&rows).contains(&("#71", t!("On hold"))));
        assert!(!read(&rows).contains(&("#71", t!("Completed"))));
        frame.worker = Some((72, 10));
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert!(read(&rows).contains(&("#71", t!("Completed"))));
        assert!(!read(&rows).contains(&("#72", t!("Completed"))));
        frame.worker = None;

        // A typed failure is not a cancellation merely because its provider
        // string resembles one; a mismatched Done/Failed proof is unknown.
        state.downloads.get_mut(&72).unwrap().phase = Phase::Failed;
        state.downloads.get_mut(&72).unwrap().error = Some("cancelled".into());
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown")), ("#71", t!("Completed"))]);
        proofs.get_mut(&72).unwrap().outcome = Outcome::Failed;
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert!(read(&rows).contains(&("#72", t!("The last download did not finish."))));

        frame.upcoming = vec![71];
        state.download_queue.push(71);
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert!(read(&rows).contains(&("#71", t!("Queued"))));
        assert!(!read(&rows).contains(&("#71", t!("Completed"))));
        state.download_queue.clear();
        frame.upcoming.clear();
        proofs.remove(&71); // actual owner memory retired on requeue
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert!(!read(&rows).iter().any(|(app, _)| *app == "#71"));

        state.launch_epoch = 8;
        let rows = render(&state, &frame, &proofs, BTreeMap::new());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown"))]);
    }

    #[test]
    fn w52_download_recovery_waits_for_account_and_queue_publication_not_old_completion() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransferOutcome, NativeTransferResult};
        use client::{Event, Link};

        let mut state = session();
        state.launch_epoch = 7;
        state.downloads.insert(71, DownloadStatus { app_id: 71, phase: Phase::Done, ..Default::default() });
        let old_warning = "fixture previous-login persistence warning";
        let no_frame = |state: &client::State| read_snapshot(
            state, true, None, Some(old_warning), || panic!("unscoped held cache"),
            |_| panic!("unscoped pause"), |_| panic!("unscoped rate"), |_| panic!("unscoped worker"),
        );

        state.apply(&Event::Link(Link::Offline));
        let offline = uncertain_status(false);
        assert_eq!(read(&no_frame(&state)), vec![(t!("Downloads"), offline.as_str())]);
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        assert_eq!(read(&no_frame(&state)), vec![(t!("Downloads"), t!("Reconnecting…"))]);

        state.apply(&Event::Connecting);
        assert_eq!(read(&no_frame(&state)), vec![(t!("Downloads"), t!("Signing in…"))]);
        state.apply(&Event::LoggedIn { steam_id: 5, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(read(&no_frame(&state)), vec![(t!("Downloads"), t!("Loading…"))]);
        let mut frame = NativeQueueFrame {
            worker: None, current: None, upcoming: Vec::new(), queue_published: true,
            catalog_ready: true, last_result: Some(NativeTransferResult {
                owner: 5, login_epoch: 7, app: 71, job: 8, outcome: NativeTransferOutcome::Completed,
            }),
        };
        // Even a late same-owner frame cannot resurrect completion before
        // the Settings account receipt admits the new authentication.
        let rows = read_snapshot(&state, false, Some(&frame), Some(old_warning),
            || panic!("unconfirmed cache"), |_| panic!("unconfirmed pause"),
            |_| panic!("unconfirmed rate"), |_| panic!("unconfirmed worker"));
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…"))]);

        state.apply(&Event::LaunchEpoch { owner: 5, epoch: 8 });
        assert_eq!(state.launch_epoch, 8);
        // Even a ready catalog/fresh-looking history cannot certify that
        // the actual queue has been republished for the new account receipt.
        frame.queue_published = false;
        frame.last_result.as_mut().unwrap().login_epoch = 8;
        state.downloads.insert(71, DownloadStatus { app_id: 71, phase: Phase::Done, ..Default::default() });
        let rows = read_snapshot(&state, true, Some(&frame), None, BTreeMap::new,
            |_| panic!("unpublished pause"), |_| panic!("unpublished rate"), |_| panic!("unpublished worker"));
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…"))]);

        frame.last_result.as_mut().unwrap().login_epoch = 7;
        frame.queue_published = true;
        frame.upcoming = vec![72];
        state.download_queue = vec![72];
        let rows = read_snapshot(&state, true, Some(&frame), None, BTreeMap::new,
            |_| panic!("queued pause"), |_| panic!("queued rate"), |_| panic!("queued worker"));
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown")), ("#72", t!("Queued"))]);
        state.downloads.clear();
        frame.last_result = None;
        let rows = read_snapshot(&state, true, Some(&frame), None, BTreeMap::new,
            |_| panic!("queued pause"), |_| panic!("queued rate"), |_| panic!("queued worker"));
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Read-only")), ("#72", t!("Queued"))]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m30zb_reconnect_republish_after_launch_epoch_keeps_queue_readout_and_warnings() {
        use client::{Event, Link};
        let mut downloads = Downloads::new(Default::default());
        let mut state = client::State::default();
        fixture_login(&mut downloads, &mut state, 5, 17);
        fixture_event(&mut downloads, &mut state, Event::DownloadQueue(vec![71, 72]));
        fixture_event(&mut downloads, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        fixture_held(&mut downloads, &mut state, false, false, true); // ReconnectSweep sees this first
        fixture_event(&mut downloads, &mut state, Event::Link(Link::Online));
        fixture_event(&mut downloads, &mut state, Event::LoggedIn { steam_id: 5, account: "fixture".into() });
        fixture_event(&mut downloads, &mut state, Event::LaunchEpoch { owner: 5, epoch: 18 });
        assert_eq!(read(&super::read(&downloads, &state, false)), vec![(t!("Downloads"), t!("Loading…"))]);
        fixture_held(&mut downloads, &mut state, false, false, true);
        fixture_event(&mut downloads, &mut state, Event::DownloadQueue(vec![71, 72]));
        let warning = crate::builtin::downloads::held_ui::warning(&state.held).unwrap();
        assert_eq!(snapshot_mode(&state, state.held.catalog_ready), Ok(SnapshotMode::CatalogPending));
        assert_eq!(read(&super::read(&downloads, &state, false)),
            vec![(t!("Downloads"), t!("Loading…")), (t!("Status"), warning),
                 ("#71", t!("Queued")), ("#72", t!("Queued"))]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn production_catalog_refresh_reconnect_and_account_gate_are_distinct() {
        let mut downloads = Downloads::new(Default::default());
        let mut state = client::State::default();
        fixture_login(&mut downloads, &mut state, 5, 7);
        fixture_held(&mut downloads, &mut state, true, false, false);
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![71]));
        let online = super::read(&downloads, &state, false);
        assert_eq!(read(&online), vec![(t!("Downloads"), t!("Read-only")), ("#71", t!("Queued"))]);
        // This is the catalog_ready=false publication before a new Apps event.
        fixture_held(&mut downloads, &mut state, false, false, true);
        let warning = crate::builtin::downloads::held_ui::warning(&state.held).unwrap();
        let rows = super::read(&downloads, &state, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…")), (t!("Status"), warning), ("#71", t!("Queued"))]);
        fixture_event(&mut downloads, &mut state, client::Event::Link(client::Link::Reconnecting {
            attempt: 1, retry_in: 1,
        }));
        let rows = super::read(&downloads, &state, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Reconnecting…")), (t!("Status"), warning)]);
        fixture_login(&mut downloads, &mut state, 6, 8);
        fixture_event(&mut downloads, &mut state, client::Event::Link(client::Link::Online));
        // A new login without a publication has no native frame.
        assert_eq!(read(&super::read(&downloads, &state, false)),
            vec![(t!("Downloads"), t!("Loading…"))]);
        fixture_held(&mut downloads, &mut state, false, false, false);
        let rows = super::read(&downloads, &state, false);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Loading…"))]);
        // Even the same account on a new login cannot reuse the old frame.
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![72]));
        fixture_login(&mut downloads, &mut state, 6, 9);
        assert_eq!(read(&super::read(&downloads, &state, false)),
            vec![(t!("Downloads"), t!("Loading…"))]);
        fixture_held(&mut downloads, &mut state, true, false, false);
        assert_eq!(read(&super::read(&downloads, &state, false)),
            vec![(t!("Downloads"), t!("Loading…"))]);
        fixture_event(&mut downloads, &mut state, client::Event::DownloadQueue(vec![73]));
        assert_eq!(read(&super::read(&downloads, &state, false)),
            vec![(t!("Downloads"), t!("Read-only")), ("#73", t!("Queued"))]);
    }



    #[test]
    fn w53_same_owner_unpublished_queue_cache_is_loading_not_current_conflict() {
        use crate::builtin::downloads::NativeQueueFrame;
        use client::{Event, Link};
        let mut state = session();
        state.account = "fixture".into();
        state.launch_epoch = 8;
        state.link = Link::Online;
        state.apply(&Event::DownloadQueue(vec![72]));
        // Same account, new login/launch epoch: State deliberately keeps the
        // raw cache but the new native queue publication has not arrived.
        state.apply(&Event::LoggedIn { steam_id: 5, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 5, epoch: 9 });
        assert_eq!((state.steam_id, state.launch_epoch), (5, 9));
        assert_eq!(state.download_queue, vec![72]);

        let mut frame = NativeQueueFrame { worker: None, current: None, upcoming: vec![],
            queue_published: false, catalog_ready: true, last_result: None };
        let render = |state: &client::State, frame: &NativeQueueFrame| read_snapshot(
            state, true, Some(frame), None, BTreeMap::new,
            |_| panic!("no worker"), |_| panic!("no live rate"), |_| panic!("no sample"),
        );
        assert_eq!(read(&render(&state, &frame)), vec![(t!("Downloads"), t!("Loading…"))]);

        // Offline readout has no loading gate, so a hidden raw orphan must
        // still prevent a false complete preview (M46L invariant).
        state.link = Link::Offline;
        let offline = uncertain_status(false);
        assert_eq!(read(&render(&state, &frame)), vec![(t!("Downloads"), offline.as_str())]);

        // A *current* queue disagreement during catalog refresh is distinct
        // from waiting for the first publication; retain the exact Unknown.
        state.link = Link::Online;
        frame.catalog_ready = false;
        frame.queue_published = true;
        let uncertain = format!("{} · {}", t!("Loading…"), t!("Unknown"));
        assert_eq!(read(&render(&state, &frame)), vec![(t!("Downloads"), uncertain.as_str())]);
        frame.catalog_ready = true;
        assert_eq!(read(&render(&state, &frame)), vec![(t!("Downloads"), t!("Unknown"))]);

        // The newly published current queue replaces the old raw cache.
        state.apply(&Event::DownloadQueue(vec![73]));
        frame.upcoming = vec![73];
        assert_eq!(read(&render(&state, &frame)),
            vec![(t!("Downloads"), t!("Read-only")), ("#73", t!("Queued"))]);
        assert_eq!(state.download_queue, vec![73]);

        // A zero ID remains an invalid observation, not an ordinary stale
        // queue AppID. Do not erase the pre-existing zero-ID guard.
        frame.queue_published = false;
        frame.upcoming.clear();
        state.download_queue = vec![0];
        assert_eq!(read(&render(&state, &frame)), vec![(t!("Downloads"), uncertain.as_str())]);
    }

    #[test]
    fn storage_gate_is_not_a_failed_transfer_and_distinct_holds_are_localized() {
        let storage = HoldTag::Storage.label();
        assert!(storage.contains(t!("On hold")) && storage.contains(t!("Storage")) && storage.contains(t!("Unknown")));
        assert!(!storage.contains(t!("The last download did not finish.")));
        let state = session();
        let held = fold_holds([(1, HoldTag::Storage), (2, HoldTag::Legacy),
            (3, HoldTag::NotReady), (4, HoldTag::ReleaseChanged), (5, HoldTag::Failed),
            (6, HoldTag::Storage), (6, HoldTag::Failed)]);
        let rows = project_details(&state, &held, None, |_| unreachable!());
        let rows = read(&rows);
        for (index, tag) in [HoldTag::Storage, HoldTag::Legacy, HoldTag::NotReady,
            HoldTag::ReleaseChanged, HoldTag::Failed, HoldTag::Unknown].into_iter().enumerate()
        {
            assert_eq!(rows[index+1].1, tag.label());
        }
    }

    #[test]
    fn canonical_exact_cancellation_is_not_inferred_from_arbitrary_error_text() {
        let mut d = DownloadStatus { phase: Phase::Failed, ..Default::default() };
        for error in ["cancelled", " Download CANCELED. ", "download cancelled"] {
            d.error = Some(error.into());
            assert_eq!(terminal_label(&d), t!("Download canceled."));
        }
        for error in ["retry cancelled game", "private/path/cancelled", ""] {
            d.error = Some(error.into());
            assert_eq!(terminal_label(&d), t!("The last download did not finish."));
            assert!(!terminal_label(&d).contains("private/path"));
        }
        d.phase = Phase::Done;
        assert_eq!(terminal_label(&d), t!("Unknown"));
        d.error = None;
        assert_eq!(terminal_label(&d), t!("Completed"));
    }

    #[test]
    fn w52_reconnecting_readout_retains_only_exact_paused_worker_amounts() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let mut state = session();
        state.launch_epoch = 7;
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 0 };
        state.download_queue = vec![18];
        let status = DownloadStatus {
            app_id: 17, phase: Phase::Downloading, paused: true,
            downloaded: 48, download_total: 100, disk_done: 31, disk_total: 100,
            speed: 54321, disk_speed: 12345, ..Default::default()
        };
        state.downloads.insert(17, status.clone());
        let metrics = transfer_readback(&status, false, None);
        let current = NativeTransfer {
            owner: state.steam_id, login_epoch: state.launch_epoch, app: 17, job: 9,
            // Even if a pace window is retained, reconnect has no live rates or ETA.
            metrics: TransferReadback {
                network_bps: 54321, disk_bps: 12345, eta_seconds: Some(300), ..metrics
            },
            cancellable: true, pausable: false, resumable: true,
        };
        let frame = NativeQueueFrame {
            worker: Some((17, 9)), current: Some(current), upcoming: vec![18],
            catalog_ready: true, queue_published: true, last_result: None,
        };
        let rows = reconnecting_rows(&state, Some(&frame), &|_| panic!("stale rate"));
        let rows = read(&rows);
        assert_eq!(rows.len(), 2); // no queue, completion, or full count
        assert_eq!(rows[0], (t!("Downloads"), t!("Reconnecting…")));
        let (title, value) = rows[1];
        assert_eq!(title, "#17");
        assert!(value.starts_with(t!("Paused")) && value.contains("48%") && value.contains("31%"));
        assert_eq!(value.lines().count(), 5); // pause + two amounts + two unknown rates
        assert!(!value.contains("54321") && !value.contains("12345"));

        let assert_unconfirmed = |state: &client::State, frame: Option<&NativeQueueFrame>| {
            let rows = reconnecting_rows(state, frame, &|_| panic!("unconfirmed rate"));
            assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Reconnecting…"))]);
        };
        assert_unconfirmed(&state, None);
        for rejected in [
            NativeTransfer { owner: state.steam_id + 1, ..current },
            NativeTransfer { login_epoch: 6, ..current },
            NativeTransfer { app: 18, ..current },
            NativeTransfer { job: 8, ..current }, // same AppID, obsolete job
            NativeTransfer { metrics: TransferReadback {
                phase: TransferActivity::Offline, ..metrics
            }, ..current },
        ] {
            let wrong = NativeQueueFrame { current: Some(rejected), ..frame.clone() };
            assert_unconfirmed(&state, Some(&wrong));
        }
        let unsampled = NativeQueueFrame { current: None, ..frame.clone() };
        assert_unconfirmed(&state, Some(&unsampled));
        state.download_queue.push(17);
        assert_unconfirmed(&state, Some(&frame));
    }

    #[test]
    fn ui_w13_settings_does_not_borrow_a_restarted_workers_old_bytes() {
        let mut state = session();
        state.downloads.insert(91, DownloadStatus {
            app_id: 91, phase: Phase::Downloading, downloaded: 81,
            download_total: 100, speed: 99_999, ..Default::default()
        });
        let rows = project_details(&state, &BTreeMap::new(), Some(WorkerView {
            id: 91, pause: PauseHint::None, sampled_this_job: false,
        }), |_| panic!("previous worker's rate"));
        assert_eq!(read(&rows)[1], ("#91", t!("Unknown")));
    }

    #[test]
    fn contradictory_success_or_active_error_never_claims_completion_or_progress() {
        let mut state = session();
        state.downloads.insert(1, DownloadStatus { app_id: 1, phase: Phase::Done,
            error: Some("private/conflicting".into()), ..Default::default() });
        state.downloads.insert(2, DownloadStatus { app_id: 2, phase: Phase::Downloading,
            downloaded: 50, download_total: 100, speed: 63_000,
            error: Some("private/conflicting".into()), ..Default::default() });
        state.downloads.insert(3, DownloadStatus { app_id: 3, phase: Phase::Verifying,
            disk_done: 50, disk_total: 100, disk_speed: 1234,
            error: Some("private/conflicting".into()), ..Default::default() });
        let rows = project(&state, &BTreeSet::new(), Some(2), |_| panic!("conflicting rate"));
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Unknown")));
        assert_eq!(rows[1], ("#2", t!("Unknown")));
        assert!(rows[2].1.contains(t!("Unknown")) && !rows[2].1.contains("50%"));
        assert_eq!(rows[3], ("#1", t!("Unknown")));
        assert!(rows.iter().all(|(_, value)| !value.contains("private/conflicting")
            && !value.contains("100%") && *value != t!("Completed")));
    }

    #[test]
    fn verifying_and_queued_remain_visible_under_one_title_until_verification_finishes() {
        let mut state = session();
        state.apply(&client::Event::Download(DownloadStatus {
            app_id: 7, phase: Phase::Verifying, disk_done: 30, disk_total: 100, ..Default::default()
        }));
        state.apply(&client::Event::DownloadQueue(vec![7]));
        for mode in [SnapshotMode::Ready, SnapshotMode::CatalogPending] {
            let rows = project_with_mode(&state, &BTreeMap::new(), None, mode, |_| unreachable!());
            let rows = read(&rows);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].0, "#7");
            assert!(rows[1].1.contains(t!("Verifying files…")) && rows[1].1.contains("30%"));
            assert!(rows[1].1.ends_with(&format!("{} · {}", t!("Downloads"), t!("Queued"))));
        }
        assert_eq!(state.download_queue, vec![7]); // the readout did not consume the request
        state.apply(&client::Event::VerifyFinished { app_id: 7, result: Err("fixture".into()), #[cfg(all(target_os = "linux", target_arch = "aarch64"))] qa_request: None });
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Read-only")), ("#7", t!("Queued"))]);
    }

    #[test]
    fn w39_installed_controls_keep_the_scoped_receipt_and_current_geometry_contract() {
        // The installed copy stores the current launch epoch as login_epoch.
        // Pin the actual typed state field and the receipt at its use site.
        let _: fn(&client::State) -> u64 = |state| state.launch_epoch;
        // Source wiring witness complements the typed real-row fixture
        // below. Normalize whitespace rather than requiring the old
        // one-line closure; preserve every earlier authorization guard.
        let normalize = |source: &str| source.split_whitespace().collect::<Vec<_>>().join(" ");
        // InstalledCopy lives in the menu module. Check its own fields so
        // another receipt with a login_epoch cannot satisfy this contract.
        let menus = include_str!("../../steam_ui/game_menus.rs");
        let (_, fields) = menus.split_once("struct InstalledCopy {").expect("InstalledCopy declaration");
        let (fields, _) = fields.split_once('}').expect("end of InstalledCopy");
        assert!(normalize(fields).contains("login_epoch: u64,"), "missing InstalledCopy login epoch");
        let source = normalize(include_str!("../../steam_ui/properties_installed.rs"));
        // Pin the live retirement closure separately from its helper. A
        // nested review guard may precede the exact-copy test.
        let (_, panel_scope) = source.split_once("let panel_scope_changed = old.as_ref().is_some_and(")
            .expect("Installed Files panel scope closure");
        let (panel_scope, _) = panel_scope.split_once("if panel_scope_changed {")
            .expect("Installed Files panel retirement");
        let compact = |code: &str| code.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let panel_scope = compact(panel_scope);
        for guard in [
            "if let FilePanel::Review(report) = &v.panel",
            "!installed_move_review_current(v.presentation, review_presentation, report, id, &g.library, &move_libraries)",
            "installed_panel_scope_changed(&v.copy, &copy,",
            "odin_body && matches!(&v.panel, FilePanel::Move) && v.presentation != panel_presentation",
            "v.move_libraries.as_deref(), &move_libraries",
        ] {
            assert!(panel_scope.contains(&compact(guard)), "missing Installed Files panel scope guard: {guard}");
        }
        let (_, scope_guard) = source.split_once("fn installed_panel_scope_changed(")
            .expect("Installed Files copy guard");
        let (scope_guard, _) = scope_guard.split_once('}').expect("end of Installed Files copy guard");
        assert!(scope_guard.contains(
            "shown != current || move_presentation_changed || installed_move_list_changed(previous_libraries, current_libraries)"
        ), "Installed Files retirement must keep copy, presentation and target-list guards");
        for guard in [
            "account: f.app.state.steam_id",
            "login_epoch: f.app.state.launch_epoch",
            "v.copy.login_epoch==copy.login_epoch",
            "(scan_revision, scan_state, mount_paired), locale, &snap.language",
            "let review_presentation = installed_move_input(copy_key, true, locale, &snap.language);",
            "if panel_scope_changed {",
            "bp.focus.take_press();",
            "allow_scoped_panel && !retired && !panel_scope_changed && v.copy == copy",
            "hit && installed_action_visible(target, clip)",
            "begin_complete_property_row(ui,focus,row,target,clip,move_action_scope(row))",
            "let pressed = move_gesture.map_or(hit.activated, |witness| witness.accept(ui,row,hit.activated));",
            "pressed && installed_action_visible(target, clip)",
            "fully_visible(move_target)",
            "job.wrap.break_anywhere = true",
            "properties_integrity_view(bp, f, g)",
            "scan_scope.with((scan_revision, scan_state)), locale, s, ctx.pixels_per_point()",
            "std::mem::discriminant(&state.link), state.connection_attempt_floor",
            "properties_integrity_permitted(bp, ui, intent.as_ref(), presentation,",
            "submit_properties_integrity(bp, f, g, request)",
        ] {
            assert!(source.contains(&normalize(guard)), "missing Installed Files guard: {guard}");
        }

        // The include's real verification calls delegate to this shared
        // implementation; enforce matching copy, current geometry and ticket.
        let verifier = normalize(include_str!("../../manage/install.rs"));
        for guard in [
            "let (owner, epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);",
            "copy.owner == owner && copy.epoch == epoch",
            "integrity_copy_matches(&row.copy, expected, owner, epoch, &volume)",
            "recording_full_rect(rect, stamp.clip)",
            "p.stamp.continues(p.frame, frame, &stamp)",
            "prior_frame.checked_add(1) == Some(frame) && self == current",
            "let (Some(intent), Some(presentation)) = (intent, presentation) else {",
            "let Some(view) = properties_integrity_view(bp, f, selected) else { return false; };",
            "view.copy == *copy && view.can_start && view.ticket == *old",
            "view.copy == *copy && view.can_cancel && view.ticket.as_ref() == Some(ticket)",
        ] {
            assert!(verifier.contains(&normalize(guard)), "missing verifier guard: {guard}");
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w50_installed_real_verify_receipt_requires_same_copy_and_full_current_geometry() {
        use crate::bigpicture::{BigPicture, focus::Place, manage::install::{
            properties_integrity_intent, properties_integrity_permitted, PropertiesIntegrityIntent,
        }};
        use crate::builtin::downloads::{IntegrityCopy, IntegrityView};
        use egui::{Id, Pos2, Rect, pos2, vec2};
        let volume = serde_json::from_value(serde_json::json!({
            "root":"/synthetic-library","canonical":"/synthetic-library","boot":"fixture",
            "mount":3,"unique_mount":3,"mount_point":"/synthetic-library",
            "device":1,"root_inode":2,"apps_inode":3,"apps_device":1
        })).unwrap();
        let copy = IntegrityCopy { owner:7, epoch:11, app:42, library:"/synthetic-library".into(),
            install_dir:"/synthetic-library/game".into(), updated:Some(1),
            state:model::InstallState::Installed, volume };
        let mut view = IntegrityView { copy:copy.clone(), title:"Synthetic".into(),
            status:"Ready".into(), fraction:None, ticket:None, can_start:true, can_cancel:false,
            has_job:false, activity:crate::builtin::downloads::IntegrityActivity::Idle };
        let first = properties_integrity_intent(&view, true, true).expect("actual typed Start");
        assert_eq!(first, PropertiesIntegrityIntent::Start(copy, None));
        assert!(properties_integrity_intent(&view, false, true).is_none());
        view.copy.epoch += 1;
        let changed = properties_integrity_intent(&view, true, true).unwrap();
        assert_ne!(first, changed);
        view.can_start=false;
        view.can_cancel=true;
        assert!(properties_integrity_intent(&view, true, true).is_none(), "no invented cancel ticket");

        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut bp=BigPicture::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1000.0,700.0));
        let rect=Rect::from_min_size(pos2(80.0,100.0),vec2(420.0,60.0));
        let clipped=Rect::from_min_max(pos2(0.0,120.0),screen.max);
        let row=Id::unique("w50-synthetic-installed-verify");
        let mut frame=0u64;
        let shown = Id::new("first-verify-presentation");
        let reflow = shown.with("new-verify-presentation");
        let mut draw=|intent:&PropertiesIntegrityIntent, clip:Rect, press:bool, presentation:Option<Id>| {
            frame+=1;
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
                time:Some(frame as f64/60.0),..Default::default()},|ui|{
                ui.set_clip_rect(screen);
                bp.focus.current=Some(row);
                bp.recording_fresh_a=press;
                bp.focus.begin(ui,None,press);
                let controller_before=bp.focus.controller_press_on(row);
                let hit=bp.focus.item(ui,row,rect,clip,Place::Page);
                result=Some(properties_integrity_permitted(&bp,ui,Some(intent),presentation,row,rect,clip,
                    hit.activated,controller_before,true));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert!(!draw(&first,screen,false,Some(shown)));
        assert!(draw(&first,screen,true,Some(shown)), "real visible exact receipt accepts a fresh A");
        assert!(!draw(&first,screen,false,Some(shown)));
        assert!(!draw(&changed,screen,true,Some(shown)), "same row ID cannot inherit a different login receipt");
        assert!(!draw(&changed,screen,false,Some(shown)));
        assert!(!draw(&changed,clipped,true,Some(shown)), "actual partially clipped control cannot submit");
        assert!(!draw(&changed,screen,false,Some(shown)), "revealing is not confirmation");
        assert!(draw(&changed,screen,true,Some(shown)), "fresh independent edge after exact current geometry");
        assert!(!draw(&changed,screen,false,Some(shown)));
        assert!(!draw(&changed,screen,true,Some(reflow)), "same geometry must not inherit the old presentation");
        assert!(!draw(&changed,screen,false,Some(reflow)));
        assert!(draw(&changed,screen,true,Some(reflow)), "fresh A on the newly presented control works");
        assert!(!draw(&changed,screen,false,Some(reflow)));
        assert!(!draw(&changed,screen,true,None), "an unpresented row cannot issue an input receipt");
        assert!(!draw(&changed,screen,false,Some(reflow)));
        assert!(draw(&changed,screen,true,Some(reflow)), "fresh A after visible re-entry works");
    }

    #[test]
    fn w36_verification_does_not_inherit_an_unpublished_queue_row() {
        let mut state = session();
        state.apply(&client::Event::Download(DownloadStatus {
            app_id: 7, phase: Phase::Verifying, disk_done: 30, disk_total: 100, ..Default::default()
        }));
        state.apply(&client::Event::DownloadQueue(vec![7]));
        let held = BTreeMap::new();
        let rows = project_with_queue(&state, &held, None, SnapshotMode::CatalogPending, &[],
            |_| false, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], (t!("Downloads"), t!("Loading…")));
        assert_eq!(rows[1].0, "#7");
        assert!(rows[1].1.contains(t!("Verifying files…")) && rows[1].1.contains("30%"));
        assert!(!rows[1].1.contains(t!("Queued")));

        let rows = project_with_queue(&state, &held, None, SnapshotMode::CatalogPending, &[7],
            |_| false, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].1.ends_with(&format!("{} · {}", t!("Downloads"), t!("Queued"))));
        assert_eq!(state.download_queue, vec![7]);
    }

    #[test]
    fn verifying_keeps_held_reason_but_ambiguous_transfer_is_unknown_even_beyond_preview() {
        let mut state = session();
        for app_id in 1..=9 {
            state.apply(&client::Event::Download(DownloadStatus {
                app_id, phase: Phase::Verifying, disk_done: 30, disk_total: 100, ..Default::default()
            }));
        }
        let held = fold_holds([(1, HoldTag::Paused), (9, HoldTag::Waiting)]);
        let rows = project_with_mode(&state, &held, None, SnapshotMode::Ready, |_| unreachable!());
        assert_eq!(read(&rows)[0].1, format!("{} · 8/9", t!("Read-only")));
        assert!(read(&rows)[1].1.ends_with(&HoldTag::Paused.label()));
        state.apply(&client::Event::DownloadQueue(vec![9]));
        let rows = project_with_mode(&state, &held, None, SnapshotMode::Ready, |_| unreachable!());
        assert_eq!(read(&rows)[0].1, t!("Unknown")); // even when the conflicting title is ninth
        state.apply(&client::Event::DownloadQueue(vec![1, 9]));
        let rows = project_with_mode(&state, &held, None, SnapshotMode::Ready, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows.len(), 9);
        assert!(rows[1].1.contains(t!("Verifying files…")));
        assert!(rows[1].1.ends_with(&format!("{} · {}", t!("Downloads"), t!("Unknown"))));
        assert!(!rows[1].1.contains(t!("On hold")) && !rows[1].1.contains(t!("Queued")));
    }

    #[test]
    fn m28y_manual_pause_survives_new_admission_and_readout_refresh() {
        let mut state = session();
        let held = fold_holds([(42, HoldTag::Paused)]);
        let paused = HoldTag::Paused.label();

        // A scheduler wake can publish another admitted job (or wait for
        // the library refresh). Neither is a resume receipt for our hold.
        for (mode, queue) in [
            (SnapshotMode::Ready, vec![]),
            (SnapshotMode::CatalogPending, vec![43]),
            (SnapshotMode::Ready, vec![43]),
            (SnapshotMode::Ready, vec![]),
        ] {
            state.download_queue = queue.clone();
            let rows = project_with_queue(&state, &held, None, mode, &queue,
                |_| unreachable!(), |_| unreachable!());
            let observed = read(&rows);
            assert_eq!(observed.iter().filter(|(title, _)| *title == "#42").count(), 1);
            assert!(observed.iter().any(|(title, value)| *title == "#42" && *value == paused));
            assert_eq!(state.download_queue, queue);
            assert_eq!(held.get(&42), Some(&HoldTag::Paused));
        }
    }


    #[test]
    fn m46l_unpublished_orphan_queue_blocks_false_complete_preview() {
        use crate::builtin::downloads::NativeQueueFrame;
        let mut state = session();
        state.launch_epoch = 11;
        state.link = client::Link::Offline;
        let held = fold_holds((1..=9).map(|id| (id, HoldTag::Waiting)));
        let mut frame = NativeQueueFrame { worker: None, current: None, upcoming: vec![],
            queue_published: false, catalog_ready: false, last_result: None };
        // A same-owner reconnect can leave an AppID in raw State before
        // owner-scoped queue publication; it has no status or held row.
        state.apply(&client::Event::DownloadQueue(vec![42]));
        let render = |state: &client::State, frame: &NativeQueueFrame| read_snapshot(
            state, true, Some(frame), None, || held.clone(),
            |_| panic!("no worker"), |_| panic!("no live rate"), |_| panic!("no sample"),
        );
        let rows = render(&state, &frame);
        let values = read(&rows);
        assert_eq!(values[0].1, format!("{} · {}", t!("Offline"), t!("Unknown")));
        assert_eq!(values.len(), 9);
        assert!(values[1..].iter().all(|(label, _)| *label != "#42"));

        // The next scoped publication can establish both the row and its
        // denominator. Recovery need not hide or relabel already known holds.
        state.link = client::Link::Online;
        frame.catalog_ready = true;
        frame.queue_published = true;
        frame.upcoming = vec![42];
        let rows = render(&state, &frame);
        let values = read(&rows);
        assert_eq!(values[0].1, format!("{} · 9/10", t!("Read-only")));
        assert_eq!(values[1], ("#42", t!("Queued")));
        assert_eq!(values[2].1, HoldTag::Waiting.label());
        assert_eq!(state.download_queue, vec![42]);
    }

    #[test]
    fn ordinary_queue_hold_overlap_keeps_held_row_and_queue_order() {
        let mut state = session();
        let mixed = [8, 2, 5, 2];
        let clear = [8, 5];
        let held = fold_holds([(2, HoldTag::Paused), (4, HoldTag::Waiting)]);
        let paused = HoldTag::Paused.label();
        let waiting = HoldTag::Waiting.label();
        let expected_rows = [
            ("#8", t!("Queued")),
            ("#5", t!("Queued")),
            ("#2", paused.as_str()),
            ("#4", waiting.as_str()),
        ];

        // Each observed view can reveal the collision, including a raw queue
        // item that the current publication omits.
        for (raw, published) in [
            (mixed.as_slice(), mixed.as_slice()),
            (mixed.as_slice(), clear.as_slice()),
            (clear.as_slice(), mixed.as_slice()),
        ] {
            state.download_queue = raw.to_vec();
            for mode in [SnapshotMode::Ready, SnapshotMode::CatalogPending] {
                let rows = project_with_queue(&state, &held, None, mode, published,
                    |_| unreachable!(), |_| unreachable!());
                let rows = read(&rows);
                let expected_status = match mode {
                    SnapshotMode::Ready => t!("Unknown").to_owned(),
                    SnapshotMode::CatalogPending => format!("{} · {}", t!("Loading…"), t!("Unknown")),
                    SnapshotMode::Reconnecting => unreachable!(),
                };
                assert_eq!(rows[0], (t!("Downloads"), expected_status.as_str()));
                assert_eq!(&rows[1..], &expected_rows);
            }
            assert_eq!(state.download_queue.as_slice(), raw);
        }

        state.download_queue = clear.to_vec();
        let rows = project_details(&state, &held, None, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Read-only")));
        assert_eq!(&rows[1..], &expected_rows);
    }

    #[test]
    fn ninth_ordinary_held_collision_hides_denominator_until_recovery_even_offline() {
        let mut state = session();
        let held = fold_holds((1..=9).map(|id| (id, HoldTag::Waiting)));
        let waiting = HoldTag::Waiting.label();
        let expected_labels = ["#1", "#2", "#3", "#4", "#5", "#6", "#7", "#8"];

        for (link, clear_status, uncertain) in [
            (client::Link::Online, t!("Read-only"), t!("Unknown").to_owned()),
            (client::Link::Offline, t!("Offline"),
                format!("{} · {}", t!("Offline"), t!("Unknown"))),
        ] {
            state.link = link;
            let count = format!("{clear_status} · 8/9");
            // The same preview stays visible on either side of a torn frame.
            for (queue, status) in [
                (vec![], count.as_str()),
                (vec![9], uncertain.as_str()),
                (vec![], count.as_str()),
            ] {
                state.download_queue = queue;
                let rows = project_details(&state, &held, None, |_| unreachable!());
                let rows = read(&rows);
                assert_eq!(rows[0], (t!("Downloads"), status));
                assert_eq!(rows.len(), 9);
                for (row, label) in rows[1..].iter().zip(expected_labels) {
                    assert_eq!(*row, (label, waiting.as_str()));
                }
            }
        }
    }

    #[test]
    fn mismatched_status_keys_never_materialize_foreign_identity_or_false_empty() {
        let mut state = session();
        state.downloads.insert(10, DownloadStatus { app_id: 99, phase: Phase::Done, ..Default::default() });
        state.downloads.insert(11, DownloadStatus { app_id: 98, phase: Phase::Verifying,
            disk_done: 50, disk_total: 100, ..Default::default() });
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown"))]);
        state.download_queue = vec![10];
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown")), ("#10", t!("Queued"))]);
    }

    #[test]
    fn m29d_free_tool_license_readout_distinguishes_waiting_refused_timeout_unknown_and_clears() {
        use client::download::FreeToolLicenseState as S;
        let state = session();
        let not_ready = HoldTag::NotReady.label();
        let waiting = HoldTag::FreeToolLicense(S::AwaitingMembership).label();
        let refused = HoldTag::FreeToolLicense(S::Refused).label();
        let timed_out = HoldTag::FreeToolLicense(S::TimedOut).label();
        let unknown = HoldTag::FreeToolLicense(S::Unknown).label();

        // All four free-tool projections are distinct from each other and from generic NotReady.
        let labels = [&not_ready, &waiting, &refused, &timed_out, &unknown];
        for i in 0..labels.len() {
            for j in (i + 1)..labels.len() {
                assert_ne!(labels[i], labels[j]);
            }
        }
        for label in [&waiting, &refused, &timed_out, &unknown] {
            assert!(label.starts_with(t!("On hold")));
        }

        // Queued row awaiting an independent membership receipt shows distinct waiting text,
        // and returns to ordinary Queued once independent ownership clears the waiting flag.
        let mut s = session();
        s.launch_epoch = 4;
        s.download_queue = vec![3029110, 400];
        let awaiting_rows = project_with_terminal_and_waiting(
            &s, &BTreeMap::new(), None, SnapshotMode::Ready, &s.download_queue,
            |_| None, |_| unreachable!(), None, |id| id == 3029110,
        );
        let awaiting_view = read(&awaiting_rows);
        assert_eq!(awaiting_view[1].0, "#3029110");
        assert_ne!(awaiting_view[1].1, t!("Queued"));
        assert!(awaiting_view[1].1.starts_with(t!("Queued")));
        assert_eq!(awaiting_view[2], ("#400", t!("Queued")));

        let cleared_rows = project_with_terminal_and_waiting(
            &s, &BTreeMap::new(), None, SnapshotMode::Ready, &s.download_queue,
            |_| None, |_| unreachable!(), None, |_| false,
        );
        assert_eq!(read(&cleared_rows)[1], ("#3029110", t!("Queued")));

        // Held rows with Refused / TimedOut / Unknown render their typed causes.
        let held = fold_holds([
            (10, HoldTag::FreeToolLicense(S::Refused)),
            (11, HoldTag::FreeToolLicense(S::TimedOut)),
            (12, HoldTag::FreeToolLicense(S::Unknown)),
            (13, HoldTag::NotReady),
        ]);
        let held_rows = project_details(&state, &held, None, |_| unreachable!());
        let held_view = read(&held_rows);
        assert_eq!(held_view[1], ("#10", refused.as_str()));
        assert_eq!(held_view[2], ("#11", timed_out.as_str()));
        assert_eq!(held_view[3], ("#12", unknown.as_str()));
        assert_eq!(held_view[4], ("#13", not_ready.as_str()));
    }

    #[test]
    fn m29d_offline_game_exit_clears_while_you_play_during_offline_and_reconnecting() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let mut state = session();
        state.steam_id = 7;
        state.launch_epoch = 12;
        state.link = client::Link::Offline;
        let paused_dl = DownloadStatus {
            app_id: 41,
            phase: Phase::Downloading,
            downloaded: 30,
            download_total: 100,
            paused: true,
            ..Default::default()
        };
        state.downloads.insert(41, paused_dl.clone());

        // While gameplay pause owns the worker: shows "Downloads paused while you play".
        let while_playing = active_with_hint(&paused_dl, false, PauseHint::Gameplay, &|_| unreachable!());
        assert!(while_playing.contains(t!("Downloads paused while you play")));

        // After the last game exits offline and gameplay marker is cleared:
        // neither Offline nor Reconnecting shows "Downloads paused while you play".
        let after_exit = active_with_hint(&paused_dl, false, PauseHint::None, &|_| unreachable!());
        assert!(after_exit.contains(t!("Paused")));
        assert!(!after_exit.contains(t!("Downloads paused while you play")));

        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 5 };
        let worker = NativeTransfer {
            owner: 7,
            login_epoch: 12,
            app: 41,
            job: 9,
            metrics: transfer_readback(&paused_dl, false, None),
            cancellable: true,
            pausable: false,
            resumable: true,
        };
        let frame = NativeQueueFrame {
            worker: Some((41, 9)),
            current: Some(worker),
            upcoming: vec![],
            queue_published: true,
            catalog_ready: true,
            last_result: None,
        };
        let reconnecting = reconnecting_rows(&state, Some(&frame), &|_| unreachable!());
        let rows = read(&reconnecting);
        assert_eq!(rows[0], (t!("Downloads"), t!("Reconnecting…")));
        assert!(rows[1].1.contains(t!("Paused")));
        assert!(!rows[1].1.contains(t!("Downloads paused while you play")));

        // Storage pause keeps precedence over cleared gameplay marker.
        assert_eq!(PauseHint::from_snapshot(false, true), PauseHint::Storage);
    }

}
