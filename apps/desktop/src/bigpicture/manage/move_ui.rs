use super::*;
use crate::builtin::library::install_storage;
use crate::odin_resume::{Input, InputStamp};
use client::odin_storage::Selection;

#[derive(Clone, Copy, PartialEq)]
struct Visit {
    account: model::SteamId,
    page: f64,
    frame: u64,
    wake: Option<InputStamp>,
}

impl Visit {
    fn follows(self, old: Self) -> bool {
        self.account == old.account
            && self.page == old.page
            && self.wake == old.wake
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
    }
}

type SpaceResult = Result<u64, local::odin_storage::StorageError>;
type SpaceSlot = std::sync::Arc<std::sync::OnceLock<SpaceResult>>;

const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

enum SpaceProbe {
    Checking { slot: SpaceSlot, deadline: std::time::Instant },
    Ready(SpaceResult),
}

impl SpaceProbe {
    // A blocked filesystem call cannot be interrupted safely. Expire the
    // confirmation even if the first repaint after its deadline sees success.
    fn observe(&mut self, now: std::time::Instant, wake: impl FnOnce(std::time::Duration)) -> Option<SpaceResult> {
        let (slot, deadline) = match self {
            Self::Ready(result) => return Some(*result),
            Self::Checking { slot, deadline } => (slot, *deadline),
        };
        let result = if now >= deadline {
            Err(local::odin_storage::StorageError::SpaceUnknown)
        } else if let Some(result) = slot.get() {
            *result
        } else {
            wake(deadline - now);
            return None;
        };
        *self = Self::Ready(result);
        Some(result)
    }
}

// Allow one replacement while a disconnected volume is blocked, but never
// spawn an unbounded number of threads on repeated Cancel / Recheck.
struct ProbePermit(&'static std::sync::atomic::AtomicUsize);

impl ProbePermit {
    fn acquire(active: &'static std::sync::atomic::AtomicUsize) -> Option<Self> {
        use std::sync::atomic::Ordering::Relaxed;
        let previous = active.fetch_add(1, Relaxed);
        let permit = Self(active);
        // An excess reservation drops here, before starting any work.
        (previous < 2).then_some(permit)
    }
}

impl Drop for ProbePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn probe_space(selection: &Selection, dest: &std::path::Path, g: &model::InstalledGame, ctx: &egui::Context) -> SpaceProbe {
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unavailable = SpaceProbe::Ready(Err(local::odin_storage::StorageError::SpaceUnknown));
    let Some(permit) = ProbePermit::acquire(&ACTIVE) else { return unavailable };
    let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
    let slot = SpaceSlot::default();
    let (pending, copy, path, game, ctx) = (
        std::sync::Arc::downgrade(&slot),
        selection.clone(),
        dest.to_path_buf(),
        g.clone(),
        ctx.clone(),
    );
    if std::thread::Builder::new()
        .spawn(move || {
            if pending.strong_count() == 0 {
                return;
            }
            let result = copy.available(&game, &path);
            drop(permit);
            if let Some(slot) = pending.upgrade() {
                let _ = slot.set(result);
                ctx.request_repaint();
            }
        })
        .is_err()
    {
        return unavailable;
    }
    SpaceProbe::Checking { slot, deadline }
}

// A failed capacity check invalidates consent, not the selected paths.
// Identity or occupancy errors, however, require a fresh selection.
fn retry_probe(error: local::odin_storage::StorageError) -> bool {
    use local::odin_storage::StorageError::*;
    matches!(error, DownloadBusy | ReadOnly | PermissionDenied | SpaceUnknown | Full | Insufficient { .. })
}

fn still_confirmed(expected: u64, observed: Option<u64>) -> bool {
    observed == Some(expected)
}

pub(super) struct Review {
    visit: Visit,
    game: PathBuf,
    updated: Option<u64>,
    destination: PathBuf,
    selection: Selection,
    space: SpaceProbe,
    confirming: Option<u64>,
    size: u64,
    state: model::InstallState,
}

impl BigPicture {
    // Shared by the Cancel row and the controller Back handler.
    pub(in crate::bigpicture) fn cancel_move_review(&mut self) -> bool {
        let Page::GameManage(id) = self.page() else { return false };
        let Some(review) = self.manage.review.take() else { return false };
        if self.manage.app_id != Some(id) || self.page_since != review.visit.page {
            return false;
        }
        self.manage.next_focus = Some(Id::unique(("bp-manage-move", id, &review.destination)));
        self.focus.current = None;
        true
    }
}

fn contains_copy(rows: &[model::InstalledGame], id: AppId, root: &std::path::Path, canonical: &std::path::Path) -> bool {
    rows.iter().any(|row| row.app_id == id && (row.library == root || row.library == canonical))
}

fn fresh_confirmation(activated: bool, moved: bool, frame: u64, previous: u64) -> bool {
    activated && !moved && frame > previous
}

// Discovery can retain visible game rows even if other manifests on the
// volume failed to parse. A cached LibraryId alone cannot prove ownership.
fn complete_pair(incomplete: &[PathBuf], from: &std::path::Path, to: &std::path::Path) -> bool {
    !incomplete.iter().any(|root| root == from || root == to)
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    g: &model::InstalledGame,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
) {
    let id = g.app_id;
    let s = f.s;
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = Visit {
        account: f.app.state.steam_id,
        page: bp.page_since,
        frame: ui.ctx().cumulative_frame_nr(),
        wake: input.as_ref().map(Input::stamp),
    };
    // A game can begin launching while the live storage check is pending.
    let busy = busy || f.app.state.launching == Some(id) || f.app.exiting || f.app.demo
        || super::progress::worker_active(&f.app.state, id);
    let enabled = !busy
        && ui.is_enabled()
        && !bp.manage.confirm_uninstall
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && super::super::handoff::focused(ui.ctx());
    // The picker shows the configured path. The scanner may report the
    // same destination by its canonical root instead. No I/O in this loop.
    let complete = |dest: &std::path::Path, root: &std::path::Path| {
        let incomplete = &f.app.local.incomplete_scans;
        complete_pair(incomplete, &g.library, dest) && complete_pair(incomplete, &g.library, root)
    };
    let source_present = f.app.local.libraries.contains(&g.library);
    let scan_failed = bp.manage.review.as_ref().is_some_and(|r| !complete(&r.destination, r.selection.destination()));
    let had_review = bp.manage.review.is_some();
    let next = bp.manage.next_focus.take();
    let mut review = bp.manage.review.take().filter(|r| {
        enabled
            && !scan_failed
            && visit.follows(r.visit)
            && r.game == g.install_dir
            && r.updated == g.last_updated
            && r.size == g.size_on_disk
            && r.state == g.state
            && source_present && f.app.local.libraries.contains(&r.destination)
            && !contains_copy(&f.app.local.installations, id, &r.destination, r.selection.destination())
            && Selection::capture(&g.library, &r.destination).as_ref() == Ok(&r.selection)
    });
    if let Some(mut r) = review.take() {
        let Some(folder) = g.install_dir.file_name() else {
            return;
        };
        let target = r.destination.join("steamapps/common").join(folder);
        for label in [
            t!("Move from {path}", path = g.install_dir.display()),
            t!("Move to {path}", path = target.display()),
        ] {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &label,
                w::font(18.0 * s),
                f.t.text,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
        if next == Some(Id::unique(("move-cancel", id))) {
            bp.preferred = next;
            bp.focus.current = None;
        }
        let cancel = compact_row(
            bp,
            ui,
            f,
            Id::unique(("move-cancel", id)),
            row(*y),
            icons::X,
            t!("Cancel"),
            "",
        )
        .activated;
        *y += 66.0 * s;
        let probe = r.space.observe(std::time::Instant::now(), |delay| {
            ui.ctx().request_repaint_after(delay);
        });
        let probe = probe.as_ref();
        let status = match probe {
            None => t!("Checking storage…").to_string(),
            Some(Err(e)) => install_storage::message(*e).to_string(),
            Some(Ok(bytes)) => t!("{free} free", free = ui::bytes(*bytes)),
        };
        let confirm_hit = compact_row(
            bp,
            ui,
            f,
            Id::unique(("move-confirm", id, &r.destination)),
            row(*y),
            icons::DRIVES,
            if matches!(probe, Some(Err(_))) { t!("Recheck storage") } else { t!("Confirm move") },
            &status,
        );
        // Navigating to another action while the probe is pending withdraws
        // the click. Keep the fresh probe as information, never auto-submit it.
        if !confirm_hit.focused || confirm_hit.response.is_none() {
            r.confirming = None;
        }
        *y += 66.0 * s;
        // Even the first probe can discover a replacement card before the
        // next library scan. Never offer an in-place retry for that identity.
        let rejected = match (r.confirming, probe) {
            (_, Some(Err(error))) if !retry_probe(*error) => Some(install_storage::message(*error)),
            (Some(expected), Some(Ok(actual))) if !still_confirmed(expected, Some(*actual)) => {
                Some(t!("Storage or session changed. Review the move again."))
            }
            _ => None,
        };
        if cancel {
            bp.manage.review = Some(r);
            bp.cancel_move_review();
            ui.ctx().request_repaint();
        } else if let Some(message) = rejected {
            f.actions.push(extensions::Action::Toast(message.into()));
            bp.manage.next_focus = Some(Id::unique(("bp-manage-move", id, &r.destination)));
            ui.ctx().request_repaint();
        } else if r.confirming.is_some() && matches!(probe, Some(Ok(_))) {
            let back = Id::unique(("bp-manage-move", id, &r.destination));
            let send = || {
                f.app.client.send(Command::MoveGame {
                    game: g.clone(),
                    dest_library: r.destination,
                    selection: Ok(r.selection),
                })
            };
            let sent = match (input, visit.wake) {
                (Some(input), Some(stamp)) => input.if_current(stamp, send).is_some(),
                (None, None) => {
                    send();
                    true
                }
                _ => false,
            };
            if sent {
                bp.focus.current = Some(Id::unique(("bp-manage-fav", id)));
            } else {
                bp.manage.next_focus = Some(back);
                f.actions.push(extensions::Action::Toast(
                    t!("Storage or session changed. Review the move again.").into(),
                ));
                ui.ctx().request_repaint();
            }
        } else {
            // Capacity failures remain visible but withdraw consent.
            if matches!(probe, Some(Err(_))) {
                r.confirming = None;
            }
            // Recheck the live mounts and the exact space the user reviewed.
            // Only a later, still-current UI visit can dispatch the command.
            if fresh_confirmation(confirm_hit.activated, bp.focus.moved, visit.frame, r.visit.frame)
                && let Some(result) = probe
            {
                // A failed initial probe only offers a new check. Even if that
                // succeeds, the newly visible capacity still needs confirmation.
                r.confirming = result.as_ref().ok().copied();
                r.space = probe_space(&r.selection, &r.destination, g, ui.ctx());
                ui.ctx().request_repaint();
            }
            r.visit = visit;
            bp.manage.review = Some(r);
        }
        return;
    }

    if had_review && enabled {
        let message = if scan_failed {
            t!("Some library files could not be read. Check the drive and rescan.")
        } else {
            t!("Storage or session changed. Review the move again.")
        };
        f.actions.push(extensions::Action::Toast(message.into()));
    }
    let mut seen = std::collections::HashSet::new();
    for (dest, _) in bp.manage.move_targets.clone() {
        let choice = if source_present && f.app.local.libraries.contains(&dest) {
            Selection::capture(&g.library, &dest)
        } else {
            Err(local::odin_storage::StorageError::Unavailable)
        };
        let root = choice.as_ref().map_or(dest.as_path(), Selection::destination);
        if !seen.insert(root.to_owned()) {
            continue;
        }
        let occupied = contains_copy(&f.app.local.installations, id, &dest, root);
        let scanned = complete(&dest, root);
        let status = match &choice {
            Ok(_) if occupied => t!("Installed"),
            Err(e) => install_storage::message(*e),
            Ok(_) if !scanned => t!("Scan incomplete"),
            Ok(_) if busy => t!("Busy"),
            Ok(_) => t!("Review move"),
        };
        if next == Some(Id::unique(("bp-manage-move", id, &dest))) {
            bp.preferred = next;
            bp.focus.current = None;
        }
        let hit = compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-move", id, &dest)),
            Rect::from_min_size(pos2(left, *y), vec2(width, 58.0 * s)),
            icons::DRIVES,
            &t!("Move to {path}", path = dest.display()),
            status,
        );
        *y += 66.0 * s;
        if hit.activated
            && !had_review
            && !occupied
            && enabled
            && let Ok(selection) = choice
        {
            if !scanned {
                f.actions.push(extensions::Action::Toast(
                    t!("Some library files could not be read. Check the drive and rescan.").into(),
                ));
                continue;
            }
            // A probe cannot dispatch a move, even if
            // the page or owner changes while the mount probe is outstanding.
            let space = probe_space(&selection, &dest, g, ui.ctx());
            bp.manage.review = Some(Review {
                space,
                confirming: None,
                size: g.size_on_disk,
                state: g.state,
                visit,
                game: g.install_dir.clone(),
                updated: g.last_updated,
                destination: dest,
                selection,
            });
            bp.manage.next_focus = Some(Id::unique(("move-cancel", id)));
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
#[test]
fn review_expires_across_gaps_navigation_and_wake() {
    let (input, change) = Input::test_pair();
    let old = Visit {
        account: 17,
        page: 1.0,
        frame: 5,
        wake: Some(input.stamp()),
    };
    assert!(Visit { frame: 6, ..old }.follows(old));
    assert!(!Visit { frame: 7, ..old }.follows(old));
    assert!(!Visit { account: 19, ..old }.follows(old));
    assert!(!Visit { page: 2.0, ..old }.follows(old));
    change(crate::odin_resume::Action::PrepareForSleep);
    assert!(
        !Visit {
            wake: Some(input.stamp()),
            ..old
        }
        .follows(old)
    );
}

#[cfg(test)]
#[test]
fn move_confirmation_requires_fresh_matching_space() {
    assert!(!fresh_confirmation(true, true, 4, 3));
    assert!(!fresh_confirmation(true, false, 3, 3));
    assert!(fresh_confirmation(true, false, 4, 3));
    assert!(still_confirmed(4096, Some(4096)));
    assert!(!still_confirmed(4096, Some(2048)));
    assert!(!still_confirmed(4096, None));
}


#[cfg(test)]
#[test]
fn move_probe_keeps_capacity_errors_but_retires_changed_targets() {
    use local::odin_storage::StorageError::*;
    for error in [SpaceUnknown, Full, Insufficient { required: 4, available: 1 }, ReadOnly, PermissionDenied] {
        assert!(retry_probe(error));
    }
    for error in [Unavailable, GameMissing, Occupied, LibraryChanged, IdentityUnknown, UnsafeDirectory] {
        assert!(!retry_probe(error));
    }
}

#[cfg(test)]
#[test]
fn move_probe_deadline_cannot_revive_a_late_confirmation() {
    use local::odin_storage::StorageError::SpaceUnknown;
    let start = std::time::Instant::now();
    let deadline = start + PROBE_TIMEOUT;
    let slot = SpaceSlot::default();
    let mut probe = SpaceProbe::Checking { slot: slot.clone(), deadline };
    let mut wait = None;
    assert_eq!(probe.observe(start, |d| wait = Some(d)), None);
    assert_eq!(wait, Some(PROBE_TIMEOUT));
    slot.set(Ok(4096)).unwrap();
    let result = probe.observe(deadline, |_| panic!()).unwrap();
    assert_eq!(result, Err(SpaceUnknown));
    assert!(!still_confirmed(4096, result.ok()));
    assert_eq!(probe.observe(deadline, |_| panic!()), Some(Err(SpaceUnknown)));
    let mut fresh = SpaceProbe::Checking { slot, deadline };
    assert_eq!(fresh.observe(start, |_| panic!()), Some(Ok(4096)));
    assert_eq!(fresh.observe(deadline, |_| panic!()), Some(Ok(4096)));
}

#[cfg(test)]
#[test]
fn move_probe_limits_blocked_checks_and_returns_capacity() {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocked = ProbePermit::acquire(&COUNT).unwrap();
    let _retry = ProbePermit::acquire(&COUNT).unwrap();
    assert!(ProbePermit::acquire(&COUNT).is_none());
    drop(blocked);
    assert!(ProbePermit::acquire(&COUNT).is_some());
}

#[cfg(test)]
#[test]
fn move_review_requires_complete_scans_of_both_libraries() {
    use std::path::Path;
    let (a, b) = (Path::new("internal"), Path::new("card"));
    assert!(complete_pair(&["other".into()], a, b));
    assert!(!complete_pair(&[a.into()], a, b));
    assert!(!complete_pair(&[b.into()], a, b));

    let card = Path::new("/card");
    let canonical_card = Path::new("/run/media/card");
    let copy = model::InstalledGame {
        app_id: 42,
        name: String::new(),
        library: canonical_card.into(),
        install_dir: canonical_card.join("steamapps/common/Game"),
        size_on_disk: 10,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    assert!(contains_copy(std::slice::from_ref(&copy), 42, card, canonical_card));
    assert!(!contains_copy(std::slice::from_ref(&copy), 99, card, canonical_card));
}
