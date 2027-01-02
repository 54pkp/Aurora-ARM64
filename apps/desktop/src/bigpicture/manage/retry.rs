//! Create a new, visible choice. A Failed phase can also mean cancellation.
use super::progress::{
    TransferLifecycle, current_download, downloads_recovery_id, is_cancelled_error, lifecycle_from_status,
};
use super::*;
use crate::builtin::is_soundtrack_app;
use model::{DownloadPhase, DownloadStatus, InstallState, InstalledGame};
use std::path::{Path, PathBuf};

const MAX_BACKOFF_SECS: u64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Choice {
    InstallOptions,
    Update,
    ReviewLanguage,
    CheckLocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Cancelled,
    TransientNetwork,
    TransientDisk,
    StorageFatal,
    InterruptedTransfer,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StorageRecovery { Mount, WriteAccess, Prefix, Capacity, RequiredSizeUnknown, Check }

impl StorageRecovery {
    fn detail(lower: &str) -> Option<Self> {
        [
            (Self::Prefix, &["proton save path", "proton save data exists", "proton prefix conflict", "compatdata conflict",
                "cannot verify the proton save path", "could not verify this game's proton save paths",
                "both libraries already have a proton save path"][..]),
            (Self::WriteAccess, &["read-only", "read only", "erofs", "write-protected", "permission denied", "eacces",
                "access denied", "access is denied", "filesystem is read-only", "file system is read-only",
                "media is write protected"][..]),
            (Self::Mount, &["not mounted", "unmounted", "sd card removed", "sd card was removed",
                "sd card is missing", "microsd removed", "microsd is missing", "missing sd card",
                "missing microsd", "no medium found", "enomedium", "sd card is unavailable",
                "source library is missing", "original library is unavailable", "target library is offline",
                "selected library is unavailable", "library is offline", "library or mount changed",
                "selected library or mount changed", "microsd card not mounted", "sd card not mounted",
                "storage changed", "no such device", "enodev", "stale file handle", "estale"][..]),
            (Self::RequiredSizeUnknown, &["required space is unknown"][..]),
            (Self::Capacity, &["insufficient space", "no space left on device", "no space available",
                "enospc", "disk full", "drive is full", "not enough free space", "not enough space",
                "there is not enough space on the disk"][..]),
        ].into_iter().find_map(|(kind, terms)| {
            storage_causes(lower).any(|cause| {
                matches_reason(cause, terms) || kind == Self::Capacity
                    && (cause == "no space" || cause.starts_with("no space: "))
            }).then_some(kind)
        })
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Mount => t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."),
            Self::WriteAccess => t!("Check that the original library is writable and that Aurora has permission to use it. Rescan it in Storage before retrying."),
            Self::Prefix => t!("Check both libraries in Storage. Keep the existing Proton prefixes and saves; do not delete or overwrite them to retry the move."),
            Self::Capacity => t!("There isn't enough free space on this drive."),
            Self::RequiredSizeUnknown => t!("The required space is unknown"),
            Self::Check => t!("Check the library and installation folder before trying again."),
        }
    }
}

fn recovery_focus(current: Option<Id>, retry: Id, safe: Id) -> Option<Id> {
    (current.is_none() || current == Some(retry)).then_some(safe)
}

fn focus_storage_recovery(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, retry_key: Id) {
    let retry = ui.ctx().data(|data| data.get_temp::<Id>(retry_key)).unwrap_or(retry_key);
    let safe = Id::unique(("manage-recovery-storage", f.app.state.steam_id, id));
    if let Some(safe) = recovery_focus(bp.focus.current, retry, safe)
        && ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
    {
        bp.preferred = Some(safe);
        bp.focus.current = Some(safe);
        bp.focus.by_pointer = false;
        bp.focus.take_press();
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
    }
}

// Display-side legacy errors are still strings. IDs, filenames, URL paths
// and arbitrary server detail are not status codes or transport evidence.
fn starts_error_phrase(lower: &str, phrase: &str) -> bool {
    lower.strip_prefix(phrase).is_some_and(|tail| {
        let mut chars = tail.chars();
        match chars.next() {
            None => true,
            Some(c) if c.is_whitespace() => true,
            Some(c) if matches!(c, ':' | '.' | ',' | ';' | ')' | '…') =>
                chars.next().is_none_or(|next| next.is_whitespace() || matches!(next, ')' | '.' | '…')),
            Some('(') => true,
            _ => false,
        }
    })
}

fn matches_reason(cause: &str, reasons: &[&str]) -> bool {
    reasons.iter().any(|reason| starts_error_phrase(cause, reason))
}

fn local_cause(lower: &str) -> &str {
    let body = lower.strip_prefix("download failed: ").unwrap_or(lower);
    let body = body.strip_prefix("disk error: ").or_else(|| body.strip_prefix("io: ")).unwrap_or(body);
    body.strip_prefix("the ").unwrap_or(body)
}

fn storage_causes(lower: &str) -> impl Iterator<Item = &str> {
    let cause = local_cause(lower);
    // Only peel a second clause from established compound receipts. The
    // remainder of a filesystem diagnostic (including a path) is opaque.
    let additional = cause.split_once(": ").and_then(|(head, detail)| {
        (matches!(head, "no space" | "network offline")
            || (explicit_http_status(head).is_some()
                && !head.contains(['/', '\\', ':'])
                && !head.contains(" for url")))
        .then_some(detail)
    });
    let primary = cause.strip_prefix("move stopped. ").unwrap_or(cause);
    std::iter::once(primary).chain(additional).map(|s| s.strip_prefix("the ").unwrap_or(s))
}

fn leading_http_status(text: &str) -> Option<(u16, &str)> {
    let text = text.trim_start();
    let digits = text.get(..3)?;
    let tail = text.get(3..)?;
    if !digits.bytes().all(|b| b.is_ascii_digit())
        || tail.chars().next().is_some_and(|c| !c.is_whitespace() && !matches!(c, ')' | ':' | ','))
    {
        return None;
    }
    Some((digits.parse().ok()?, tail.trim_start()))
}

fn retry_http_status(code: u16) -> bool {
    // Actual HTTP transport/server status categories from client download
    // failure.rs; preserve the existing explicit CDN auth retry cooldown.
    matches!(code, 401 | 403 | 408 | 425 | 429 | 500..=599)
        && !matches!(code, 501 | 505)
}

fn explicit_http_status(lower: &str) -> Option<u16> {
    for prefix in [
        "http status server error (", "http status client error (", "http status error (",
        "http status code ", "http status ", "http error: ", "http/1.0 ", "http/1.1 ", "http/2 ", "http/2.0 ",
        "http ", "http: ", "cdn http ", "cdn returned http ", "cdn error (http ",
        "cdn status ", "cdn error: ", "cdn returned ", "cdn ",
        "steam content server refused authorization (http ",
    ] {
        if let Some((code, _)) = lower.strip_prefix(prefix).and_then(leading_http_status) {
            return Some(code);
        }
    }

    // Some existing receipts begin with a bare HTTP status and its actual
    // reason phrase. A number by itself (including an EResult or depot ID)
    // isn't sufficient, even if it happens to be a valid HTTP status.
    let (code, reason) = leading_http_status(lower)?;
    let phrases: &[&str] = match code {
        401 => &["unauthorized"],
        403 => &["forbidden", "cdn auth rejected"],
        408 => &["request timeout"],
        425 => &["too early"],
        429 => &["too many requests"],
        500 => &["internal server error"],
        502 => &["bad gateway"],
        503 => &["service unavailable", "service temporarily unavailable"],
        504 => &["gateway timeout"],
        _ => &[],
    };
    phrases.iter().any(|phrase| starts_error_phrase(reason, phrase)).then_some(code)
}

fn explicit_network_failure(lower: &str) -> bool {
    // Known error wrappers, not a search for a protocol inside a path/URL.
    let wrapped = lower.strip_prefix("download failed: ").unwrap_or(lower);
    if let Some(status) = explicit_http_status(wrapped) {
        return retry_http_status(status);
    }
    let (transport, message) = if let Some(body) = wrapped.strip_prefix("http: ")
        .or_else(|| wrapped.strip_prefix("websocket: "))
    {
        (true, body.trim_start())
    } else {
        (wrapped != lower, wrapped.strip_prefix("io: ").unwrap_or(wrapped))
    };
    if transport && let Some(status) = explicit_http_status(message) {
        return retry_http_status(status);
    }

    const NETWORK_MESSAGES: &[&str] = &[
        "download failed due to a network or server error",
        "temporary network error", "transient network error", "network error",
        "failed to connect", "connection reset", "connection refused", "connection closed",
        "connection aborted", "connection lost", "not connected", "disconnected from steam", "broken pipe",
        "network unreachable", "network is unreachable", "host unreachable", "host is unreachable",
        "network offline", "network is offline", "network unavailable", "network is unavailable",
        "network connection failed", "network request failed", "network failure", "network timed out", "network timeout",
        "request timed out", "request timeout", "connection timed out", "connection timeout",
        "no steam servers available", "no content servers available",
        "steam is temporarily unavailable", "server busy, try again",
        "cdn authorization expired", "too many requests", "rate limit exceeded", "rate limited",
        "dns error", "dns lookup failed", "dns resolution failed", "failed to resolve host", "could not resolve host",
        "name resolution failed", "temporary failure in name resolution", "failed to perform dns lookup",
        "tls error", "tls handshake failed", "tls handshake error", "ssl handshake failed",
    ];
    if NETWORK_MESSAGES.iter().any(|phrase| starts_error_phrase(message, phrase)) {
        return true;
    }
    // A bare local EOF or generic timeout isn't itself transport evidence.
    transport && [
        "unexpected eof", "early eof", "timed out", "timeout", "error sending request for url",
        "error reading a body from connection", "error decoding response body",
        "connection error", "dns", "tls", "connection reset without closing handshake",
    ].iter().any(|phrase| starts_error_phrase(message, phrase))
}

fn classify_failure(error: Option<&str>) -> FailureKind {
    if is_cancelled_error(error) {
        return FailureKind::Cancelled;
    }
    let Some(raw) = error.map(str::trim).filter(|s| !s.is_empty()) else {
        return FailureKind::Other;
    };
    // A paused worker notice does not confer authority to start a fresh
    // install or update. Downloads owns verification of the original request.
    if raw == client::download::PAUSED_FAILURE_NOTICE {
        return FailureKind::InterruptedTransfer;
    }
    let lower = raw.to_ascii_lowercase();

    // Check storage/mount/capacity failures first so disk errors on a full,
    // read-only, or removed SD card never look like transient retryable errors.
    const OTHER_STORAGE_FATAL: &[&str] = &[
        "staging or destination changed", "download staging or destination changed",
        "original game folder is unavailable", "game folder is unavailable",
        "target directory is unsafe or redirected", "unsafe or redirected", "library folder is unsafe",
        "cannot identify the selected storage device", "cannot identify mounted volume",
        "cannot determine available space", "required space is too large",
        "size overflow", "confirm the installation location",
    ];
    let cause = local_cause(&lower);
    if StorageRecovery::detail(&lower).is_some()
        || storage_causes(&lower).any(|cause| matches_reason(cause, OTHER_STORAGE_FATAL))
        || cause == "bad data: download staging or destination changed"
    {
        return FailureKind::StorageFatal;
    }

    const TRANSIENT_DISK: &[&str] = &[
        "a download is in progress",
        "download busy",
        "resource busy",
        "device or resource busy",
        "ebusy",
        "text file busy",
        "etxtbsy",
        "would block",
        "ewouldblock",
        "eagain",
        "operation interrupted",
        "interrupted system call",
        "eintr",
        "sharing violation",
    ];
    if cause == "interrupted" || matches_reason(cause, TRANSIENT_DISK) {
        return FailureKind::TransientDisk;
    }

    if explicit_network_failure(&lower) {
        return FailureKind::TransientNetwork;
    }
    // Preserve the existing generic local-busy fallback, but don't mistake
    // an explicit Steam/HTTP service-unavailable response for storage busy.
    if matches_reason(cause, &["temporarily unavailable", "resource temporarily unavailable"]) {
        return FailureKind::TransientDisk;
    }

    FailureKind::Other
}

fn backoff_seconds(kind: FailureKind, attempt: u32) -> Option<u64> {
    if attempt == 0 {
        return None;
    }
    let base = match kind {
        FailureKind::TransientNetwork => 2u64,
        FailureKind::TransientDisk => 3u64,
        FailureKind::Cancelled | FailureKind::StorageFatal | FailureKind::InterruptedTransfer
        | FailureKind::Other => return None,
    };
    let shift = attempt.saturating_sub(1).min(5);
    Some(base.saturating_mul(1u64 << shift).min(MAX_BACKOFF_SECS))
}

fn transient_notice(kind: FailureKind) -> Option<&'static str> {
    match kind {
        FailureKind::TransientNetwork => Some(t!("Temporary network error. You can retry shortly.")),
        FailureKind::TransientDisk => Some(t!("Storage was temporarily busy. You can retry shortly.")),
        FailureKind::Cancelled | FailureKind::StorageFatal | FailureKind::InterruptedTransfer | FailureKind::Other => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RetryTracker {
    owner: model::SteamId,
    attempts: u32,
    last_kind: Option<FailureKind>,
    cooldown_until: Option<f64>,
    in_failure: bool,
}

impl RetryTracker {
    fn reset(&mut self, owner: model::SteamId) {
        *self = Self {
            owner,
            ..Self::default()
        };
    }

    fn observe(
        &mut self,
        owner: model::SteamId,
        lifecycle: TransferLifecycle,
        failure: Option<FailureKind>,
        now: f64,
    ) {
        if self.owner != owner {
            self.reset(owner);
        }
        match lifecycle {
            TransferLifecycle::Idle
            | TransferLifecycle::Completed
            | TransferLifecycle::Cancelled => {
                self.reset(owner);
            }
            TransferLifecycle::Queued
            | TransferLifecycle::Active
            | TransferLifecycle::Paused
            | TransferLifecycle::Finishing => {
                self.cooldown_until = None;
                self.in_failure = false;
            }
            TransferLifecycle::Failed => {
                if !self.in_failure || self.last_kind != failure {
                    self.in_failure = true;
                    match failure {
                        Some(kind @ (FailureKind::TransientNetwork | FailureKind::TransientDisk)) => {
                            if self.last_kind == Some(kind) {
                                self.attempts = self.attempts.saturating_add(1);
                            } else {
                                self.attempts = 1;
                                self.last_kind = Some(kind);
                            }
                            self.cooldown_until = backoff_seconds(kind, self.attempts)
                                .filter(|_| now.is_finite())
                                .map(|secs| now + secs as f64);
                        }
                        other => {
                            self.attempts = 0;
                            self.last_kind = other;
                            self.cooldown_until = None;
                        }
                    }
                }
            }
        }
    }

    fn remaining_cooldown(&self, now: f64) -> u64 {
        let Some(until) = self.cooldown_until else {
            return 0;
        };
        if !now.is_finite() || !until.is_finite() || now >= until {
            0
        } else {
            (until - now).ceil() as u64
        }
    }
}

// One retained tracker per owner/epoch/app, not one per path: moving A
// -> B -> A must not resurrect A's retired retry cooldown.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RetryScope<V> {
    selected: Option<PathBuf>,
    target: Option<PathBuf>,
    volume: Option<V>,
    language: String,
    branch: String,
}

#[derive(Clone, Debug)]
struct ScopedRetryTracker<V> {
    scope: RetryScope<V>,
    frame: u64,
    revision: u64,
    tracker: RetryTracker,
}

impl<V: Eq> ScopedRetryTracker<V> {
    fn sample(previous: Option<Self>, scope: RetryScope<V>, frame: u64, revision: u64,
        owner: model::SteamId, lifecycle: TransferLifecycle, failure: Option<FailureKind>, now: f64) -> Self {
        let settings_changed = previous.as_ref().is_some_and(|old| old.tracker.owner == owner
            && old.scope.selected == scope.selected && old.scope.target == scope.target
            && old.scope.volume == scope.volume
            && (old.scope.language != scope.language || old.scope.branch != scope.branch));
        let mut tracker = previous.filter(|old| old.scope == scope && frame >= old.frame
            && (frame <= old.frame.saturating_add(1) || revision == old.revision))
            .map_or_else(RetryTracker::default, |old| old.tracker);
        if settings_changed && lifecycle == TransferLifecycle::Failed {
            // The visible failure is the old request, not a new failure of
            // the newly selected language/branch. Wait for a new lifecycle.
            tracker = RetryTracker { owner, in_failure: true, last_kind: failure, ..Default::default() };
        } else {
            tracker.observe(owner, lifecycle, failure, now);
        }
        Self { scope, frame, revision, tracker }
    }
}

#[cfg(test)]
#[test]
fn w52_retry_tracker_target_mount_and_unobserved_job_do_not_reuse_old_cooldown() {
    let scope = |name: &str, volume| RetryScope {
        selected: None, target: Some(PathBuf::from(name)), volume: Some(volume),
        language: String::new(), branch: String::new(),
    };
    let step = |previous, name, volume, frame, revision, lifecycle, now|
        ScopedRetryTracker::sample(previous, scope(name, volume), frame, revision, 1,
            lifecycle, Some(FailureKind::TransientNetwork), now);
    let a = step(None, "fixture-a", 1, 1, 1, TransferLifecycle::Failed, 0.0);
    let b = step(Some(a), "fixture-a", 1, 2, 2, TransferLifecycle::Active, 1.0);
    let a = step(Some(b), "fixture-a", 1, 3, 3, TransferLifecycle::Failed, 2.0);
    assert_eq!(a.tracker.attempts, 2);
    let b = step(Some(a), "fixture-b", 1, 4, 4, TransferLifecycle::Failed, 3.0);
    assert_eq!(b.tracker.attempts, 1);
    let a = step(Some(b), "fixture-a", 1, 5, 5, TransferLifecycle::Failed, 4.0);
    assert_eq!(a.tracker.attempts, 1);
    let active = step(Some(a), "fixture-a", 1, 6, 6, TransferLifecycle::Active, 5.0);
    let failed = step(Some(active), "fixture-a", 1, 7, 7, TransferLifecycle::Failed, 6.0);
    assert_eq!(failed.tracker.attempts, 2);
    let replaced = step(Some(failed), "fixture-a", 2, 8, 8, TransferLifecycle::Failed, 7.0);
    assert_eq!(replaced.tracker.attempts, 1);
    let same = step(Some(replaced), "fixture-a", 2, 20, 8, TransferLifecycle::Failed, 8.0);
    assert_eq!(same.tracker.attempts, 1);
    assert_eq!(same.tracker.cooldown_until, Some(7.0 + backoff_seconds(FailureKind::TransientNetwork, 1).unwrap() as f64));
    let unseen = step(Some(same), "fixture-a", 2, 24, 10, TransferLifecycle::Failed, 9.0);
    assert_eq!(unseen.tracker.attempts, 1);
    assert_eq!(unseen.tracker.cooldown_until, Some(9.0 + backoff_seconds(FailureKind::TransientNetwork, 1).unwrap() as f64));
}

fn reviewed_retry_choice(choice: Choice, requires_language_review: bool) -> Choice {
    if choice == Choice::Update && requires_language_review {
        Choice::ReviewLanguage
    } else {
        choice
    }
}

#[test]
fn w53_retry_parameter_change_discards_old_failure_cooldown_and_keeps_review() {
    let scope = |language: &str, branch: &str| RetryScope {
        selected: Some(PathBuf::from("copy")), target: Some(PathBuf::from("copy")),
        volume: Some(1), language: language.into(), branch: branch.into(),
    };
    let step = |prior, language, branch, frame, lifecycle| {
        ScopedRetryTracker::sample(prior, scope(language, branch), frame, 1, 7, lifecycle,
            Some(FailureKind::TransientNetwork), frame as f64)
    };
    let old = step(None, "japanese", "public", 1, TransferLifecycle::Failed);
    assert_eq!(old.tracker.remaining_cooldown(1.0), 2);
    let language = step(Some(old), "french", "public", 2, TransferLifecycle::Failed);
    assert_eq!(language.tracker.remaining_cooldown(2.0), 0);
    let branch = step(Some(language), "french", "beta", 3, TransferLifecycle::Failed);
    assert_eq!(branch.tracker.remaining_cooldown(3.0), 0);
    let active = step(Some(branch), "french", "beta", 4, TransferLifecycle::Active);
    let new = step(Some(active), "french", "beta", 5, TransferLifecycle::Failed);
    assert_eq!(new.tracker.remaining_cooldown(5.0), 2);
    assert_eq!(reviewed_retry_choice(Choice::Update, true), Choice::ReviewLanguage);
    assert_eq!(reviewed_retry_choice(Choice::Update, false), Choice::Update);
    assert_eq!(reviewed_retry_choice(Choice::CheckLocation, true), Choice::CheckLocation);
}

fn offline_retry(online: bool, failed: bool, unhealthy: bool) -> bool {
    !online && (failed || unhealthy)
}

fn focus_downloads_after_retry(bp: &mut BigPicture, ui: &Ui, focus_key: Id, downloads_key: Id) {
    let previous = ui.ctx().data(|data| data.get_temp::<Id>(focus_key));
    if previous.is_some() && bp.focus.current == previous && bp.focus.exists(downloads_key)
        && ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
    {
        // This already presented row only navigates. Do not pass the retired
        // Retry press through to it or to another actionable row.
        if bp.preferred == previous {
            bp.preferred = Some(downloads_key);
        }
        bp.focus.take_press();
        bp.focus.redirect_direction(downloads_key);
        ui.ctx().request_repaint();
    }
}

fn retire_retry_focus(bp: &mut BigPicture, ui: &Ui, focus_key: Id) -> bool {
    let previous = ui.ctx().data(|data| data.get_temp::<Id>(focus_key));
    if previous.is_some() && bp.focus.current == previous
        && ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
    {
        if bp.preferred == previous {
            bp.preferred = None;
        }
        bp.focus.current = None;
        bp.focus.take_press();
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
        true
    } else {
        false
    }
}

// A lost SD card is not proof that this was a new install. In particular,
// the first available library may now be the internal drive.
fn missing_library(path: Option<&std::path::Path>, libraries: &[std::path::PathBuf]) -> bool {
    let Some(path) = path else { return false };
    path.file_name().is_none()
        || !libraries.iter().any(|lib| path.parent().is_some_and(|dir| dir == lib.join("steamapps/common")))
}

// An unreadable manifest may hide the original installation even when its
// library is still mounted. A failed scan is not evidence of an empty slot.
fn checked_choice(
    choice: Choice,
    destination: Option<&std::path::Path>,
    libraries: &[std::path::PathBuf],
    incomplete: &[std::path::PathBuf],
) -> Choice {
    if missing_library(destination, libraries) {
        return Choice::CheckLocation;
    }
    if choice == Choice::InstallOptions && incomplete.iter().any(|lib| {
        destination.is_none_or(|dest| dest.parent().is_some_and(|p| p == lib.join("steamapps/common")))
    }) {
        return Choice::CheckLocation;
    }
    choice
}

fn route_choice(
    choice: Choice,
    destination: Option<&std::path::Path>,
    libraries: &[std::path::PathBuf],
    incomplete: &[std::path::PathBuf],
    failure: Option<FailureKind>,
) -> Choice {
    if failure == Some(FailureKind::StorageFatal) {
        return Choice::CheckLocation;
    }
    checked_choice(choice, destination, libraries, incomplete)
}

fn retry_on_selected_copy(selected: Option<&Path>, status: &DownloadStatus) -> bool {
    selected.is_none_or(|selected| status.install_dir.as_deref().is_none_or(|target| target == selected))
}

fn settled_failure(
    download: Option<&DownloadStatus>, queued: bool, worker: bool,
) -> Option<&DownloadStatus> {
    if queued || worker {
        return None;
    }
    download.filter(|d| d.phase == DownloadPhase::Failed && !is_cancelled_error(d.error.as_deref()))
}

/// A real capacity failure may offer an explicitly new first-install review.
/// It is never a retarget of an installed, held, missing or unverified copy.
fn capacity_review_library<'a>(destination: Option<&Path>, libraries: &'a [PathBuf]) -> Option<&'a Path> {
    let destination = destination?;
    destination.file_name()?;
    let parent = destination.parent()?;
    let mut candidates = libraries.iter().filter(|root| root.join("steamapps/common") == parent);
    let root = candidates.next()?;
    candidates.next().is_none().then_some(root.as_path())
}

fn can_reselect_after_capacity(
    reason: Option<StorageRecovery>, has_copy_or_slot: bool, destination: Option<&Path>,
    libraries: &[PathBuf], incomplete: &[PathBuf], original_volume_verified: bool,
) -> bool {
    reason == Some(StorageRecovery::Capacity) && !has_copy_or_slot && incomplete.is_empty()
        && original_volume_verified && capacity_review_library(destination, libraries).is_some()
}

// A previous failure with an exact destination may not open a new install
// review if its discovery root disappeared or now denotes a different volume.
fn install_retry_target_is_current<V: Eq>(
    old_target: Option<&Path>, libraries: &[PathBuf], expected: Option<&V>,
    live: impl FnOnce(&Path) -> Option<V>,
) -> bool {
    old_target.is_none_or(|target| expected.is_some_and(|expected|
        capacity_review_library(Some(target), libraries).and_then(live).as_ref() == Some(expected)))
}

fn retry_row_id(
    scope: (model::SteamId, u64, u64, u64, AppId), choice: Choice,
    old_target: Option<&Path>, displayed_target: Option<&Path>,
) -> Id {
    Id::unique(("manage-reselect", scope, choice, old_target, displayed_target))
}

#[derive(Clone)]
struct RetryInput<V> {
    row: Id,
    rect: Rect,
    volume: V,
    frame: u64,
    first: u64,
}

fn retry_dispatch_available(last_queued: Option<Id>, receipt: Id) -> bool {
    last_queued != Some(receipt)
}

fn retry_input_first<V: PartialEq>(
    previous: Option<&RetryInput<V>>, row: Id, rect: Rect, volume: &V, frame: u64,
) -> u64 {
    previous.filter(|prior| prior.row == row && prior.rect == rect && &prior.volume == volume
        && (prior.frame..=prior.frame.saturating_add(1)).contains(&frame))
        .map_or(frame, |prior| prior.first)
}

fn choose(
    id: AppId,
    games: &[InstalledGame],
    failed: Option<Option<&std::path::Path>>,
    reviewed: bool,
    blocked: bool,
) -> Option<Choice> {
    if blocked || (failed.is_none() && !reviewed) {
        return None;
    }
    let mut rows = games.iter().filter(|g| g.app_id == id);
    let Some(g) = rows.next() else {
        return failed.map(|_| Choice::InstallOptions);
    };
    if rows.next().is_some()
        || !matches!(
            g.state,
            InstallState::Installed | InstallState::UpdateRequired
        )
        || !g.library.is_absolute()
        || g.install_dir.file_name().is_none()
        || g.install_dir.parent().is_none_or(|p| p != g.library.join("steamapps/common"))
        || g.install_dir
            .to_str()
            .is_none_or(|p| p.chars().any(char::is_control))
        || failed.is_some_and(|old| old != Some(g.install_dir.as_path()))
    {
        return Some(Choice::CheckLocation);
    }
    Some(Choice::Update)
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    reviewed: bool,
    busy: bool,
    y: &mut f32,
    width: f32,
) -> bool {
    let settings = with_library(f.app, f.actions, |lib, _| {
        let snap = lib.game_manage_snapshot(id);
        (snap.language, snap.branch)
    });
    let busy = busy || settings.as_ref().is_none_or(|(language, _)| {
        super::super::game_language::active_language_hold(f, id, language, None, bp.installation(f.app, id)).is_some()
    });
    let storage_busy = busy || super::progress::worker_active(&f.app.state, id)
        || f.app.state.playing == Some(id) || f.app.state.launching == Some(id);
    if super::move_ui::missing_source_before_actions(bp, ui, f, id, storage_busy, y, width) {
        return true;
    }
    let st = &f.app.state;
    // Use the same identity check as progress::show. A stale receipt for
    // another app must not publish Retry under the selected game's key.
    let download = st.downloads.get(&id).filter(|status| status.app_id == id);
    let queued = st.download_queue.contains(&id);
    let held = st.download_held(id);
    let transfer_worker = crate::builtin::downloads::held_ui::worker_active(st, id);
    let worker = super::progress::worker_active(st, id);
    let path = bp.installation(f.app, id);
    let observed = current_download(download, queued, held, transfer_worker);
    // Failed updates on another copy may be inspected in Downloads. They do
    // not advertise Retry, a cooldown, or success on the selected copy.
    let observed = observed.filter(|d| retry_on_selected_copy(path.map(|game| game.install_dir.as_path()), d));
    let lifecycle = lifecycle_from_status(observed, queued || held, transfer_worker);
    let failed = settled_failure(observed, queued || held, worker);
    let failure_kind = failed.map(|d| classify_failure(d.error.as_deref()));
    let requires_language_review = super::super::game_language::retry_requires_language_review(f, id, path, failed);

    let volume = path.and_then(|game| local::odin_storage::scanned_library(&game.library).ok());
    let selected = path.map(|game| game.install_dir.clone());
    let target = observed.and_then(|status| status.install_dir.clone()).or_else(|| selected.clone());
    // A fresh-install error also owns an exact target; use only its matching
    // discovery root, never infer a different mounted volume or probe live.
    let target_volume = volume.clone().or_else(|| {
        let library = capacity_review_library(target.as_deref(), &f.app.local.libraries)?;
        local::odin_storage::scanned_library(library).ok()
    });
    let input_volume = target_volume.clone();
    let settings = settings.unwrap_or_default();
    let scope = RetryScope { selected, target, volume: target_volume,
        language: settings.0.clone(), branch: settings.1.clone(),
    };
    let tracker_key = Id::unique((
        "bp-manage-retry-tracker", st.steam_id, st.launch_epoch, id,
    ));
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let revision = st.download_consent_revision();
    let primary_tracker_sample = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let tracker = ctx.data_mut(|data| {
        type Scoped = ScopedRetryTracker<local::odin_storage::LibraryId>;
        let state = Scoped::sample(data.get_temp::<Scoped>(tracker_key), scope, frame, revision,
            st.steam_id, lifecycle, failure_kind, f.now);
        let tracker = state.tracker;
        if primary_tracker_sample {
            data.insert_temp(tracker_key, state);
        }
        tracker
    });

    let focus_key = Id::unique(("bp-manage-retry-row", st.steam_id, st.launch_epoch, id, bp.page_focus_epoch));
    let input_key = focus_key.with(("readback", ctx.viewport_id()));
    // Once locally queued, do not resubmit an unchanged failed receipt even
    // after a frame debounce, a return to Manage or a change to row geometry.
    // Only evidence of this same game's work (not an unrelated revision), or
    // a different visible failure, can offer another dispatch.
    let stamp_key = Id::unique(("bp-manage-retry-queued", st.steam_id, st.launch_epoch, id));
    let receipt = failed.map(|status| Id::unique(("bp-manage-retry-failure",
        status.app_id, status.install_dir.as_deref(), status.error.as_deref())));
    if primary_tracker_sample && matches!(lifecycle,
        TransferLifecycle::Active | TransferLifecycle::Paused | TransferLifecycle::Finishing)
    {
        ctx.data_mut(|data| data.remove::<Id>(stamp_key));
    }
    let local_worker = worker && !transfer_worker;
    if local_worker {
        retire_retry_focus(bp, ui, focus_key);
    }
    if lifecycle == TransferLifecycle::Cancelled {
        // A late Failed report must repaint a new Retry input observation.
        if primary_tracker_sample {
            ctx.data_mut(|data| data.remove::<RetryInput<Option<local::odin_storage::LibraryId>>>(input_key));
        }
        if !local_worker {
            focus_downloads_after_retry(bp, ui, focus_key, downloads_recovery_id(st.steam_id, st.launch_epoch, id));
        }
        return false;
    }
    let interrupted = lifecycle == TransferLifecycle::Failed && observed.is_some_and(|status|
        classify_failure(status.error.as_deref()) == FailureKind::InterruptedTransfer);
    if !local_worker && (!st.online() || queued || held || transfer_worker || interrupted) {
        focus_downloads_after_retry(bp, ui, focus_key, downloads_recovery_id(st.steam_id, st.launch_epoch, id));
    }
    if interrupted {
        // The progress section already presents the interrupted notice and
        // a navigation-only Open Downloads action; do not advertise Retry.
        return false;
    }

    let (c_text, c_away) = if f.is_steam_skin() {
        (
            crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS,
            crate::bigpicture::steam_skin::SpPalette::AMBER,
        )
    } else {
        (f.t.text, f.t.away)
    };
    let title_active = st.playing == Some(id) || st.launching == Some(id);
    let soundtrack = is_soundtrack_app(st, &f.app.local, id);
    let busy = busy || title_active || soundtrack || f.app.exiting || f.app.demo || worker || queued;
    let old_target = failed.and_then(|d| d.install_dir.as_deref());
    let storage_reason = failed.and_then(|d| d.error.as_deref())
        .and_then(|s| StorageRecovery::detail(&s.to_ascii_lowercase()));
    let has_copy_or_slot = bp.slot.active(id) || f.app.local.installations.iter().any(|g| g.app_id == id)
        || f.app.local.games.iter().any(|g| g.app_id == id);
    let fresh_capacity_review = st.online() && can_reselect_after_capacity(
        storage_reason, has_copy_or_slot, old_target, &f.app.local.libraries,
        &f.app.local.incomplete_scans, input_volume.is_some(),
    );
    // Inspecting a local disk does not require network connectivity. A known
    // fatal storage error must not be masked by an offline/network retry hint.
    if failure_kind == Some(FailureKind::StorageFatal) && !fresh_capacity_review && !busy
        && !st.download_held(id) && !st.restoring.as_ref().is_some_and(|r| r.app_id == id)
        && st.phase == client::state::Phase::LoggedIn && st.steam_id != 0
    {
        let reason = storage_reason.unwrap_or(StorageRecovery::Check);
        *y = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), reason.hint(),
            w::font(18.0 * f.s), c_away, width, usize::MAX).bottom() + 10.0 * f.s;

        focus_storage_recovery(bp, ui, f, id, focus_key);
        return super::progress::storage_row(bp, ui, f, id, y, width);
    }
    if !busy && !held && st.phase == client::state::Phase::LoggedIn && st.steam_id != 0
        && offline_retry(st.online(), failed.is_some(), reviewed)
    {
        *y = paint::wrapped(
            ui.painter(),
            pos2(f.view.left() + f.pad, *y),
            t!("Go online to retry the download."),
            w::font(18.0 * f.s),
            c_away,
            width,
            usize::MAX,
        ).bottom() + 10.0 * f.s;
        return false;
    }
    let blocked = busy
        || st.download_held(id)
        || st.restoring.as_ref().is_some_and(|r| r.app_id == id)
        || !st.online()
        || st.phase != client::state::Phase::LoggedIn
        || st.steam_id == 0
        || st
            .apps
            .as_ref()
            .and_then(|a| a.get(&id))
            .is_none_or(|a| a.is_dlc());
    let rows = if bp.slot.active(id) {
        path.map_or(&[][..], std::slice::from_ref)
    } else {
        &f.app.local.games[..]
    };
    let Some(action) = choose(
        id,
        rows,
        failed.map(|d| d.install_dir.as_deref()),
        reviewed,
        blocked,
    ) else {
        return false;
    };
    let s = f.s;
    let left = f.view.left() + f.pad;
    // A verification failure may have no download record. Still check
    // the selected installation, and never convert a lost slot into Install.
    let action = if (bp.slot.active(id) && path.is_none())
        || (action == Choice::InstallOptions && has_copy_or_slot)
    {
        Choice::CheckLocation
    } else {
        route_choice(
            action,
            failed.map_or_else(|| path.map(|g| g.install_dir.as_path()), |d| d.install_dir.as_deref()),
            &f.app.local.libraries,
            &f.app.local.incomplete_scans,
            if fresh_capacity_review && action == Choice::InstallOptions { None } else { failure_kind },
        )
    };
    // A path is not a mount identity. Updates and install reviews with an
    // old destination require the exact scanned volume before taking input.
    let action = if (action == Choice::Update && volume.is_none())
        || (action == Choice::InstallOptions && old_target.is_some() && input_volume.is_none())
    {
        Choice::CheckLocation
    } else {
        action
    };
    let action = reviewed_retry_choice(action, requires_language_review);
    let label = match action {
        Choice::ReviewLanguage => t!("Game language"),
        Choice::InstallOptions => t!("Choose installation options again"),
        Choice::CheckLocation => {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                t!("Check the library and installation folder before trying again."),
                w::font(18.0 * s),
                c_away,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
            focus_storage_recovery(bp, ui, f, id, focus_key);
            return super::progress::storage_row(bp, ui, f, id, y, width);
        }
        Choice::Update => {
            let Some(g) = path else { return false };
            let text = g.install_dir.display().to_string();
            let galley = super::progress::transfer_status_galley(ui.painter(), &text, w::font(18.0 * s), width);
            *y = paint::line_galley(ui.painter(), pos2(left, *y), egui::Align2::LEFT_TOP,
                &text, galley, c_text).bottom() + 10.0 * s;
            t!("Update this installation with current settings")
        }
    };
    if fresh_capacity_review && action == Choice::InstallOptions {
        *y = paint::wrapped(ui.painter(), pos2(left, *y), StorageRecovery::Capacity.hint(),
            w::font(18.0 * s), c_away, width, usize::MAX).bottom() + 10.0 * s;
    }
    if let Some(hint) = failure_kind.and_then(transient_notice) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            hint,
            w::font(18.0 * s),
            c_away,
            width,
            usize::MAX,
        )
        .bottom()
            + 10.0 * s;
    }
    let cooldown = if action == Choice::ReviewLanguage { 0 } else { tracker.remaining_cooldown(f.now) };
    if cooldown > 0 {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    let already_queued = action == Choice::Update && receipt.is_some_and(|receipt|
        !retry_dispatch_available(ctx.data(|data| data.get_temp::<Id>(stamp_key)), receipt));
    let row_status = if action == Choice::ReviewLanguage {
        t!("Download failed").to_owned()
    } else if already_queued {
        t!("Review the pending task in Downloads first.").to_owned()
    } else if cooldown > 0 {
        t!("Retry available in {s} s", s = cooldown)
    } else {
        String::new()
    };
    let row_h = (58.0 * s).max(44.0);
    let rect = Rect::from_min_size(pos2(left, *y), vec2(width, row_h));
    let row = retry_row_id(
        (st.steam_id, st.launch_epoch, bp.page_focus_epoch, st.download_consent_revision(), id),
        action, old_target, path.map(|g| g.install_dir.as_path()),
    ).with((&settings, failed.map(|status| status.error.as_deref())));
    let frame = ctx.cumulative_frame_nr();
    let visible = rect.is_positive() && ui.clip_rect().intersect(f.view).contains_rect(rect);
    let primary = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let (key, shown, prior_focus) = ctx.data_mut(|data| {
        type Readback = RetryInput<Option<local::odin_storage::LibraryId>>;
        let previous = data.get_temp::<Readback>(input_key);
        let first = retry_input_first(previous.as_ref(), row, rect, &input_volume, frame);
        // A held pointer/touch release cannot migrate across a new ID after
        // a frame gap, storage replacement or geometry change.
        let key = row.with(first);
        let prior_focus = data.get_temp::<Id>(focus_key);
        if primary && visible {
            data.insert_temp(input_key, RetryInput { row, rect, volume: input_volume.clone(), frame, first });
            data.insert_temp(focus_key, key);
        } else if primary {
            data.remove::<Readback>(input_key);
        }
        (key, frame > first, prior_focus)
    });
    if primary && ui.is_enabled() && prior_focus.is_some_and(|prior|
        prior != key && bp.focus.current == Some(prior))
        && super::super::handoff::focused(ctx) && bp.page() == Page::GameManage(id)
        && !bp.launch_dialog && !bp.manage.confirm_uninstall && bp.menu.is_none()
        && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
    {
        // Preserve controller focus when the old retry row is retired, but
        // never replay its old A/touch on the replacement target or rectangle.
        bp.preferred = Some(key);
        bp.focus.redirect_direction(key);
        bp.focus.take_press();
        bp.focus.pause_frame();
        if !visible {
            // Remember the focus destination even before it is visible. Its
            // separate input stamp remains absent until a whole painted row.
            ctx.data_mut(|data| data.insert_temp(focus_key, key));
            ui.scroll_to_rect(rect, None);
        }
        ctx.request_repaint();
    }
    let hit = super::steam_or_aurora_row(
        bp,
        ui,
        f,
        key,
        rect,
        icons::DOWNLOAD,
        label,
        &row_status,
        false,
        false,
    );
    *y += row_h + (8.0 * s).max(6.0);
    if !hit.activated
        || !ui.is_enabled()
        || !primary || !visible || !shown
        || bp.focus.moved
        || bp.page() != Page::GameManage(id)
        || !super::super::handoff::focused(ui.ctx())
        || bp.launch_dialog
        || bp.menu.is_some()
        || bp.quick_access.is_some()
    {
        return false;
    }
    if cooldown > 0 {
        f.actions.push(extensions::Action::Toast(t!("Retry available in {s} s", s = cooldown)));
        return false;
    }
    bp.focus.pause_frame();
    match action {
        Choice::ReviewLanguage => {
            bp.open(Page::GameLanguage(id), f.now);
            true
        }
        Choice::Update => {
            // The signal may settle between paint and input routing. Any
            // exact frozen-language failure goes back through a new review.
            if super::super::game_language::retry_requires_language_review(f, id, path, failed) {
                bp.open(Page::GameLanguage(id), f.now);
                return true;
            }
            let Some(game) = path else { return false };
            // Match the detail page's last live check before queuing an update.
            if volume.as_ref().is_none_or(|expected|
                local::odin_storage::scanned_library(&game.library).as_ref() != Ok(expected)
            ) || !bp.slot.valid_now(f.app, id) {
                bp.slot.retire();
                f.actions.push(extensions::Action::Toast(t!("Install folder unavailable").into()));
                ui.ctx().request_repaint();
                return true;
            }
            let library = game.library.clone();
            if receipt.is_some_and(|receipt| !retry_dispatch_available(
                ctx.data(|data| data.get_temp::<Id>(stamp_key)), receipt))
            {
                return false;
            }
            // Queued is a local dispatch, not engine acceptance. Rejected
            // input does not spend this choice. Keep failure/focus until
            // there is new evidence rather than replaying the old request.
            let queued = with_library(f.app, f.actions, |lib, cx| {
                lib.try_queue_update_copy(cx, id, library)
            });
            if matches!(queued, Some(crate::builtin::library::CopyUpdateOutcome::Queued { .. }))
                && let Some(receipt) = receipt
            {
                ctx.data_mut(|data| data.insert_temp(stamp_key, receipt));
            }
            false
        }
        Choice::InstallOptions => {
            if !install_retry_target_is_current(
                old_target, &f.app.local.libraries, input_volume.as_ref(),
                |library| local::odin_storage::scanned_library(library).ok(),
            )
            {
                f.actions.push(extensions::Action::Toast(t!("Install folder unavailable").into()));
                ui.ctx().request_repaint();
                return true;
            }
            bp.install = None;
            bp.open(Page::Install(id), f.now);
            true
        }
        Choice::CheckLocation => false, // the navigation-only branch above already returned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> InstalledGame {
        let library = std::path::PathBuf::from(if cfg!(windows) {
            "D:/sample"
        } else {
            "/sample"
        });
        InstalledGame {
            app_id: 17,
            install_dir: library.join("steamapps/common/item"),
            library,
            name: String::new(),
            size_on_disk: 20,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }
    #[test]
    fn failed_scan_does_not_offer_a_fresh_install_on_another_drive() {
        let old = sample();
        let internal = old.library.with_file_name("internal");
        let libraries = [internal.clone(), old.library.clone()];
        let dest = Some(old.install_dir.as_path());
        let route = |rows: &[InstalledGame], incomplete: &[std::path::PathBuf]| {
            let action = choose(17, rows, Some(dest), false, false).unwrap();
            checked_choice(action, dest, &libraries, incomplete)
        };
        let partial = std::slice::from_ref(&old.library);
        assert_eq!(route(&[], partial), Choice::CheckLocation);
        assert_eq!(route(&[], &[internal]), Choice::InstallOptions);
        assert_eq!(route(&[], &[]), Choice::InstallOptions);
        // A different corrupt manifest does not invalidate a known row.
        assert_eq!(route(&[sample()], partial), Choice::Update);
        let mut replacement = sample();
        replacement.library = libraries[0].clone();
        replacement.install_dir = replacement.library.join("steamapps/common/item");
        assert_eq!(route(&[replacement], &[]), Choice::CheckLocation);
    }

    #[test]
    fn retry_refuses_an_unknown_destination_during_a_partial_scan() {
        let mut game = sample();
        let libs = std::slice::from_ref(&game.library);
        assert_eq!(checked_choice(Choice::InstallOptions, None, libs, libs), Choice::CheckLocation);
        assert_eq!(checked_choice(Choice::InstallOptions, None, libs, &[]), Choice::InstallOptions);
        let action = choose(17, std::slice::from_ref(&game), None, true, false).unwrap();
        assert_eq!(checked_choice(action, Some(&game.install_dir), &[], &[]), Choice::CheckLocation);
        game.install_dir = game.library.ancestors().last().unwrap().to_owned();
        assert_eq!(choose(17, &[game], None, true, false), Some(Choice::CheckLocation));
    }

    #[test]
    fn w37_retry_uses_only_a_settled_non_cancelled_failure() {
        let mut old = DownloadStatus {
            phase: DownloadPhase::Failed,
            error: Some("Insufficient space: need 1024 bytes, 1023 available".into()),
            ..Default::default()
        };
        assert!(settled_failure(Some(&old), false, false).is_some());
        assert!(settled_failure(Some(&old), true, false).is_none());
        assert!(settled_failure(Some(&old), false, true).is_none());
        old.error = Some("Download canceled.".into());
        assert!(settled_failure(Some(&old), false, false).is_none());
        old.phase = DownloadPhase::Done;
        assert!(settled_failure(Some(&old), false, false).is_none());
    }

    #[test]
    fn w37_only_capacity_can_open_a_new_first_install_review() {
        let old = sample();
        let dirs = [old.library.clone()];
        let target = Some(old.install_dir.as_path());
        let capacity = StorageRecovery::detail("insufficient space: need 20 bytes, 19 available");
        assert!(can_reselect_after_capacity(capacity, false, target, &dirs, &[], true));
        assert!(!can_reselect_after_capacity(capacity, true, target, &dirs, &[], true));
        assert!(!can_reselect_after_capacity(capacity, false, target, &[], &[], true));
        assert!(!can_reselect_after_capacity(capacity, false, target, &dirs, &dirs, true));
        assert!(!can_reselect_after_capacity(Some(StorageRecovery::Mount), false, target, &dirs, &[], true));
        assert!(!can_reselect_after_capacity(capacity, false, None, &dirs, &[], true));
        assert!(!can_reselect_after_capacity(capacity, false, target, &dirs, &[], false));
        let duplicate = [old.library.clone(), old.library.clone()];
        assert!(!can_reselect_after_capacity(capacity, false, target, &duplicate, &[], true));
        assert_eq!(StorageRecovery::detail("no space: library is offline"), Some(StorageRecovery::Mount));
    }


    #[test]
    fn m52b_failed_copy_recovery_sequence_keeps_mount_title_and_new_job_separate() {
        let mut a = sample();
        a.name = "Same title".into();
        let mut b = a.clone();
        b.app_id = 18;
        b.library = a.library.with_file_name("replacement");
        b.install_dir = b.library.join("steamapps/common/item");
        let roots = [a.library.clone(), b.library.clone()];
        let reason = "HTTP 503 Service Unavailable";
        let old = DownloadStatus {
            app_id: a.app_id, phase: DownloadPhase::Failed,
            install_dir: Some(a.install_dir.clone()), error: Some(reason.into()),
            ..Default::default()
        };
        let route = |game: &InstalledGame, status: &DownloadStatus, libs: &[PathBuf]| {
            let observed = current_download(Some(status), false, false, false)
                .filter(|d| d.app_id == game.app_id)
                .filter(|d| retry_on_selected_copy(Some(&game.install_dir), d));
            let failed = settled_failure(observed, false, false)?;
            let choice = choose(game.app_id, std::slice::from_ref(game),
                Some(failed.install_dir.as_deref()), false, false)?;
            Some(route_choice(choice, failed.install_dir.as_deref(), libs, &[],
                Some(classify_failure(failed.error.as_deref()))))
        };
        assert_eq!(route(&a, &old, &roots), Some(Choice::Update));
        assert_eq!(route(&b, &old, &roots), None, "same title cannot borrow A's failure");
        let replacement = InstalledGame { app_id: a.app_id, ..b.clone() };
        assert_eq!(route(&replacement, &old, &roots), None, "another installed copy");
        assert_eq!(route(&a, &old, &roots[1..]), Some(Choice::CheckLocation));
        assert!(!install_retry_target_is_current(Some(&a.install_dir), &roots, Some(&1), |_| Some(2)));
        assert!(!install_retry_target_is_current(Some(&a.install_dir), &roots[1..], Some(&1), |_| Some(1)));

        let storage = DownloadStatus { error: Some("HTTP 503 Service Unavailable: selected library is unavailable".into()), ..old.clone() };
        assert_eq!(route(&a, &storage, &roots), Some(Choice::CheckLocation));
        assert_eq!(StorageRecovery::detail(&storage.error.as_deref().unwrap().to_ascii_lowercase()), Some(StorageRecovery::Mount));
        assert!(!StorageRecovery::Mount.hint().is_empty());
        assert_eq!(storage.error.as_deref(), Some("HTTP 503 Service Unavailable: selected library is unavailable"));

        let cancelled = DownloadStatus { error: Some("Download canceled.".into()), ..old.clone() };
        assert_eq!(route(&a, &cancelled, &roots), None);
        // A queued/restarted task must mask both the retired failure and its
        // later cancellation, even before its first worker-progress receipt.
        for stale in [&old, &cancelled] {
            for (queued, held, worker) in [(true,false,false),(true,false,true),(false,true,false),(false,false,true)] {
                let observed = current_download(Some(stale), queued, held, worker);
                assert!(observed.is_none(), "old terminal receipt cannot belong to successor");
                assert!(settled_failure(observed, queued || held, worker).is_none());
                assert!(matches!(lifecycle_from_status(observed, queued || held, worker),
                    TransferLifecycle::Queued | TransferLifecycle::Active));
            }
        }
        // Same error after real successor work, but storage is now busy:
        // one new exact failure can be dispatched, not the old one twice.
        let newer = DownloadStatus { error: Some("Device or resource busy".into()), ..old.clone() };
        let receipt = |d: &DownloadStatus| Id::unique(("bp-manage-retry-failure",
            d.app_id, d.install_dir.as_deref(), d.error.as_deref()));
        let stored = receipt(&old);
        assert!(retry_dispatch_available(None, stored));
        assert!(!retry_dispatch_available(Some(stored), receipt(&old)));
        assert!(retry_dispatch_available(Some(stored), receipt(&newer)));
        assert!(!retry_dispatch_available(Some(receipt(&newer)), receipt(&newer)));
        assert_eq!(route(&a, &newer, &roots), Some(Choice::Update));
        assert_eq!(reviewed_retry_choice(Choice::Update, true), Choice::ReviewLanguage);
        assert_eq!(newer.error.as_deref(), Some("Device or resource busy"));
        assert_eq!(classify_failure(newer.error.as_deref()), FailureKind::TransientDisk);
    }

    #[test]
    fn m52b_retry_reappearing_same_rectangle_requires_fresh_contact() {
        // Real egui input and real retry stamp. Model the production row's
        // adjacent whole-frame registration/activation gate; no service actor.
        for mode in 0..4 {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0));
            let rect = Rect::from_min_size(pos2(40.0, 80.0), vec2(280.0, 58.0));
            let at = rect.center();
            let base = sample();
            let target = base.install_dir.as_path();
            let other = base.install_dir.with_file_name("new-copy");
            let old_row = retry_row_id((7, 3, 5, 10, 17), Choice::Update, Some(target), Some(target));
            let new_row = match mode {
                0 => retry_row_id((7, 3, 5, 10, 18), Choice::Update, Some(target), Some(target)),
                1 => retry_row_id((7, 3, 5, 10, 17), Choice::Update, Some(&other), Some(&other)),
                2 => old_row, // same path, different mounted volume
                _ => old_row, // same original failure hidden while new work starts
            };
            let mut old: Option<RetryInput<u64>> = None;
            let mut frame = 0;
            let mut run = |row: Option<Id>, volume: u64, events: Vec<egui::Event>| {
                frame += 1;
                let mut fired = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame as f64 * 0.016), focused: true,
                    events, ..Default::default()
                }, |ui| {
                    if let Some(row) = row {
                        let first = retry_input_first(old.as_ref(), row, rect, &volume, frame);
                        let hit = ui.interact(rect, row.with(first), egui::Sense::click());
                        fired = hit.clicked() && frame > first;
                        old = Some(RetryInput { row, rect, volume, frame, first });
                    } else {
                        old = None;
                    }
                });
                textures.finish(&mut out);
                fired
            };
            let ev = |pressed| egui::Event::PointerButton {
                pos: at, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            assert!(!run(Some(old_row), 1, vec![]));
            assert!(!run(Some(old_row), 1, vec![egui::Event::PointerMoved(at), ev(true)]));
            if mode == 3 { assert!(!run(None, 1, vec![])); }
            let volume = if mode == 2 { 2 } else { 1 };
            assert!(!run(Some(new_row), volume, vec![]));
            assert!(!run(Some(new_row), volume, vec![ev(false)]),
                "late release from retired retry, mode={mode}");
            assert!(!run(Some(new_row), volume, vec![egui::Event::PointerMoved(at), ev(true)]));
            assert!(run(Some(new_row), volume, vec![ev(false)]), "fresh input mode={mode}");
            assert!(!run(Some(new_row), volume, vec![]));
        }
    }

    #[test]
    fn m55x_retry_dispatch_remains_app_scoped_across_reconnect_and_return() {
        // A and B deliberately have the same displayed game and failure
        // text. Keep the failed receipt during each offline/online change;
        // reconnect alone is not evidence that a retry was accepted.
        let mut a = sample();
        a.name = "Same title".into();
        let b = InstalledGame { app_id: a.app_id + 1, ..a.clone() };
        let failed = |game: &InstalledGame| DownloadStatus {
            app_id: game.app_id,
            phase: DownloadPhase::Failed,
            install_dir: Some(game.install_dir.clone()),
            error: Some("HTTP 503 Service Unavailable".into()),
            ..Default::default()
        };
        let a_fail = failed(&a);
        let b_fail = failed(&b);
        let a_job = DownloadStatus { phase: DownloadPhase::Downloading, ..a_fail.clone() };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0));
        let rect = Rect::from_min_size(pos2(40.0, 80.0), vec2(280.0, 58.0));
        let at = rect.center();
        let event = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let press = || vec![egui::Event::PointerMoved(at), event(true)];
        let release = || vec![event(false)];
        let (owner, epoch) = (77, 3);
        let mut frame = 0;
        let mut run = |game: &InstalledGame, page: u64,
                       online: bool, report: &DownloadStatus, worker: bool, events| {
            frame += 1;
            let id = game.app_id;
            let mut drawn = None;
            let mut queued = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(frame as f64 / 20.0),
                focused: true, events, ..Default::default()
            }, |ui| {
                let key = Id::unique(("m55x-retry-row", owner, epoch, id, page));
                let stamp = Id::unique(("bp-manage-retry-queued", owner, epoch, id));
                let observed = current_download(Some(report).filter(|d| d.app_id == id),
                    false, false, worker)
                    .filter(|d| retry_on_selected_copy(Some(&game.install_dir), d));
                let lifecycle = lifecycle_from_status(observed, false, worker);
                if matches!(lifecycle, TransferLifecycle::Active |
                    TransferLifecycle::Paused | TransferLifecycle::Finishing)
                {
                    ctx.data_mut(|data| data.remove::<Id>(stamp));
                }
                let failed = settled_failure(observed, false, worker);
                if offline_retry(online, failed.is_some(), false) {
                    return;
                }
                let Some(choice) = choose(id, std::slice::from_ref(game),
                    failed.map(|d| d.install_dir.as_deref()), false, !online || worker)
                else { return };
                assert_eq!(choice, Choice::Update);
                let failed = failed.expect("retry is a settled failure");
                let receipt = Id::unique(("bp-manage-retry-failure",
                    failed.app_id, failed.install_dir.as_deref(), failed.error.as_deref()));
                let row = retry_row_id((owner, epoch, page, 10, id), choice,
                    failed.install_dir.as_deref(), Some(&game.install_dir));
                let prior = ctx.data(|data| data.get_temp::<RetryInput<u8>>(key));
                let first = retry_input_first(prior.as_ref(), row, rect, &1, frame);
                let widget = row.with(first);
                drawn = Some(widget);
                let pressed = ui.interact(rect, widget, egui::Sense::click()).clicked();
                ctx.data_mut(|data| data.insert_temp(key,
                    RetryInput { row, rect, volume: 1u8, frame, first }));
                if pressed && frame > first && retry_dispatch_available(
                    ctx.data(|data| data.get_temp::<Id>(stamp)), receipt)
                {
                    // An accepted local dispatch only; no worker or service.
                    ctx.data_mut(|data| data.insert_temp(stamp, receipt));
                    queued = true;
                }
            });
            textures.finish(&mut out);
            (drawn, queued)
        };
        let (a_key, sent) = run(&a, 1, true, &a_fail, false, vec![]);
        assert!(a_key.is_some() && !sent);
        assert!(!run(&a, 1, true, &a_fail, false, press()).1);
        assert!(run(&a, 1, true, &a_fail, false, release()).1);
        assert!(!run(&a, 1, true, &a_fail, false, press()).1);

        // Switching to B before release must not retarget old input. Even
        // with the same error text and path, the stale A receipt is not B.
        assert_eq!(run(&b, 2, true, &a_fail, false, release()), (None, false));
        let (b_key, sent) = run(&b, 2, true, &b_fail, false, vec![]);
        assert!(b_key.is_some() && b_key != a_key && !sent);
        assert!(!run(&b, 2, true, &b_fail, false, press()).1);
        assert!(run(&b, 2, true, &b_fail, false, release()).1,
            "A's dedup stamp cannot spend B's choice");

        assert_eq!(run(&a, 3, false, &a_fail, false, vec![]), (None, false));
        let (return_key, sent) = run(&a, 3, true, &a_fail, false, vec![]);
        assert!(return_key.is_some() && return_key != a_key && !sent);
        assert!(!run(&a, 3, true, &a_fail, false, press()).1);
        assert!(!run(&a, 3, true, &a_fail, false, release()).1,
            "return and reconnect did not retire the unchanged A receipt");

        assert_eq!(run(&a, 3, true, &a_job, true, vec![]), (None, false));
        assert!(!run(&a, 3, true, &a_fail, false, vec![]).1);
        assert!(!run(&a, 3, true, &a_fail, false, press()).1);
        assert!(run(&a, 3, true, &a_fail, false, release()).1,
            "observed successor work permits a new deliberate retry");
    }

    #[test]
    fn m46q_retry_rechecks_original_volume_and_spends_only_an_exact_dispatch() {
        let game = sample();
        let roots = [game.library.clone()];
        let target = Some(game.install_dir.as_path());
        for live in [None, Some(4)] {
            assert!(!install_retry_target_is_current(target, &roots, Some(&5), |_| live));
        }
        assert!(!install_retry_target_is_current(target, &[], Some(&5), |_| Some(5)));
        assert!(install_retry_target_is_current(target, &roots, Some(&5), |_| Some(5)));
        assert!(install_retry_target_is_current::<u32>(None, &roots, None, |_| panic!("new install has no old root")));
        let old = Id::unique("m46q-previous-failure");
        let next = Id::unique("m46q-next-failure");
        assert!(retry_dispatch_available(None, old));
        assert!(!retry_dispatch_available(Some(old), old));
        assert!(retry_dispatch_available(Some(old), next));
    }

    #[test]
    fn w37_retry_input_binds_the_exact_failed_copy_and_view() {
        let old = sample();
        let other = old.install_dir.with_file_name("replacement-in-same-library");
        let dest = Some(old.install_dir.as_path());
        let stamp = (1, 3, 4, 5, 17);
        let key = retry_row_id(stamp, Choice::Update, dest, dest);
        assert_ne!(key, retry_row_id(stamp, Choice::Update, dest, Some(&other)));
        assert_ne!(key, retry_row_id(stamp, Choice::Update, Some(&other), dest));
        assert_ne!(key, retry_row_id(stamp, Choice::InstallOptions, dest, None));
        assert_ne!(key, retry_row_id((1, 4, 4, 5, 17), Choice::Update, dest, dest));
        assert_ne!(key, retry_row_id((1, 3, 5, 5, 17), Choice::Update, dest, dest));
        assert_ne!(key, retry_row_id((1, 3, 4, 6, 17), Choice::Update, dest, dest));
    }

    #[test]
    fn w47_retry_requires_continuous_volume_and_visible_action_after_reconnect() {
        let row = Id::unique("retry");
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 48.0));
        let old = RetryInput { row, rect, volume: Some(5_u64), frame: 10, first: 8 };
        assert_eq!(retry_input_first(Some(&old), row, rect, &Some(5), 11), 8);
        assert_eq!(retry_input_first(Some(&old), row, rect, &Some(6), 11), 11);
        assert_eq!(retry_input_first(Some(&old), row, rect, &None, 11), 11);
        assert_eq!(retry_input_first(Some(&old), row, rect, &Some(5), 12), 12);
        assert_eq!(retry_input_first(Some(&old), row, rect.translate(vec2(0.0, 16.0)), &Some(5), 11), 11);
        assert_eq!(retry_input_first(None, row, rect, &Some(5), 11), 11);
    }

    #[test]
    fn held_or_busy_wins() {
        assert_eq!(choose(17, &[sample()], Some(None), true, true), None);
        assert_eq!(choose(17, &[], Some(None), false, true), None);
    }
    #[test]
    fn only_a_fresh_choice_for_absent_games() {
        assert_eq!(
            choose(17, &[], Some(None), false, false),
            Some(Choice::InstallOptions)
        );
        assert_eq!(choose(17, &[], None, true, false), None);
    }
    #[test]
    fn exact_directory_or_no_update() {
        let g = sample();
        let p = Some(Some(g.install_dir.as_path()));
        assert_eq!(
            choose(17, &[sample()], p, false, false),
            Some(Choice::Update)
        );
        assert_eq!(
            choose(17, &[sample(), sample()], p, false, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], Some(None), false, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], Some(Some(&g.library)), true, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], None, true, false),
            Some(Choice::Update)
        );
        assert_eq!(choose(17, &[sample()], None, false, false), None);
    }
}

#[cfg(test)]
#[test]
fn w52_move_queue_retry_rejects_another_copys_receipt() {
    let library = PathBuf::from(if cfg!(windows) { "D:/fixture/sd" } else { "/fixture/sd" });
    let game = InstalledGame {
        app_id: 42,
        install_dir: library.join("steamapps/common/Game"),
        library,
        name: String::new(),
        size_on_disk: 10,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: InstallState::Installed,
    };
    let mut failed = DownloadStatus {
        phase: DownloadPhase::Failed,
        error: Some("network unavailable".into()),
        install_dir: Some(game.library.with_file_name("internal").join("steamapps/common/Game")),
        ..Default::default()
    };
    let rows = std::slice::from_ref(&game);
    let selected = Some(game.install_dir.as_path());
    assert!(!retry_on_selected_copy(selected, &failed));

    failed.install_dir = Some(game.install_dir.clone());
    assert!(retry_on_selected_copy(selected, &failed));
    assert_eq!(choose(42, rows, Some(failed.install_dir.as_deref()), false, false), Some(Choice::Update));

    failed.install_dir = None;
    assert!(retry_on_selected_copy(selected, &failed));
    assert_eq!(choose(42, rows, Some(None), false, false), Some(Choice::CheckLocation));
}

#[cfg(test)]
#[test]
fn offline_retry_notice_clears_on_reconnect() {
    assert!(offline_retry(false, false, true));
    assert!(!offline_retry(true, false, true));
    assert!(!offline_retry(false, false, false));
}

#[cfg(test)]
#[test]
fn missing_sd_is_not_a_fresh_internal_install() {
    let dir = std::path::Path::new("/sd/steamapps/common/Game");
    assert!(missing_library(Some(dir), &["/internal".into()]));
    assert!(!missing_library(Some(dir), &["/internal".into(), "/sd".into()]));
    assert!(!missing_library(None, &["/internal".into()]));
}

#[cfg(test)]
#[test]
fn failure_classification_separates_cancelled_transient_and_fatal_storage() {
    for raw in ["cancelled", "CANCELED", "Download canceled."] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::Cancelled);
    }
    for raw in [
        "disk error: Insufficient space: need 100 bytes, 10 available",
        "The filesystem is read-only",
        "Permission denied for the selected directory",
        "The selected library is unavailable",
        "The selected library or mount changed. Select it again",
        "No space available on the selected drive",
        "EROFS: read-only filesystem",
        "The required space is unknown",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::StorageFatal, "{raw}");
    }
    for raw in [
        "Device or resource busy",
        "A download is in progress",
        "EBUSY writing temp file",
        "Operation interrupted (EINTR)",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::TransientDisk, "{raw}");
    }
    for raw in [
        "http: connection reset by peer",
        "request timed out",
        "503 Service Unavailable",
        "no Steam servers available",
        "websocket: unexpected EOF",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::TransientNetwork, "{raw}");
    }
    for raw in [None, Some(""), Some("   "), Some("Depot manifest identity mismatch")] {
        assert_eq!(classify_failure(raw), FailureKind::Other);
    }
}

#[cfg(test)]
#[test]
fn interrupted_install_is_a_downloads_review_not_a_retry() {
    let kind = classify_failure(Some(client::download::PAUSED_FAILURE_NOTICE));
    assert_eq!(kind, FailureKind::InterruptedTransfer);
    assert_eq!(backoff_seconds(kind, 1), None);
    assert_eq!(transient_notice(kind), None);
}

#[cfg(test)]
#[test]
fn w52_retry_class_keeps_ids_and_paths_outside_network_cooldown() {
    for raw in [
        "depot 14031: mismatched response",
        "depot 503: invalid key length",
        "Steam denied manifest access for depot 14031 (EResult 503). Check account ownership or retry later.",
        "manifest request code denied for depot 403 manifest 429502504 (EResult 15)",
        "bad manifest: unexpected EOF",
        "bad data: not a directory: /media/No Space/Interrupted/Game",
        r"bad data: not a directory: D:\Games\No Space\Interrupted",
        "download failed: bad data: not a directory: /games/No Space/cannot identify",
        "disk error: cannot open /games/interrupted/permission denied",
        "disk error: not a directory: /games/failed: device or resource busy",
        "bad data: refusing symlink directory: /games/Proton Save Path",
        "bad data: path /tmp/503/manifest/403.bin",
        r"failed to open D:\games\503\network_offline\manifest_14031.vdf",
        "cannot resolve /tmp/tls/dns/503/cache",
        "bad data: https://synthetic.invalid/depot/503/manifest",
        "503 Service Unavailable.bin",
        "network error.txt",
        "Steam error 503: depot 14031",
        "503",
        "403",
        "HTTP 404 Not Found",
        "HTTP 407 Proxy Authentication Required",
        "HTTP status server error (501 Not Implemented)",
        "HTTP: invalid URL",
        "The Steam session expired. Sign in again to go online. Offline mode requires a saved account and a local library. Downloaded files are unchanged.",
    ] {
        let kind = classify_failure(Some(raw));
        assert_eq!(kind, FailureKind::Other, "{raw}");
        assert_eq!(StorageRecovery::detail(&raw.to_ascii_lowercase()), None, "{raw}");
        assert_eq!(backoff_seconds(kind, 1), None);
        let mut tracker = RetryTracker::default();
        tracker.observe(42, TransferLifecycle::Failed, Some(kind), 10.0);
        assert_eq!(tracker.remaining_cooldown(10.0), 0, "{raw}");
        assert_eq!(tracker.attempts, 0);
    }
}

#[cfg(test)]
#[test]
fn w52_retry_class_preserves_real_protocol_and_storage_priority() {
    for raw in [
        "http: connection reset by peer",
        "HTTP/1.1 503 Service Unavailable",
        "HTTP status server error (503 Service Unavailable) for url (https://synthetic.invalid/14031)",
        "download failed: HTTP status server error (502 Bad Gateway)",
        "download failed: error sending request for url (https://synthetic.invalid/503)",
        "HTTP status code 429",
        "503 Service Temporarily Unavailable",
        "websocket: unexpected EOF",
        "Steam is temporarily unavailable (depot 14031)",
        "Download failed due to a network or server error.",
        "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready.",
        "CDN 403 Forbidden",
        "CDN authorization expired. Retrying on another server…",
        "403 cdn auth rejected",
        "request timed out",
        "network offline",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::TransientNetwork, "{raw}");
    }
    for raw in [
        "HTTP 503 Service Unavailable: insufficient space",
        "network offline: read-only filesystem on /tmp/503",
        "HTTP 403 Forbidden: selected library is unavailable",
        "disk error: device or resource busy (depot 14031)",
    ] {
        let expected = if raw.starts_with("disk error") { FailureKind::TransientDisk } else { FailureKind::StorageFatal };
        assert_eq!(classify_failure(Some(raw)), expected, "{raw}");
    }
    for raw in [
        "disk error: No space left on device (os error 28)",
        "disk error: There is not enough space on the disk. (os error 112)",
        "The required space is unknown",
        "Cannot determine available space on the selected drive",
        "bad data: download staging or destination changed",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::StorageFatal, "{raw}");
    }

    // A path in a real network receipt must not replace the actual status.
    let raw = "HTTP status server error (503 Service Unavailable) for url (https://synthetic.invalid/No Space/interrupted)";
    assert_eq!(classify_failure(Some(raw)), FailureKind::TransientNetwork);
    assert_eq!(StorageRecovery::detail(&raw.to_ascii_lowercase()), None);

    // Run the actual classifier into the existing cooldown tracker, not a
    // guessed UI delay. Ordinary repeated paints don't renew the deadline.
    let mut tracker = RetryTracker::default();
    let old = classify_failure(Some("depot 14031: mismatched response"));
    tracker.observe(7, TransferLifecycle::Failed, Some(old), 20.0);
    assert_eq!(tracker.remaining_cooldown(20.0), 0);
    let actual = classify_failure(Some("HTTP 503 Service Unavailable"));
    tracker.observe(7, TransferLifecycle::Failed, Some(actual), 22.0);
    assert_eq!(tracker.remaining_cooldown(22.0), 2);
    tracker.observe(7, TransferLifecycle::Failed, Some(actual), 23.0);
    assert_eq!(tracker.remaining_cooldown(23.0), 1);
    assert_eq!(tracker.remaining_cooldown(24.0), 0);
    tracker.observe(7, TransferLifecycle::Active, None, 24.0);
    tracker.observe(7, TransferLifecycle::Failed, Some(actual), 25.0);
    assert_eq!(tracker.remaining_cooldown(25.0), 4);
    tracker.observe(7, TransferLifecycle::Failed, Some(old), 25.1);
    assert_eq!(tracker.remaining_cooldown(25.1), 0);
    assert_eq!(tracker.attempts, 0);
}

#[cfg(test)]
#[test]
fn fatal_storage_recovery_beats_network_words_and_never_retries_on_a_timer() {
    use StorageRecovery::{Mount, Prefix, WriteAccess};
    for (error, expected) in [
        ("network offline: microSD card not mounted", Mount),
        ("target library is offline; temporarily unavailable", Mount),
        ("EROFS: read-only filesystem", WriteAccess),
        ("The Proton save path for this game already exists in the original library.", Prefix),
        ("Could not verify this game's Proton save paths. Check both library drives and try again.", Prefix),
    ] {
        assert_eq!(classify_failure(Some(error)), FailureKind::StorageFatal);
        assert_eq!(StorageRecovery::detail(&error.to_ascii_lowercase()), Some(expected));
        assert!(!expected.hint().is_empty());
        assert_eq!(route_choice(Choice::Update, None, &[], &[], Some(FailureKind::StorageFatal)), Choice::CheckLocation);
    }
    assert_eq!(classify_failure(Some("network offline")), FailureKind::TransientNetwork);
    let retry = Id::unique("old-retry");
    let safe = Id::unique("inspect-storage");
    assert_eq!(recovery_focus(Some(retry), retry, safe), Some(safe));
    assert_eq!(recovery_focus(None, retry, safe), Some(safe));
    assert_eq!(recovery_focus(Some(safe), retry, safe), None);
    assert_eq!(recovery_focus(Some(Id::unique("tab")), retry, safe), None);
    let mut tracker = RetryTracker::default();
    tracker.observe(5, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 1.0);
    assert!(tracker.remaining_cooldown(1.0) > 0);
    tracker.observe(5, TransferLifecycle::Failed, Some(FailureKind::StorageFatal), 1.1);
    assert_eq!(tracker.remaining_cooldown(1.1), 0);
    assert_eq!(tracker.attempts, 0);
}

#[cfg(test)]
#[test]
fn deterministic_backoff_scales_and_caps_by_failure_kind() {
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 0), None);
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 1), Some(2));
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 2), Some(4));
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 3), Some(8));
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 4), Some(16));
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, 5), Some(MAX_BACKOFF_SECS));
    assert_eq!(backoff_seconds(FailureKind::TransientNetwork, u32::MAX), Some(MAX_BACKOFF_SECS));

    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 0), None);
    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 1), Some(3));
    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 2), Some(6));
    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 3), Some(12));
    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 4), Some(24));
    assert_eq!(backoff_seconds(FailureKind::TransientDisk, 5), Some(MAX_BACKOFF_SECS));

    for kind in [FailureKind::Cancelled, FailureKind::StorageFatal, FailureKind::Other] {
        assert_eq!(backoff_seconds(kind, 1), None);
        assert_eq!(transient_notice(kind), None);
    }
    assert!(transient_notice(FailureKind::TransientNetwork).is_some());
    assert!(transient_notice(FailureKind::TransientDisk).is_some());
}

#[cfg(test)]
#[test]
fn w52_move_queue_retry_counts_engine_transitions_and_resets_on_completion() {
    let mut tracker = RetryTracker::default();

    // First transient network failure starts a 2s cooldown; re-observing on later frames does not escalate.
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 10.0);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(10.0), 2);
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 11.0);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(11.0), 1);
    assert_eq!(tracker.remaining_cooldown(12.0), 0);

    // A button request may get rejected. An unchanged old report after
    // dispatch must not become a second failure or a new cooldown.
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 12.25);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(12.25), 0);

    // Only observed new work followed by another failure escalates to 4s.
    tracker.observe(7, TransferLifecycle::Active, None, 12.5);
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 15.0);
    assert_eq!(tracker.attempts, 2);
    assert_eq!(tracker.remaining_cooldown(15.0), 4);

    // Cancel clears attempts and cooldown cleanly.
    tracker.observe(7, TransferLifecycle::Cancelled, Some(FailureKind::Cancelled), 16.0);
    assert_eq!(tracker.attempts, 0);
    assert_eq!(tracker.remaining_cooldown(16.0), 0);

    // Transient disk failure starts a 3s cooldown; completion resets everything.
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientDisk), 20.0);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(20.0), 3);
    tracker.observe(7, TransferLifecycle::Completed, None, 25.0);
    assert_eq!(tracker.attempts, 0);
    assert_eq!(tracker.remaining_cooldown(25.0), 0);

    // Account switch resets prior account's retry state.
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 30.0);
    assert_eq!(tracker.attempts, 1);
    tracker.observe(9, TransferLifecycle::Idle, None, 31.0);
    assert_eq!(tracker.owner, 9);
    assert_eq!(tracker.attempts, 0);
    assert_eq!(tracker.remaining_cooldown(31.0), 0);
}

#[cfg(test)]
#[test]
fn wave3_cancelled_operation_never_retries_and_protected_prefix_routes_to_storage() {
    assert_eq!(classify_failure(Some("Operation cancelled.")), FailureKind::Cancelled);
    assert_eq!(classify_failure(Some("Operation canceled")), FailureKind::Cancelled);
    for msg in ["Move stopped. Both libraries already have a Proton save path",
        "Proton save data exists in library SD", "cannot verify the Proton save path in library SD"] {
        assert_eq!(classify_failure(Some(msg)), FailureKind::StorageFatal);
        assert_eq!(backoff_seconds(FailureKind::StorageFatal, 2), None);
    }
}

#[cfg(test)]
#[test]
fn m29r_retry_cause_routes_from_the_diagnostic_not_the_install_path() {
    let dir = Path::new("/sd/steamapps/common/No Space interrupted");
    let libraries = [PathBuf::from("/sd")];
    for (raw, expected, recovery, choice) in [
        ("bad data: not a directory: /sd/steamapps/common/No Space interrupted",
            FailureKind::Other, None, Choice::Update),
        ("disk error: No space left on device (os error 28)",
            FailureKind::StorageFatal, Some(StorageRecovery::Capacity), Choice::CheckLocation),
        ("disk error: Device or resource busy (os error 16)",
            FailureKind::TransientDisk, None, Choice::Update),
        ("The required space is unknown",
            FailureKind::StorageFatal, Some(StorageRecovery::RequiredSizeUnknown), Choice::CheckLocation),
    ] {
        let kind = classify_failure(Some(raw));
        assert_eq!(kind, expected, "{raw}");
        assert_eq!(StorageRecovery::detail(&raw.to_ascii_lowercase()), recovery, "{raw}");
        assert_eq!(route_choice(Choice::Update, Some(dir), &libraries, &[], Some(kind)), choice, "{raw}");
        assert_eq!(backoff_seconds(kind, 1).is_some(), kind == FailureKind::TransientDisk, "{raw}");
    }
}

#[cfg(test)]
#[test]
fn storage_fatal_error_routes_to_check_location() {
    let dir = std::path::Path::new("/sd/steamapps/common/Game");
    let libs = [std::path::PathBuf::from("/sd")];
    assert_eq!(
        route_choice(Choice::Update, Some(dir), &libs, &[], Some(FailureKind::StorageFatal)),
        Choice::CheckLocation
    );
    assert_eq!(
        route_choice(Choice::Update, Some(dir), &libs, &[], Some(FailureKind::TransientNetwork)),
        Choice::Update
    );
    assert_eq!(
        route_choice(Choice::InstallOptions, Some(dir), &libs, &[], Some(FailureKind::StorageFatal)),
        Choice::CheckLocation
    );
}

#[cfg(test)]
#[test]
fn cdn_403_auth_expired_uses_transient_network_backoff_and_handles_non_finite_clock() {
    for raw in [
        "HTTP 403 Forbidden",
        "CDN authorization expired. Retrying on another server…",
        "403 cdn auth rejected",
    ] {
        assert_eq!(classify_failure(Some(raw)), FailureKind::TransientNetwork, "{raw}");
    }

    let mut tracker = RetryTracker::default();
    tracker.observe(11, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), f64::NAN);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(f64::NAN), 0);
    assert_eq!(tracker.remaining_cooldown(100.0), 0);

    tracker.reset(11);
    tracker.observe(11, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 10.0);
    assert_eq!(tracker.remaining_cooldown(10.0), 2);
    assert_eq!(tracker.remaining_cooldown(f64::INFINITY), 0);
    assert_eq!(tracker.remaining_cooldown(f64::NAN), 0);
}

#[cfg(test)]
#[test]
fn m31w_retry_cancelled_handoff_moves_focus_to_downloads_and_drops_press() {
    // SteamApp and a second BigPicture exceed the default ARM64 test stack.
    // Keep the large frame out of the parent and isolate app startup from
    // the user's profile and the other tests' process-wide client state.
    const CHILD: &str = "AURORA_M31W_RETRY_HANDOFF_CHILD";
    const DONE: &str = "M31W_RETRY_HANDOFF_DONE";
    if std::env::var_os(CHILD).is_some() {
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("retry fixture requires an isolated preview");
        store::disable_for_preview().unwrap();
        run_retry_handoff_fixture();
        println!("{DONE}");
        return;
    }

    let home = tempfile::tempdir().unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::m31w_retry_cancelled_handoff_moves_focus_to_downloads_and_drops_press");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", &test, "--nocapture", "--skip", "--demo", "--skip", "--no-local", "--skip", "--no-auto-login"])
        .env(CHILD, "1")
        .env("AURORA_ISOLATED_PROBE", "1")
        .env("AURORA_WAYLAND_PROBE", "1")
        .env("RUST_MIN_STACK", "16777216");
    for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
        child.env(key, home.path());
    }
    let out = child.output().expect("launch isolated retry handoff fixture");
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
        "retry handoff fixture exited {}: {}\n{}", out.status,
        String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

#[cfg(test)]
#[inline(never)]
fn run_retry_handoff_fixture() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    paint::set_reduced_motion_ctx(&ctx, true);

    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = crate::app::SteamApp::new(&cc, None);
    assert!(app.demo && app.local.games.is_empty());
    app.demo = false;
    app.state = client::State::default();
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    app.client = client::Client::from_sender(cmd_tx);

    let owner: model::SteamId = 77;
    let epoch: u64 = 3;
    let id: AppId = 42;
    app.state.phase = client::state::Phase::LoggedIn;
    app.state.steam_id = owner;
    app.state.launch_epoch = epoch;
    app.state.link = client::Link::Online;
    app.state.apps = Some(std::collections::BTreeMap::from([(
        id,
        model::OwnedApp { app_id: id, name: "Fixture".into(), ..Default::default() },
    )]));

    let mut bp = BigPicture { active: true, ..Default::default() };
    bp.open(Page::GameManage(id), 1.0);

    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 900.0));
    let view = screen.shrink2(vec2(24.0, 24.0));
    let pad = 24.0;
    let width = view.width() - 2.0 * pad;
    let dl_key = downloads_recovery_id(owner, epoch, id);
    let focus_key = Id::unique(("bp-manage-retry-row", owner, epoch, id, bp.page_focus_epoch));
    let trailing_id = Id::unique("m31w-trailing-row");

    let run_manage_frame = |ctx: &egui::Context,
                            textures: &mut crate::test_textures::FrameTextures,
                            app: &mut crate::app::SteamApp,
                            bp: &mut BigPicture,
                            press: bool,
                            now: f64| {
        let mut progress_acted = false;
        let mut retry_acted = false;
        let mut trailing_activated = false;
        let mut remaining_press = false;
        let mut dl_exists = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, press);
                let mut actions = Vec::new();
                let mut f = Frame {
                    app: &mut *app,
                    actions: &mut actions,
                    t: ui::Theme::default(),
                    s: 1.0,
                    view,
                    pad,
                    now,
                    x: false,
                    y: false,
                    lb: false,
                    rb: false,
                    lt: false,
                    rt: false,
                    start: false,
                    stick_scroll: 0.0,
                };
                let mut y = view.top() + pad;
                progress_acted = super::progress::show(bp, ui, &mut f, id, &mut y, width);
                dl_exists = bp.focus.exists(dl_key);
                retry_acted = show(bp, ui, &mut f, id, false, false, &mut y, width);
                let trailing_rect = Rect::from_min_size(pos2(view.left() + pad, y), vec2(width, 58.0));
                let trailing = bp.focus.item(ui, trailing_id, trailing_rect, view, Place::Page);
                trailing_activated = trailing.activated;
                remaining_press = bp.focus.take_press();
            },
        );
        textures.finish(&mut out);
        let repaint = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        (progress_acted, retry_acted, trailing_activated, remaining_press, dl_exists, repaint)
    };

    // The map key alone cannot identify a transfer. Neither row should
    // be registered until the receipt itself belongs to this game.
    app.state.downloads.insert(
        id,
        DownloadStatus {
            app_id: id + 1,
            phase: DownloadPhase::Failed,
            error: Some("HTTP 503 Service Unavailable".into()),
            ..Default::default()
        },
    );
    let (progress_acted, retry_acted, _, _, dl_exists, _) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 1.9);
    assert!(!progress_acted && !retry_acted && !dl_exists);
    assert!(ctx.data(|data| data.get_temp::<Id>(focus_key)).is_none(),
        "a mismatched failure must not register a retry target");

    // Frame 1: settled non-cancelled failure paints both Open Downloads and Retry.
    app.state.downloads.insert(
        id,
        DownloadStatus {
            app_id: id,
            phase: DownloadPhase::Failed,
            error: Some("HTTP 503 Service Unavailable".into()),
            ..Default::default()
        },
    );
    let (progress_acted, retry_acted, _, _, dl_exists, _) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.0);
    assert!(!progress_acted && !retry_acted);
    assert!(dl_exists, "failed download should expose Open Downloads");
    let retry_id = ctx
        .data(|data| data.get_temp::<Id>(focus_key))
        .expect("retry::show should record active retry row focus ID");

    // Frame 2: user focused Retry, then download settles to Cancelled with a pending A press.
    bp.focus.current = Some(retry_id);
    bp.preferred = Some(retry_id);
    app.state.downloads.insert(
        id,
        DownloadStatus {
            app_id: id,
            phase: DownloadPhase::Failed,
            error: Some("Download canceled.".into()),
            ..Default::default()
        },
    );
    let (progress_acted, retry_acted, trailing_activated, remaining_press, dl_exists, repaint) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, true, 2.1);
    assert!(!progress_acted && !retry_acted);
    assert!(dl_exists, "cancelled download should still present Open Downloads");
    assert_eq!(
        bp.focus.current,
        Some(dl_key),
        "vanished retry focus must hand off to Open Downloads on Cancelled"
    );
    assert_eq!(bp.preferred, Some(dl_key));
    assert!(!remaining_press, "retired retry press must be consumed");
    assert!(!trailing_activated, "retired retry press must not leak to trailing row");
    assert_eq!(repaint, Duration::ZERO, "focus handoff must request repaint");

    // Frame 3: focus Retry on a failed download again, then a local backup worker takes over
    // (worker == true, transfer_worker == false) where Open Downloads is not rendered.
    app.state.downloads.insert(
        id,
        DownloadStatus {
            app_id: id,
            phase: DownloadPhase::Failed,
            error: Some("HTTP 503 Service Unavailable".into()),
            ..Default::default()
        },
    );
    let _ = run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.2);
    let retry_id = ctx
        .data(|data| data.get_temp::<Id>(focus_key))
        .expect("retry::show should record retry row focus ID before local worker takeover");

    bp.focus.current = Some(retry_id);
    bp.preferred = Some(retry_id);
    app.state.backing_up.insert(
        id,
        client::state::TransferProgress { done_bytes: 16, total_bytes: 64 },
    );
    let (progress_acted, retry_acted, trailing_activated, remaining_press, dl_exists, repaint) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, true, 2.3);
    assert!(!progress_acted && !retry_acted);
    assert!(!dl_exists, "local backup worker hides Open Downloads");
    assert_eq!(
        bp.focus.current, None,
        "local worker takeover must retire vanished retry focus without redirecting to absent Open Downloads"
    );
    assert_eq!(bp.preferred, None);
    assert!(!remaining_press, "retired retry press must be consumed on local worker takeover");
    assert!(!trailing_activated, "retired retry press must not leak to trailing row");
    assert_eq!(repaint, Duration::ZERO, "retired retry focus must request repaint");

    // Frame 4: unrelated focus must remain untouched on both local worker and Cancelled states.
    bp.focus.current = Some(trailing_id);
    app.state.downloads.insert(
        id,
        DownloadStatus {
            app_id: id,
            phase: DownloadPhase::Failed,
            error: Some("Download canceled.".into()),
            ..Default::default()
        },
    );
    let _ = run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.4);
    assert_eq!(bp.focus.current, Some(trailing_id));

    app.state.backing_up.remove(&id);
    let _ = run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.5);
    assert_eq!(bp.focus.current, Some(trailing_id));

    // A settled cancellation is still visible after the local worker leaves.
    // The navigation-only recovery row must not forward an old Retry press;
    // entering Downloads and B returns to this exact Manage page.
    let _ = run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.6);
    assert!(bp.focus.exists(dl_key));
    bp.focus.current = Some(dl_key);
    bp.preferred = Some(dl_key);
    let (opened, retried, trailing, _, _, _) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, true, 2.7);
    assert!(opened && !retried && !trailing, "Open Downloads is navigation only");
    assert_eq!(bp.page(), Page::Tab(crate::bigpicture::Tab::Downloads));
    bp.back(2.8);
    assert_eq!(bp.page(), Page::GameManage(id));
    assert_eq!(bp.focus.current, Some(dl_key));
    let (opened, retried, trailing, _, _, _) =
        run_manage_frame(&ctx, &mut textures, &mut app, &mut bp, false, 2.9);
    assert!(!opened && !retried && !trailing, "B return does not retry automatically");
}
