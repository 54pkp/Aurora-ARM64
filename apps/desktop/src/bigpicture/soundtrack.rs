//! Account-scoped local soundtrack transport. UI methods use only actor/manifest memory.
//! An accepted request is not playback evidence; only the worker's current readback is visible.
use crate::app::SteamApp;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod transport;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Transport {
    Pause,
    Resume,
    Next,
    Previous,
    Stop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlaybackIntent {
    Single,
    Album,
}
impl PlaybackIntent {
    #[cfg(any(target_os = "linux", test))]
    fn after_eof(self, index: usize, len: usize) -> Option<usize> {
        let next = index.checked_add(1)?;
        (self == Self::Album && next < len).then_some(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub app_id: u32,
    pub title: String,
    pub paused: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub generation: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct Grant {
    owner: u64,
    epoch: u64,
    catalog_turn: u64,
    app_id: u32,
    root: PathBuf,
    installed: (u64, Option<u64>, Option<u64>),
}

fn permitted_row(row: &model::InstalledGame, app_id: u32, root: &Path) -> bool {
    if row.app_id != app_id
        || row.state != model::InstallState::Installed
        || !row.library.is_absolute()
        || !root.is_absolute()
        || !local::soundtrack::is_valid_music_dir_path(root)
    {
        return false;
    }
    let Some(leaf) = root.file_name() else {
        return false;
    };
    let apps = row.library.join("steamapps");
    root == apps.join("music").join(leaf)
        && (row.install_dir == root || row.install_dir == apps.join("common").join(leaf))
}

fn grant(app: &SteamApp, id: u32, root: &Path) -> Option<Grant> {
    let state = &app.state;
    let owner = super::signed_recording_owner(app)?;
    if !state.has_current_catalog_license(id)
        || !state
            .apps
            .as_ref()?
            .get(&id)
            .is_some_and(|a| a.app_id == id && local::is_music_kind(&a.kind))
    {
        return None;
    }
    let mut rows = app.local.games.iter();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut rows = rows.chain(app.local.installations.iter());
    let row = rows.find(|row| {
        permitted_row(row, id, root) && app.local.libraries.contains(&row.library)
    })?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if app.local.incomplete_scans.contains(&row.library) {
        return None;
    }
    Some(Grant {
        owner,
        epoch: state.launch_epoch,
        catalog_turn: state.current_catalog_license.as_ref()?.turn,
        app_id: id,
        root: root.to_owned(),
        installed: (row.size_on_disk, row.last_updated, row.last_update_bytes),
    })
}

struct Active {
    grant: Grant,
    grant_seen_at: Instant,
    token: u64,
    view: Option<(Snapshot, Instant)>,
    pending: Option<PendingTransport>,
    // A manual skip rejected before any player replacement. Only a new
    // positive readback from that same generation can release its wait.
    #[cfg(any(target_os = "linux", test))]
    rejected_skip: Option<(PendingTransport, Instant)>,
    #[cfg(target_os = "linux")]
    child: Option<transport::Revoker>,
}
impl Active {
    fn new(grant: Grant, token: u64) -> Self {
        Self {
            grant,
            grant_seen_at: Instant::now(),
            token,
            view: None,
            pending: None,
            #[cfg(any(target_os = "linux", test))]
            rejected_skip: None,
            #[cfg(target_os = "linux")]
            child: None,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn album_end_is_current(&self, token: u64, grant: &Grant, now: Instant) -> bool {
        self.token == token
            && &self.grant == grant
            && self.pending.is_none()
            && now.checked_duration_since(self.grant_seen_at).is_some_and(|age| age <= FRESH)
    }

    // Never let an EOF race an admitted manual transport action or an old login,
    // catalogue/install grant, or worker. Clear the previous readback before
    // any filesystem check or replacement player can publish a new generation.
    #[cfg(any(target_os = "linux", test))]
    fn claim_album_end(&mut self, token: u64, grant: &Grant, now: Instant) -> bool {
        if !self.album_end_is_current(token, grant, now) {
            return false;
        }
        self.view = None;
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn defer_album_end_for_skip(
        &mut self,
        token: u64,
        grant: &Grant,
        generation: u64,
        now: Instant,
    ) -> bool {
        // A retiring player must never clear a replacement session.
        if self.token != token {
            return false;
        }
        let fresh = |when| now.checked_duration_since(when).is_some_and(|age| age <= FRESH);
        let defer = &self.grant == grant
            && fresh(self.grant_seen_at)
            && self.pending.is_some_and(|p| {
                p.generation == generation
                    && p.started_at.is_none()
                    && matches!(p.action, Transport::Next | Transport::Previous)
                    && fresh(p.queued_at)
                    && self.view.as_ref().is_some_and(|(v, seen)| {
                        fresh(*seen) && admitted(v, generation, p.action)
                    })
            });
        if !defer {
            // Close admission for the ended track under the same lock, before
            // advance rechecks the grant. No new command can enter the gap.
            self.view = None;
        }
        defer
    }

    // The internal view is the worker's admission proof. Do not publish it
    // while a different track/player or pause state is awaiting readback.
    fn published_view(&mut self, now: Instant) -> Option<&Snapshot> {
        let (view, seen) = self.view.as_ref()?;
        if now.checked_duration_since(*seen)? > FRESH {
            return None;
        }
        if let Some(pending) = self.pending {
            if !pending.is_confirmed(view, *seen)
                && !pending.has_post_deadline_toggle_readback(view, *seen)
            {
                return None;
            }
            self.pending = None;
        }
        Some(view)
    }

    #[cfg(any(target_os = "linux", test))]
    fn begin_pending(&mut self, generation: u64, action: Transport, now: Instant) -> bool {
        let Some(pending) = self.pending.as_mut().filter(|p| {
            p.generation == generation && p.action == action && p.started_at.is_none()
        }) else {
            return false;
        };
        // A refreshed view does not renew the lifetime of a queued press.
        let fresh = |when| now.checked_duration_since(when).is_some_and(|age| age <= FRESH);
        if !fresh(pending.queued_at)
            || !self.view.as_ref().is_some_and(|(v, seen)| {
                fresh(*seen) && admitted(v, generation, action)
            })
        {
            self.pending = None;
            return false;
        }
        pending.started_at = Some(now);
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn skip_ticket_current(&self, token: u64, grant: &Grant, ticket: PendingTransport, now: Instant) -> bool {
        self.token == token && &self.grant == grant
            && self.pending == Some(ticket) && self.rejected_skip.is_none()
            && matches!(ticket.action, Transport::Next | Transport::Previous)
            && ticket.started_at.is_some_and(|started| now >= started)
            && now.checked_duration_since(self.grant_seen_at).is_some_and(|age| age <= FRESH)
    }

    #[cfg(any(target_os = "linux", test))]
    fn skip_preflight_current(&self, token: u64, grant: &Grant, ticket: PendingTransport, now: Instant) -> bool {
        self.skip_ticket_current(token, grant, ticket, now)
            && now.checked_duration_since(ticket.queued_at).is_some_and(|age| age <= FRESH)
    }

    #[cfg(any(target_os = "linux", test))]
    fn reject_skip_preflight(&mut self, token: u64, grant: &Grant, ticket: PendingTransport, now: Instant) -> bool {
        // This is a refusal, not a confirmation or a new command. It may
        // happen after the queued deadline, but never under an expired grant.
        if !self.skip_ticket_current(token, grant, ticket, now) {
            return false;
        }
        self.view = None;
        self.rejected_skip = Some((ticket, now));
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn worker_readback(&mut self, token: u64, grant: &Grant, view: Option<Snapshot>, seen: Instant) -> bool {
        if self.token != token || &self.grant != grant {
            return false;
        }
        if let Some((ticket, rejected_at)) = self.rejected_skip {
            if self.pending != Some(ticket)
                || !seen.checked_duration_since(self.grant_seen_at).is_some_and(|age| age <= FRESH)
            {
                return false;
            }
            // No timeout, old cached snapshot or absent readback releases
            // the failed skip. The old player must prove its own current state.
            if !view.as_ref().is_some_and(|v| v.app_id == grant.app_id
                && v.generation == ticket.generation && seen > rejected_at)
            {
                self.view = None;
                return true;
            }
            self.rejected_skip = None;
            self.pending = None;
        }
        self.view = view.map(|view| (view, seen));
        if self.pending.is_some_and(|pending| {
            self.view.as_ref().is_some_and(|(view, at)| pending.is_confirmed(view, *at))
        }) {
            self.pending = None;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingTransport {
    generation: u64,
    action: Transport,
    queued_at: Instant,
    started_at: Option<Instant>,
}

impl PendingTransport {
    fn is_confirmed(self, view: &Snapshot, seen: Instant) -> bool {
        // The serial worker cannot publish a replacement track until that
        // player's readback succeeds. Do not treat later polls of the old
        // state, or a stale timestamp, as completion.
        self.started_at.is_some_and(|started| seen > started)
            && match self.action {
                Transport::Pause => view.generation == self.generation && view.paused,
                Transport::Resume => view.generation == self.generation && !view.paused,
                Transport::Next | Transport::Previous => view.generation > self.generation,
                Transport::Stop => false,
            }
    }

    fn has_post_deadline_toggle_readback(self, view: &Snapshot, seen: Instant) -> bool {
        // The serial worker has returned from Pause/Resume before polling this
        // same track. After the deadline, release the wait using its actual
        // state, never a guessed success. A skip still needs a new generation.
        matches!(self.action, Transport::Pause | Transport::Resume)
            && self.generation == view.generation
            && self.started_at
                .and_then(|started| seen.checked_duration_since(started))
                .is_some_and(|elapsed| elapsed >= FRESH)
    }
}
type Shared = Arc<Mutex<Option<Active>>>;
enum Request {
    Play(u64, Grant, PathBuf, Arc<local::soundtrack::SoundtrackAlbum>, PlaybackIntent),
    Command(u64, u64, Transport),
}
struct Service {
    tx: SyncSender<Request>,
    state: Shared,
}
static SERVICE: OnceLock<Option<Service>> = OnceLock::new();
static SEQUENCE: AtomicU64 = AtomicU64::new(1);
fn next_id() -> Option<u64> {
    SEQUENCE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .ok()
}
fn current(s: &Shared, token: u64) -> bool {
    s.lock()
        .is_ok_and(|v| v.as_ref().is_some_and(|a| a.token == token))
}
fn retire(s: &Shared, token: u64) {
    if let Ok(mut v) = s.lock()
        && v.as_ref().is_some_and(|a| a.token == token)
    {
        *v = None;
    }
}
const FRESH: Duration = Duration::from_secs(1);

fn service() -> Option<&'static Service> {
    SERVICE
        .get_or_init(|| {
            #[cfg(target_os = "linux")]
            {
                let (tx, rx) = std::sync::mpsc::sync_channel(8);
                let state: Shared = Arc::new(Mutex::new(None));
                let shared = state.clone();
                std::thread::Builder::new()
                    .name("local-soundtrack".into())
                    .spawn(move || transport::run(shared, rx))
                    .ok()?;
                Some(Service { tx, state })
            }
            #[cfg(not(target_os = "linux"))]
            {
                None
            }
        })
        .as_ref()
}

// Called even when the QAM is closed. A retired/replaced catalogue or install
// row immediately invalidates both outstanding reads and queued commands.
pub(super) fn observe(app: &SteamApp) -> bool {
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else {
        return false;
    };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    v.is_some()
}

fn retain_grant(active: &mut Option<Active>, read: impl FnOnce(&Grant) -> Option<Grant>) {
    if let Some(a) = active {
        if read(&a.grant).as_ref() == Some(&a.grant) {
            a.grant_seen_at = Instant::now();
        } else {
            *active = None;
        }
    }
}
pub(super) fn revoke() {
    if let Some(s) = SERVICE.get().and_then(Option::as_ref)
        && let Ok(mut v) = s.state.lock()
    {
        *v = None;
    }
}

pub(crate) fn snapshot(app: &SteamApp) -> Option<Snapshot> {
    let s = SERVICE.get()?.as_ref()?;
    let mut v = s.state.lock().ok()?;
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    v.as_mut()?.published_view(Instant::now()).cloned()
}

pub(crate) fn transport(app: &SteamApp, generation: u64, action: Transport) -> bool {
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else {
        return false;
    };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    retain_grant(&mut v, |old| grant(app, old.app_id, &old.root));
    let Some(a) = v.as_mut() else { return false };
    let now = Instant::now();
    if !a.published_view(now).is_some_and(|read| admitted(read, generation, action)) {
        return false;
    }
    if action == Transport::Stop {
        *v = None;
        return true;
    }
    if s.tx.try_send(Request::Command(a.token, generation, action)).is_err() {
        return false;
    }
    a.pending = Some(PendingTransport {
        generation, action, queued_at: now, started_at: None,
    });
    true
}
fn admitted(v: &Snapshot, g: u64, a: Transport) -> bool {
    g != 0
        && g == v.generation
        && match a {
            Transport::Pause => !v.paused,
            Transport::Resume => v.paused,
            Transport::Previous => v.can_previous,
            Transport::Next => v.can_next,
            Transport::Stop => true,
        }
}
pub(crate) fn play(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
    track: &Path,
) -> bool {
    request_play(app, app_id, album, track, PlaybackIntent::Single)
}

// Only an explicit Play Album action may call this. In particular, selecting
// a track (even the first row of a multi-track album) remains single play.
#[allow(dead_code)] // The separate detail-screen action is an integration follow-up.
pub(crate) fn play_album(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
) -> bool {
    album.tracks.first().is_some_and(|first| {
        request_play(app, app_id, album, &first.path, PlaybackIntent::Album)
    })
}

fn request_play(
    app: &SteamApp,
    app_id: u32,
    album: &Arc<local::soundtrack::SoundtrackAlbum>,
    track: &Path,
    intent: PlaybackIntent,
) -> bool {
    observe(app);
    let root = &album.root_dir;
    let Some(g) = grant(app, app_id, root) else {
        return false;
    };
    let Ok(rel) = track.strip_prefix(root) else {
        return false;
    };
    if rel.as_os_str().is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        || !local::soundtrack::is_supported_audio_file(rel)
    {
        return false;
    }
    let Some(s) = service() else { return false };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    let Some(token) = next_id() else { return false };
    if s.tx
        .try_send(Request::Play(token, g.clone(), rel.into(), Arc::clone(album), intent))
        .is_err()
    {
        return false;
    }
    *v = Some(Active::new(g, token));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_eof_progresses_only_explicit_albums_without_wrap() {
        assert_eq!(PlaybackIntent::Single.after_eof(0, 3), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 3), Some(1));
        assert_eq!(PlaybackIntent::Album.after_eof(1, 3), Some(2));
        assert_eq!(PlaybackIntent::Album.after_eof(2, 3), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 1), None);
        assert_eq!(PlaybackIntent::Album.after_eof(0, 0), None);
        assert_eq!(PlaybackIntent::Album.after_eof(usize::MAX, usize::MAX), None);
    }

    #[test]
    fn w52_album_end_needs_current_login_catalog_and_no_manual_action() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "fixture".into(), installed: (10, None, None),
        };
        let mut a = Active::new(grant.clone(), 5);
        let now = a.grant_seen_at;
        a.view = Some((Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false,
            can_next: true, can_previous: false, generation: 6,
        }, now));
        assert!(!a.claim_album_end(3, &grant, now));
        let reconnected = Grant { epoch: 7, ..grant.clone() };
        let refreshed = Grant { catalog_turn: 8, ..grant.clone() };
        let reinstall = Grant { installed: (10, Some(9), None), ..grant.clone() };
        let different_album = Grant { root: "other-fixture".into(), ..grant.clone() };
        for changed in [reconnected, refreshed, reinstall, different_album] {
            assert!(!a.claim_album_end(5, &changed, now));
        }
        assert!(!a.claim_album_end(5, &grant, now + FRESH + Duration::from_millis(1)));
        for action in [Transport::Pause, Transport::Resume, Transport::Next, Transport::Previous, Transport::Stop] {
            a.pending = Some(PendingTransport {
                generation: 6, action, queued_at: now, started_at: None,
            });
            assert!(!a.claim_album_end(5, &grant, now));
            assert!(a.view.is_some());
        }
        a.pending = None;
        assert!(a.claim_album_end(5, &grant, now + FRESH));
        assert!(a.view.is_none());
        // A cold replacement must recheck the same grant before unpausing.
        assert!(!a.album_end_is_current(5, &grant, now + FRESH + Duration::from_millis(1)));
        assert!(!admitted(&Snapshot {
            app_id: 4, title: "Next fixture".into(), paused: false,
            can_next: true, can_previous: true, generation: 7,
        }, 6, Transport::Next));
    }

    #[test]
    fn w52_album_eof_preserves_only_the_original_queued_skip() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for (action, has_next, has_previous) in [
            (Transport::Next, true, false),
            (Transport::Previous, false, true), // Last track: no automatic successor.
        ] {
            let mut active = Active::new(grant.clone(), 5);
            let now = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Synthetic outgoing track".into(),
                paused: false,
                can_next: has_next,
                can_previous: has_previous,
                generation: 6,
            };
            active.view = Some((view, now));
            let pending = PendingTransport {
                generation: 6, action, queued_at: now, started_at: None,
            };
            active.pending = Some(pending);
            assert!(active.defer_album_end_for_skip(5, &grant, 6, now));
            assert_eq!(active.pending, Some(pending));
            assert!(active.view.is_some()); // Proof only for the already queued worker command.
            assert!(active.published_view(now).is_none());
            assert!(active.begin_pending(6, action, now));
            assert!(!active.begin_pending(6, action, now));
        }

        let mut active = Active::new(grant.clone(), 8);
        let start = active.grant_seen_at;
        let view = Snapshot {
            app_id: 4,
            title: "Synthetic transition".into(),
            paused: false,
            can_next: true,
            can_previous: true,
            generation: 9,
        };
        let pending = PendingTransport {
            generation: 9, action: Transport::Previous, queued_at: start, started_at: None,
        };
        active.view = Some((view.clone(), start));
        active.pending = Some(pending);
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, start));
        assert!(active.view.is_some()); // Old retirement cannot hide a replacement.
        let later = start + FRESH + Duration::from_millis(1);
        active.grant_seen_at = later;
        active.view = Some((view.clone(), later));
        assert!(!active.defer_album_end_for_skip(8, &grant, 9, later)); // New polls cannot extend a press.
        assert!(active.view.is_none());

        for rejected in [
            None,
            Some(PendingTransport { action: Transport::Pause, ..pending }),
            Some(PendingTransport { generation: 10, ..pending }),
            Some(PendingTransport { started_at: Some(start), ..pending }),
        ] {
            active.grant_seen_at = start;
            active.view = Some((view.clone(), start));
            active.pending = rejected;
            assert!(!active.defer_album_end_for_skip(8, &grant, 9, start));
            assert!(active.view.is_none()); // No new admission after EOF classification.
        }

        active.view = Some((view, start));
        active.pending = Some(pending);
        let replaced_grant = Grant { catalog_turn: 7, ..grant };
        assert!(!active.defer_album_end_for_skip(8, &replaced_grant, 9, start));
        assert!(active.view.is_none());
    }

    #[test]
    fn w52_soundtrack_readback_retires_controls_while_transport_is_pending() {
        let grant = Grant {
            owner: 1, epoch: 1, catalog_turn: 1, app_id: 2,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let start = Instant::now();
        let later = start + Duration::from_millis(10);
        let playing = Snapshot {
            app_id: 2, title: "Track A".into(), paused: false,
            can_next: true, can_previous: false, generation: 6,
        };
        active.view = Some((playing.clone(), start));
        assert_eq!(active.published_view(start), Some(&playing));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Pause, queued_at: start, started_at: None,
        });
        // Neither a matching earlier poll nor later unchanged truth settles
        // the pause. Only what the worker verifies after dispatch can do so.
        assert!(active.published_view(start).is_none());
        let paused = Snapshot { paused: true, ..playing.clone() };
        active.view = Some((paused.clone(), later));
        assert!(active.published_view(later).is_none());
        active.view = Some((playing.clone(), start));
        assert!(!active.begin_pending(7, Transport::Pause, start));
        assert!(!active.begin_pending(6, Transport::Resume, start));
        assert!(active.begin_pending(6, Transport::Pause, start));
        assert!(!active.begin_pending(6, Transport::Pause, later));
        active.view = Some((playing.clone(), later));
        assert!(active.published_view(later).is_none());
        active.view = Some((paused.clone(), start));
        assert!(active.published_view(later).is_none());
        active.view = Some((paused.clone(), later));
        assert_eq!(active.published_view(later), Some(&paused));
        assert!(active.pending.is_none());

        let after = later + Duration::from_millis(10);
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Resume, queued_at: later, started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Resume, later));
        active.view = Some((paused.clone(), after));
        assert!(active.published_view(after).is_none());
        active.view = Some((playing.clone(), after));
        assert_eq!(active.published_view(after), Some(&playing));

        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: later, started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Next, after));
        let after = after + Duration::from_millis(10);
        active.view = Some((paused, after));
        assert!(active.published_view(after).is_none());
        // The replacement must itself read back from the verified player.
        active.view = None;
        assert!(active.published_view(after).is_none());
        let next = Snapshot { title: "Track B".into(), generation: 7, ..playing };
        active.view = Some((next.clone(), after));
        assert_eq!(active.published_view(after), Some(&next));
        assert!(active.published_view(after + FRESH + Duration::from_millis(1)).is_none());
        let expired = after + FRESH + Duration::from_millis(1);
        active.pending = Some(PendingTransport {
            generation: 7, action: Transport::Pause, queued_at: after, started_at: None,
        });
        active.view = Some((next.clone(), expired));
        assert!(!active.begin_pending(7, Transport::Pause, expired));
        assert!(active.pending.is_none());
        assert_eq!(active.published_view(expired), Some(&next));
        let mut retired = Some(active);
        retain_grant(&mut retired, |_| None);
        assert!(retired.is_none());
        assert!(Active::new(grant, 9).published_view(after).is_none());
    }
    #[test]
    fn w52_wrong_toggle_readback_releases_only_after_same_track_deadline() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for (action, paused) in [(Transport::Pause, false), (Transport::Resume, true)] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Current synthetic track".into(),
                paused,
                can_next: true,
                can_previous: true,
                generation: 6,
            };
            active.view = Some((view.clone(), start));
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: start, started_at: None,
            });
            assert!(active.begin_pending(6, action, start));
            let deadline = start + FRESH;
            active.view = Some((view.clone(), deadline - Duration::from_millis(1)));
            assert!(active.published_view(deadline).is_none()); // Old poll: clock alone proves nothing.
            active.view = None;
            assert!(active.published_view(deadline).is_none()); // No player truth.
            active.view = Some((Snapshot { generation: 7, ..view.clone() }, deadline));
            assert!(active.published_view(deadline).is_none()); // Different track.
            active.view = Some((view.clone(), deadline));
            assert_eq!(active.published_view(deadline), Some(&view)); // Still unpaused/paused, respectively.
            assert!(active.pending.is_none());
        }
    }

    #[test]
    fn w52_refused_skip_releases_only_original_new_readback_and_never_confirms_switch() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        for action in [Transport::Previous, Transport::Next] {
            for paused in [false, true] {
                let mut active = Active::new(grant.clone(), 5);
                let start = active.grant_seen_at;
                let view = Snapshot {
                    app_id: 4, title: "Fixture".into(), paused,
                    can_previous: true, can_next: true, generation: 6,
                };
                active.view = Some((view.clone(), start));
                active.pending = Some(PendingTransport {
                    generation: 6, action, queued_at: start, started_at: None,
                });
                assert!(active.begin_pending(6, action, start));
                let ticket = active.pending.unwrap();
                let expiry = start + FRESH + Duration::from_millis(1);
                active.grant_seen_at = expiry; // UI grant can refresh; the press cannot.
                assert!(!active.skip_preflight_current(5, &grant, ticket, expiry));
                assert!(active.reject_skip_preflight(5, &grant, ticket, expiry));
                assert!(!active.reject_skip_preflight(5, &grant, ticket, expiry));
                assert!(active.published_view(expiry).is_none());
                assert!(active.worker_readback(5, &grant, Some(view.clone()), expiry));
                assert!(active.published_view(expiry).is_none()); // Not a new poll.
                let later = expiry + Duration::from_millis(1);
                assert!(active.worker_readback(5, &grant, None, later));
                assert!(active.published_view(later).is_none());
                assert!(active.worker_readback(5, &grant, Some(Snapshot {
                    generation: 7, ..view.clone()
                }), later));
                assert!(active.published_view(later).is_none());
                assert!(!active.worker_readback(7, &grant, Some(view.clone()), later));
                assert!(!active.worker_readback(5, &Grant { epoch: 9, ..grant.clone() }, Some(view.clone()), later));
                assert_eq!(active.pending, Some(ticket));
                assert!(active.worker_readback(5, &grant, Some(view.clone()), later));
                assert_eq!(active.published_view(later), Some(&view));
                assert!(active.pending.is_none());
                assert!(active.rejected_skip.is_none());
                assert!(!ticket.is_confirmed(&view, later));
                assert!(!active.skip_ticket_current(5, &grant, ticket, later));
                // Same-generation actions may enter only after that actual readback.
                assert!(admitted(active.published_view(later).unwrap(), 6, action));
            }
        }
    }

    #[test]
    fn w52_skip_handoff_checks_original_ticket_and_grant_not_new_poll_deadline() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let mut active = Active::new(grant.clone(), 5);
        let start = active.grant_seen_at;
        active.view = Some((Snapshot {
            app_id: 4, title: "Fixture".into(), paused: false, can_previous: true,
            can_next: true, generation: 6,
        }, start));
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Next, queued_at: start, started_at: None,
        });
        assert!(active.begin_pending(6, Transport::Next, start));
        let ticket = active.pending.unwrap();
        assert!(active.skip_preflight_current(5, &grant, ticket, start + FRESH));
        assert!(!active.skip_preflight_current(9, &grant, ticket, start));
        for wrong in [
            Grant { owner: 9, ..grant.clone() },
            Grant { catalog_turn: 9, ..grant.clone() },
            Grant { root: "other".into(), ..grant.clone() },
        ] {
            assert!(!active.skip_preflight_current(5, &wrong, ticket, start));
            assert!(!active.reject_skip_preflight(5, &wrong, ticket, start));
        }
        for wrong in [
            PendingTransport { generation: 7, ..ticket },
            PendingTransport { action: Transport::Previous, ..ticket },
            PendingTransport { queued_at: start + Duration::from_nanos(1), ..ticket },
        ] {
            assert!(!active.skip_preflight_current(5, &grant, wrong, start + FRESH));
            assert!(!active.reject_skip_preflight(5, &grant, wrong, start));
        }
        let later = start + FRESH + Duration::from_millis(1);
        assert!(!active.reject_skip_preflight(5, &grant, ticket, later)); // Grant stale.
        active.grant_seen_at = later;
        assert!(!active.skip_preflight_current(5, &grant, ticket, later));
        assert!(active.skip_ticket_current(5, &grant, ticket, later)); // Already admitted cold readback.
        // Failure after real handoff must not use the preflight-only refusal entry.
        let next = Snapshot {
            app_id: 4, title: "Fixture next".into(), paused: false,
            can_previous: true, can_next: false, generation: 7,
        };
        assert!(active.worker_readback(5, &grant, Some(next.clone()), later));
        assert_eq!(active.published_view(later), Some(&next));
        assert!(active.pending.is_none());
        assert!(!active.reject_skip_preflight(5, &grant, ticket, later));
    }

    #[test]
    fn w52_skip_cannot_release_on_old_track_after_toggle_deadline() {
        let grant = Grant {
            owner: 1,
            epoch: 2,
            catalog_turn: 3,
            app_id: 4,
            root: "synthetic".into(),
            installed: (1, None, None),
        };
        for action in [Transport::Next, Transport::Previous] {
            let mut active = Active::new(grant.clone(), 5);
            let start = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4,
                title: "Outgoing synthetic track".into(),
                paused: false,
                can_next: true,
                can_previous: true,
                generation: 6,
            };
            active.view = Some((view.clone(), start));
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: start, started_at: None,
            });
            assert!(active.begin_pending(6, action, start));
            let later = start + FRESH + Duration::from_millis(1);
            active.view = Some((view.clone(), later));
            assert!(active.published_view(later).is_none());
            assert!(active.pending.is_some());
            let next = Snapshot { generation: 7, ..view };
            active.view = Some((next.clone(), later));
            assert_eq!(active.published_view(later), Some(&next));
            assert!(active.pending.is_none());
        }
    }

    #[test]
    fn w44_transport_is_bound_to_observed_track_and_buttons() {
        let view = Snapshot {
            app_id: 1,
            title: "fixture".into(),
            paused: false,
            can_next: true,
            can_previous: false,
            generation: 3,
        };
        assert!(admitted(&view, 3, Transport::Pause));
        for a in [Transport::Stop, Transport::Pause, Transport::Next] {
            assert!(!admitted(&view, 2, a));
        }
        assert!(!admitted(&view, 3, Transport::Previous));
        assert!(!admitted(&view, 3, Transport::Resume));
    }
    #[test]
    fn w52_same_path_install_refresh_retires_the_old_soundtrack_grant() {
        let grant = Grant {
            owner: 4, epoch: 5, catalog_turn: 1, app_id: 9,
            root: "fixture".into(), installed: (100, Some(1), None),
        };
        let mut active = Some(Active::new(grant.clone(), 8));
        retain_grant(&mut active, |g| Some(g.clone()));
        assert_eq!(active.as_ref().map(|a| a.token), Some(8));
        retain_grant(&mut active, |g| Some(Grant { installed: (100, Some(2), None), ..g.clone() }));
        assert!(active.is_none());
        retain_grant(&mut active, |_| Some(grant));
        assert!(active.is_none());
    }

    #[test]
    fn w44_old_worker_cannot_retire_new_account_grant() {
        let g = Grant {
            owner: 4,
            epoch: 5,
            catalog_turn: 1,
            app_id: 9,
            root: "fixture".into(),
            installed: (100, Some(1), None),
        };
        let s = Arc::new(Mutex::new(Some(Active::new(g, 8))));
        retire(&s, 7);
        assert!(current(&s, 8));
        retire(&s, 8);
        assert!(!current(&s, 8));
    }
}
