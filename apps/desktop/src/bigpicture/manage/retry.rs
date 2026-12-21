//! Create a new, visible choice. A Failed phase can also mean cancellation.
use super::progress::{TransferLifecycle, is_cancelled_error, lifecycle_from_status};
use super::*;
use crate::builtin::is_soundtrack_app;
use model::{DownloadPhase, InstallState, InstalledGame};

const MAX_BACKOFF_SECS: u64 = 30;

#[derive(Debug, PartialEq)]
enum Choice {
    InstallOptions,
    Update,
    CheckLocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Cancelled,
    TransientNetwork,
    TransientDisk,
    StorageFatal,
    Other,
}

fn classify_failure(error: Option<&str>) -> FailureKind {
    if is_cancelled_error(error) {
        return FailureKind::Cancelled;
    }
    let Some(raw) = error.map(str::trim).filter(|s| !s.is_empty()) else {
        return FailureKind::Other;
    };
    let lower = raw.to_ascii_lowercase();

    // Check storage/mount/capacity failures first so disk errors on a full,
    // read-only, or removed SD card never look like transient retryable errors.
    const STORAGE_FATAL: &[&str] = &[
        "insufficient space",
        "no space",
        "enospc",
        "disk full",
        "drive is full",
        "read-only",
        "read only",
        "erofs",
        "permission denied",
        "eacces",
        "access denied",
        "selected library is unavailable",
        "library is offline",
        "library or mount changed",
        "storage changed",
        "staging or destination changed",
        "proton save path",
        "proton save data exists",
        "original game folder is unavailable",
        "game folder is unavailable",
        "unsafe or redirected",
        "library folder is unsafe",
        "cannot identify",
        "cannot determine available space",
        "required space is too large",
        "size overflow",
        "confirm the installation location",
        "no such device",
        "enodev",
        "stale file handle",
        "estale",
    ];
    if STORAGE_FATAL.iter().any(|needle| lower.contains(needle)) {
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
        "interrupted",
        "eintr",
        "temporarily unavailable",
        "sharing violation",
    ];
    if TRANSIENT_DISK.iter().any(|needle| lower.contains(needle)) {
        return FailureKind::TransientDisk;
    }

    const TRANSIENT_NETWORK: &[&str] = &[
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "connection closed",
        "connection aborted",
        "broken pipe",
        "unexpected eof",
        "early eof",
        "dns",
        "resolve",
        "network",
        "unreachable",
        "offline",
        "no steam servers available",
        "http:",
        "websocket:",
        "tls",
        "502",
        "503",
        "504",
        "403",
        "429",
        "forbidden",
        "authorization expired",
        "too many requests",
        "rate limit",
        "temporary",
        "transient",
    ];
    if TRANSIENT_NETWORK.iter().any(|needle| lower.contains(needle)) {
        return FailureKind::TransientNetwork;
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
        FailureKind::Cancelled | FailureKind::StorageFatal | FailureKind::Other => return None,
    };
    let shift = attempt.saturating_sub(1).min(5);
    Some(base.saturating_mul(1u64 << shift).min(MAX_BACKOFF_SECS))
}

fn transient_notice(kind: FailureKind) -> Option<&'static str> {
    match kind {
        FailureKind::TransientNetwork => Some(t!("Temporary network error. You can retry shortly.")),
        FailureKind::TransientDisk => Some(t!("Storage was temporarily busy. You can retry shortly.")),
        FailureKind::Cancelled | FailureKind::StorageFatal | FailureKind::Other => None,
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
                if !self.in_failure {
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

    fn note_retry_dispatched(&mut self) {
        self.cooldown_until = None;
        self.in_failure = false;
    }
}

fn offline_retry(online: bool, failed: bool, unhealthy: bool) -> bool {
    !online && (failed || unhealthy)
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
    let st = &f.app.state;
    let download = st.downloads.get(&id);
    let queued = st.download_queue.contains(&id);
    let worker = super::progress::worker_active(st, id);
    let lifecycle = lifecycle_from_status(download, queued, worker);
    let failed = download.filter(|d| d.phase == DownloadPhase::Failed);
    let failure_kind = failed.map(|d| classify_failure(d.error.as_deref()));

    let tracker_key = Id::unique(("bp-manage-retry-tracker", st.steam_id, id));
    let mut tracker = ui.ctx().data_mut(|data| {
        let mut state = data.get_temp::<RetryTracker>(tracker_key).unwrap_or_default();
        state.observe(st.steam_id, lifecycle, failure_kind, f.now);
        data.insert_temp(tracker_key, state);
        state
    });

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
    let busy = busy || title_active || soundtrack || f.app.exiting || f.app.demo || worker;
    if !busy && st.phase == client::state::Phase::LoggedIn && st.steam_id != 0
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
    let path = bp.installation(f.app, id);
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
    let action = if bp.slot.active(id) && path.is_none() {
        Choice::CheckLocation
    } else {
        route_choice(
            action,
            failed.map_or_else(|| path.map(|g| g.install_dir.as_path()), |d| d.install_dir.as_deref()),
            &f.app.local.libraries,
            &f.app.local.incomplete_scans,
            failure_kind,
        )
    };
    let label = match action {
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
            return super::progress::storage_row(bp, ui, f, id, y, width);
        }
        Choice::Update => {
            let Some(g) = path else { return false };
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &g.install_dir.display().to_string(),
                w::font(18.0 * s),
                c_text,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
            t!("Update this installation with current settings")
        }
    };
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
    let cooldown = tracker.remaining_cooldown(f.now);
    if cooldown > 0 {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    let row_status = if cooldown > 0 {
        t!("Retry available in {s} s", s = cooldown)
    } else {
        String::new()
    };
    let selected = path.map(|g| g.library.clone());
    let row_h = (58.0 * s).max(44.0);
    let hit = compact_row(
        bp,
        ui,
        f,
        Id::unique(("manage-reselect", st.steam_id, id, &selected)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        icons::DOWNLOAD,
        label,
        &row_status,
    );
    *y += row_h + (8.0 * s).max(6.0);
    if !hit.activated
        || !ui.is_enabled()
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
    tracker.note_retry_dispatched();
    ui.ctx().data_mut(|data| data.insert_temp(tracker_key, tracker));
    bp.focus.pause_frame();
    if let Some(library) = selected {
        // Match the detail page's last live check before queuing an update.
        if !bp.slot.valid_now(f.app, id) {
            bp.slot.retire();
            f.actions.push(extensions::Action::Toast(t!("Install folder unavailable").into()));
            ui.ctx().request_repaint();
            return true;
        }
        bp.focus.current = Some(Id::unique(("bp-manage-fav", id)));
        with_library(f.app, f.actions, |lib, cx| {
            lib.queue_update_game(cx, id, library)
        });
        return false;
    }
    bp.install = None;
    bp.open(Page::Install(id), f.now);
    true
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
fn retry_tracker_backs_off_and_resets_cleanly_on_cancel_completion_or_account_switch() {
    let mut tracker = RetryTracker::default();

    // First transient network failure starts a 2s cooldown; re-observing on later frames does not escalate.
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 10.0);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(10.0), 2);
    tracker.observe(7, TransferLifecycle::Failed, Some(FailureKind::TransientNetwork), 11.0);
    assert_eq!(tracker.attempts, 1);
    assert_eq!(tracker.remaining_cooldown(11.0), 1);
    assert_eq!(tracker.remaining_cooldown(12.0), 0);

    // Retry dispatched -> Active -> second failure escalates to 4s.
    tracker.note_retry_dispatched();
    assert_eq!(tracker.remaining_cooldown(12.0), 0);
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
