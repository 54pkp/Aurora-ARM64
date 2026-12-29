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
    token: u64,
    view: Option<(Snapshot, Instant)>,
    #[cfg(target_os = "linux")]
    child: Option<transport::Revoker>,
}
impl Active {
    fn new(grant: Grant, token: u64) -> Self {
        Self {
            grant,
            token,
            view: None,
            #[cfg(target_os = "linux")]
            child: None,
        }
    }
}
type Shared = Arc<Mutex<Option<Active>>>;
enum Request {
    Play(u64, Grant, PathBuf, Arc<local::soundtrack::SoundtrackAlbum>),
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
    if active
        .as_ref()
        .is_some_and(|a| read(&a.grant).as_ref() != Some(&a.grant))
    {
        *active = None;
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
    observe(app);
    let s = SERVICE.get()?.as_ref()?;
    let v = s.state.lock().ok()?;
    let (view, seen) = v.as_ref()?.view.as_ref()?;
    (seen.elapsed() <= FRESH).then(|| view.clone())
}

pub(crate) fn transport(app: &SteamApp, generation: u64, action: Transport) -> bool {
    observe(app);
    let Some(s) = SERVICE.get().and_then(Option::as_ref) else {
        return false;
    };
    let Ok(mut v) = s.state.lock() else {
        return false;
    };
    let Some(a) = v.as_ref() else { return false };
    let Some((read, t)) = a.view.as_ref() else {
        return false;
    };
    if t.elapsed() > FRESH || !admitted(read, generation, action) {
        return false;
    }
    if action == Transport::Stop {
        *v = None;
        return true;
    }
    s.tx.try_send(Request::Command(a.token, generation, action))
        .is_ok()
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
        .try_send(Request::Play(token, g.clone(), rel.into(), Arc::clone(album)))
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
