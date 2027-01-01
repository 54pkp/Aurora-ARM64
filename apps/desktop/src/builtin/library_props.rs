//! The game Properties window (a separate OS window, like Steam's).

use ui::widgets::EditMenu;
use super::{GameSettings, Library};
use client::Command;
use egui::{Align, Layout, Margin, Sense, Ui, vec2};
use extensions::{Action, Ctx};
use i18n::t;
use model::{AppId, InstalledGame, OwnedApp, art};
use crate::local_art::{ChangeError, ChangeReceipt, ChangeWrite};
use std::sync::{Arc, Mutex};
use store::events::WorkshopItem as RemoteItem;
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum PropTab {
    #[default]
    General,
    Updates,
    Files,
    Betas,
    Dlc,
    Controller,
    Workshop,
    Notes,
    Privacy,
    Customization,
}

// The legacy global prefs snapshot and the account-scoped receipt are different
// stores. Keep the originals separately so switching users or autosaving cannot
// turn one person's explicit override (including zero) into another's default.
type InputRecords = std::collections::BTreeMap<AppId, crate::app::SteamInputRecord>;
struct InputWrite {
    token: u64, app: AppId, old: u8, mode: u8, revision: u64, last_frame: u64,
    rx: std::sync::mpsc::Receiver<std::io::Result<crate::app::SteamInputStage>>,
}
type InputRecoveryKey = (model::SteamId, u64, AppId, u64);
type InputRecoveryResult = std::io::Result<Option<crate::app::SteamInputRecord>>;

struct InputRecovery {
    key: InputRecoveryKey,
    // Retain a completed failed attempt until another visit rather than
    // issuing a new disk read on each paint.
    rx: Option<std::sync::mpsc::Receiver<InputRecoveryResult>>,
}

#[derive(Default)]
pub(super) struct SteamInputProperties {
    pub(super) scope: Option<(model::SteamId,u64)>,
    records: Option<InputRecords>,
    // Unconfigured previews may expose legacy controls but never authorize an Odin launch.
    owner_read_confirmed: bool,
    loading: Option<std::sync::mpsc::Receiver<std::io::Result<InputRecords>>>,
    pending: Option<InputWrite>,
    serial: u64,
    retry_visit: Option<u64>,
    unverified: std::collections::BTreeSet<AppId>,
    recovery: Option<InputRecovery>,
    #[cfg(test)] root: Option<std::path::PathBuf>,
}
impl SteamInputProperties {
    fn root(&self) -> Option<std::path::PathBuf> {
        #[cfg(test)] { self.root.clone() }
        #[cfg(not(test))] {
            client::store::preview_root().is_none().then(client::store::config_dir_for_read)
        }
    }
}

impl Library {
    pub(super) fn bind_game_input(&mut self, scope: Option<(model::SteamId,u64)>) {
        self.steam_input_properties.loading = None;
        self.steam_input_properties.owner_read_confirmed = false;
        self.steam_input_properties.pending = None;
        self.steam_input_properties.recovery = None;
        self.steam_input_properties.unverified.clear();
        let records = self.steam_input_properties.records.take().unwrap_or_default();
        for (id,(library,client)) in std::mem::take(&mut self.steam_input_legacy.before) {
            if let Some(r) = records.get(&id) {
                if let Some(settings) = self.games.get_mut(&id) && settings.controller == r.mode {
                    settings.controller = library;
                }
                if client::app_controller(id) == r.mode && client != r.mode {
                    client::set_app_controller(id,client);
                }
            }
        }
        for id in std::mem::take(&mut self.steam_input_legacy.transient) {
            super::SteamInputLegacy::strip_blank(id,&mut self.games);
        }
        self.steam_input_legacy.projected.clear();
        self.steam_input_properties.scope = scope;
        self.steam_input_properties.retry_visit = None;
        let Some((owner,_)) = scope else { return };
        let Some(root) = self.steam_input_properties.root() else {
            // No durable backend in an unconfigured fixture or private preview.
            // Legacy readback is still useful; edits fail closed.
            self.steam_input_properties.records = Some(Default::default());
            return;
        };
        let (tx,rx) = std::sync::mpsc::channel();
        let repaint = self.egui.clone();
        if std::thread::Builder::new().name("per-game-input-load".into()).spawn(move || {
            let _ = tx.send(crate::app::load_steam_input_records(&root,owner));
            if let Some(ctx) = repaint { ctx.request_repaint(); }
        }).is_ok() { self.steam_input_properties.loading = Some(rx); }
    }

    fn project_game_input(&mut self, app: AppId, value: u8) {
        let library = self.games.get(&app).map_or(0, |s| s.controller);
        let client = client::app_controller(app);
        self.steam_input_legacy.remember(app,library,client,value,self.games.contains_key(&app));
        self.settings_mut(app).controller = value;
        if client != value { client::set_app_controller(app,value); }
    }

    #[cfg(test)]
    pub(super) fn bind_game_input_test_root(&mut self, state: &client::State, root: &std::path::Path) {
        self.steam_input_properties.root = Some(root.to_owned());
        self.bind_game_input(Some((state.steam_id, state.launch_epoch)));
    }

    #[cfg(test)]
    pub(super) fn await_game_input_test_load(&mut self, state: &client::State, app: AppId)
        -> Option<crate::app::SteamInputRecord>
    {
        let result = self.steam_input_properties.loading.take().expect("private input loader started")
            .recv_timeout(std::time::Duration::from_secs(5)).expect("private input loader replied");
        let observed = result.as_ref().ok().and_then(|records| records.get(&app)).copied();
        // Return the worker's actual result to the normal owner/epoch-checked consumer.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(result).expect("install private input result");
        self.steam_input_properties.loading = Some(rx);
        self.poll_game_input_load(state);
        observed
    }

    pub(super) fn poll_game_input_load(&mut self, state: &client::State) {
        if let Some(slot) = self.steam_input_properties.pending.as_ref()
            && self.egui.as_ref().is_some_and(|ctx| ctx.cumulative_frame_nr() > slot.last_frame.saturating_add(2))
        {
            // A staged file has no effect until its own sheet finishes it.
            self.steam_input_properties.pending = None;
        }
        let Some(rx) = &self.steam_input_properties.loading else { return };
        let result = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(std::io::Error::other("controller policy load interrupted")),
            Ok(result) => result,
        };
        self.steam_input_properties.loading = None;
        if self.account != Some(state.steam_id) || client::family::viewer(state) != self.account
            || self.steam_input_properties.scope != Some((state.steam_id,state.launch_epoch)) { return; }
        if let Ok(records) = result {
            for (&id, record) in &records { self.project_game_input(id,record.mode); }
            self.steam_input_properties.records = Some(records);
            self.steam_input_properties.owner_read_confirmed = true;
        } // Unreadable is not missing: retain legacy values and block writes.
        if let Some(ctx) = &self.egui { ctx.request_repaint(); }
    }

    pub(crate) fn observe_game_input(&mut self, state: &client::State, owner: model::SteamId, app: AppId, visit: u64) -> bool {
        let data = &mut self.steam_input_properties;
        let key = (owner, state.launch_epoch, app, visit);
        if data.recovery.as_ref().is_some_and(|read| read.key != key) {
            // A response to another controller sheet is not its successor's
            // evidence, even when both views ultimately belong to one owner.
            data.recovery = None;
        }
        if !self.game_input_scope_current(state, owner, app) {
            self.steam_input_properties.recovery = None;
            return false;
        }
        if self.steam_input_properties.loading.is_none() && self.steam_input_properties.records.is_none()
            && self.steam_input_properties.retry_visit != Some(visit)
        {
            self.bind_game_input(Some((owner, state.launch_epoch)));
            self.steam_input_properties.retry_visit = Some(visit);
        }
        if self.steam_input_properties.unverified.contains(&app) {
            self.recover_game_input(key);
        }
        self.game_input_ready(state, owner, app)
    }

    fn recover_game_input(&mut self, key: InputRecoveryKey) {
        let (owner, _, app, _) = key;
        let data = &mut self.steam_input_properties;
        if data.recovery.is_none() {
            let Some(root) = data.root() else { return };
            let (tx, rx) = std::sync::mpsc::channel();
            let repaint = self.egui.clone();
            let started = std::thread::Builder::new().name("per-game-input-readback".into()).spawn(move || {
                let result = crate::app::load_steam_input_records(&root, owner)
                    .map(|mut records| records.remove(&app));
                let _ = tx.send(result);
                if let Some(ctx) = repaint { ctx.request_repaint(); }
            }).is_ok();
            data.recovery = Some(InputRecovery { key, rx: started.then_some(rx) });
            return;
        }

        let Some(read) = &mut data.recovery else { return };
        let Some(rx) = &read.rx else { return };
        let result = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            other => other,
        };
        read.rx = None;
        let Ok(Ok(record)) = result else { return };
        let Some(map) = &mut data.records else { return };
        if let Some(record) = record {
            map.insert(app, record);
        } else if map.contains_key(&app) {
            // A known record unexpectedly vanished; absence is not a receipt
            // for Inherit, and must not reset the last verified projection.
            return;
        }
        data.unverified.remove(&app);
        self.steam_input_properties.recovery = None;
        if let Some(record) = record { self.project_game_input(app, record.mode); }
        if let Some(ctx) = &self.egui { ctx.request_repaint(); }
    }

    fn game_input_scope_current(&self, state: &client::State, owner: model::SteamId, app: AppId) -> bool {
        app != 0 && client::family::viewer(state) == Some(owner) && self.account == Some(owner)
            && state.launch_epoch != 0
            && self.steam_input_properties.scope == Some((owner, state.launch_epoch))
    }

    pub(crate) fn game_input_ready(&self, state: &client::State, owner: model::SteamId, app: AppId) -> bool {
        self.game_input_scope_current(state, owner, app)
            && !self.steam_input_properties.unverified.contains(&app)
            && self.steam_input_properties.records.as_ref().is_some_and(|map|
                map.get(&app).is_none_or(|r| r.mode == client::app_controller(app)))
    }

    // Odin Play and Retry share this final read, after validating the exact
    // installation. A verified empty record set retains legacy tri-state
    // semantics; missing/unreadable storage is not a verified empty set.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn selected_game_input(&self, state: &client::State, app: AppId) -> Option<u8> {
        let data = &self.steam_input_properties;
        if !self.game_input_ready(state, state.steam_id, app)
            || data.pending.as_ref().is_some_and(|write| write.app == app)
            || !data.owner_read_confirmed
        { return None; }
        let mode = data.records.as_ref()?.get(&app).map_or_else(
            || self.games.get(&app).map_or(0, |legacy| legacy.controller),
            |record| record.mode,
        );
        (mode <= 2).then_some(mode)
    }

    pub(crate) fn mask_game_input_mirror(&self, cfg: &mut client::ControllerSettings) {
        self.steam_input_legacy.mask_client(cfg);
    }

    pub(crate) fn stage_game_input(&mut self, state: &client::State, owner: model::SteamId, app: AppId,
        old: u8, mode: u8, revision: u64, frame: u64) -> Option<u64> {
        if mode > 2 || old == mode || !self.game_input_ready(state,owner,app)
            || client::app_controller(app) != old || client::preferences_revision() != revision {
            return None;
        }
        let data = &mut self.steam_input_properties;
        if data.pending.as_ref().is_some_and(|p| frame <= p.last_frame.saturating_add(1)) {
            return None;
        }
        let before = data.records.as_ref()?.get(&app).copied();
        let root = data.root()?;
        let serial = data.serial.checked_add(1)?;
        let (tx,rx) = std::sync::mpsc::channel();
        let repaint = self.egui.clone();
        std::thread::Builder::new().name("per-game-input-stage".into()).spawn(move || {
            let _ = tx.send(crate::app::SteamInputStage::prepare(&root,owner,app,before,mode));
            if let Some(ctx) = repaint { ctx.request_repaint(); }
        }).ok()?;
        data.serial = serial;
        data.pending = Some(InputWrite { token:serial,app,old,mode,revision,last_frame:frame,rx });
        Some(serial)
    }

    /// None: still staging. Only one tiny per-app file is committed here; no
    /// settings collection, registry or Library is serialized on the paint path.
    pub(crate) fn finish_game_input(&mut self, state: &client::State, owner: model::SteamId, app: AppId,
        token: u64, frame: u64) -> Option<bool> {
        self.finish_game_input_with(state, owner, app, token, frame, crate::app::SteamInputStage::finish)
    }

    fn finish_game_input_with(&mut self, state: &client::State, owner: model::SteamId, app: AppId,
        token: u64, frame: u64, finish: impl FnOnce(crate::app::SteamInputStage) -> std::io::Result<crate::app::SteamInputRecord>) -> Option<bool> {
        let Some(ticket) = self.steam_input_properties.pending.as_ref() else { return Some(false); };
        if ticket.token != token { return Some(false); }
        if ticket.app != app || !self.game_input_ready(state,owner,app) {
            self.steam_input_properties.pending = None;
            return Some(false);
        }
        let Some(p) = &mut self.steam_input_properties.pending else { return Some(false); };
        if client::preferences_revision() != p.revision || client::app_controller(app) != p.old
            || frame > p.last_frame.saturating_add(1) { self.steam_input_properties.pending = None; return Some(false); }
        p.last_frame = frame;
        let mode = p.mode;
        let revision = p.revision;
        let stage = match p.rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(_) => None,
            Ok(result) => result.ok(),
        };
        self.steam_input_properties.pending = None;
        let Some(stage) = stage else { return Some(false); };
        let Ok(record) = finish(stage) else {
            // The file could already have been replaced. Keep the last
            // verified value in both mirrors, but do not stage from it again.
            self.steam_input_properties.unverified.insert(app);
            return Some(false);
        };
        if record.mode != mode || client::preferences_revision() != revision {
            self.steam_input_properties.unverified.insert(app);
            return Some(false);
        }
        self.project_game_input(app,mode);
        self.steam_input_properties.records.as_mut()?.insert(app,record);
        Some(true)
    }
}

#[test]
fn m34f_steam_input_staged_token_rejects_reentry_wrong_game_login_and_stale_frame() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
    let owner = 391_u64;
    let app = 4_194_963_201_u32;
    let mut state = client::State::default();
    state.steam_id = owner;
    state.account = "synthetic".into();
    state.phase = client::state::Phase::LoggedIn;
    state.launch_epoch = 4;
    let mut lib = Library::default();
    lib.account = Some(owner);
    lib.steam_input_properties.scope = Some((owner,4));
    lib.steam_input_properties.root = Some(root.path().to_path_buf());
    lib.steam_input_properties.records = Some(Default::default());
    let old = client::app_controller(app);
    let desired = if old == 1 { 0 } else { 1 };
    let rev = client::preferences_revision();
    // Finish background staging without applying it. The same production
    // stage is returned through the receiver after changing the live scope.
    let await_stage = |lib: &mut Library| {
        let pending = lib.steam_input_properties.pending.as_mut().unwrap();
        let stage = pending.rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().unwrap();
        let (tx,rx) = std::sync::mpsc::channel();
        assert!(tx.send(Ok(stage)).is_ok());
        pending.rx = rx;
    };
    let token = lib.stage_game_input(&state,owner,app,old,desired,rev,10).unwrap();
    assert!(lib.stage_game_input(&state,owner,app,old,desired,rev,10).is_none());
    assert_eq!(client::app_controller(app),old);
    await_stage(&mut lib);
    assert_eq!(lib.finish_game_input(&state,owner,app+1,token,11),Some(false));
    assert_eq!(lib.finish_game_input(&state,owner,app,token,11),Some(false));
    let token = lib.stage_game_input(&state,owner,app,old,desired,rev,12).unwrap();
    await_stage(&mut lib);
    state.launch_epoch = 5;
    assert_eq!(lib.finish_game_input(&state,owner,app,token,12),Some(false));
    state.launch_epoch = 4;
    let token = lib.stage_game_input(&state,owner,app,old,desired,rev,16).unwrap();
    await_stage(&mut lib);
    assert_eq!(lib.finish_game_input(&state,owner,app,token,18),Some(false));
    assert!(crate::app::load_steam_input_records(root.path(),owner).unwrap().is_empty());
    assert_eq!(client::app_controller(app),old);

    // A newly corrupted target rejects the actual pending edit even while
    // the two runtime tables still agree. No inverse write or overwrite.
    let token = lib.stage_game_input(&state,owner,app,old,desired,rev,20).unwrap();
    await_stage(&mut lib);
    let target = root.path().join(format!("steam-input-v1-{owner}")).join(format!("{app}.json"));
    std::fs::write(&target,b"broken fixture").unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&target,std::fs::Permissions::from_mode(0o600)).unwrap(); }
    assert_eq!(lib.finish_game_input(&state,owner,app,token,21),Some(false));
    assert_eq!(client::app_controller(app),old);
    assert_eq!(client::controller_settings().app_overrides.get(&app).copied().unwrap_or(0),old);
    assert_eq!(std::fs::read(target).unwrap(),b"broken fixture");
}

#[test]
fn m34f_steam_input_library_cold_projection_and_account_retirement() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
    let owner = 394_u64;
    let app = 4_194_963_211_u32;
    let old = client::app_controller(app);
    struct Restore(AppId,u8);
    impl Drop for Restore { fn drop(&mut self) { client::set_app_controller(self.0,self.1); } }
    let _restore = Restore(app,old);
    let desired = if old == 1 { 0 } else { 1 };
    let verified = crate::app::SteamInputStage::prepare(root.path(),owner,app,None,desired).unwrap().finish().unwrap();
    let mut state = client::State::default();
    state.steam_id = owner;
    state.launch_epoch = 7;
    state.phase = client::state::Phase::LoggedIn;
    state.account = "synthetic".into();
    let mut lib = Library::default();
    lib.account = Some(owner);
    lib.bind_game_input_test_root(&state, root.path());
    assert_eq!(lib.selected_game_input(&state, app), None, "no admission until this owner's result is consumed");
    assert_eq!(lib.await_game_input_test_load(&state, app), Some(verified));
    assert_eq!(lib.selected_game_input(&state, app), Some(desired));
    let other = app + 1;
    lib.settings_mut(other).controller = 2;
    assert_eq!(lib.selected_game_input(&state, other), Some(2), "verified record absence retains legacy override");
    lib.steam_input_properties.unverified.insert(app);
    assert_eq!(lib.selected_game_input(&state, app), None, "uncertain write affects exactly its AppID");
    assert_eq!(lib.selected_game_input(&state, other), Some(2));
    lib.steam_input_properties.unverified.remove(&app);
    state.launch_epoch += 1;
    assert_eq!(lib.selected_game_input(&state, app), None);
    state.launch_epoch -= 1;
    assert_eq!(lib.games[&app].controller,desired);
    assert_eq!(client::app_controller(app),desired);
    let mut mirror = client::controller_settings();
    lib.mask_game_input_mirror(&mut mirror);
    assert_eq!(mirror.app_overrides.get(&app).copied().unwrap_or(0),old);
    lib.bind_game_input(None);
    assert_eq!(client::app_controller(app),old);
    assert!(!lib.games.contains_key(&app),"retiring a readback must not leak a synthetic AppID into another account");
    assert!(crate::app::load_steam_input_records(root.path(),owner+1).unwrap().is_empty());
}

#[test]
fn w53_steam_input_failed_receipt_reopens_from_fresh_scoped_readback() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap(); }
    let owner = 395_u64;
    let app = 4_194_963_221_u32;
    let other = app + 1;
    let original = client::app_controller(app);
    struct Restore(AppId, u8);
    impl Drop for Restore {
        fn drop(&mut self) { client::set_app_controller(self.0, self.1); }
    }
    let _restore = Restore(app, original);
    let enabled = crate::app::SteamInputStage::prepare(root.path(), owner, app, None, 1)
        .unwrap().finish().unwrap();
    let unrelated = crate::app::SteamInputStage::prepare(root.path(), owner, other, None, 2)
        .unwrap().finish().unwrap();
    let mut state = client::State::default();
    state.steam_id = owner;
    state.account = "synthetic".into();
    state.phase = client::state::Phase::LoggedIn;
    state.launch_epoch = 7;
    let mut lib = Library::default();
    lib.account = Some(owner);
    lib.steam_input_properties.scope = Some((owner, 7));
    lib.steam_input_properties.root = Some(root.path().to_path_buf());
    lib.steam_input_properties.records = Some(InputRecords::from([(app, enabled)]));
    lib.project_game_input(app, enabled.mode);

    let await_stage = |lib: &mut Library| {
        let pending = lib.steam_input_properties.pending.as_mut().unwrap();
        let stage = pending.rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(tx.send(Ok(stage)).is_ok());
        pending.rx = rx;
    };
    let await_read = |lib: &mut Library| {
        let read = lib.steam_input_properties.recovery.as_mut().unwrap();
        let result = read.rx.take().unwrap().recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(tx.send(result).is_ok());
        read.rx = Some(rx);
    };
    let disk = || crate::app::load_steam_input_records(root.path(), owner).unwrap();

    let revision = client::preferences_revision();
    let token = lib.stage_game_input(&state, owner, app, 1, 0, revision, 10).unwrap();
    await_stage(&mut lib);
    assert_eq!(lib.finish_game_input_with(&state, owner, app, token, 11,
        |_stage| Err(std::io::Error::other("synthetic precommit failure"))), Some(false));
    assert_eq!(disk()[&app], enabled);
    assert_eq!(client::app_controller(app), 1);
    assert_eq!(lib.games[&app].controller, 1);
    assert!(!lib.observe_game_input(&state, owner, app, 12));
    await_read(&mut lib);
    assert!(lib.observe_game_input(&state, owner, app, 12));
    assert_eq!(disk()[&app], enabled);

    let revision = client::preferences_revision();
    let token = lib.stage_game_input(&state, owner, app, 1, 0, revision, 13).unwrap();
    await_stage(&mut lib);
    assert_eq!(lib.finish_game_input_with(&state, owner, app, token, 14, |stage| {
        stage.finish()?;
        // Exercise the same post-persist error contract as the app.rs fixture.
        Err(std::io::Error::other("synthetic post-persist readback failure"))
    }), Some(false));
    let persisted = disk();
    assert_eq!(persisted[&app].mode, 0, "explicit Inherit is a real disk record");
    assert_eq!(persisted[&other], unrelated);
    assert_eq!(client::app_controller(app), 1, "keep last verified value until readback");
    assert_eq!(lib.games[&app].controller, 1);
    assert_eq!(lib.steam_input_properties.records.as_ref().unwrap()[&app], enabled);
    assert!(!lib.game_input_ready(&state, owner, app));
    assert!(lib.game_input_ready(&state, owner, other), "do not quarantine a different AppID");
    assert!(lib.stage_game_input(&state, owner, app, 1, 2, revision, 15).is_none());

    assert!(!lib.observe_game_input(&state, owner, app, 15));
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Err(std::io::Error::other("synthetic unreadable recovery"))).unwrap();
    lib.steam_input_properties.recovery.as_mut().unwrap().rx = Some(rx);
    assert!(!lib.observe_game_input(&state, owner, app, 15));
    assert!(!lib.observe_game_input(&state, owner, app, 15));
    assert!(lib.steam_input_properties.recovery.as_ref().unwrap().rx.is_none(),
        "read failure remains closed without repaint-driven retry");
    assert_eq!(client::app_controller(app), 1);

    assert!(!lib.observe_game_input(&state, owner, app, 16));
    await_read(&mut lib);
    assert!(lib.observe_game_input(&state, owner, other, 16));
    assert!(lib.steam_input_properties.recovery.is_none(), "switching games retires the old reply");
    assert_eq!(client::app_controller(app), 1);

    assert!(!lib.observe_game_input(&state, owner, app, 17));
    await_read(&mut lib);
    state.launch_epoch = 8;
    assert!(!lib.observe_game_input(&state, owner, app, 17));
    assert!(lib.steam_input_properties.recovery.is_none(), "a later login epoch cannot take old readback");
    assert_eq!(client::app_controller(app), 1);
    state.launch_epoch = 7;

    assert!(!lib.observe_game_input(&state, owner, app, 18));
    await_read(&mut lib);
    state.steam_id = owner + 1;
    assert!(!lib.observe_game_input(&state, owner + 1, app, 18));
    assert!(lib.steam_input_properties.recovery.is_none(), "a different owner cannot take old readback");
    assert_eq!(client::app_controller(app), 1);
    state.steam_id = owner;

    assert!(!lib.observe_game_input(&state, owner, app, 19));
    await_read(&mut lib);
    assert!(lib.observe_game_input(&state, owner, app, 19));
    assert_eq!(client::app_controller(app), 0);
    assert_eq!(lib.games[&app].controller, 0);
    assert_eq!(lib.steam_input_properties.records.as_ref().unwrap().get(&other), None,
        "recovery must not project an unrelated disk record");
    assert_eq!(disk(), persisted, "reopen only read; it performed no writes");
    assert_eq!(lib.finish_game_input(&state, owner, app, token, 20), Some(false));

    let next = lib.stage_game_input(&state, owner, app, 0, 2, client::preferences_revision(), 20).unwrap();
    assert_ne!(next, token, "another choice needs fresh confirmation");
    await_stage(&mut lib);
    assert_eq!(lib.finish_game_input(&state, owner, app, next, 21), Some(true));
    assert_eq!(disk()[&app].mode, 2);
    assert_eq!(disk()[&other], unrelated);
    assert_eq!(client::app_controller(app), 2);
    assert_eq!(lib.games[&app].controller, 2);
}

const TABS: [(PropTab, &str); 10] = [
    (PropTab::General, "General"),
    (PropTab::Updates, "Updates"),
    (PropTab::Files, "Installed files"),
    (PropTab::Betas, "Versions & betas"),
    (PropTab::Dlc, "DLC"),
    (PropTab::Controller, "Controller"),
    (PropTab::Workshop, "Workshop"),
    (PropTab::Notes, "Game notes"),
    (PropTab::Privacy, "Privacy"),
    (PropTab::Customization, "Customization"),
];

const NOTES_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(600);
const CLOUD_LIST_PAGE_SIZE: usize = 50;

#[derive(Clone, PartialEq, Eq)]
struct CloudOrderCache {
    list_scope: egui::Id,
    finished: u64,
    files_len: usize,
    ambiguous_names: std::collections::HashSet<String>,
    max_known_time: Option<u64>,
    min_future_time: Option<u64>,
    order: Vec<usize>,
    report_to_sorted: Vec<usize>,
}

impl CloudOrderCache {
    fn build(list_scope: egui::Id, files: &[model::CloudFile], version: u64, now_unix: u64) -> Self {
        let order = super::cloud_browser::date_order(files, now_unix);
        let mut report_to_sorted = vec![0usize; files.len()];
        for (sorted_pos, &report_idx) in order.iter().enumerate() {
            if let Some(slot) = report_to_sorted.get_mut(report_idx) {
                *slot = sorted_pos;
            }
        }
        let max_known_time = files
            .iter()
            .map(|f| f.time)
            .filter(|&t| t != 0 && t <= now_unix)
            .max();
        let min_future_time = files
            .iter()
            .map(|f| f.time)
            .filter(|&t| t > now_unix)
            .min();
        let mut seen = std::collections::HashSet::new();
        let ambiguous_names = files.iter().filter(|f| !seen.insert(f.name.as_str())).map(|f| f.name.clone()).collect();
        Self {
            ambiguous_names,
            list_scope,
            finished: version,
            files_len: files.len(),
            max_known_time,
            min_future_time,
            order,
            report_to_sorted,
        }
    }

    fn matches(&self, list_scope: egui::Id, files: &[model::CloudFile], version: u64, now_unix: u64) -> bool {
        self.list_scope == list_scope
            && self.finished == version
            && self.files_len == files.len()
            && self.max_known_time.is_none_or(|t| now_unix >= t)
            && self.min_future_time.is_none_or(|t| now_unix < t)
    }

    fn total_pages(&self) -> usize {
        self.order.len().div_ceil(CLOUD_LIST_PAGE_SIZE).max(1)
    }

    fn page_for_report_row(&self, report_index: usize) -> Option<usize> {
        self.report_to_sorted
            .get(report_index)
            .map(|&sorted_pos| sorted_pos / CLOUD_LIST_PAGE_SIZE)
    }

    fn page_slice(&self, page: usize) -> &[usize] {
        let start = page.saturating_mul(CLOUD_LIST_PAGE_SIZE).min(self.order.len());
        let end = start.saturating_add(CLOUD_LIST_PAGE_SIZE).min(self.order.len());
        &self.order[start..end]
    }
}

#[derive(Clone, PartialEq, Eq)]
struct CloudRowDetail {
    list_scope: egui::Id,
    raw: String,
    name: String,
    size: u64,
    size_reported: bool,
    time: u64,
    unambiguous: bool,
    origin: egui::Id,
    opened_frame: u64,
}

impl CloudRowDetail {
    fn from_file(
        list_scope: egui::Id,
        file: &model::CloudFile,
        unambiguous: bool,
        origin: egui::Id,
        opened_frame: u64,
    ) -> Self {
        Self {
            list_scope,
            raw: file.raw.clone(),
            name: file.name.clone(),
            size: file.size,
            size_reported: file.size_reported,
            time: file.time,
            unambiguous,
            origin,
            opened_frame,
        }
    }

    fn matches_file(&self, file: &model::CloudFile) -> bool {
        self.raw == file.raw
            && self.name == file.name
            && self.size == file.size
            && self.size_reported == file.size_reported
            && self.time == file.time
    }
}

#[derive(Default)]
pub(super) struct CloudListView {
    cache: Option<CloudOrderCache>,
    page: usize,
    scroll_reset: bool,
    detail: Option<CloudRowDetail>,
    detail_return_focus: Option<(egui::Id, egui::Id, u64)>,
    #[cfg(test)]
    last_rendered_rows: usize,
    #[cfg(test)]
    sort_builds: usize,
    #[cfg(test)]
    last_detail_buttons: Vec<(String, egui::Id, egui::Rect)>,
    #[cfg(test)]
    last_trash_enabled: Vec<(String, bool)>,
    #[cfg(test)]
    last_pager_prev: Option<egui::Rect>,
    #[cfg(test)]
    last_pager_next: Option<egui::Rect>,
    #[cfg(test)]
    last_detail_close_rect: Option<egui::Rect>,
}

impl CloudListView {
    #[cfg(test)]
    fn begin_test_frame(&mut self) {
        self.last_rendered_rows = 0;
        self.last_detail_buttons.clear();
        self.last_trash_enabled.clear();
        self.last_pager_prev = None;
        self.last_pager_next = None;
        self.last_detail_close_rect = None;
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn clear_detail(&mut self) {
        self.detail = None;
        self.detail_return_focus = None;
    }

    fn has_detail(&self) -> bool {
        self.detail.is_some()
    }

    fn ensure_order(&mut self, list_scope: egui::Id, files: &[model::CloudFile], version: u64, now_unix: u64) {
        let rebuild = self
            .cache
            .as_ref()
            .is_none_or(|cache| !cache.matches(list_scope, files, version, now_unix));
        if rebuild {
            if self.cache.as_ref().is_some_and(|c| c.list_scope != list_scope) {
                self.page = 0;
                self.scroll_reset = true;
                self.clear_detail();
            }
            self.cache = Some(CloudOrderCache::build(list_scope, files, version, now_unix));
            #[cfg(test)]
            {
                self.sort_builds += 1;
            }
        }
        let pages = self.cache.as_ref().map_or(1, CloudOrderCache::total_pages);
        if self.page >= pages {
            self.page = pages - 1;
            self.scroll_reset = true;
        }
    }

    fn close_detail(&mut self, list_scope: egui::Id, frame: u64, focused: bool) {
        let detail = self.detail.take();
        self.detail_return_focus = None;
        if let Some(detail) = detail
            && focused
            && detail.list_scope == list_scope
        {
            self.detail_return_focus = Some((list_scope, detail.origin, frame));
        }
    }

    fn take_detail_return_focus(
        &mut self,
        list_scope: egui::Id,
        id: egui::Id,
        frame: u64,
        focused: bool,
    ) -> bool {
        let Some((scope, origin, closed)) = self.detail_return_focus else {
            return false;
        };
        if scope != list_scope || !focused || frame < closed || frame.saturating_sub(closed) > 1 {
            self.detail_return_focus = None;
            return false;
        }
        if id != origin || frame == closed {
            return false;
        }
        self.detail_return_focus = None;
        true
    }
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopVerifyTone {
    Accent,
    Good,
    Warn,
    Dim,
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
#[derive(Clone, Debug)]
enum DesktopVerifyStage<T = client::IntegrityVerifyTicket> {
    Waiting,
    Rejected {
        reason: String,
    },
    Running {
        progress: client::IntegrityVerifyProgress,
        ticket: T,
        cancel_sent: bool,
    },
    CancelRequested {
        progress: client::IntegrityVerifyProgress,
    },
    Passed {
        report: local::manage::VerifyReport,
    },
    NeedsReview {
        report: local::manage::VerifyReport,
    },
    Cancelled,
    Failed {
        reason: String,
    },
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
#[derive(Clone, Debug)]
struct DesktopScopedVerifyView<T = client::IntegrityVerifyTicket> {
    status: String,
    fraction: Option<f32>,
    cancel_ticket: Option<T>,
    cancel_button_label: Option<String>,
    cancel_enabled: bool,
    manual_review_report: Option<local::manage::VerifyReport>,
    tone: DesktopVerifyTone,
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
fn integrity_verify_fraction(progress: client::IntegrityVerifyProgress) -> Option<f32> {
    let total = progress.total_bytes.filter(|&total| total > 0)?;
    Some((progress.done_bytes.min(total) as f64 / total as f64) as f32)
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
fn integrity_verify_progress_text(progress: client::IntegrityVerifyProgress) -> (String, Option<f32>) {
    let fraction = integrity_verify_fraction(progress);
    let text = match progress.total_bytes.filter(|&n| n > 0) {
        Some(total) => format!(
            "{} / {} · {:.0}%",
            ui::bytes(progress.done_bytes.min(total)),
            ui::bytes(total),
            f64::from(fraction.unwrap_or_default()) * 100.0
        ),
        None => format!("{} · {}", ui::bytes(progress.done_bytes), t!("Total unknown")),
    };
    (text, fraction)
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
fn project_desktop_scoped_verify<T: Clone>(
    stage: DesktopVerifyStage<T>,
) -> DesktopScopedVerifyView<T> {
    match stage {
        DesktopVerifyStage::Waiting => DesktopScopedVerifyView {
            status: t!("Waiting for verification acceptance").to_owned(),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: None,
            tone: DesktopVerifyTone::Accent,
        },
        DesktopVerifyStage::Rejected { reason } => DesktopScopedVerifyView {
            status: format!(
                "{}: {}",
                t!("Verification unavailable"),
                super::format_generic_io_error(&reason)
            ),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: None,
            tone: DesktopVerifyTone::Warn,
        },
        DesktopVerifyStage::Running {
            progress,
            ticket,
            cancel_sent,
        } => {
            let (detail, fraction) = integrity_verify_progress_text(progress);
            let prefix = if cancel_sent {
                t!("Cancellation requested. Waiting for confirmation.")
            } else {
                t!("Verifying files")
            };
            DesktopScopedVerifyView {
                status: format!("{prefix} · {detail}"),
                fraction,
                cancel_ticket: (!cancel_sent).then_some(ticket),
                cancel_button_label: Some(
                    if cancel_sent {
                        t!("Cancelling verification")
                    } else {
                        t!("Cancel verification")
                    }
                    .to_owned(),
                ),
                cancel_enabled: !cancel_sent,
                manual_review_report: None,
                tone: DesktopVerifyTone::Accent,
            }
        }
        DesktopVerifyStage::CancelRequested { progress } => {
            let (detail, fraction) = integrity_verify_progress_text(progress);
            DesktopScopedVerifyView {
                status: format!("{} · {detail}", t!("Cancelling verification")),
                fraction,
                cancel_ticket: None,
                cancel_button_label: Some(t!("Cancelling verification").to_owned()),
                cancel_enabled: false,
                manual_review_report: None,
                tone: DesktopVerifyTone::Dim,
            }
        }
        DesktopVerifyStage::Passed { report } => DesktopScopedVerifyView {
            status: format!(
                "{}  {} · {}/{}",
                icons::CHECK,
                t!("Verification completed"),
                report.ok,
                report.files
            ),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: None,
            tone: DesktopVerifyTone::Good,
        },
        DesktopVerifyStage::NeedsReview { report } => DesktopScopedVerifyView {
            status: format!(
                "{}  {} · {} missing / {} corrupt / {} unchecked",
                icons::WARNING,
                t!("Review required"),
                report.missing.len(),
                report.corrupt.len(),
                report.unchecked_depots.len()
            ),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: Some(report),
            tone: DesktopVerifyTone::Warn,
        },
        DesktopVerifyStage::Cancelled => DesktopScopedVerifyView {
            status: t!("Verification cancelled").to_owned(),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: None,
            tone: DesktopVerifyTone::Dim,
        },
        DesktopVerifyStage::Failed { reason } => DesktopScopedVerifyView {
            status: format!(
                "{}: {}",
                t!("Verification failed"),
                super::format_generic_io_error(&reason)
            ),
            fraction: None,
            cancel_ticket: None,
            cancel_button_label: None,
            cancel_enabled: false,
            manual_review_report: None,
            tone: DesktopVerifyTone::Warn,
        },
    }
}

#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
fn render_desktop_scoped_verify<T: Clone>(
    ui: &mut Ui,
    t: &Theme,
    view: &DesktopScopedVerifyView<T>,
    mut on_cancel: impl FnMut(T),
    mut on_manual_review: impl FnMut(&mut Ui, &local::manage::VerifyReport),
) {
    let color = match view.tone {
        DesktopVerifyTone::Accent => t.accent,
        DesktopVerifyTone::Good => t.play,
        DesktopVerifyTone::Warn => t.away,
        DesktopVerifyTone::Dim => t.text_dim,
    };
    w::panel(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(w::text_semibold(&view.status, 13.5, color)).wrap());
        if let Some(fraction) = view.fraction {
            ui.add_space(4.0);
            w::progress(ui, t, fraction, ui.available_width());
        }
        if let Some(label) = &view.cancel_button_label {
            ui.add_space(6.0);
            let clicked = ui
                .add_enabled_ui(view.cancel_enabled, |ui| {
                    w::button(ui, t, Some(icons::X), label, w::Kind::Secondary, w::Size::Sm)
                })
                .inner
                .clicked();
            if clicked
                && view.cancel_enabled
                && let Some(ticket) = view.cancel_ticket.clone()
            {
                on_cancel(ticket);
            }
        }
        if let Some(report) = &view.manual_review_report {
            on_manual_review(ui, report);
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NotesSaveStatus {
    #[default]
    Idle,
    Dirty,
    Saved,
    Failed,
}

#[derive(Default)]
pub(super) struct PropsNotesState {
    loaded_key: Option<(u64, AppId)>,
    game_notes: Option<local::notes::GameNotes>,
    selected_id: Option<u64>,
    draft_title: String,
    draft_body: String,
    dirty: bool,
    dirty_since: Option<std::time::Instant>,
    status: NotesSaveStatus,
    corrupt_recovered: bool,
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl PropsNotesState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn ensure_loaded(&mut self, store: &local::notes::NotesStore, steam_id: u64, app_id: AppId) {
        if self.loaded_key == Some((steam_id, app_id)) {
            return;
        }
        self.reset();
        self.loaded_key = Some((steam_id, app_id));
        if steam_id == 0 || app_id == 0 {
            self.game_notes = Some(local::notes::GameNotes::empty(steam_id, app_id));
            return;
        }
        match store.load_or_recover(steam_id, app_id) {
            Ok((notes, backup)) => {
                self.corrupt_recovered = backup.is_some();
                if let Some(first) = notes.notes.first() {
                    self.selected_id = Some(first.id);
                    self.draft_title = first.title.clone();
                    self.draft_body = first.body.clone();
                }
                self.game_notes = Some(notes);
                self.status = NotesSaveStatus::Idle;
            }
            Err(_) => {
                self.game_notes = Some(local::notes::GameNotes::empty(steam_id, app_id));
                self.status = NotesSaveStatus::Failed;
            }
        }
    }

    fn sync_draft_into_notes(&mut self) {
        let Some(notes) = self.game_notes.as_mut() else {
            return;
        };
        let title = truncate_utf8_bytes(&self.draft_title, local::notes::MAX_TITLE_BYTES);
        let body = truncate_utf8_bytes(&self.draft_body, local::notes::MAX_BODY_BYTES);
        self.draft_title = title.clone();
        self.draft_body = body.clone();
        let now = now_unix_secs();
        if let Some(sel) = self.selected_id
            && let Some(entry) = notes.notes.iter_mut().find(|n| n.id == sel)
        {
            entry.title = title;
            entry.body = body;
            entry.updated_at = now;
            return;
        }
        if (!title.is_empty() || !body.is_empty()) && notes.notes.len() < local::notes::MAX_NOTES_PER_GAME {
            let id = notes.next_id.max(1);
            notes.next_id = id.saturating_add(1);
            notes.notes.push(local::notes::NoteEntry {
                id,
                title,
                body,
                pinned: false,
                created_at: now,
                updated_at: now,
            });
            notes.normalize_order();
            self.selected_id = Some(id);
        }
    }

    fn mark_dirty(&mut self, now: std::time::Instant) {
        self.sync_draft_into_notes();
        self.dirty = true;
        self.dirty_since = Some(now);
        self.status = NotesSaveStatus::Dirty;
    }

    fn should_flush(&self, now: std::time::Instant) -> bool {
        self.dirty
            && self
                .dirty_since
                .is_some_and(|since| now.saturating_duration_since(since) >= NOTES_DEBOUNCE)
    }

    fn remaining_debounce(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if !self.dirty {
            return None;
        }
        let elapsed = self
            .dirty_since
            .map(|since| now.saturating_duration_since(since))
            .unwrap_or(NOTES_DEBOUNCE);
        Some(NOTES_DEBOUNCE.saturating_sub(elapsed))
    }

    fn flush_save(&mut self, store: &local::notes::NotesStore) -> bool {
        self.sync_draft_into_notes();
        let Some(notes) = self.game_notes.as_ref() else {
            self.dirty = false;
            self.dirty_since = None;
            return false;
        };
        if notes.steam_id == 0 || notes.app_id == 0 {
            self.dirty = false;
            self.dirty_since = None;
            self.status = NotesSaveStatus::Failed;
            return false;
        }
        match store.save(notes) {
            Ok(()) => {
                self.dirty = false;
                self.dirty_since = None;
                self.status = NotesSaveStatus::Saved;
                true
            }
            Err(_) => {
                self.dirty = false;
                self.dirty_since = None;
                self.status = NotesSaveStatus::Failed;
                false
            }
        }
    }

    fn select_note(&mut self, note_id: u64) {
        if self.selected_id == Some(note_id) {
            return;
        }
        if self.dirty {
            self.sync_draft_into_notes();
        }
        if let Some(entry) = self.game_notes.as_ref().and_then(|n| n.get(note_id)) {
            self.selected_id = Some(entry.id);
            self.draft_title = entry.title.clone();
            self.draft_body = entry.body.clone();
        }
    }

    fn create_note(&mut self, store: &local::notes::NotesStore) -> bool {
        if self.dirty {
            let _ = self.flush_save(store);
        }
        let Some(notes) = self.game_notes.as_mut() else {
            return false;
        };
        if notes.notes.len() >= local::notes::MAX_NOTES_PER_GAME {
            self.status = NotesSaveStatus::Failed;
            return false;
        }
        let now = now_unix_secs();
        let id = notes.next_id.max(1);
        notes.next_id = id.saturating_add(1);
        notes.notes.push(local::notes::NoteEntry {
            id,
            title: String::new(),
            body: String::new(),
            pinned: false,
            created_at: now,
            updated_at: now,
        });
        notes.normalize_order();
        self.selected_id = Some(id);
        self.draft_title.clear();
        self.draft_body.clear();
        self.flush_save(store)
    }

    fn toggle_selected_pinned(&mut self, store: &local::notes::NotesStore) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        self.sync_draft_into_notes();
        if let Some(notes) = self.game_notes.as_mut() {
            if let Some(entry) = notes.notes.iter_mut().find(|n| n.id == sel) {
                entry.pinned = !entry.pinned;
                entry.updated_at = now_unix_secs();
            }
            notes.normalize_order();
        }
        self.flush_save(store)
    }

    fn delete_selected(&mut self, store: &local::notes::NotesStore) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        if let Some(notes) = self.game_notes.as_mut() {
            notes.notes.retain(|n| n.id != sel);
            if let Some(first) = notes.notes.first() {
                self.selected_id = Some(first.id);
                self.draft_title = first.title.clone();
                self.draft_body = first.body.clone();
            } else {
                self.selected_id = None;
                self.draft_title.clear();
                self.draft_body.clear();
            }
        }
        self.flush_save(store)
    }
}

#[derive(Default)]
pub struct Props {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) dlc_snapshot: Option<(std::path::PathBuf, Option<u64>, std::time::Instant, Arc<std::collections::BTreeSet<AppId>>)>,
    pub(super) browser: super::cloud_browser::Browser,
    pub(super) cloud_view: CloudListView,
    pub(super) art_picker: ArtworkPicker,
    pub(super) art_visit: Option<u64>,
    pub app: AppId,
    pub tab: PropTab,
    pub workshop: Option<Arc<Mutex<Option<Vec<RemoteItem>>>>>,
    /// Workshop tab: search, sort, and items picked for batch unsubscribe.
    pub ws_search: String,
    pub ws_sort: WsSort,
    /// 0 any size, 1 under 100 MB, 2 100 MB to 1 GB, 3 over 1 GB.
    pub ws_size: u8,
    pub ws_selecting: bool,
    pub ws_selected: std::collections::BTreeSet<u64>,
    pub ws_confirm: bool,
    pub dlc_search: String,
    pub(super) notes: PropsNotesState,
    pub(super) storage_dialog: Option<super::super::storage_ui::StorageDialog>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum WsSort {
    #[default]
    Updated,
    Name,
    Size,
}

fn custom_art_kind_id(kind: &str) -> Option<u8> {
    match kind {
        "capsule" => Some(0),
        "hero" => Some(1),
        "logo" => Some(2),
        _ => None,
    }
}

/// Published custom art only. Cold or expired probes enqueue through the local
/// source worker; even the path lookup and metadata checks stay off the frame.
pub fn custom_art(app: AppId, kind: &str) -> Option<String> {
    crate::local_art::lookup(app, kind)
}

pub fn capsule(app: AppId) -> String {
    custom_art(app, "capsule").unwrap_or_else(|| art::capsule(app))
}
pub fn hero(app: AppId) -> String {
    custom_art(app, "hero").unwrap_or_else(|| art::hero(app))
}
pub fn logo(app: AppId) -> String {
    custom_art(app, "logo").unwrap_or_else(|| art::logo(app))
}

// A small pure gate shared by the OS chooser and foreground consumer. It
// knows no renderer, runtime, file API or importer; only a live reply can
// reach the caller's separately checked import handoff.
mod art_pick_gate {
    use std::{path::PathBuf, time::{Duration, Instant}};

    pub(super) type Scope = (u64, u64, u32, u64, u64);
    pub(super) type Reply<E> = Result<Option<(PathBuf, Instant)>, E>;
    pub(super) const LIMIT: Duration = Duration::from_secs(10 * 60);
    pub(super) const FRESH: Duration = Duration::from_secs(30);

    pub(super) struct Gate {
        scope: Scope,
        frame: u64,
        pub(super) opened: Instant,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Poll<E> { Waiting, Retired, Failed(E), Expired, Cancelled, Selected(PathBuf) }

    impl Gate {
        pub(super) fn new(scope: Scope, frame: u64, opened: Instant) -> Self { Self { scope, frame, opened } }

        pub(super) fn poll<E>(&mut self, live: Option<Scope>, frame: u64, foreground: bool,
            receive: impl FnOnce() -> Option<Reply<E>>, clock: impl FnOnce() -> Instant) -> Poll<E> {
            if Some(self.scope) != live || !(self.frame == frame || self.frame.checked_add(1) == Some(frame)) {
                return Poll::Retired;
            }
            self.frame = frame;
            // A selection can arrive during try_recv; sample the clock *after* the
            // non-blocking read so a just-selected file is never spuriously "future".
            let reply = if foreground { receive() } else { None };
            let now = clock();
            if now < self.opened || now >= self.opened + LIMIT { return Poll::Expired; }
            match reply {
                None => Poll::Waiting,
                Some(Err(e)) => Poll::Failed(e),
                Some(Ok(None)) => Poll::Cancelled,
                // Some platforms tolerate a tiny negative checked_duration_since
                // as zero. A reply still cannot claim a time later than this observation.
                Some(Ok(Some((path, at)))) if at >= self.opened && at <= now && at < self.opened + LIMIT
                    && now.checked_duration_since(at).is_some_and(|age| age <= FRESH) => Poll::Selected(path),
                Some(Ok(Some(_))) => Poll::Expired,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;
        const S: Scope = (7, 11, 42, 13, 17);
        #[test]
        fn frames_keep_moving_unfocused_does_not_consume_and_cancel_differs_from_failure() {
            let t = Instant::now();
            let mut gate = Gate::new(S, 8, t);
            for frame in 8..35 {
                assert_eq!(gate.poll(Some(S), frame, true, || None::<Reply<&str>>, || t), Poll::Waiting);
            }
            assert_eq!(gate.poll(Some(S), 35, false, || panic!("must not consume when unfocused"),
                || t), Poll::<&str>::Waiting);
            let read = Cell::new(false);
            let reply = gate.poll(Some(S), 36, true,
                || { read.set(true); Some(Ok(Some(("only-a-path".into(), t)))) },
                || { assert!(read.get()); t });
            assert_eq!(reply, Poll::<&str>::Selected("only-a-path".into()));
            assert_eq!(Gate::new(S, 1, t).poll(Some(S), 1, true, || Some(Ok(None)), || t), Poll::<&str>::Cancelled);
            assert_eq!(Gate::new(S, 1, t).poll(Some(S), 1, true, || Some(Err("portal unavailable")), || t),
                Poll::Failed("portal unavailable"));
        }
        #[test]
        fn every_binding_component_and_frame_gaps_retire_before_reading() {
            let t = Instant::now();
            for (live, frame) in [(None, 4), (Some((8,11,42,13,17)), 4), (Some((7,12,42,13,17)), 4),
                (Some((7,11,43,13,17)), 4), (Some((7,11,42,14,17)), 4), (Some((7,11,42,13,18)), 4),
                (Some(S), 6), (Some(S), 3)] {
                assert_eq!(Gate::new(S, 4, t).poll(live, frame, true, || panic!("stale reply consumed"),
                    || t), Poll::<()>::Retired);
            }
        }
        #[test]
        fn deadline_beats_a_buffered_path_and_source_grant_has_bounded_age() {
            let t = Instant::now();
            let ns = Duration::from_nanos(1);
            let check = |at, now| Gate::new(S, 1, t).poll(Some(S), 2, true,
                || Some(Ok::<_, ()>(Some(("synthetic".into(), at)))), || now);
            assert_eq!(check(t, t + FRESH), Poll::Selected("synthetic".into()));
            assert_eq!(check(t, t + FRESH + ns), Poll::Expired);
            assert_eq!(check(t + LIMIT - ns, t + LIMIT), Poll::Expired);
            assert_eq!(check(t + ns, t), Poll::Expired);
            assert_eq!(Gate::new(S, 4, t).poll(Some(S), 4, false, || panic!("must not consume"), || t + LIMIT),
                Poll::<()>::Expired);
        }
    }
}

use art_pick_gate::{Gate as PickGate, LIMIT as PICK_LIMIT, Poll as GatePoll, Reply as PickerReply, Scope as PickScope};
#[cfg(test)]
use art_pick_gate::FRESH as PICK_FRESH;
type PickReply = PickerReply<ChangeError>;
type PickResult<T> = (&'static str, Result<Option<T>, ChangeError>);

// Only one outstanding native artwork dialog across the application's viewports.
static ART_DIALOG: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Default)]
pub(crate) struct ArtworkPicker {
    pending: Option<PendingPick>,
}

struct PendingPick {
    app: AppId,
    kind: &'static str,
    previous: Option<String>,
    gate: PickGate,
    rx: tokio::sync::oneshot::Receiver<PickReply>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PendingPick {
    fn drop(&mut self) {
        // The OS may not immediately dismiss its dialog; its return loses all authority.
        self.task.abort();
    }
}

impl ArtworkPicker {
    pub(crate) fn kind(&self) -> Option<&'static str> {
        self.pending.as_ref().map(|p| p.kind)
    }

    pub(crate) fn start(&mut self, ctx: &egui::Context, rt: &tokio::runtime::Handle,
        scope: PickScope, kind: &'static str, previous: Option<String>) -> Result<(), ChangeError> {
        let slot = ART_DIALOG.try_acquire().map_err(|_| ChangeError::Busy)?;
        self.start_with(ctx, rt, scope, kind, previous, async move {
            let _slot = slot;
            // RFD has no separate reason for None. Never call that an import
            // failure; timeout, worker loss and explicit chooser errors are distinct.
            Ok(rfd::AsyncFileDialog::new().add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file().await.map(|file| file.path().to_owned()))
        })
    }

    fn start_with(&mut self, ctx: &egui::Context, rt: &tokio::runtime::Handle,
        scope: PickScope, kind: &'static str, previous: Option<String>,
        choose: impl std::future::Future<Output = Result<Option<std::path::PathBuf>, ChangeError>> + Send + 'static)
        -> Result<(), ChangeError> {
        if scope.2 == 0 || custom_art_kind_id(kind).is_none() { return Err(ChangeError::Unavailable); }
        if self.pending.is_some() { return Err(ChangeError::Busy); }
        let opened = std::time::Instant::now();
        let deadline = opened + PICK_LIMIT;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let wake = ctx.clone();
        let viewport = ctx.viewport_id();
        let task = rt.spawn(async move {
            let reply = if std::time::Instant::now() >= deadline {
                Err(ChangeError::Unavailable)
            } else {
                match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), choose).await {
                    Ok(Ok(path)) => Ok(path.map(|path| (path, std::time::Instant::now()))),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(ChangeError::Unavailable),
                }
            };
            let _ = tx.send(reply);
            wake.request_repaint_of(viewport);
        });
        self.pending = Some(PendingPick { app: scope.2, kind, previous,
            gate: PickGate::new(scope, ctx.cumulative_frame_nr(), opened), rx, task });
        ctx.request_repaint();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn start_buffered_test_pick(&mut self, ctx: &egui::Context,
        rt: &tokio::runtime::Runtime, scope: PickScope, kind: &'static str, previous: Option<String>,
        reply: Result<Option<std::path::PathBuf>, ChangeError>,
    ) {
        self.start_with(ctx, rt.handle(), scope, kind, previous, std::future::ready(reply)).unwrap();
        rt.block_on(&mut self.pending.as_mut().unwrap().task).unwrap();
    }

    // Poll only; the bound chooser can never submit an import from its task.
    fn poll_with<T>(&mut self, scope: Option<PickScope>, frame: u64, clock: impl FnOnce() -> std::time::Instant,
        foreground: bool, current: impl FnOnce(AppId, &'static str, Option<&str>) -> bool,
        submit: impl FnOnce(AppId, &'static str, std::path::PathBuf) -> Result<T, ChangeError>) -> Option<PickResult<T>> {
        use tokio::sync::oneshot::error::TryRecvError;
        let p = self.pending.as_mut()?;
        let reply = p.gate.poll(scope, frame, foreground, || match p.rx.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(Err(ChangeError::Unavailable)),
        }, clock);
        if matches!(reply, GatePoll::Waiting) { return None; }
        let p = self.pending.take()?;
        let outcome = match reply {
            GatePoll::Waiting | GatePoll::Retired => return None,
            GatePoll::Expired => Err(ChangeError::Unavailable),
            GatePoll::Failed(error) => Err(error),
            GatePoll::Cancelled => Ok(None),
            GatePoll::Selected(path) if current(p.app, p.kind, p.previous.as_deref()) =>
                submit(p.app, p.kind, path).map(Some),
            GatePoll::Selected(_) => Err(ChangeError::Superseded),
        };
        Some((p.kind, outcome))
    }

    pub(crate) fn poll(&mut self, ctx: &egui::Context, scope: Option<PickScope>, foreground: bool,
        may_change: impl FnOnce(&str) -> bool) -> Option<PickResult<ChangeReceipt>> {
        let result = self.poll_with(scope, ctx.cumulative_frame_nr(), std::time::Instant::now,
            foreground, |app, kind, previous| may_change(kind) && custom_art(app, kind).as_deref() == previous,
            |app, kind, path| crate::local_art::change(ctx, app, kind, move || install_custom_art(&path, app, kind)));
        if let Some(p) = self.pending.as_ref() {
            ctx.request_repaint_after((p.gate.opened + PICK_LIMIT).saturating_duration_since(std::time::Instant::now()));
        }
        result
    }
}

pub(crate) fn clear_custom_art(
    ctx: &egui::Context, app: AppId, kind: &'static str,
) -> Result<ChangeReceipt, ChangeError> {
    if app == 0 || custom_art_kind_id(kind).is_none() {
        return Err(ChangeError::Unavailable);
    }
    crate::local_art::change(ctx, app, kind, move || reset_custom_art(app, kind))
}

/// Use the exact current State readout, including the paired quota RPC's
/// Option limit (Some(0) is a real limit). A raw sync report alone is not a
/// current capacity observation, and a configured limit is not measured usage.
fn cloud_usage_and_remaining(
    state: &client::State,
    app: AppId,
    live: bool,
    syncing: bool,
    pending: bool,
) -> (Option<u64>, Option<u64>) {
    let Some(r) = state.cloud.get(&app) else { return (None, None) };
    if r.app_id != app || !live || syncing || pending || !r.errors.is_empty() || r.uploaded != 0
        || r.review_changed || (!r.conflicts.is_empty() && r.review.is_none())
    {
        return (None, None);
    }
    let capacity = state.cloud_capacity(app);
    let used = capacity.used;
    let remaining = capacity.limit.zip(used).map(|(limit, used)| limit.saturating_sub(used));
    (used, remaining)
}

impl Library {
    pub(crate) fn cloud_reports_match(a:&model::CloudReport,b:&model::CloudReport)->bool {
        super::cloud_browser::same_report(a,b)
    }

    /// Current applied app/owner/login report only. A cached map entry is
    /// not a successful check or a file-list authorization.
    pub(crate) fn current_cloud_property_report<'a>(state:&client::State,app:AppId,
        report:Option<&'a model::CloudReport>)->Option<&'a model::CloudReport> {
        let report=report?;
        if app==0 || report.app_id!=app || !crate::offline_ui::cloud_live(state)
            || !state.cloud.get(&app).is_some_and(|applied| Self::cloud_reports_match(applied,report)) { return None; }
        if state.account!="demo" && !state.cloud_readout_stamp(app).is_some_and(|stamp|
            stamp.app_id==app && stamp.owner==state.steam_id && stamp.epoch!=0 && stamp.epoch==state.launch_epoch)
        { return None; }
        Some(report)
    }

    pub(crate) fn cloud_time_is_known(stamp:u64,now:u64)->bool { stamp != 0 && stamp <= now }

    pub(crate) fn cloud_property_notice(live:bool,syncing:bool,pending:bool,
        report:Option<&model::CloudReport>,now:u64)->Option<String> {
        // Keep failure/pending/conflict priority. Unknown or future clocks
        // cannot justify the narrower "cloud timestamps are newer" sentence.
        if live && !syncing && let Some(r)=report
            && r.errors.is_empty() && !r.review_changed && !r.conflicts.is_empty()
            && r.review.is_some() && crate::offline_ui::can_restore_cloud(r)
            && !r.conflicts.iter().all(|c| Self::cloud_time_is_known(c.local_time,now)
                && Self::cloud_time_is_known(c.cloud_time,now) && c.cloud_time>c.local_time)
        {
            return Some(t!("Review {n} saves before syncing.", n=r.conflicts.len()));
        }
        crate::offline_ui::cloud_notice(live,syncing,pending,report)
    }

    pub(crate) fn cloud_property_summary(r:&model::CloudReport,now:u64)->String {
        if r.uploaded>0 || r.downloaded>0 {
            if Self::cloud_time_is_known(r.finished,now) {
                t!("Synced {when}: {up} up, {down} down", when=ui::ago(r.finished),up=r.uploaded,down=r.downloaded)
            } else {
                t!("Files transferred").to_string()
            }
        } else if Self::cloud_time_is_known(r.finished,now) {
            t!("{n} files in the cloud · checked {when}",n=r.cloud_files,when=ui::ago(r.finished))
        } else {
            t!("{n} files in the cloud",n=r.cloud_files)
        }
    }

    fn remember_cloud_return(&mut self, state: &client::State) {
        if let Some(p) = self.props.as_ref().filter(|p| p.tab == PropTab::General) {
            self.cloud_return = p.browser.return_view(state);
        }
    }

    pub(super) fn open_cloud_scoped_properties(&mut self, state: &client::State, app: AppId, tab: PropTab) {
        if self.props.as_ref().is_some_and(|p| p.app != app) {
            self.cloud_return = None;
        } else {
            self.remember_cloud_return(state);
        }
        if self.cloud_return.as_ref().is_some_and(|v| !v.matches_app(app)) {
            self.cloud_return = None;
        }
        self.props = Some(Props { app, tab, ..Default::default() });
    }

    pub(super) fn properties_window(&mut self, ui: &Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(app_id) = self.props.as_ref().map(|p| p.app) else { return };
        let name = ctx.state.app_name(app_id).map(String::from).or_else(|| ctx.local.games.iter().find(|g| g.app_id == app_id).map(|g| g.name.clone())).unwrap_or_default();
        let installed = ctx.local.games.iter().find(|g| g.app_id == app_id).cloned();
        let owned = ctx.state.apps.as_ref().and_then(|a| a.get(&app_id)).cloned();
        let builder = egui::ViewportBuilder::default().with_title(&name).with_inner_size([860.0, 620.0]).with_min_inner_size([700.0, 480.0]);
        let mut close = false;
        ui.ctx().show_viewport_immediate(egui::ViewportId::from_hash_of(("props", app_id)), builder, |ui, _| {
            // An active cloud confirmation or row detail modal owns Escape.
            // Closing the parent would discard the verified list instead of returning to its row.
            let cloud_confirm = self.props.as_ref().is_some_and(|p| {
                p.tab == PropTab::General
                    && (p.browser.selection.is_some() || p.cloud_view.has_detail())
            });
            if ui.input(|i| i.viewport().close_requested() || (!cloud_confirm && i.key_pressed(egui::Key::Escape))) {
                close = true;
                return;
            }
            egui::Panel::left("props-nav")
                .exact_size(210.0)
                .resizable(false)
                .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin::same(14)))
                .show(ui, |ui| {
                    let current = self.props.as_ref().map(|p| p.tab).unwrap_or_default();
                    for (tab, label) in TABS {
                        let r = ui.add(egui::Button::selectable(current == tab, w::text_medium(i18n::tr_dyn(label), 14.0, t.text)).min_size(vec2(ui.available_width(), 34.0)));
                        if r.clicked() {
                            if current == PropTab::General && current != tab {
                                self.remember_cloud_return(ctx.state);
                            }
                            if let Some(p) = &mut self.props {
                                if p.tab != tab {
                                    if p.tab == PropTab::Notes && p.notes.dirty
                                        && let Ok(store) = local::notes::NotesStore::default_store()
                                    {
                                        let _ = p.notes.flush_save(&store);
                                    }
                                    p.browser = Default::default();
                                    p.cloud_view.reset();
                                    p.art_picker = Default::default();
                                    p.art_visit = None;
                                }
                                p.tab = tab;
                            }
                        }
                    }
                });
            egui::CentralPanel::default().frame(egui::Frame::new().fill(t.bg).inner_margin(Margin::same(22))).show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let tab = self.props.as_ref().map(|p| p.tab).unwrap_or_default();
                    ui.label(w::text_bold(i18n::tr_dyn(TABS.iter().find(|x| x.0 == tab).map(|x| x.1).unwrap_or("")), 24.0, t.text));
                    ui.add_space(10.0);
                    match tab {
                        PropTab::General => {
                            self.tab_cloud(ui, t, ctx, app_id, &name, installed.as_ref(), owned.as_ref());
                            self.tab_general(ui, t, ctx, app_id, owned.as_ref());
                        }
                        PropTab::Updates => self.tab_updates(ui, t, ctx, app_id, installed.as_ref(), owned.as_ref()),
                        PropTab::Files => self.tab_files(ui, t, ctx, app_id, installed.as_ref()),
                        PropTab::Betas => self.tab_betas(ui, t, ctx, app_id, installed.as_ref(), owned.as_ref()),
                        PropTab::Controller => self.tab_controller(ui, t, ctx, app_id),
                        PropTab::Dlc => self.tab_dlc(ui, t, ctx, app_id, installed.as_ref(), owned.as_ref()),
                        PropTab::Workshop => self.tab_workshop(ui, t, ctx, app_id, installed.as_ref()),
                        PropTab::Notes => self.tab_notes(ui, t, ctx, app_id),
                        PropTab::Privacy => self.tab_privacy(ui, t, app_id),
                        PropTab::Customization => self.tab_custom(ui, t, app_id, ctx.state.steam_id, ctx.state.launch_epoch),
                    }
                });
            });
            if (ctx.state.moving.contains_key(&app_id)
                || ctx.state.backing_up.contains_key(&app_id)
                || ctx.state.restoring.is_some())
                && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true))
            {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
            if let Some(mut dlg) = self.props.as_mut().and_then(|p| p.storage_dialog.take()) {
                if dlg.show(ui, t, ctx, "props")
                    && let Some(p) = &mut self.props
                {
                    p.storage_dialog = Some(dlg);
                }
            }
        });
        if close {
            if let Some(p) = &mut self.props
                && p.notes.dirty
                && let Ok(store) = local::notes::NotesStore::default_store()
            {
                let _ = p.notes.flush_save(&store);
            }
            self.remember_cloud_return(ctx.state);
            self.props = None;
        }
    }

    fn settings_mut(&mut self, app: AppId) -> &mut GameSettings {
        self.games.entry(app).or_default()
    }

    /// Steam Cloud, as in Steam's Properties: toggle, usage, sync now.
    #[allow(clippy::too_many_arguments)]
    fn tab_cloud(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, name: &str, installed: Option<&InstalledGame>, owned: Option<&OwnedApp>) {
        if owned.and_then(|o| o.cloud.as_ref()).is_none() {
            self.cloud_return = None;
            if let Some(p) = &mut self.props {
                p.browser = Default::default();
                p.cloud_view.reset();
            }
            return;
        }
        if owned.is_some_and(|a| a.app_id != app) || !self.props.as_ref().is_some_and(|p| p.app == app) {
            return;
        }
        let report = Self::current_cloud_property_report(ctx.state, app, ctx.state.cloud.get(&app)).cloned();
        let install_absent = installed.is_none();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let install_absent = install_absent && ctx.local.incomplete_scans.is_empty()
            && !ctx.local.installations.iter().any(|g| g.app_id == app);
        let syncing = ctx.state.cloud_syncing.contains(&app);
        let live = crate::offline_ui::cloud_live(ctx.state);
        let pending = ctx.state.cloud_pending.contains(&app);
        let notice = Self::cloud_property_notice(live, syncing, pending, report.as_ref(), now_unix_secs());
        let ready = live && !syncing && !self.is_app_busy(ctx, app)
            && ctx.state.launching != Some(app) && ctx.state.restoring.is_none()
            && !self.cloud_hold.as_ref().is_some_and(|h| h.app == app);
        let mut sync_clicked = false;
        let mut changed = false;
        ui.label(w::text_semibold(t!("Cloud saves"), 16.0, t.text));
        let description = if self.cloud_global() {
            t!("Steam Cloud keeps your game data the same on every PC.")
        } else {
            t!("Automatic Steam Cloud sync is off in Settings.")
        };
        ui.label(w::text(description, 12.5, t.text_dim));
        ui.add_space(6.0);
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let s = self.games.entry(app).or_default();
                let mut on = !s.cloud_off;
                ui.add(egui::Label::new(w::text(t!("Keep saves for “{name}” in sync with Steam Cloud", name = name), 14.0, t.text)).wrap());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(crate::builtin::settings::toggle(&mut on)).changed() {
                        s.cloud_off = !on;
                        changed = true;
                    }
                });
            });
        });
        let local_check_unresolved = installed.is_some_and(|g|
            self.props.as_ref().is_some_and(|p| p.browser.blocks_capacity(
                ctx.state.steam_id, ctx.state.launch_epoch, app, &g.install_dir, ui.ctx().cumulative_frame_nr(),
            )));
        let (used, remaining) = cloud_usage_and_remaining(ctx.state, app, live, syncing, pending || local_check_unresolved);
        // The compatibility helper retains configured quota for its existing
        // callers/tests. A Properties readout may label only measured limits
        // as available, never a PICS fallback or a missing field.
        let remaining = (ctx.state.cloud_capacity(app).limit_source == client::cloud::CloudCapacitySource::Measured)
            .then_some(remaining).flatten();
        let size_label = |size: Option<u64>| size.map(ui::bytes).unwrap_or_else(|| "—".into());
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(w::text_semibold(t!("Available: {size}", size = size_label(remaining)), 12.5, t.accent));
                ui.label(w::text("/", 12.5, t.text_faint));
                ui.label(w::text(t!("Used: {size}", size = size_label(used)), 12.5, t.text_dim));
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            if let Some(g) = installed {
                ui.add_enabled_ui(ready, |ui| {
                    if w::button(ui, t, Some(icons::REFRESH), if syncing { t!("Syncing…") } else { t!("Sync now") }, w::Kind::Secondary, w::Size::Sm).clicked() {
                        sync_clicked = true;
                        ctx.send(Command::CloudSync { app_id: app, install_dir: g.install_dir.clone(), mode: client::cloud::Mode::Sync, keep_local: vec![], keep_cloud: vec![], then_launch: None });
                    }
                });
            }
            let backups = client::cloud::backups_dir(app);
            if backups.exists() && w::button(ui, t, Some(icons::FOLDER), t!("Backups of replaced saves"), w::Kind::Ghost, w::Size::Sm).clicked() {
                local::open_folder(&backups);
            }
            if let Some(receipt) = client::cloud::latest_backup(app, ctx.state.steam_id)
                && installed.is_some() && ready
                && w::button(ui, t, Some(icons::REFRESH), t!("Restore last rollback backup"), w::Kind::Ghost, w::Size::Sm).clicked()
            {
                match client::cloud::restore_from_backup(&receipt) {
                    Ok(outcome) => ctx.toast(t!("Restored {n} local save files from rollback backup.", n = outcome.restored_files)),
                    Err(err) => ctx.toast(t!("Could not restore rollback backup: {err}", err = err)),
                }
            }
            if let Some(summary) = notice {
                ui.label(w::text(summary, 12.5, t.away));
            } else if let Some(r) = &report {
                let text = Self::cloud_property_summary(r, now_unix_secs());
                ui.label(w::text(text, 12.5, if r.conflicts.is_empty() && !r.review_changed { t.text_faint } else { t.away }));
            } else {
                ui.label(w::text(t!("Not verified"), 12.5, t.text_dim));
            }
            if install_absent {
                ui.label(w::text(t!("Not installed"), 12.5, t.text_dim));
            }
        });
        if let (Some(r), Some(g)) = (&report, installed) {
            if ready && !sync_clicked && !changed && !r.conflicts.is_empty() && r.errors.is_empty() && r.review.is_some() {
                ui.horizontal(|ui| {
                    let names: Vec<String> = r.conflicts.iter().map(|c| c.name.clone()).collect();
                    if crate::offline_ui::can_restore_cloud(r)
                        && w::button(ui, t, Some(icons::DOWNLOAD), t!("Use the cloud's saves"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        ctx.resolve_cloud(r, g.install_dir.clone(), vec![], names.clone(), None);
                    }
                    if w::button(ui, t, Some(icons::DESKTOP), t!("Upload local saves"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        ctx.resolve_cloud(r, g.install_dir.clone(), names, vec![], None);
                    }
                });
            }
        }
        if let Some(g) = installed.filter(|_| !changed && !sync_clicked) {
            self.cloud_file_list(ui, t, ctx, app, &g.install_dir);
        } else if let Some(p) = &mut self.props {
            self.cloud_return = None;
            p.browser = Default::default();
            p.cloud_view.reset();
        }
        ui.add_space(14.0);
        if changed {
            self.send_cloud_settings(ctx);
        }
    }

    pub(crate) fn cloud_exact_time_label(time: u64, now_unix: u64, lang: i18n::Lang) -> String {
        if Self::cloud_time_is_known(time, now_unix) {
            ui::utc_timestamp(time, lang, true)
        } else {
            t!("Unknown", @lang lang).to_string()
        }
    }

    pub(crate) fn cloud_exact_size_label(size: u64, size_reported: bool, lang: i18n::Lang) -> String {
        let file = model::CloudFile {
            size,
            size_reported,
            ..Default::default()
        };
        file.size_for_display()
            .map_or_else(|| t!("Unknown", @lang lang).to_string(), ui::bytes)
    }

    /// Browse remote metadata without scanning saves. Management requires a separate copy check.
    fn cloud_file_list(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, dir: &std::path::Path) {
        self.cloud_file_list_at(ui, t, ctx, app, dir, now_unix_secs());
    }

    fn cloud_file_list_at(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        app: AppId,
        dir: &std::path::Path,
        now_unix: u64,
    ) {
        let state = ctx.state;
        let report = Self::current_cloud_property_report(state, app, state.cloud.get(&app));
        let live = crate::offline_ui::cloud_live(state);
        let busy = self.is_app_busy(ctx, app) || state.launching == Some(app) || state.restoring.is_some()
            || self.cloud_hold.as_ref().is_some_and(|h| h.app == app);
        let enabled = self.cloud_enabled(app);
        let Some(props) = self.props.as_mut() else { return };
        if app == 0 || props.app != app {
            self.cloud_return = None;
            props.browser = Default::default();
            props.cloud_view.reset();
            return;
        }
        let browser = &mut props.browser;
        let cloud_view = &mut props.cloud_view;
        #[cfg(test)]
        cloud_view.begin_test_frame();
        if !enabled && live {
            self.cloud_return = None;
            *browser = Default::default();
            cloud_view.reset();
            ui.label(w::text(t!("Not verified"), 12.5, t.text_dim));
            return;
        }
        if !live {
            self.cloud_return = None;
            *browser = Default::default();
            cloud_view.reset();
            ui.label(w::text(t!("Cloud files are unavailable offline."), 12.5, t.text_dim));
            return;
        }
        let frame = ui.ctx().cumulative_frame_nr();
        let focused = ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
            && i.viewport().minimized != Some(true));
        browser.bind_current(state, app, dir, frame, focused);
        let now = std::time::Instant::now();
        if let Some(wait) = browser.remote_wait(now) {
            cloud_view.clear_detail();
            ui.ctx().request_repaint_after(wait);
            ui.label(w::text(t!("Checking cloud files…"), 12.5, t.text_dim));
            return;
        }
        if busy {
            browser.selection = None;
            cloud_view.clear_detail();
            if state.cloud_syncing.contains(&app) {
                ui.label(w::text(t!("Syncing…"), 12.5, t.text_dim));
            }
            return;
        }
        ui.add_space(8.0);
        let refresh = ui.add_enabled_ui(focused, |ui| {
            w::button(ui, t, Some(icons::REFRESH), t!("Refresh cloud files"), w::Kind::Ghost, w::Size::Sm).clicked()
        }).inner;
        let auto = enabled && browser.needs_browse();
        if focused && (auto || refresh) {
            browser.restore_return_view(state, self.cloud_return.take());
            if let Some(command) = browser.browse(now) {
                cloud_view.clear_detail();
                ctx.send(command);
                ui.ctx().request_repaint();
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(12));
            }
            return;
        }
        if browser.submitted {
            cloud_view.clear_detail();
            ui.label(w::text(t!("Refresh the list to check the deletion result."), 12.5, t.text_dim));
            return;
        }
        // Remote metadata never authorizes a local comparison or file operation.
        // Only the matching, independently requested copy proof enters the managed path.
        let managed = browser.management_current(state, now);
        let verified = if managed {
            report.filter(|r| browser.listed_current(state, r))
        } else { None };
        let remote = if managed { None } else { browser.remote_rows() };
        Self::paint_cloud_rows(ui, t, ctx, app, dir, now_unix, now, frame, focused,
            browser, cloud_view, verified, remote);
    }

    // Paint either a read-only remote snapshot or an independently admitted local
    // comparison. The production caller obtains the latter only via management_current.
    // View data alone cannot dispatch a file operation: the browser rechecks its
    // exact visit, listed metadata and selected row when choosing and confirming.
    fn paint_cloud_rows(
        ui: &mut Ui, t: &Theme, ctx: &Ctx, app: AppId, dir: &std::path::Path,
        now_unix: u64, now: std::time::Instant, frame: u64, focused: bool,
        browser: &mut super::cloud_browser::Browser, cloud_view: &mut CloudListView,
        verified: Option<&model::CloudReport>, remote: Option<(u64, bool, Arc<Vec<model::CloudFile>>)>,
    ) {
        use super::cloud_browser::{Readback, RefreshScroll, Selection, file_size_label, with_file_row};
        let state = ctx.state;
        let (files, version, list_scope, scroll_scope, open) = if let Some(r) = verified {
            let (Some(list), Some(scroll)) = (browser.list_identity(), browser.scroll_identity()) else {
                browser.selection = None;
                cloud_view.reset();
                return;
            };
            (r.files.as_slice(), r.finished, list, scroll, browser.open)
        } else if let Some((request, expanded, rows)) = &remote {
            browser.selection = None;
            let list = ui.id().with(("properties-remote-list", *request));
            (rows.as_slice(), *request, list, list.with("read-only"), *expanded)
        } else {
            browser.selection = None;
            cloud_view.reset();
            let label = if browser.remote_failed() || browser.comparison_failed() {
                t!("Could not check cloud files. Refresh to try again.")
            } else { t!("Not verified") };
            ui.label(w::text(label, 12.5, t.text_dim));
            return;
        };
        let readback = if verified.is_some() { browser.readback() } else { browser.remote_readback() };
        if let Some((path, result)) = readback {
            // A count for this exact reviewed path, not a claim that a
            // deletion was acknowledged. Conflicts and replacements stay unknown.
            let result = match result {
                Readback::Present => t!("Files in the cloud ({n})", n = 1),
                Readback::Missing => t!("Files in the cloud ({n})", n = 0),
                Readback::Unverified => t!("Not verified").to_string(),
            };
            w::panel(t).show(ui, |ui| {
                Self::cloud_path_detail(ui, t, list_scope.with("deletion-readback"), path);
                ui.label(w::text_medium(result, 12.5, t.text_dim));
            });
        }
        if files.is_empty() {
            cloud_view.reset();
            ui.label(w::text(t!("No files in Steam Cloud."), 12.5, t.text_dim));
            return;
        }
        let can_delete = focused && verified.is_some_and(|r| r.conflicts.is_empty());
        if !can_delete { browser.selection = None; }
        ui.horizontal(|ui| {
            let label = t!("Files in the cloud ({n})", n = files.len());
            if w::button(ui, t, Some(if open { icons::CARET_DOWN } else { icons::CARET_RIGHT }), &label, w::Kind::Ghost, w::Size::Sm).clicked() {
                if verified.is_some() { browser.set_open(!open); } else { browser.toggle_remote(); }
                if open {
                    cloud_view.clear_detail();
                }
            }
            if open && let Some(r) = verified {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.push_id(list_scope.with("all-files"), |ui| {
                        ui.add_enabled_ui(can_delete, |ui| {
                            let response = w::button(ui, t, Some(icons::TRASH), t!("Delete all"), w::Kind::Ghost, w::Size::Sm);
                            if response.enabled() && browser.take_return_focus(response.id, frame) {
                                response.request_focus();
                            }
                            if response.clicked() {
                                cloud_view.clear_detail();
                                let names = r.files.iter().map(|f| f.raw.clone()).collect();
                                browser.choose(r, Selection { names, label: t!("all {n} files", n = r.files.len()).to_string(), frame }, response.id);
                            }
                        });
                    });
                });
            }
        });
        if verified.is_none() && open {
            if browser.comparison_failed() {
                ui.label(w::text(t!("Could not check cloud files. Refresh to try again."), 12.5, t.away));
            }
            let waiting = browser.management_waiting();
            let manage = ui.add_enabled_ui(focused && !waiting, |ui|
                w::button(ui, t, Some(icons::GEAR), t!("Manage"), w::Kind::Ghost, w::Size::Sm).clicked()).inner;
            if manage && let Some(command) = browser.begin_management(state, dir, now) {
                ctx.send(command);
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(12));
            }
        }
        if !open {
            cloud_view.clear_detail();
            return;
        }
        if !focused || browser.selection.is_some() {
            cloud_view.clear_detail();
        } else if cloud_view.detail.as_ref().is_some_and(|detail| {
            detail.list_scope != list_scope || !files.iter().any(|f| detail.matches_file(f))
        }) {
            cloud_view.clear_detail();
        }
        if verified.is_some() {
            ui.label(w::text(t!("Individual file downloads are unavailable. Deleting a cloud file keeps the local copy."), 12.5, t.text_dim));
        }
        cloud_view.ensure_order(list_scope, files, version, now_unix);
        let restore = if verified.is_some() { browser.take_refresh_scroll() }
            else { browser.take_remote_scroll().map(RefreshScroll::ReportRow) };
        match restore {
            Some(RefreshScroll::Start) => {
                cloud_view.page = 0;
                cloud_view.scroll_reset = true;
            }
            Some(RefreshScroll::ReportRow(index)) => {
                if let Some(target_page) = cloud_view.cache.as_ref().and_then(|c| c.page_for_report_row(index))
                    && cloud_view.page != target_page
                {
                    cloud_view.page = target_page;
                    cloud_view.scroll_reset = true;
                }
            }
            None => {}
        }
        let total_pages = cloud_view.cache.as_ref().map_or(1, CloudOrderCache::total_pages);
        if total_pages > 1 {
            let cur_page = cloud_view.page;
            ui.push_id(list_scope.with("cloud-pager"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                    let prev_resp = ui.add_enabled_ui(focused && cur_page > 0, |ui| {
                        w::button(ui, t, Some(icons::CARET_LEFT), t!("Previous"), w::Kind::Ghost, w::Size::Sm)
                    }).inner;
                    ui.label(w::text(
                        t!("Page {page} of {pages}", page = cur_page + 1, pages = total_pages),
                        12.0,
                        t.text_dim,
                    ));
                    let next_resp = ui.add_enabled_ui(focused && cur_page + 1 < total_pages, |ui| {
                        w::button(ui, t, Some(icons::CARET_RIGHT), t!("Next"), w::Kind::Ghost, w::Size::Sm)
                    }).inner;
                    #[cfg(test)]
                    {
                        cloud_view.last_pager_prev = Some(prev_resp.rect);
                        cloud_view.last_pager_next = Some(next_resp.rect);
                    }
                    if prev_resp.clicked() {
                        cloud_view.page = cur_page.saturating_sub(1);
                        cloud_view.scroll_reset = true;
                        cloud_view.clear_detail();
                    } else if next_resp.clicked() {
                        cloud_view.page = (cur_page + 1).min(total_pages - 1);
                        cloud_view.scroll_reset = true;
                        cloud_view.clear_detail();
                    }
                });
            });
        }
        let page_indices: Vec<usize> = cloud_view
            .cache
            .as_ref()
            .map(|c| c.page_slice(cloud_view.page).to_vec())
            .unwrap_or_default();
        let reset_scroll = std::mem::take(&mut cloud_view.scroll_reset);
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut area = egui::ScrollArea::vertical().id_salt(scroll_scope).max_height(260.0);
            if restore == Some(RefreshScroll::Start) || (restore.is_none() && reset_scroll) {
                area = area.vertical_scroll_offset(0.0);
            }
            area.show(ui, |ui| {
                let mut first_visible = None;
                #[cfg(test)]
                {
                    cloud_view.last_rendered_rows = page_indices.len();
                }
                for index in page_indices {
                    let f = &files[index];
                    let row = with_file_row(ui, list_scope, f, |ui| {
                        let unambiguous = if verified.is_some() { browser.displayed_row_selectable(f) }
                            else { !f.raw.is_empty() && !f.name.is_empty() &&
                                cloud_view.cache.as_ref().is_some_and(|c| !c.ambiguous_names.contains(&f.name)) };
                        let inspected = cloud_view
                            .detail
                            .as_ref()
                            .is_some_and(|d| d.list_scope == list_scope && d.matches_file(f));
                        ui.horizontal(|ui| {
                            ui.label(w::text(icons::NOTE, 13.0, t.text_faint));
                            let when = if Self::cloud_time_is_known(f.time, now_unix) { ui::ago(f.time) } else { "—".into() };
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if let Some(r) = verified {
                                    ui.add_enabled_ui(can_delete && unambiguous, |ui| {
                                    let response = w::icon_button_sized(ui, t, icons::TRASH, &t!("Delete from Steam Cloud"), false, 0, 22.0);
                                    #[cfg(test)]
                                    cloud_view.last_trash_enabled.push((f.raw.clone(), response.enabled()));
                                    if response.enabled() && browser.take_return_focus(response.id, frame) {
                                        response.request_focus();
                                        if !ui.clip_rect().contains_rect(response.rect) {
                                            response.scroll_to_me(Some(Align::Center));
                                        }
                                    }
                                    if response.clicked() {
                                        cloud_view.clear_detail();
                                        browser.choose(r, Selection { names: vec![f.raw.clone()], label: f.name.clone(), frame }, response.id);
                                    }
                                    if !unambiguous { let _ = response.on_disabled_hover_text(t!("Ambiguous cloud path")); }
                                    });
                                }
                                let detail_btn = ui.push_id("row-details", |ui| {
                                    ui.add_enabled_ui(focused, |ui| {
                                        w::icon_button_sized(ui, t, icons::INFO, t!("Details"), inspected, 0, 22.0)
                                    }).inner
                                }).inner;
                                #[cfg(test)]
                                cloud_view.last_detail_buttons.push((f.raw.clone(), detail_btn.id, detail_btn.rect));
                                if detail_btn.enabled()
                                    && cloud_view.take_detail_return_focus(list_scope, detail_btn.id, frame, focused)
                                {
                                    detail_btn.request_focus();
                                    if !ui.clip_rect().contains_rect(detail_btn.rect) {
                                        detail_btn.scroll_to_me(Some(Align::Center));
                                    }
                                }
                                ui.label(w::text(when, 12.0, t.text_faint));
                                ui.label(w::text(file_size_label(f), 12.0, t.text_dim));
                                let name_resp = ui
                                    .add(egui::Label::new(w::text(&f.name, 12.5, t.text)).truncate().sense(Sense::click()))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_ui(|ui| {
                                        ui.set_max_width(420.0);
                                        Self::cloud_path_detail(ui, t, list_scope.with("row-tooltip"), &f.name);
                                    });
                                if focused && browser.selection.is_none() && (detail_btn.clicked() || name_resp.clicked()) {
                                    cloud_view.detail = Some(CloudRowDetail::from_file(
                                        list_scope,
                                        f,
                                        unambiguous,
                                        detail_btn.id,
                                        frame,
                                    ));
                                    cloud_view.detail_return_focus = None;
                                    ui.ctx().request_repaint();
                                }
                            });
                        });
                        if !unambiguous {
                            ui.label(w::text(t!("Ambiguous cloud path"), 11.5, t.away));
                        }
                    }).response;
                    if restore == Some(RefreshScroll::ReportRow(index)) {
                        // Navigation only; never focus a destructive control on refresh.
                        row.scroll_to_me(Some(Align::Min));
                    }
                    if first_visible.is_none() && ui.clip_rect().intersects(row.rect) {
                        first_visible = Some(f);
                    }
                }
                if restore.is_none() && let Some(file) = first_visible {
                    if verified.is_some() { browser.remember_visible_row(file); }
                    else { browser.remember_remote_row(file); }
                }
            });
        });
        if browser.selection.is_none()
            && let Some(detail) = cloud_view.detail.clone()
        {
            let mut close_detail = false;
            let lang = i18n::language();
            let exact_time = Self::cloud_exact_time_label(detail.time, now_unix, lang);
            let exact_size = Self::cloud_exact_size_label(detail.size, detail.size_reported, lang);
            let content_rect = ui.ctx().content_rect();
            let modal_w = (content_rect.width() - 88.0).clamp(200.0, 440.0);
            let path_max_h = if content_rect.height() <= 320.0 { 68.0 } else { 104.0 };
            let modal = w::modal(ui.ctx(), list_scope.with(("cloud_detail", detail.opened_frame))).show(ui.ctx(), |ui| {
                ui.set_width(modal_w);
                ui.label(w::text_bold(t!("Details"), 16.0, t.text));
                Self::cloud_path_detail_max(
                    ui,
                    t,
                    list_scope.with(("detail-path", detail.opened_frame)),
                    &detail.name,
                    path_max_h,
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text_medium(format!("{}:", t!("Modified")), 12.5, t.text_dim));
                    ui.label(w::text(&exact_time, 12.5, t.text));
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text_medium(format!("{}:", t!("Size")), 12.5, t.text_dim));
                    ui.label(w::text(&exact_size, 12.5, t.text));
                });
                if !detail.unambiguous {
                    ui.label(w::text(t!("Ambiguous cloud path"), 12.0, t.away));
                }
                ui.add_space(8.0);
                let back = w::button(ui, t, None, t!("Close"), w::Kind::Secondary, w::Size::Sm);
                #[cfg(test)]
                {
                    cloud_view.last_detail_close_rect = Some(back.rect);
                }
                if frame == detail.opened_frame {
                    back.request_focus();
                }
                close_detail = back.clicked();
            });
            if close_detail || modal.should_close() {
                cloud_view.close_detail(list_scope, frame, focused);
                ui.ctx().request_repaint();
            }
            return;
        }
        let Some(r) = verified else { return };
        let Some(pick) = &browser.selection else { return };
        let mut cancel = false;
        let mut confirm = false;
        let modal = w::modal(ui.ctx(), list_scope.with(("cloud_delete", pick.frame))).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.label(w::text(icons::TRASH, 28.0, t.danger));
            ui.label(w::text_bold(t!("Delete from Steam Cloud"), 18.0, t.text));
            Self::cloud_path_detail(ui, t, list_scope.with(("review-path", pick.frame)), &pick.label);
            ui.add_space(4.0);
            ui.add(egui::Label::new(w::text(t!("Your other PCs won't get it any more. The copy on this PC stays, and Aurora won't upload it again."), 13.0, t.text_dim)).wrap());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let back = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                if frame == pick.frame { back.request_focus(); }
                cancel = back.clicked();
                confirm = w::button(ui, t, Some(icons::TRASH), t!("Delete"), w::Kind::Danger, w::Size::Md).clicked();
            });
        });
        if cancel || modal.should_close() {
            browser.cancel_selection(frame);
            ui.ctx().request_repaint();
        } else if confirm && can_delete && let Some(names) = browser.confirm(r, frame) {
            ctx.send(Command::CloudDelete { app_id: app, install_dir: dir.to_path_buf(), names });
        }
    }

    // Keep the exact path fully readable without letting its length push
    // confirmation controls off screen. It is not part of a localized sentence.
    fn cloud_path_detail(ui: &mut Ui, t: &Theme, id: egui::Id, path: &str) -> egui::Rect {
        Self::cloud_path_detail_max(ui, t, id, path, 104.0)
    }

    fn cloud_path_detail_max(
        ui: &mut Ui,
        t: &Theme,
        id: egui::Id,
        path: &str,
        max_height: f32,
    ) -> egui::Rect {
        egui::ScrollArea::vertical().id_salt(id).max_height(max_height)
            .auto_shrink([false, true]).show(ui, |ui| {
                ui.add(egui::Label::new(w::text(path, 13.0, t.text)).wrap());
            }).inner_rect
    }

    // Property windows belong to a single app. Never use this display cache to plan a download.
    fn displayed_dlc(&mut self, g: &InstalledGame) -> Arc<std::collections::BTreeSet<AppId>> {
        let read = || Arc::new(local::manage::installed_depots(g).into_iter().filter_map(|d| d.dlc_app).collect());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(p) = self.props.as_mut().filter(|p| p.app == g.app_id) {
            if let Some((root, stamp, at, ids)) = &p.dlc_snapshot
                && root == &g.library && *stamp == g.last_updated && at.elapsed().as_secs() < 10
            {
                return Arc::clone(ids);
            }
            let ids = read();
            p.dlc_snapshot = Some((g.library.clone(), g.last_updated, std::time::Instant::now(), Arc::clone(&ids)));
            return ids;
        }
        read()
    }

    /// DLC, like Steam's tab: choose which to install, with size.
    fn tab_dlc(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, installed: Option<&InstalledGame>, owned: Option<&OwnedApp>) {
        let state = ctx.state;
        let mut dlc: Vec<&OwnedApp> = state.apps.as_ref().map(|a| a.values().filter(|d| d.is_dlc() && d.parent == Some(app)).collect()).unwrap_or_default();
        dlc.sort_by_cached_key(|d| (d.name.to_lowercase(), d.app_id));
        ui.horizontal(|ui| {
            if w::button(ui, t, Some(icons::STORE), t!("More in store"), w::Kind::Secondary, w::Size::Md).clicked() {
                ctx.navigate("store", Some(format!("app:{app}")));
            }
            let search = &mut self.props.as_mut().expect("open").dlc_search;
            w::search(ui, t, search, &t!("Search…"), 260.0);
        });
        ui.add_space(10.0);
        if dlc.is_empty() {
            ui.label(w::text(t!("You don't own any DLC for this game."), 13.5, t.text_faint));
            return;
        }
        let q = self.props.as_ref().map(|p| p.dlc_search.trim().to_lowercase()).unwrap_or_default();
        // Size of each DLC's own content, from the game's depots.
        let installed_branch = installed.map(|g| self.cached_build(g).1.to_owned()).unwrap_or_default();
        let branch = super::display_branch(self.games.get(&app).map_or("", |s| s.branch.as_str()), &installed_branch).to_owned();
        let size_of = |d: AppId| -> u64 { owned.map(|o| o.depots.iter().filter(|x| x.dlc_app == Some(d))
            .filter_map(|x| x.manifest(&branch).filter(|m| m.0 != 0).map(|m| m.1)).sum()).unwrap_or(0) };
        let mut changed = false;
        // What's on disk now: a DLC with content counts as installed when its
        // depots are (an update keeps those; ticking adds, unticking removes).
        let on_disk = installed.map(|g| self.displayed_dlc(g));
        let has_content = |d: AppId| owned.is_some_and(|o| o.depots.iter().any(|x| x.dlc_app == Some(d)));
        let is_installed = |d: AppId| on_disk.as_ref().is_some_and(|ids| ids.contains(&d));
        egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.add_sized(vec2(70.0, 30.0), egui::Label::new(w::caption_text(&t, t!("INSTALL"))));
                ui.add_sized(vec2((ui.available_width() - 110.0).max(0.0), 30.0), egui::Label::new(w::caption_text(&t, t!("NAME"))));
                ui.label(w::caption_text(&t, t!("SIZE")));
            });
            for d in dlc.iter().filter(|d| q.is_empty() || d.name.to_lowercase().contains(&q)) {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    let s = self.games.entry(app).or_default();
                    let mut on = if installed.is_some() && has_content(d.app_id) {
                        (is_installed(d.app_id) && !s.disabled_dlc.contains(&d.app_id)) || s.enabled_dlc.contains(&d.app_id)
                    } else {
                        // Not installed yet: a new install gets owned DLC unless unticked.
                        !s.disabled_dlc.contains(&d.app_id)
                    };
                    if w::check(ui, t, &mut on, "").changed() {
                        if on {
                            s.disabled_dlc.remove(&d.app_id);
                            s.enabled_dlc.insert(d.app_id);
                        } else {
                            s.disabled_dlc.insert(d.app_id);
                            s.enabled_dlc.remove(&d.app_id);
                        }
                        changed = true;
                    }
                    ui.add_space(22.0);
                    // DLC without its own art shows the game's, with a DLC badge, like Steam.
                    let (r, _) = ui.allocate_exact_size(vec2(96.0, 45.0), Sense::hover());
                    let own = d.store_assets && w::paint_cover(ui, r, &art::header(d.app_id), t.corner_small());
                    if !own {
                        w::image_or_skeleton(ui, t, r, &art::header(app), t.corner_small());
                        let badge = egui::Rect::from_min_size(r.min, vec2(28.0, 14.0));
                        ui.painter().rect_filled(badge, egui::CornerRadius { nw: 4, se: 4, ne: 0, sw: 0 }, t.accent_2);
                        ui.painter().text(badge.center(), egui::Align2::CENTER_CENTER, "DLC", w::font_bold(9.0), egui::Color32::WHITE);
                    }
                    ui.add_space(8.0);
                    ui.add_sized(vec2((ui.available_width() - 100.0).max(0.0), 45.0), egui::Label::new(w::text_medium(&d.name, 13.5, t.text)).wrap());
                    let size = size_of(d.app_id);
                    ui.label(w::text(if size > 0 { ui::bytes(size) } else { "—".into() }, 12.5, t.text_dim));
                });
            }
            ui.add_space(6.0);
        });
        if changed {
            ctx.toast(t!("DLC choice saved. Apply now to download or remove it, or it applies on the next update."));
        }
        if let Some(g) = installed {
            ui.add_space(10.0);
            let running = ctx.state.downloads.get(&app).is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed) && !d.verifying());
            let hint = if running { t!("Restarts the running download with your DLC choice") } else { t!("Downloads ticked DLC and removes unticked DLC") };
            if w::button(ui, t, Some(icons::DOWNLOAD), t!("Apply now"), w::Kind::Primary, w::Size::Sm).on_hover_text(hint).clicked() {
                self.apply_game_changes(ctx, app, g.library.clone());
            }
        }
    }

    fn tab_general(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, owned: Option<&OwnedApp>) {
        let steam_opts = ctx.local.steam_launch_options.get(&app).cloned();
        let mut imported = false;
        let s = self.settings_mut(app);
        section(ui, t, t!("Launch options"), t!("Extra arguments added when the game starts. As in Steam, %command% stands for the game: MANGOHUD=1 gamemoderun %command% -novid"), |ui| {
            ui.add(egui::TextEdit::singleline(&mut s.args).hint_text("MANGOHUD=1 %command% -novid").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).with_edit_menu();
            if let Some(opts) = steam_opts.as_deref().filter(|o| o.trim() != s.args.trim()) {
                ui.add_space(6.0);
                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Import from Steam"), w::Kind::Secondary, w::Size::Sm)
                    .on_hover_text(opts)
                    .clicked()
                {
                    s.args = opts.to_string();
                    imported = true;
                }
            }
        });
        if imported {
            ctx.toast(t!("Imported launch options from Steam"));
        }
        section(ui, t, t!("In-game overlay"), t!("Open friends and chat with Shift+Tab while playing."), |ui| {
            if ui.add(crate::builtin::settings::toggle(&mut s.overlay_on)).changed() {
                client::set_app_overlay(app, s.overlay_on);
            }
        });
        use crate::bigpicture::game_language::label;
        let langs = owned.map(client::game_language::choices).unwrap_or_default();
        if !langs.is_empty() || !s.language.is_empty() {
            section(ui, t, t!("Language"), t!("Which language to download for this game."), |ui| {
                let current = if s.language.is_empty() {
                    t!("Keep game language").to_owned()
                } else {
                    label(&s.language).into_owned()
                };
                egui::ComboBox::from_id_salt(("game-lang", app)).selected_text(current).width(240.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.language, String::new(), t!("Keep game language"));
                    for l in &langs {
                        ui.selectable_value(&mut s.language, l.clone(), label(l).as_ref());
                    }
                });
            });
        }
        if let Some(notice) = crate::bigpicture::remote_play::game_notice(
            owned.map_or(&[], |o| o.categories.as_slice()),
        ) {
            section(
                ui,
                t,
                crate::bigpicture::remote_play::settings_title(),
                notice,
                |_| {},
            );
        }
    }

    fn tab_updates(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, installed: Option<&InstalledGame>, owned: Option<&OwnedApp>) {
        if let Some(g) = installed {
            let (build, installed_branch) = self.cached_build(g);
            let installed_branch = installed_branch.to_owned();
            let branch = super::display_branch(self.games.get(&app).map_or("", |s| s.branch.as_str()), &installed_branch);
            let latest = owned.and_then(|o| super::visible_release(&o.branches, branch)).map(|b| (b.build_id, b.updated));
            let switching = branch != installed_branch;
            let idle = !ctx.state.download_held(app) && !ctx.state.download_queue.contains(&app)
                && ctx.state.downloads.get(&app).is_none_or(|d| d.phase == model::DownloadPhase::Done && d.error.is_none());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let idle = idle && !super::pending_change(ctx.state, app);
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("upd-grid").num_columns(2).spacing(vec2(24.0, 6.0)).show(ui, |ui| {
                    ui.label(w::caption_text(&t, t!("INSTALLED BUILD")));
                    ui.label(w::text(if build == 0 { "—".into() } else { build.to_string() }, 13.5, t.text));
                    ui.end_row();
                    if let Some((b, when)) = latest {
                        ui.label(w::caption_text(&t, if client::STANDALONE_ARM && !ctx.state.online() { t!("CACHED BUILD") } else { t!("LATEST BUILD") }));
                        ui.label(w::text(format!("{b}  ·  {}", super::news::date(when)), 13.5, t.text));
                        ui.end_row();
                    }
                    ui.label(w::caption_text(&t, t!("LAST UPDATED")));
                    ui.label(w::text(g.last_updated.map(super::news::date).unwrap_or_else(|| "—".into()), 13.5, t.text));
                    ui.end_row();
                });
                ui.add_space(8.0);
                match latest {
                    _ if client::STANDALONE_ARM && g.state == model::InstallState::UpdateRequired && !ctx.state.online() => {
                        ui.label(w::text(t!("Update required"), 14.0, t.away));
                    }
                    _ if client::STANDALONE_ARM && !ctx.state.online() => {
                        if build != 0 && !switching && latest.is_some_and(|(b, _)| b != build) {
                            ui.label(w::text(t!("Cached version differs"), 14.0, t.away));
                        }
                    }
                    Some((b, _)) if build != 0 && (switching || b != build) => {
                        ui.label(w::text(format!("{}  {}", icons::DOWNLOAD, t!("An update is available.")), 14.0, t.away));
                        if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update now"), w::Kind::Primary, w::Size::Sm).clicked() {
                            self.queue_install(ctx, app, Some(g.library.clone()));
                        }
                    }
                    Some(_) if build != 0 && idle && g.state == model::InstallState::Installed => {
                        ui.label(w::text(format!("{}  {}", icons::CHECK, t!("Up to date")), 14.0, t.play));
                    }
                    _ => {}
                }
            });
            ui.add_space(12.0);
        }
        let s = self.settings_mut(app);
        section(ui, t, t!("Automatic updates"), t!("When this game should be updated."), |ui| {
            let opts = [(0u8, t!("Always keep this game updated")), (1, t!("Only update when I launch it")), (2, t!("High priority: update before other games"))];
            for (v, l) in opts {
                w::radio_value(ui, t, &mut s.auto_update, v, l);
            }
        });
        let mut background = s.background;
        section(ui, t, t!("Background downloads"), t!("Whether updates for this game may download while you play something else."), |ui| {
            let opts = [(0u8, t!("Use the global setting")), (1, t!("Always allow")), (2, t!("Never allow"))];
            for (v, l) in opts {
                w::radio_value(ui, t, &mut background, v, l);
            }
        });
        if background != s.background {
            self.set_game_background_downloads(app, background);
        }
    }

    fn tab_files(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, installed: Option<&InstalledGame>) {
        // Being downloaded: its folder already exists, so it can be opened.
        match super::setup_state(ctx, app, installed.is_some()) {
            super::Setup::Downloading(d) => {
                w::panel(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let pct = d.disk_done as f64 * 100.0 / d.disk_total.max(1) as f64;
                    let label = if d.paused { t!("Download paused at {pct}%", pct = format!("{pct:.0}")) } else { t!("Installing… {pct}%", pct = format!("{pct:.0}")) };
                    ui.label(w::text_semibold(label, 15.0, t.accent));
                    ui.label(w::text(format!("{} / {}", ui::bytes(d.disk_done), ui::bytes(d.disk_total)), 12.5, t.text_dim));
                    w::progress(ui, t, (pct / 100.0) as f32, ui.available_width());
                    if let Some(dir) = &d.install_dir {
                        ui.add_space(6.0);
                        let path = dir.display().to_string();
                        ui.add(egui::Label::new(w::text(&path, 12.5, t.text_dim).monospace()).truncate()).on_hover_text(&path);
                    }
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        if let Some(dir) = d.install_dir.as_ref().filter(|p| p.exists()) {
                            if w::button(ui, t, Some(icons::FOLDER), t!("Browse…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                local::open_folder(dir);
                            }
                        }
                        let (icon, label, cmd) = if d.paused {
                            (icons::PLAY, t!("Resume download"), Command::ResumeDownload { app_id: app })
                        } else {
                            ("\u{E39E}", t!("Pause download"), Command::PauseDownload { app_id: app })
                        };
                        if w::button(ui, t, Some(icon), label, w::Kind::Secondary, w::Size::Sm).clicked() {
                            ctx.send(cmd);
                        }
                        if w::button(ui, t, Some(icons::X), t!("Cancel download"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            ctx.send(Command::CancelDownload { app_id: app });
                        }
                    });
                });
                return;
            }
            super::Setup::Queued if installed.is_none() => {
                ui.label(w::text(t!("Waiting in the download queue."), 14.0, t.accent));
                if w::button(ui, t, Some(icons::X), t!("Remove from download queue"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    ctx.send(Command::CancelDownload { app_id: app });
                }
                return;
            }
            _ => {}
        }
        let Some(g) = installed else {
            ui.label(w::text(t!("This game isn't installed."), 14.0, t.text_dim));
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Install"), w::Kind::Primary, w::Size::Md).clicked() {
                    self.open_install_dialog(ctx, app);
                }
                if w::button(ui, t, Some(icons::RESTORE), t!("Restore game backup…"), w::Kind::Secondary, w::Size::Md).clicked() {
                    let dlg = super::super::storage_ui::StorageDialog::Restore(super::super::storage_ui::RestoreDialog::new(ctx));
                    if let Some(p) = &mut self.props {
                        p.storage_dialog = Some(dlg);
                    }
                }
            });
            if let Some(r) = &ctx.state.restoring {
                ui.add_space(8.0);
                super::super::storage_ui::restore_progress_card(ui, t, ctx, r);
            }
            return;
        };
        let game_name = ctx
            .state
            .app_name(app)
            .map(String::from)
            .unwrap_or_else(|| g.name.clone());
        let op_busy = self.is_app_busy(ctx, app);
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_semibold(t!("Size of installation: {size}", size = ui::bytes(g.size_on_disk)), 15.0, t.text));
            let path = g.install_dir.display().to_string();
            ui.add(egui::Label::new(w::text(&path, 12.5, t.text_dim).monospace()).truncate()).on_hover_text(&path);
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if w::button(ui, t, Some(icons::FOLDER), t!("Browse…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    local::open_folder(&g.install_dir);
                }
                #[cfg(not(windows))]
                if let Some(pfx) = local::compat::prefix_dir(&g.install_dir, app) {
                    if w::button(ui, t, Some(icons::FOLDER), t!("Browse Proton prefix"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        local::open_folder(&pfx);
                    }
                }
                if ui.add_enabled_ui(!op_busy, |ui| w::button(ui, t, Some(icons::SHIELD), t!("Verify integrity of game files"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
                    self.start_verify(ctx, g);
                }
                if ui.add_enabled_ui(!op_busy, |ui| w::button(ui, t, Some(icons::DRIVES), t!("Move install folder…"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
                    let dlg = super::super::storage_ui::StorageDialog::Move(super::super::storage_ui::MoveDialog::new(g.clone(), game_name.clone(), ctx));
                    if let Some(p) = &mut self.props {
                        p.storage_dialog = Some(dlg);
                    }
                }
                if ui.add_enabled_ui(!op_busy, |ui| w::button(ui, t, Some(icons::PACKAGE), t!("Back up game files…"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
                    let dlg = super::super::storage_ui::StorageDialog::Backup(super::super::storage_ui::BackupDialog::new(g.clone(), game_name.clone()));
                    if let Some(p) = &mut self.props {
                        p.storage_dialog = Some(dlg);
                    }
                }
                if w::button(ui, t, Some(icons::DESKTOP), t!("Add desktop shortcut"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.add_shortcut(ctx, app, g);
                }
            });
        });
        if let Some(mp) = ctx.state.moving.get(&app) {
            ui.add_space(8.0);
            super::super::storage_ui::move_progress_panel(ui, t, ctx, app, mp);
        }
        if let Some(bp) = ctx.state.backing_up.get(&app) {
            ui.add_space(8.0);
            super::super::storage_ui::backup_progress_panel(ui, t, ctx, app, bp);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scoped_verify_shown = {
            if let Some(view) = self.resolve_desktop_scoped_verify(ctx, g) {
                ui.add_space(8.0);
                let mut cancel_ticket = None;
                let mut manual_update_library = None;
                let can_manual_update = !self.is_app_busy(ctx, app) && !ctx.state.download_held(app);
                render_desktop_scoped_verify(
                    ui,
                    t,
                    &view,
                    |ticket| cancel_ticket = Some(ticket),
                    |ui, report| {
                        if can_manual_update {
                            for copy in local::odin_verify::manual_targets(app, &ctx.local.installations)
                                .filter(|copy| {
                                    copy.library == g.library
                                        && copy.install_dir == g.install_dir
                                        && report.applies_to(copy)
                                })
                            {
                                ui.add_space(6.0);
                                ui.push_id(
                                    ("odin-scoped-manual-update", ctx.state.steam_id, app, &copy.install_dir),
                                    |ui| {
                                        ui.label(w::text(copy.install_dir.display().to_string(), 12.5, t.text_dim).monospace());
                                        if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update this installation"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                            manual_update_library = Some(copy.library.clone());
                                        }
                                    },
                                );
                            }
                        }
                    },
                );
                if let Some(ticket) = cancel_ticket {
                    self.cancel_desktop_scoped_verify(ctx, g, ticket);
                }
                if let Some(library) = manual_update_library {
                    self.queue_install(ctx, app, Some(library));
                }
                true
            } else {
                false
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let scoped_verify_shown = false;

        if !scoped_verify_shown
            && let Some((done_bytes, total_bytes)) = ctx
                .state
                .downloads
                .get(&app)
                .filter(|d| d.verifying())
                .map(|d| (d.disk_done, (d.disk_total > 0).then_some(d.disk_total)))
        {
            let mut cancel_compat = false;
            ui.add_space(8.0);
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let (detail, fraction) = integrity_verify_progress_text(client::IntegrityVerifyProgress {
                    done_bytes,
                    total_bytes,
                });
                ui.label(w::text_semibold(format!("{} · {detail}", t!("Verifying files")), 13.5, t.accent));
                if let Some(frac) = fraction {
                    ui.add_space(4.0);
                    w::progress(ui, t, frac, ui.available_width());
                }
                ui.add_space(6.0);
                if w::button(ui, t, Some(icons::X), t!("Cancel verification"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    cancel_compat = true;
                }
            });
            if cancel_compat {
                ctx.send(Command::CancelVerify { app_id: app });
            }
        }
        let report = (!scoped_verify_shown).then(|| self.reports.get(&app)).flatten();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let report = report.filter(|r| r.applies_to(g));
        if let Some(r) = report {
            ui.add_space(10.0);
            let (icon, color) = if r.healthy() { (icons::CHECK, t.play) } else { (icons::WARNING, t.away) };
            ui.label(w::text_semibold(format!("{icon}  {}", t!("Last check: {ok} of {total} files OK", ok = r.ok, total = r.files)), 14.0, color));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !r.healthy() && !self.is_app_busy(ctx, app) && !ctx.state.download_held(app) {
                let mut selected = None;
                for copy in local::odin_verify::manual_targets(app, &ctx.local.installations).filter(|copy| r.applies_to(copy)) {
                    ui.push_id(("odin-manual-update", ctx.state.steam_id, app, &copy.install_dir), |ui| {
                        ui.label(w::text(copy.install_dir.display().to_string(), 12.5, t.text_dim).monospace());
                        if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update this installation"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            selected = Some(copy.library.clone());
                        }
                    });
                }
                if let Some(library) = selected {
                    self.queue_install(ctx, app, Some(library));
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if !r.healthy() && w::button(ui, t, Some(icons::DOWNLOAD), t!("Repair now"), w::Kind::Primary, w::Size::Sm).clicked() {
                self.queue_install(ctx, app, Some(g.library.clone()));
            }
        }
        ui.add_space(14.0);
        if !crate::builtin::is_soundtrack_app(&ctx.state, &ctx.local, app)
            && ui.add_enabled_ui(!op_busy, |ui| w::button(ui, t, Some(icons::TRASH), t!("Uninstall…"), w::Kind::Danger, w::Size::Sm)).inner.clicked()
        {
            self.dialog = Some(super::Dialog::Uninstall);
            self.selected = Some(app);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn resolve_desktop_scoped_verify(
        &self,
        ctx: &Ctx,
        g: &InstalledGame,
    ) -> Option<DesktopScopedVerifyView> {
        use client::{IntegrityVerifyOutcome as O, IntegrityVerifyPhase as P};
        let state = ctx.state;
        if state.phase != client::state::Phase::LoggedIn
            || state.account == "demo"
            || state.steam_id == 0
            || state.launch_epoch == 0
            || state.integrity_verify_epoch != Some((state.steam_id, state.launch_epoch))
        {
            return None;
        }
        let owner = state.steam_id;
        let epoch = state.launch_epoch;
        let volume = local::odin_storage::scanned_library(&g.library).ok()?;
        let snapshot = state.integrity_verify_for(g, &volume);
        let pending = self.pending_integrity_verify.get(&g.app_id).filter(|r| {
            r.matches_context(owner, epoch) && r.matches_game(g) && r.matches_volume(&volume)
        });
        let rejected_req = pending.or_else(|| {
            self.rejected_integrity_verify.get(&g.app_id).filter(|r| {
                r.matches_context(owner, epoch) && r.matches_game(g) && r.matches_volume(&volume)
            })
        });
        let rejected = rejected_req
            .filter(|req| snapshot.is_none_or(|s| s.ticket.request().attempt() < req.attempt()))
            .and_then(|req| state.integrity_verify_rejection(req));
        let stage = if let Some(req) = pending
            && snapshot.is_none_or(|s| s.ticket.request() != req)
            && rejected.is_none()
        {
            DesktopVerifyStage::Waiting
        } else if let Some(reason) = rejected {
            DesktopVerifyStage::Rejected {
                reason: reason.to_owned(),
            }
        } else if let Some(s) = snapshot {
            match &s.phase {
                P::Running => DesktopVerifyStage::Running {
                    progress: s.progress,
                    ticket: s.ticket.clone(),
                    cancel_sent: self.integrity_cancel_sent.contains(&s.ticket),
                },
                P::CancelRequested => DesktopVerifyStage::CancelRequested {
                    progress: s.progress,
                },
                P::Terminal(O::Passed { report }) => DesktopVerifyStage::Passed {
                    report: report.clone(),
                },
                P::Terminal(O::NeedsReview { report }) => DesktopVerifyStage::NeedsReview {
                    report: report.clone(),
                },
                P::Terminal(O::Cancelled) => DesktopVerifyStage::Cancelled,
                P::Terminal(O::Failed { reason }) => DesktopVerifyStage::Failed {
                    reason: reason.clone(),
                },
            }
        } else {
            return None;
        };
        Some(project_desktop_scoped_verify(stage))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn cancel_desktop_scoped_verify(
        &mut self,
        ctx: &mut Ctx,
        g: &InstalledGame,
        ticket: client::IntegrityVerifyTicket,
    ) -> bool {
        let Ok(volume) = local::odin_storage::scanned_library(&g.library) else {
            return false;
        };
        let Some(snapshot) = ctx.state.integrity_verify_for(g, &volume) else {
            return false;
        };
        if snapshot.ticket != ticket
            || !matches!(snapshot.phase, client::IntegrityVerifyPhase::Running)
            || self.integrity_cancel_sent.contains(&ticket)
        {
            return false;
        }
        self.integrity_cancel_sent.push(ticket.clone());
        ctx.send(Command::CancelVerifyScoped { ticket });
        true
    }

    fn tab_betas(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, installed: Option<&InstalledGame>, owned: Option<&OwnedApp>) {
        let branches = owned.map(|o| o.branches.clone()).unwrap_or_default();
        let (installed_build, installed_branch) = installed.map(|g| {
            let (build, branch) = self.cached_build(g);
            (build, branch.to_owned())
        }).unwrap_or_else(|| (0, "public".into()));
        ui.label(w::text(t!("Choose which version of the game to play. Older versions and betas are provided by the developer."), 13.5, t.text_dim));
        ui.add_space(8.0);
        if branches.is_empty() {
            ui.label(w::text(t!("Version information appears once your owned games are loaded from Steam."), 13.5, t.text_faint));
            return;
        }
        let mut chosen = self.games.get(&app).map(|g| g.branch.clone()).filter(|b| !b.is_empty()).unwrap_or(installed_branch.clone());
        let previous = chosen.clone();
        for b in &branches {
            let label = if b.name == "public" { t!("None (default version)").to_string() } else { b.name.clone() };
            let r = w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    w::radio_value(ui, t, &mut chosen, b.name.clone(), w::text_semibold(label, 14.0, t.text));
                    if b.password {
                        w::pill(ui, t!("Needs a code"), t.away, t.away.gamma_multiply(0.15));
                    }
                    if installed_build != 0 && b.name == installed_branch {
                        w::pill(ui, t!("Installed"), t.play, t.play.gamma_multiply(0.15));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(w::text(format!("{} {}  ·  {}", t!("build"), b.build_id, super::news::date(b.updated)), 12.0, t.text_faint));
                    });
                });
                if !b.description.is_empty() {
                    ui.label(w::text(&b.description, 12.5, t.text_dim));
                }
            });
            let _ = r;
            ui.add_space(6.0);
        }
        if chosen != previous {
            if let Some(owner) = self.account.filter(|&o| o != 0 && ctx.state.account != "demo") {
                let stored = self.games.get(&app).map_or("", |g| g.branch.as_str()).to_owned();
                if !self.try_set_game_branch(owner, app, &stored, &chosen) {
                    ctx.toast(t!("Unavailable"));
                    chosen = self
                        .games
                        .get(&app)
                        .map(|g| g.branch.clone())
                        .filter(|b| !b.is_empty())
                        .unwrap_or_else(|| installed_branch.clone());
                }
            } else {
                self.set_game_branch(app, chosen.clone());
            }
        }
        let s = self.settings_mut(app);
        ui.add_space(8.0);
        section(ui, t, t!("Private beta code"), t!("Some betas need a code from the developer."), |ui| {
            ui.add(egui::TextEdit::singleline(&mut s.beta_code).desired_width(260.0).margin(vec2(10.0, 8.0))).with_edit_menu();
        });
        // Like Steam: an installed game downloads the other version on
        // request; one that isn't installed just remembers the choice.
        match installed {
            Some(g) if chosen != installed_branch => {
                ui.label(w::text(t!("Switching versions downloads the files for that version."), 13.0, t.away));
                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Switch now"), w::Kind::Primary, w::Size::Sm).clicked() {
                    self.queue_install(ctx, app, Some(g.library.clone()));
                }
            }
            None if chosen != "public" => {
                ui.label(w::text(t!("This version installs when you install the game."), 13.0, t.text_dim));
            }
            _ => {}
        }
    }

    pub(crate) fn set_game_controller(&mut self, app: AppId, choice: u8) -> bool {
        if app == 0 || choice > 2 { return false; }
        let old = client::app_controller(app);
        if old == choice { return true; }
        if let Some((owner,_)) = self.steam_input_properties.scope {
            let Some(records) = &self.steam_input_properties.records else { return false; };
            if self.account != Some(owner) || records.get(&app).is_some_and(|r| r.mode != old) { return false; }
            let Some(root) = self.steam_input_properties.root() else { return false; };
            let Ok(stage) = crate::app::SteamInputStage::prepare(&root,owner,app,records.get(&app).copied(),choice)
                else { return false; };
            let Ok(receipt) = stage.finish() else {
                self.steam_input_properties.unverified.insert(app);
                return false;
            };
            self.project_game_input(app,receipt.mode);
            self.steam_input_properties.records.as_mut().unwrap().insert(app,receipt);
        } else {
            // Keep the pre-existing classic, non-account projection outside the native flow.
            self.settings_mut(app).controller = choice;
            client::set_app_controller(app, choice);
        }
        true
    }

    fn tab_controller(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId) {
        let mut choice = self.settings_mut(app).controller;
        section(ui, t, t!("Steam Input"), t!("Override controller handling for this game."), |ui| {
            for (v, l) in [(0u8, t!("Use the default settings")), (1, t!("Enable Steam Input")), (2, t!("Disable Steam Input"))] {
                if w::radio_value(ui, t, &mut choice, v, l).changed()
                    && !self.set_game_controller(app, choice) {
                    ctx.toast(t!("Could not save controller settings."));
                }
            }
            ui.add_space(6.0);
            let cfg = client::controller_settings();
            let decision = client::resolve_steam_input(choice, &cfg.families);
            let status = if !decision.enabled && choice == 2 {
                t!("Aurora Steam Input and non-Xbox controller bridging are disabled for this game.").to_string()
            } else if !decision.enabled {
                t!("All controller families are currently turned off in global Controller settings.").to_string()
            } else {
                let mut active = Vec::new();
                if cfg.families.xbox { active.push(t!("Xbox")); }
                if cfg.families.playstation { active.push(t!("PlayStation")); }
                if cfg.families.switch_pro { active.push(t!("Switch Pro")); }
                if cfg.families.generic { active.push(t!("Generic")); }
                t!("Enabled for: {list}", list = active.join(", "))
            };
            ui.add(egui::Label::new(w::text(status, 12.5, t.text_dim)).wrap());
            ui.add_space(6.0);
            if w::button(ui, t, Some(icons::CONTROLLER), t!("Controller Settings…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                ctx.navigate("settings", Some(format!("controller:{app}")));
            }
        });
    }

    fn tab_workshop(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId, installed: Option<&InstalledGame>) {
        let Some(g) = installed else {
            ui.label(w::text(t!("This game isn't installed."), 14.0, t.text_dim));
            return;
        };
        let ready = super::super::hub::workshop_ready(ctx.state, app);
        let items = local::manage::workshop_items(g);
        let total: u64 = items.iter().map(|i| i.size).fold(0, u64::saturating_add);
        ui.horizontal(|ui| {
            ui.label(w::text_semibold(t!("{n} items · {size}", n = items.len(), size = ui::bytes(total)), 15.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::STORE), t!("Browse the Workshop"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    ctx.act(Action::Navigate { page: "workshop".into(), arg: Some(app.to_string()) });
                }
                if w::button(ui, t, Some(icons::DOWNLOAD), t!("Download subscribed items"), w::Kind::Secondary, w::Size::Sm)
                    .on_hover_text(t!("Downloads every item you subscribe to that's missing or out of date. This also happens before the game starts."))
                    .clicked()
                {
                    ctx.send(Command::SyncWorkshop { app_id: app });
                    ctx.toast(t!("Checking your Workshop subscriptions…"));
                }
            });
        });
        ui.add_space(8.0);
        if items.is_empty() {
            ui.label(w::text(t!("No local Workshop records for this game."), 13.5, t.text_faint));
            return;
        }
        // Titles and previews from Steam (one request for all items).
        let need_fetch = self.props.as_ref().is_some_and(|p| p.workshop.is_none());
        if need_fetch && ready {
            let slot = Arc::new(Mutex::new(None));
            if let (Some(rt), Some(ectx)) = (&self.rt, &self.egui) {
                let ids: Vec<u64> = items.iter().map(|i| i.id).collect();
                let (out, ectx) = (slot.clone(), ectx.clone());
                rt.spawn(async move {
                    let r = store::StoreClient::default().workshop_details(&ids).await.unwrap_or_default();
                    *out.lock().unwrap() = Some(r);
                    ectx.request_repaint();
                });
            }
            if let Some(p) = &mut self.props {
                p.workshop = Some(slot);
            }
        }
        let remote = self.props.as_ref().and_then(|p| p.workshop.as_ref()).and_then(|s| s.lock().unwrap().clone()).unwrap_or_default();
        let Some(props) = self.props.as_mut() else { return };
        let title_of = |id: u64| remote.iter().find(|r| r.id == id).map(|r| r.title.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("#{id}"));

        // Toolbar: search, sort, select mode.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            w::search(ui, t, &mut props.ws_search, &t!("Search your items"), 220.0);
            w::segmented(ui, t, &mut props.ws_sort, &[(WsSort::Updated, &t!("Recently updated")), (WsSort::Name, &t!("Name")), (WsSort::Size, &t!("Size"))]);
            w::segmented(ui, t, &mut props.ws_size, &[(0u8, &t!("Any size")), (1, &t!("Under 100 MB")), (2, &t!("100 MB – 1 GB")), (3, &t!("Over 1 GB"))]);
            let label = if props.ws_selecting { t!("Done") } else { t!("Select") };
            if w::toggle_chip(ui, t, label, &mut props.ws_selecting).changed() && !props.ws_selecting {
                props.ws_selected.clear();
            }
        });
        let q = props.ws_search.trim().to_lowercase();
        const MB: u64 = 1024 * 1024;
        let size_ok = |n: u64| match props.ws_size {
            1 => n < 100 * MB,
            2 => (100 * MB..1024 * MB).contains(&n),
            3 => n >= 1024 * MB,
            _ => true,
        };
        let mut shown: Vec<&local::manage::WorkshopItem> = items
            .iter()
            .filter(|i| size_ok(i.size))
            .filter(|i| q.is_empty() || title_of(i.id).to_lowercase().contains(&q) || i.id.to_string().contains(&q))
            .collect();
        match props.ws_sort {
            WsSort::Updated => shown.sort_by_key(|i| std::cmp::Reverse(i.updated)),
            WsSort::Name => shown.sort_by_key(|i| title_of(i.id).to_lowercase()),
            WsSort::Size => shown.sort_by_key(|i| std::cmp::Reverse(i.size)),
        }
        // Batch bar.
        if props.ws_selecting {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let all = !shown.is_empty() && shown.iter().all(|i| props.ws_selected.contains(&i.id));
                let mut pick_all = all;
                if w::check(ui, t, &mut pick_all, t!("Select all")).changed() {
                    if pick_all {
                        props.ws_selected.extend(shown.iter().map(|i| i.id));
                    } else {
                        props.ws_selected.clear();
                    }
                }
                let n = props.ws_selected.len();
                let size: u64 = items.iter().filter(|i| props.ws_selected.contains(&i.id)).map(|i| i.size).fold(0, u64::saturating_add);
                ui.label(w::text(t!("{n} selected · {size}", n = n, size = ui::bytes(size)), 13.0, t.text_dim));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(ready && n > 0, |ui| {
                        if w::button(ui, t, Some(icons::TRASH), &t!("Unsubscribe selected ({n})", n = n), w::Kind::Danger, w::Size::Sm).clicked() {
                            props.ws_confirm = true;
                        }
                    });
                });
            });
        }
        ui.add_space(8.0);
        for item in &shown {
            let info = remote.iter().find(|r| r.id == item.id);
            let picked = props.ws_selected.contains(&item.id);
            let frame = w::panel(t).stroke(egui::Stroke::new(1.0, if picked { t.accent } else { t.border }));
            let resp = frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if props.ws_selecting {
                        let mut on = picked;
                        if w::check(ui, t, &mut on, "").changed() {
                            if on {
                                props.ws_selected.insert(item.id);
                            } else {
                                props.ws_selected.remove(&item.id);
                            }
                        }
                    }
                    let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                    match info.and_then(|i| i.preview.as_deref()) {
                        Some(u) => w::image_or_skeleton(ui, t, r, u, t.corner_small()),
                        None => w::placeholder(ui, t, r, "", t.corner_small()),
                    }
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(w::text_semibold(title_of(item.id), 14.0, t.text)).truncate());
                        ui.label(w::text(format!("{}  ·  {}", ui::bytes(item.size), t!("updated {when}", when = super::news::date(item.updated))), 12.5, t.text_faint));
                    });
                    if !props.ws_selecting {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ready && item.id != 0 && w::button(ui, t, Some(icons::TRASH), t!("Unsubscribe"), w::Kind::Danger, w::Size::Sm).on_hover_text(t!("Unsubscribe and keep local files")).clicked() {
                                ctx.send(Command::UnsubscribeWorkshop { app_id: app, file_id: item.id });
                            }
                            if w::icon_button(ui, t, icons::FOLDER, t!("Open folder"), false, 0).clicked() {
                                local::open_folder(&item.folder);
                            }
                            if w::icon_button(ui, t, icons::CUBE, t!("Workshop page"), false, 0).clicked() {
                                ctx.navigate("workshop_item", Some(item.id.to_string()));
                            }
                        });
                    }
                });
            });
            // In select mode the whole row toggles.
            if props.ws_selecting && resp.response.interact(Sense::click()).clicked() {
                if !props.ws_selected.remove(&item.id) {
                    props.ws_selected.insert(item.id);
                }
            }
            ui.add_space(6.0);
        }
        if shown.is_empty() {
            ui.label(w::text(t!("No items match your search."), 13.0, t.text_faint));
        }
        // Confirm batch unsubscribe.
        if props.ws_confirm {
            let n = props.ws_selected.len();
            let mut go = false;
            let mut cancel = false;
            ui::widgets::modal(ui.ctx(), egui::Id::unique(("ws-confirm", app))).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.label(w::text_bold(t!("Unsubscribe from {n} items?", n = n), 17.0, t.text));
                ui.add(egui::Label::new(w::text(t!("Local files will be kept. Other accounts may use them."), 13.0, t.text_dim)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if w::button(ui, t, Some(icons::TRASH), t!("Unsubscribe"), w::Kind::Danger, w::Size::Md).clicked() {
                        go = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked() {
                        cancel = true;
                    }
                });
            });
            if go {
                if ready {
                    for &file_id in &props.ws_selected {
                        if file_id != 0 && items.iter().any(|item| item.id == file_id) {
                            ctx.send(Command::UnsubscribeWorkshop { app_id: app, file_id });
                        }
                    }
                }
                props.ws_selected.clear();
                props.ws_selecting = false;
            }
            if go || cancel {
                props.ws_confirm = false;
            }
        }
    }

    fn tab_notes(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId) {
        let steam_id = ctx.state.steam_id;
        let store = match local::notes::NotesStore::default_store() {
            Ok(store) => store,
            Err(_) => {
                ui.label(w::text(t!("Failed to save notes"), 13.5, t.danger));
                return;
            }
        };
        let Some(props) = self.props.as_mut() else { return };
        let notes_state = &mut props.notes;
        notes_state.ensure_loaded(&store, steam_id, app);

        let now = std::time::Instant::now();
        if notes_state.should_flush(now) {
            let _ = notes_state.flush_save(&store);
        } else if let Some(wait) = notes_state.remaining_debounce(now) {
            ui.ctx().request_repaint_after(wait.max(std::time::Duration::from_millis(50)));
        }

        let has_selection = notes_state.selected_id.is_some();
        let selected_pinned = notes_state
            .selected_id
            .and_then(|sel| notes_state.game_notes.as_ref().and_then(|g| g.get(sel)))
            .is_some_and(|n| n.pinned);
        let note_summaries: Vec<(u64, String, bool)> = notes_state
            .game_notes
            .as_ref()
            .map(|g| {
                g.sorted_notes()
                    .into_iter()
                    .map(|n| {
                        let label = if n.title.trim().is_empty() {
                            t!("Untitled").to_owned()
                        } else {
                            n.title.clone()
                        };
                        (n.id, label, n.pinned)
                    })
                    .collect()
            })
            .unwrap_or_default();

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            if w::button(ui, t, Some(icons::PLUS), t!("Notes"), w::Kind::Primary, w::Size::Sm).clicked() {
                let _ = notes_state.create_note(&store);
            }
            if ui
                .add_enabled_ui(notes_state.dirty || has_selection, |ui| {
                    w::button(ui, t, Some(icons::CHECK), t!("Save"), w::Kind::Secondary, w::Size::Sm)
                })
                .inner
                .clicked()
            {
                let _ = notes_state.flush_save(&store);
            }
            if has_selection {
                let pin_icon = if selected_pinned { icons::PUSH_PIN } else { icons::PUSH_PIN_SLASH };
                if w::button(ui, t, Some(pin_icon), t!("Pinned"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    let _ = notes_state.toggle_selected_pinned(&store);
                }
                if w::button(ui, t, Some(icons::TRASH), t!("Delete"), w::Kind::Danger, w::Size::Sm).clicked() {
                    let _ = notes_state.delete_selected(&store);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match notes_state.status {
                    NotesSaveStatus::Dirty => {
                        ui.label(w::text(t!("Saving…"), 12.5, t.text_dim));
                    }
                    NotesSaveStatus::Saved => {
                        ui.label(w::text(t!("Saved to local notes"), 12.5, t.play));
                    }
                    NotesSaveStatus::Failed => {
                        ui.label(w::text(t!("Failed to save notes"), 12.5, t.danger));
                    }
                    NotesSaveStatus::Idle => {}
                }
            });
        });

        ui.add_space(8.0);
        if note_summaries.is_empty() {
            ui.label(w::text(t!("No notes for this game yet"), 13.5, t.text_dim));
            ui.add_space(6.0);
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (note_id, label, pinned) in &note_summaries {
                    let display = if *pinned {
                        format!("{} {}", icons::PUSH_PIN, label)
                    } else {
                        label.clone()
                    };
                    if w::chip(ui, t, &display, notes_state.selected_id == Some(*note_id)).clicked() {
                        notes_state.select_note(*note_id);
                    }
                }
            });
            ui.add_space(8.0);
        }

        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title_resp = ui
                .add(
                    egui::TextEdit::singleline(&mut notes_state.draft_title)
                        .hint_text(t!("Untitled"))
                        .desired_width(f32::INFINITY)
                        .margin(vec2(10.0, 8.0)),
                )
                .with_edit_menu();
            ui.add_space(8.0);
            let body_resp = ui
                .add(
                    egui::TextEdit::multiline(&mut notes_state.draft_body)
                        .hint_text(t!("Write a note for yourself…"))
                        .desired_rows(12)
                        .desired_width(f32::INFINITY)
                        .margin(vec2(10.0, 8.0)),
                )
                .with_edit_menu();
            if title_resp.changed() || body_resp.changed() {
                notes_state.mark_dirty(now);
            }
        });
    }

    fn tab_privacy(&mut self, ui: &mut Ui, t: &Theme, app: AppId) {
        let mut hidden = self.hidden.contains(&app);
        section(ui, t, t!("Hide in library"), t!("Hidden games only show when you turn on “Show hidden games”."), |ui| {
            if ui.add(crate::builtin::settings::toggle(&mut hidden)).changed() {
                if hidden {
                    self.hidden.insert(app);
                } else {
                    self.hidden.remove(&app);
                }
            }
        });
        let s = self.settings_mut(app);
        section(ui, t, t!("Mark as private"), t!("Don't show this game as “now playing” in your status while you play."), |ui| {
            ui.add(crate::builtin::settings::toggle(&mut s.private));
        });
    }

    fn tab_custom(&mut self, ui: &mut Ui, t: &Theme, app: AppId, owner: model::SteamId, epoch: u64) {
        use crate::local_art::{ChangeFeedback, ChangeOperation, ChangeStatus};
        let Some(props) = self.props.as_mut() else { return };
        let visit = *props.art_visit.get_or_insert_with(|| ui.ctx().cumulative_pass_nr());
        let scope = (owner, epoch, app, visit, 0);
        let live = (props.app == app && props.storage_dialog.is_none() && ui.is_enabled() && ui.is_visible()).then_some(scope);
        let focused = live.is_some() && !ui.ctx().will_discard()
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true));
        let mut feedback = ChangeFeedback::begin(ui.ctx(), live);
        let pending = |v: &ChangeFeedback, k: &str| v.status(k).is_some_and(|(_, s)| s == ChangeStatus::Pending);
        let picker = &mut props.art_picker;
        if let Some((kind, outcome)) = picker.poll(ui.ctx(), live, focused,
            |kind| feedback.as_ref().is_some_and(|v| !pending(v, kind)))
            && let Some(view) = feedback.as_mut()
        {
            match outcome {
                Ok(Some(receipt)) => view.record(kind, ChangeOperation::Import, Ok(receipt)),
                Err(error) => view.record(kind, ChangeOperation::Import, Err(error)),
                Ok(None) => {}
            }
        }
        let rt = self.rt.as_ref();
        for (kind, title, body, size) in [
            ("capsule", t!("Capsule"), t!("Shown in the library grid and collections. Best at 600 × 900."), vec2(100.0, 150.0)),
            ("hero", t!("Background"), t!("Shown at the top of the game's page. Best at 3840 × 1240."), vec2(220.0, 71.0)),
            ("logo", t!("Logo"), t!("Shown over the background. Transparent PNG works best."), vec2(220.0, 80.0)),
        ] {
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let url = match kind {
                        "capsule" => capsule(app),
                        "hero" => hero(app),
                        _ => logo(app),
                    };
                    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                    if !w::paint_cover(ui, r, &url, t.corner_small()) {
                        w::placeholder(ui, t, r, "", t.corner_small());
                    }
                    ui.vertical(|ui| {
                        ui.label(w::text_semibold(title, 15.0, t.text));
                        ui.add(egui::Label::new(w::text(body, 12.5, t.text_dim)).wrap());
                        ui.horizontal(|ui| {
                            let custom = custom_art(app, kind);
                            let status = feedback.as_ref().and_then(|v| v.status(kind));
                            let ready = focused && picker.kind().is_none()
                                && !matches!(status, Some((_, ChangeStatus::Pending)));
                            if ui.add_enabled_ui(ready && rt.is_some(), |ui| w::button(ui, t,
                                Some(icons::IMAGE), t!("Change"), w::Kind::Secondary, w::Size::Sm)).inner.clicked()
                                && let (Some(rt), Some(v)) = (rt, feedback.as_mut())
                                && let Err(error) = picker.start(ui.ctx(), rt, scope, kind, custom.clone())
                            {
                                v.record(kind, ChangeOperation::Import, Err(error));
                            }
                            if ui.add_enabled_ui(ready && custom.is_some() && picker.kind().is_none(),
                                |ui| w::button(ui, t, None, t!("Reset"), w::Kind::Ghost, w::Size::Sm)).inner.clicked()
                                && let Some(v) = feedback.as_mut()
                            {
                                v.record(kind, ChangeOperation::Reset, clear_custom_art(ui.ctx(), app, kind));
                            }
                            if picker.kind() == Some(kind) {
                                ui.label(w::text(t!("Waiting for file selection"), 12.5, t.text_dim));
                            } else if matches!(status, Some((_, ChangeStatus::Failed(_)))) {
                                ui.label(w::text(t!("Artwork change failed. Try again."), 12.5, t.away));
                            }
                        });
                    });
                });
            });
            ui.add_space(8.0);
        }
        if let Some(view) = feedback { view.save(ui.ctx()); }
    }
}

/// Title + description + control block used throughout Properties.
fn section(ui: &mut Ui, t: &Theme, title: &str, body: &str, add: impl FnOnce(&mut Ui)) {
    w::panel(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(w::text_semibold(title, 15.0, t.text));
        ui.label(w::text(body, 12.5, t.text_dim));
        ui.add_space(6.0);
        add(ui);
    });
    ui.add_space(8.0);
}

const CUSTOM_ART_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const MAX_CUSTOM_ART_ALLOC: u64 = 256 * 1024 * 1024;
static CUSTOM_ART_LOCK: std::sync::LazyLock<Mutex<()>> = std::sync::LazyLock::new(|| Mutex::new(()));

fn art_format(extension: &str) -> Option<(image::ImageFormat, &'static str)> {
    match extension {
        "png" => Some((image::ImageFormat::Png, "png")),
        "jpeg" | "jpg" => Some((image::ImageFormat::Jpeg, "jpg")),
        "webp" => Some((image::ImageFormat::WebP, "webp")),
        _ => None,
    }
}

fn complete_image_envelope(bytes: &[u8], format: image::ImageFormat) -> bool {
    match format {
        // Do not publish a raster whose decoded first rows happen to succeed
        // on an incomplete stream. The full decode still verifies the pixels.
        image::ImageFormat::Png => bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82"),
        image::ImageFormat::Jpeg => bytes.ends_with(b"\xff\xd9"),
        image::ImageFormat::WebP => bytes.get(4..8).and_then(|size| {
            Some(u32::from_le_bytes(size.try_into().ok()?))
        }).is_some_and(|len| u64::from(len) + 8 == bytes.len() as u64),
        _ => false,
    }
}

fn validate_custom_art(bytes: &[u8], extension: &str, kind: &str) -> Result<&'static str, ChangeError> {
    use crate::local_art::{MAX_BYTES, MAX_SIDE, bounded_dimensions};
    use std::io::Cursor;

    let (expected, canonical) = art_format(extension).ok_or(ChangeError::InvalidImage)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES
        || !complete_image_envelope(bytes, expected)
    {
        return Err(ChangeError::InvalidImage);
    }
    let reader = || {
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format().map_err(|_| ChangeError::InvalidImage)?;
        if reader.format() != Some(expected) {
            return Err(ChangeError::InvalidImage);
        }
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_CUSTOM_ART_ALLOC);
        reader.limits(limits);
        Ok(reader)
    };
    let (width, height) = reader()?.into_dimensions().map_err(|_| ChangeError::InvalidImage)?;
    if !bounded_dimensions(width, height) {
        return Err(ChangeError::InvalidImage);
    }
    let decoded = reader()?.decode().map_err(|_| ChangeError::InvalidImage)?;
    if (decoded.width(), decoded.height()) != (width, height) {
        return Err(ChangeError::InvalidImage);
    }
    if kind == "hero" {
        // Home takes only landscape pixels. Its bounded decoder applies EXIF
        // to registered JPEGs, not to PNG/WebP. Inspect direction without
        // allocating a second transformed raster or changing the saved bytes.
        let swaps_axes = if expected == image::ImageFormat::Jpeg {
            use image::ImageDecoder as _;
            let mut decoder = reader()?.into_decoder().map_err(|_| ChangeError::InvalidImage)?;
            decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms).to_exif() >= 5
        } else { false };
        if !(if swaps_axes { height > width } else { width > height }) {
            return Err(ChangeError::InvalidImage);
        }
    }
    Ok(canonical)
}

fn validated_custom_art_write(
    bytes: Vec<u8>, extension: &str, kind: &str,
    write: impl FnOnce(&'static str, &[u8]) -> Result<bool, ChangeError>,
) -> Result<ChangeWrite, ChangeError> {
    let ext = validate_custom_art(&bytes, extension, kind)?;
    let alternates_removed = write(ext, &bytes)?;
    Ok(ChangeWrite::Imported { ext, bytes, alternates_removed })
}

fn real_art_dir(path: &std::path::Path) -> Result<bool, ChangeError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !local::is_symlink_or_reparse(&meta) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(ChangeError::Storage),
    }
}

fn ensure_real_custom_art_dir(app: AppId) -> Result<std::path::PathBuf, ChangeError> {
    let base = client::store::config_dir().join("custom-art");
    let dir = base.join(app.to_string());
    for path in [&base, &dir] {
        if !real_art_dir(path)? {
            std::fs::create_dir_all(path).map_err(|_| ChangeError::Storage)?;
            if !real_art_dir(path)? {
                return Err(ChangeError::Storage);
            }
        }
    }
    Ok(dir)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VariantClear {
    Absent,
    Removed,
    Retained,
    Reappeared,
}

impl VariantClear {
    fn confirmed_absent(self) -> bool {
        matches!(self, Self::Absent | Self::Removed)
    }

    fn changed(self) -> bool {
        matches!(self, Self::Removed | Self::Reappeared)
    }
}

fn remove_custom_art_variant(path: &std::path::Path) -> VariantClear {
    use std::io::ErrorKind::NotFound;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == NotFound => return VariantClear::Absent,
        Ok(meta) if meta.is_file() && !local::is_symlink_or_reparse(&meta) => {}
        _ => return VariantClear::Retained,
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == NotFound => VariantClear::Absent,
        Err(_) => VariantClear::Retained,
        Ok(()) => match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == NotFound => VariantClear::Removed,
            _ => VariantClear::Reappeared,
        },
    }
}

fn reset_custom_art_variants(
    mut remove: impl FnMut(&str) -> VariantClear,
) -> Result<ChangeWrite, ChangeError> {
    let (mut clear, mut changed) = (true, false);
    for ext in CUSTOM_ART_EXTENSIONS {
        let result = remove(ext);
        clear &= result.confirmed_absent();
        changed |= result.changed();
    }
    if clear {
        Ok(ChangeWrite::Reset)
    } else if changed {
        Ok(ChangeWrite::Partial)
    } else {
        Err(ChangeError::Storage)
    }
}

fn reset_custom_art(app: AppId, kind: &str) -> Result<ChangeWrite, ChangeError> {
    if app == 0 || custom_art_kind_id(kind).is_none() {
        return Err(ChangeError::Unavailable);
    }
    let _guard = CUSTOM_ART_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = client::store::config_dir().join("custom-art");
    let dir = base.join(app.to_string());
    if !real_art_dir(&base)? || !real_art_dir(&dir)? {
        return Ok(ChangeWrite::Reset);
    }
    reset_custom_art_variants(|ext| remove_custom_art_variant(&dir.join(format!("{kind}.{ext}"))))
}

fn read_selected_custom_art(src: &std::path::Path) -> Result<Vec<u8>, ChangeError> {
    use crate::local_art::MAX_BYTES;
    use std::io::Read;
    let pre = std::fs::symlink_metadata(src).map_err(|_| ChangeError::Source)?;
    if !pre.is_file() || local::is_symlink_or_reparse(&pre) {
        return Err(ChangeError::Source);
    }
    if pre.len() > MAX_BYTES {
        return Err(ChangeError::InvalidImage);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = opts.open(src).map_err(|_| ChangeError::Source)?;
    let meta = file.metadata().map_err(|_| ChangeError::Source)?;
    if !meta.is_file() || local::is_symlink_or_reparse(&meta) {
        return Err(ChangeError::Source);
    }
    if meta.len() > MAX_BYTES {
        return Err(ChangeError::InvalidImage);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| ChangeError::Source)?;
    let after = file.metadata().map_err(|_| ChangeError::Source)?;
    if bytes.len() as u64 != meta.len() || after.len() != meta.len()
        || after.modified().ok() != meta.modified().ok()
    {
        return Err(ChangeError::Source);
    }
    Ok(bytes)
}

fn install_custom_art(
    src: &std::path::Path, app: AppId, kind: &str,
) -> Result<ChangeWrite, ChangeError> {
    if app == 0 || custom_art_kind_id(kind).is_none() {
        return Err(ChangeError::Unavailable);
    }
    let ext = src.extension().and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase()).filter(|e| art_format(e).is_some())
        .ok_or(ChangeError::InvalidImage)?;
    // A single bounded file snapshot feeds both the decoder and the write.
    // Neither destination creation nor rename is reachable on invalid pixels.
    validated_custom_art_write(read_selected_custom_art(src)?, &ext, kind, |ext, bytes| {
        stage_custom_art(app, kind, ext, bytes)
    })
}

fn stage_custom_art(
    app: AppId, kind: &str, canonical_ext: &'static str, bytes: &[u8],
) -> Result<bool, ChangeError> {
    use std::io::{ErrorKind, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let _guard = CUSTOM_ART_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = ensure_real_custom_art_dir(app)?;
    let pid = std::process::id();
    let (tmp, mut out) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{kind}.{pid}.{seq}.tmp"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(ChangeError::Storage),
        }
    };
    if out.write_all(bytes).is_err() {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Err(ChangeError::Storage);
    }
    drop(out);

    let final_path = dir.join(format!("{kind}.{canonical_ext}"));
    let can_replace = match std::fs::symlink_metadata(&final_path) {
        Ok(meta) => meta.is_file() && !local::is_symlink_or_reparse(&meta),
        Err(e) => e.kind() == ErrorKind::NotFound,
    };
    if !can_replace || std::fs::rename(&tmp, &final_path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(ChangeError::Storage);
    }

    // Keep the existing variant set and only clean it after the atomic rename.
    // A failed cleanup is not a successful receipt.
    let mut alternates_removed = true;
    for ext in CUSTOM_ART_EXTENSIONS.into_iter().filter(|ext| *ext != canonical_ext) {
        alternates_removed &=
            remove_custom_art_variant(&dir.join(format!("{kind}.{ext}"))).confirmed_absent();
    }
    Ok(alternates_removed)
}

#[cfg(test)]
mod m29g_art_picker_tests {
    use super::{ArtworkPicker, ChangeError, PICK_FRESH, PICK_LIMIT, PickScope};
    use std::{path::PathBuf, time::Instant};
    use tokio::{runtime::{Builder, Runtime}, sync::oneshot};

    const SCOPE: PickScope = (7, 11, 42, 13, 17);
    type Release = oneshot::Sender<Result<Option<PathBuf>, ChangeError>>;

    fn setup() -> (Runtime, egui::Context, ArtworkPicker, Release) {
        let rt = Builder::new_current_thread().enable_time().build().unwrap();
        let ctx = egui::Context::default();
        let mut picker = ArtworkPicker::default();
        let (release, rx) = oneshot::channel();
        picker.start_with(&ctx, rt.handle(), SCOPE, "hero", Some("old-source".into()),
            async { rx.await.map_err(|_| ChangeError::Unavailable)? }).unwrap();
        (rt, ctx, picker, release)
    }

    fn settle(rt: &Runtime, p: &mut ArtworkPicker) {
        rt.block_on(&mut p.pending.as_mut().unwrap().task).unwrap();
    }

    fn no_import(_: u32, _: &'static str, _: PathBuf) -> Result<(), ChangeError> {
        panic!("must not enter the image importer")
    }

    #[test]
    fn delayed_selection_keeps_egui_ticking_and_submits_original_variant_once() {
        let (rt, ctx, mut p, release) = setup();
        let mut frames = vec![];
        for _ in 0..4 {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                frames.push(frame);
                assert!(p.poll_with(Some(SCOPE), frame, Instant::now, true,
                    |_, _, _| true, no_import).is_none());
                ui.label("ordinary property frame");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert!(frames.last() > frames.first());
        assert_eq!(p.start_with(&ctx, rt.handle(), SCOPE, "logo", None,
            async { panic!("duplicate picker polled") }), Err(ChangeError::Busy));
        // A fake chooser returns only an opaque synthetic path. No OS portal,
        // image file, account or production write is ever used by these tests.
        release.send(Ok(Some("synthetic-image".into()))).unwrap();
        settle(&rt, &mut p);
        let frame = ctx.cumulative_frame_nr();
        assert!(p.poll_with(Some(SCOPE), frame, Instant::now, false,
            |_, _, _| true, no_import).is_none());
        let selected = p.poll_with(Some(SCOPE), frame, Instant::now, true,
            |app, kind, previous| app == 42 && kind == "hero" && previous == Some("old-source"),
            |app, kind, path| {
                assert_eq!((app, kind, path), (42, "hero", PathBuf::from("synthetic-image")));
                Ok(23)
            });
        assert_eq!(selected, Some(("hero", Ok(Some(23)))));
        assert_eq!(p.kind(), None);
        assert!(p.poll_with(Some(SCOPE), frame, Instant::now, true,
            |_, _, _| true, no_import).is_none());
    }

    #[test]
    fn dialog_cancel_explicit_failure_and_worker_loss_have_no_import() {
        for (reply, expected) in [(Ok(None), Ok(None)), (Err(ChangeError::Unavailable), Err(ChangeError::Unavailable))] {
            let (rt, ctx, mut p, release) = setup();
            release.send(reply).unwrap();
            settle(&rt, &mut p);
            assert_eq!(p.poll_with(Some(SCOPE), ctx.cumulative_frame_nr(), Instant::now, true,
                |_, _, _| true, no_import), Some(("hero", expected)));
            assert!(p.pending.is_none());
        }
        let (rt, ctx, mut p, _release) = setup();
        p.pending.as_ref().unwrap().task.abort();
        assert!(rt.block_on(&mut p.pending.as_mut().unwrap().task).unwrap_err().is_cancelled());
        assert_eq!(p.poll_with(Some(SCOPE), ctx.cumulative_frame_nr(), Instant::now, true,
            |_, _, _| true, no_import), Some(("hero", Err(ChangeError::Unavailable))));
    }

    #[test]
    fn buffered_result_cannot_cross_owner_login_app_visit_focus_or_missing_frame() {
        for (scope, skip) in [
            (Some((8,11,42,13,17)), 0), (Some((7,12,42,13,17)), 0),
            (Some((7,11,43,13,17)), 0), (Some((7,11,42,14,17)), 0),
            (Some((7,11,42,13,18)), 0), (None, 0), (Some(SCOPE), 2),
        ] {
            let (rt, ctx, mut p, release) = setup();
            release.send(Ok(Some("old-visit".into()))).unwrap();
            settle(&rt, &mut p);
            assert!(p.poll_with(scope, ctx.cumulative_frame_nr() + skip, Instant::now, true,
                |_, _, _| true, no_import).is_none());
            assert_eq!(p.kind(), None);
        }
        let (rt, ctx, mut p, mut release) = setup();
        assert!(p.poll_with(None, ctx.cumulative_frame_nr(), Instant::now, false,
            |_, _, _| true, no_import).is_none());
        // Abort runs even if the old native chooser would otherwise return later.
        rt.block_on(release.closed());
        assert!(release.send(Ok(Some("late-visit".into()))).is_err());
    }

    #[test]
    fn absolute_expiry_stale_delivery_and_changed_source_never_submit() {
        for mode in 0..4 {
            let (rt, ctx, mut p, release) = setup();
            let opened = p.pending.as_ref().unwrap().gate.opened;
            let at = if mode == 0 {
                opened + PICK_LIMIT // even when the chooser has not replied
            } else {
                release.send(Ok(Some("fake".into()))).unwrap();
                settle(&rt, &mut p);
                match mode {
                    1 => opened + PICK_LIMIT, // already buffered at expiry
                    2 => Instant::now() + PICK_FRESH + std::time::Duration::from_millis(1),
                    _ => Instant::now(), // selected row no longer represents this source
                }
            };
            let expected = if mode == 3 { ChangeError::Superseded } else { ChangeError::Unavailable };
            assert_eq!(p.poll_with(Some(SCOPE), ctx.cumulative_frame_nr(), || at, true,
                |_, _, _| mode != 3, no_import), Some(("hero", Err(expected))));
            assert_eq!(p.kind(), None);
        }
    }
}

#[cfg(test)]
mod w52_custom_art_write_tests {
    use super::*;

    fn encoded(format: image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3).write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn png_with_size(width: u32, height: u32) -> Vec<u8> {
        let mut png = encoded(image::ImageFormat::Png);
        png[16..20].copy_from_slice(&width.to_be_bytes());
        png[20..24].copy_from_slice(&height.to_be_bytes());
        let mut crc = 0xffff_ffff_u32;
        for byte in &png[12..29] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
            }
        }
        png[29..33].copy_from_slice(&(!crc).to_be_bytes());
        png
    }

    #[test]
    fn w52_custom_art_supported_formats_write_the_exact_decoded_bytes() {
        for (format, extension, expected) in [
            (image::ImageFormat::Png, "png", "png"),
            (image::ImageFormat::Jpeg, "jpeg", "jpg"),
            (image::ImageFormat::WebP, "webp", "webp"),
        ] {
            let input = encoded(format);
            let mut staged = Vec::new();
            let actual = validated_custom_art_write(input.clone(), extension, "capsule", |ext, bytes| {
                assert_eq!(ext, expected);
                staged.extend_from_slice(bytes);
                Ok(true)
            }).unwrap();
            assert_eq!(staged, input);
            assert!(matches!(actual, ChangeWrite::Imported { ext, bytes, alternates_removed: true }
                if ext == expected && bytes == input));
        }
    }

    #[test]
    fn w53_m45v_background_direction_checked_before_any_write() {
        use crate::local_art::preview_test_art::quadrant_jpeg;
        let png = |w, h| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(w, h).write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let mut saved = b"previous custom source".to_vec();
        for (ext, bytes) in [("png", png(2, 5)), ("png", png(3, 3)), ("jpg", quadrant_jpeg(6))] {
            let before = saved.clone();
            let result = validated_custom_art_write(bytes.clone(), ext, "hero", |_, bytes| {
                saved = bytes.to_vec(); Ok(true)
            });
            assert!(matches!(result, Err(ChangeError::InvalidImage)));
            assert_eq!(saved, before);
            for kind in ["capsule", "logo"] {
                assert!(validated_custom_art_write(bytes.clone(), ext, kind, |_, _| Ok(true)).is_ok());
            }
        }
        for (ext, expected) in [("png", png(5, 2)), ("png", png(6, 2)), ("jpg", quadrant_jpeg(2))] {
            let result = validated_custom_art_write(expected.clone(), ext, "hero", |_, bytes| {
                saved = bytes.to_vec(); Ok(true)
            });
            assert!(matches!(result, Ok(ChangeWrite::Imported { .. })));
            assert_eq!(saved, expected);
        }
    }

    #[test]
    fn w52_custom_art_invalid_inputs_never_replace_the_fake_previous_artwork() {
        let good = encoded(image::ImageFormat::Png);
        let previous = good.clone();
        let mut corrupt = good.clone();
        let idat = corrupt.windows(4).position(|w| w == b"IDAT").unwrap();
        corrupt[idat + 4..idat + 7].fill(0);
        let truncated = good[..good.len() - 3].to_vec();
        let mut previous_after = previous.clone();
        for (bytes, ext) in [
            (good.clone(), "webp"),
            (good[..8].to_vec(), "png"),
            (truncated, "png"),
            (corrupt, "png"),
            (png_with_size(8193, 2), "png"),
            (png_with_size(8192, 8192), "png"),
        ] {
            let result = validated_custom_art_write(bytes, ext, "capsule", |_, selected| {
                previous_after = selected.to_vec();
                Ok(true)
            });
            assert!(matches!(result, Err(ChangeError::InvalidImage)));
            assert_eq!(previous_after, previous);
        }
    }

    #[test]
    fn w52_custom_art_failed_atomic_stage_and_partial_cleanup_are_distinct() {
        let bytes = encoded(image::ImageFormat::Png);
        let failed = validated_custom_art_write(bytes.clone(), "png", "capsule", |_, _| Err(ChangeError::Storage));
        assert!(matches!(failed, Err(ChangeError::Storage)));
        let partial = validated_custom_art_write(bytes, "png", "capsule", |_, _| Ok(false));
        assert!(matches!(partial, Ok(ChangeWrite::Imported { alternates_removed: false, .. })));
    }

    #[test]
    fn w52_custom_art_reset_only_checks_legacy_variants_and_reports_failures() {
        let mut visited = Vec::new();
        let partial = reset_custom_art_variants(|ext| {
            visited.push(ext.to_owned());
            match ext {
                "png" => VariantClear::Removed,
                "jpeg" => VariantClear::Retained,
                _ => VariantClear::Absent,
            }
        });
        assert_eq!(visited, CUSTOM_ART_EXTENSIONS.map(str::to_owned));
        assert!(matches!(partial, Ok(ChangeWrite::Partial)));
        assert!(matches!(reset_custom_art_variants(|_| VariantClear::Retained), Err(ChangeError::Storage)));
        assert!(matches!(reset_custom_art_variants(|_| VariantClear::Reappeared), Ok(ChangeWrite::Partial)));
        assert!(matches!(reset_custom_art_variants(|_| VariantClear::Absent), Ok(ChangeWrite::Reset)));
    }
}

#[cfg(test)]
mod cloud_quota_tests {
    use super::cloud_usage_and_remaining;
    use client::{Event, Link, State, state::Phase};
    use model::{CloudConfig, CloudReport, OwnedApp};
    use std::collections::BTreeMap;

    const APP: u32 = 42;

    fn fixture(configured_quota: u64) -> State {
        let mut state = State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = Phase::LoggedIn;
        state.link = Link::Online;
        state.apps = Some(BTreeMap::from([(APP, OwnedApp {
            app_id: APP, cloud: Some(CloudConfig {
                quota: configured_quota, max_files: 5, save_files: vec![], root_overrides: vec![],
            }), ..Default::default()
        })]));
        state
    }

    fn report(quota: u64, used: u64) -> CloudReport {
        CloudReport { app_id: APP, finished: 11, quota_bytes: quota, cloud_bytes: used,
            ..Default::default() }
    }

    fn admit(state: &mut State, report: &CloudReport) {
        state.apply(&Event::CloudSyncing { app_id: APP });
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
    }

    fn usage(state: &State) -> (Option<u64>, Option<u64>) {
        cloud_usage_and_remaining(state, APP, true, false, false)
    }

    #[test]
    fn w48_properties_report_current_app_clock_and_notice() {
        use super::Library;
        use i18n::t;
        let mut state=fixture(500);
        let mut r=report(100,80);
        r.finished=0;
        state.cloud.insert(APP,r.clone());
        assert!(Library::current_cloud_property_report(&state,APP,Some(&r)).is_none());
        admit(&mut state,&r);
        assert!(Library::current_cloud_property_report(&state,APP,Some(&r)).is_some());
        let mut late=r.clone(); late.cloud_bytes=88;
        assert!(Library::current_cloud_property_report(&state,APP,Some(&late)).is_none());
        assert!(Library::current_cloud_property_report(&state,APP+1,Some(&r)).is_none());
        assert!(!Library::cloud_time_is_known(0,100) && !Library::cloud_time_is_known(101,100));
        assert!(Library::cloud_time_is_known(100,100));
        assert_eq!(Library::cloud_property_summary(&r,100),t!("{n} files in the cloud",n=0));
        r.finished=101; r.uploaded=2;
        assert_eq!(Library::cloud_property_summary(&r,100),t!("Files transferred"));
        assert_eq!(Library::cloud_property_notice(false,false,false,Some(&r),100).as_deref(),
            Some(t!("Cloud files are unavailable offline.")));
        assert_eq!(Library::cloud_property_notice(true,true,true,Some(&r),100).as_deref(),Some(t!("Syncing…")));
        state.apply(&Event::Link(Link::Offline));
        assert!(Library::current_cloud_property_report(&state,APP,state.cloud.get(&APP)).is_none());
    }

    #[test]
    fn w52_multilingual_long_cloud_path_does_not_cover_confirmation_controls() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::daylight();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(488.0, 280.0));
        let path = format!("fixture/{}{}", "保存/данные/sauvegarde/".repeat(160), "a".repeat(260));
        for title in ["Delete from Steam Cloud", "从 Steam 云中删除", "Удалить из Steam Cloud"] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_width(440.0);
                ui.label(ui::widgets::text_bold(title, 18.0, theme.text));
                let path_rect = super::Library::cloud_path_detail(ui, &theme, egui::Id::new(title), &path);
                let back = ui.button("Cancel");
                assert!(path_rect.height() > 0.0 && path_rect.height() <= 105.0);
                assert!(back.rect.top() >= path_rect.bottom() && screen.contains_rect(back.rect));
                assert!(!back.clicked());
            });
            textures.finish(&mut out);
            assert!(!out.shapes.is_empty());
        }
    }

    #[test]
    fn remaining_subtracts_usage_and_saturates() {
        let mut state = fixture(500);
        let mut r = report(100, 80);
        admit(&mut state, &r);
        assert_eq!(usage(&state), (Some(80), Some(20)));
        r.cloud_bytes = 120;
        admit(&mut state, &r);
        assert_eq!(usage(&state), (Some(120), Some(0)));
        r.quota_bytes = 0;
        admit(&mut state, &r);
        assert_eq!(usage(&state), (Some(120), Some(380))); // no paired quota field
        let mut no_limit = fixture(0);
        admit(&mut no_limit, &r);
        assert_eq!(usage(&no_limit), (Some(120), None));
    }

    #[test]
    fn untrusted_usage_hides_remaining() {
        let unknown = (None, None);
        let mut state = fixture(100);
        let mut r = report(100, 80);
        assert_eq!(usage(&state), unknown);
        admit(&mut state, &r);
        for (live, syncing, pending) in [(false, false, false), (true, true, false), (true, false, true)] {
            assert_eq!(cloud_usage_and_remaining(&state, APP, live, syncing, pending), unknown);
        }
        r.uploaded = 1;
        admit(&mut state, &r);
        assert_eq!(usage(&state), unknown);
        r.uploaded = 0;
        r.errors.push(("save".into(), "failed".into()));
        admit(&mut state, &r);
        assert_eq!(usage(&state), unknown);
        r.errors.clear();
        r.conflicts.push(Default::default());
        admit(&mut state, &r);
        assert_eq!(usage(&state), unknown);
    }

    #[test]
    fn w15_classic_cloud_capacity_rejects_unpaired_and_keeps_explicit_zero() {
        let mut state = fixture(500);
        let r = report(0, 120);
        state.apply(&Event::CloudReport { report: r.clone(), held_launch: None });
        assert_eq!(usage(&state), (None, None)); // unpaired app event is rejected
        state.cloud.insert(APP, r.clone()); // a legacy cached report is not a stamp
        assert_eq!(usage(&state), (None, None));
        state.apply(&Event::CloudSyncing { app_id: APP });
        state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: APP, read: 1 });
        state.apply(&Event::CloudReport { report: r.clone(), held_launch: None });
        state.apply(&Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id: APP, read: 1, limit: Some(0) });
        assert_eq!(usage(&state), (Some(120), Some(0)));
        state.apply(&Event::CloudSyncing { app_id: APP });
        state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: APP, read: 2 });
        state.apply(&Event::CloudReport { report: r.clone(), held_launch: None });
        state.apply(&Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id: APP, read: 1, limit: Some(0) });
        assert_eq!(usage(&state), (Some(120), Some(380))); // older limit is not current
        state.apply(&Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id: APP, read: 2, limit: None });
        assert_eq!(usage(&state), (Some(120), Some(380)));
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        state.apply(&Event::CloudReport { report: r, held_launch: None });
        assert_eq!(usage(&state), (None, None));
    }

    fn collect_painted_texts(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            egui::epaint::Shape::Vec(children) => {
                for child in children {
                    collect_painted_texts(child, out);
                }
            }
            _ => {}
        }
    }

    fn all_painted_text(out: &egui::FullOutput) -> String {
        let mut lines = Vec::new();
        for clipped in &out.shapes {
            collect_painted_texts(&clipped.shape, &mut lines);
        }
        lines.join("\n")
    }

    fn find_painted_text_center(
        shapes: &[egui::epaint::ClippedShape],
        needle: &str,
    ) -> Option<egui::Pos2> {
        fn visit(shape: &egui::epaint::Shape, needle: &str) -> Option<egui::Pos2> {
            match shape {
                egui::epaint::Shape::Text(text) if text.galley.text().contains(needle) => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                egui::epaint::Shape::Vec(children) => children.iter().find_map(|c| visit(c, needle)),
                _ => None,
            }
        }
        shapes.iter().find_map(|cs| visit(&cs.shape, needle))
    }

    fn cloud_raw_input(
        screen: egui::Rect,
        scale: f32,
        events: Vec<egui::Event>,
    ) -> egui::RawInput {
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale);
        input
    }

    fn key_press(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn tap_events(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }


    #[test]
    fn m50e_cloud_properties_reopen_dispatches_one_new_read_and_restores_only_display() {
        use super::PropTab;
        let state = fixture(4096);
        let dir = std::path::Path::new("/synthetic/return-properties");
        let now = std::time::Instant::now();
        let rows = ["prefix//one", "prefix/two"].map(|raw| model::CloudFile {
            raw: raw.into(), name: raw.replace("//", "/"), ..Default::default()
        }).to_vec();
        let gui = egui::Context::default();
        ui::install_fonts(&gui);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let theme = ui::Theme::daylight();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut lib = super::Library::default();
        let mut draw = |lib: &mut super::Library| {
            let mut out = gui.run_ui(cloud_raw_input(screen, 1.0, vec![]), |ui| {
                let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.cloud_file_list_at(ui, &theme, &mut ctx, APP, dir, 1);
            });
            textures.finish(&mut out);
        };
        lib.open_cloud_scoped_properties(&state, APP, PropTab::General);
        draw(&mut lib);
        let client::Command::BrowsePropertiesFiles(first) = rx.try_recv().expect("first visible visit reads") else {
            panic!("expected Browse")
        };
        assert!(rx.try_recv().is_err());
        {
            let b = &mut lib.props.as_mut().unwrap().browser;
            b.receive_test_remote(&state, &first, &rows, now);
            b.toggle_remote();
            b.remember_remote_row(&rows[0]);
        }
        lib.remember_cloud_return(&state);
        lib.props = None;
        lib.open_cloud_scoped_properties(&state, APP, PropTab::General);
        draw(&mut lib);
        let client::Command::BrowsePropertiesFiles(fresh) = rx.try_recv().expect("return needs a fresh read") else {
            panic!("expected Browse")
        };
        assert_ne!(first.number(), fresh.number());
        draw(&mut lib);
        assert!(rx.try_recv().is_err(), "no duplicate auto Browse during pending receipt");
        let b = &mut lib.props.as_mut().unwrap().browser;
        b.receive_test_remote(&state, &first, &rows, now);
        assert!(b.remote_rows().is_none());
        let mut reordered = rows.clone();
        reordered.swap(0, 1);
        b.receive_test_remote(&state, &fresh, &reordered, now);
        assert_eq!(b.take_remote_scroll(), Some(1));
        assert!(b.take_remote_scroll().is_none() && b.selection.is_none());
        assert!(b.list_identity().is_none());
        assert!(!b.management_current(&state, now));
    }


    fn setup_cloud_browser_visit(
        gui: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: egui::Rect,
        scale: f32,
        state: &mut State,
        report: &CloudReport,
        dir: &std::path::Path,
        now_unix: u64,
    ) -> (
        super::Library,
        tokio::sync::mpsc::UnboundedReceiver<client::Command>,
        client::Client,
    ) {
        let mut lib = super::Library::default();
        lib.props = Some(super::Props {
            app: APP,
            tab: super::PropTab::General,
            ..Default::default()
        });
        let theme = ui::Theme::daylight();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        // Frame 0 binds the visible browser visit without dispatching a Check.
        let mut out = gui.run_ui(cloud_raw_input(screen, scale, vec![]), |ui| {
            let mut ctx = extensions::Ctx::new(state, &local, &theme, scale, &client, &mut registry, &mut actions);
            let frame = ui.ctx().cumulative_frame_nr();
            let focused = ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true));
            let browser = &mut lib.props.as_mut().unwrap().browser;
            browser.bind_current(ctx.state, APP, dir, frame, focused);
            browser.request(std::time::Instant::now());
            lib.cloud_file_list_at(ui, &theme, &mut ctx, APP, dir, now_unix);
        });
        textures.finish(&mut out);

        let now = std::time::Instant::now();
        {
            let browser = &mut lib.props.as_mut().unwrap().browser;
            browser.request(now);
            state.apply(&Event::CloudSyncing { app_id: APP });
            browser.started_scoped(state, APP, now);
            state.apply(&Event::CloudReport {
                report: report.clone(),
                held_launch: None,
            });
            browser.finished_scoped(state, report);
            browser.set_open(true);
            assert!(browser.listed_current(state, report));
        }
        (lib, rx, client)
    }

    // Run the complete copy-bound Properties route on the desktop harness with
    // an empty isolated temp directory. No command goes to a live actor.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn admit_requested_fixture(lib: &mut super::Library, state: &mut State, report: &CloudReport,
        dir: &std::path::Path, now: std::time::Instant) {
        let browser = &mut lib.props.as_mut().unwrap().browser;
        let client::Command::BrowsePropertiesFiles(ticket) = browser.browse(now).unwrap() else { panic!("not browse") };
        browser.receive_test_remote(state, &ticket, &report.files, now);
        assert!(!browser.management_current(state, now), "browsing is not a comparison");
        let client::Command::CheckCloudCopy { source, request } = browser.begin_management(state, dir, now).unwrap()
            else { panic!("missing explicit copy comparison"); };
        assert!(!browser.management_current(state, now), "asking is not an applied receipt");
        let (owner, epoch) = (state.steam_id, state.launch_epoch);
        let read = state.cloud_readout_stamp(APP).map_or(1, |stamp| stamp.quota_read.saturating_add(1).max(1));
        state.apply(&Event::CloudSyncing { app_id: APP });
        state.apply(&Event::CloudQuotaReadStarted { owner, epoch, app_id: APP, read });
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        state.apply(&Event::CloudSourceRead { source, request: Some(request), read, report: report.clone() });
        assert!(browser.management_current(state, now));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn paint_admitted_comparison(ui: &mut egui::Ui, theme: &ui::Theme, ctx: &mut extensions::Ctx,
        lib: &mut super::Library, dir: &std::path::Path, now_unix: u64) {
        lib.cloud_file_list_at(ui, theme, ctx, APP, dir, now_unix);
    }

    // On Odin do not probe or register any real mount for a widget test. Exercise
    // the same production comparison renderer; the full remote/foreign-route
    // regression below runs independently on every platform.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn paint_admitted_comparison(ui: &mut egui::Ui, theme: &ui::Theme, ctx: &mut extensions::Ctx,
        lib: &mut super::Library, dir: &std::path::Path, now_unix: u64) {
        let props = lib.props.as_mut().unwrap();
        let frame = ui.ctx().cumulative_frame_nr();
        let focused = ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
            && i.viewport().minimized != Some(true));
        props.browser.bind_current(ctx.state, APP, dir, frame, focused);
        let report = ctx.state.cloud.get(&APP).expect("applied synthetic comparison");
        assert!(props.browser.listed_current(ctx.state, report));
        props.cloud_view.begin_test_frame();
        super::Library::paint_cloud_rows(ui, theme, ctx, APP, dir, now_unix,
            std::time::Instant::now(), frame, focused, &mut props.browser,
            &mut props.cloud_view, Some(report), None);
    }

    #[test]
    fn w53_properties_remote_rows_ignore_generic_comparison_and_keep_delete_hidden() {
        let gui = egui::Context::default();
        ui::install_fonts(&gui);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(490., 280.));
        let dir = std::path::Path::new("/synthetic/cloud-properties-no-filesystem");
        let now_unix = super::now_unix_secs();
        let report = CloudReport { app_id: APP, finished: 1, cloud_files: 1,
            files: vec![model::CloudFile { raw: "fixture/row".into(), name: "fixture-row.txt".into(),
                size: 7, size_reported: true, time: 1 }], ..Default::default() };
        let mut state = fixture(500_000);
        let (mut lib, mut rx, client) = setup_cloud_browser_visit(&gui, &mut textures,
            screen, 1.0, &mut state, &report, dir, now_unix);
        let theme = ui::Theme::daylight();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut frame = |lib: &mut super::Library| {
            let mut out = gui.run_ui(cloud_raw_input(screen, 1.0, vec![]), |ui| {
                let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1., &client, &mut registry, &mut actions);
                lib.cloud_file_list_at(ui, &theme, &mut ctx, APP, dir, now_unix);
            });
            textures.finish(&mut out);
        };
        frame(&mut lib);
        assert_eq!(lib.props.as_ref().unwrap().cloud_view.last_rendered_rows, 0,
            "an already applied generic report must not show rows or confer management");
        let now = std::time::Instant::now();
        let browser = &mut lib.props.as_mut().unwrap().browser;
        let client::Command::BrowsePropertiesFiles(ticket) = browser.browse(now).unwrap() else { panic!("not remote browse") };
        browser.receive_test_remote(&state, &ticket, &report.files, now);
        assert_eq!(browser.remote_rows().unwrap().2.len(), 1);
        assert!(!browser.management_current(&state, now));
        frame(&mut lib);
        let view = &lib.props.as_ref().unwrap().cloud_view;
        assert_eq!(view.last_rendered_rows, 1);
        assert_eq!(view.last_detail_buttons[0].0, "fixture/row");
        assert!(view.last_trash_enabled.is_empty(), "read-only rows must not paint file actions");
        assert!(rx.try_recv().is_err(), "rendering cannot send a sync, comparison or delete");
    }

    #[test]
    fn w53_cloud_browse_long_paths_are_readable_without_delete() {
        use i18n::{Lang, t};
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(490.0, 280.0));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cloud_fixture = tempfile::tempdir().expect("isolated empty comparison root");
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let dir = cloud_fixture.path().to_owned();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dir = std::path::PathBuf::from("/fixture/steamapps/common/Game");
        let now_unix = super::now_unix_secs().max(1_735_689_600);
        // Two timestamps in the exact same "3 days ago" relative bucket, differing only in seconds.
        let time_a = now_unix - 3 * 86_400 - 11;
        let time_b = now_unix - 3 * 86_400 - 47;
        let time_future = now_unix + 3_600;
        let shared_prefix = "saves/campaign/long_shared_prefix_0123456789abcdef_".repeat(3);
        let name_a = format!("{shared_prefix}slot_alpha.sav");
        let name_b = format!("{shared_prefix}slot_beta.sav");

        let make_report = || CloudReport {
            app_id: APP,
            finished: now_unix,
            cloud_files: 6,
            files: vec![
                model::CloudFile {
                    raw: "a//slot_alpha".into(),
                    name: name_a.clone(),
                    size: 4096,
                    time: time_a,
                    size_reported: true,
                },
                model::CloudFile {
                    raw: "b//slot_beta".into(),
                    name: name_b.clone(),
                    size: 4096,
                    time: time_b,
                    size_reported: true,
                },
                model::CloudFile {
                    raw: "c//unknown".into(),
                    name: "unknown_meta.sav".into(),
                    size: 0,
                    time: 0,
                    size_reported: false,
                },
                model::CloudFile {
                    raw: "d//future".into(),
                    name: "future_clock.sav".into(),
                    size: 512,
                    time: time_future,
                    size_reported: true,
                },
                model::CloudFile {
                    raw: "e1//dup".into(),
                    name: "ambiguous_dup.sav".into(),
                    size: 128,
                    time: time_b - 60,
                    size_reported: true,
                },
                model::CloudFile {
                    raw: "e2//dup".into(),
                    name: "ambiguous_dup.sav".into(),
                    size: 128,
                    time: time_b - 120,
                    size_reported: true,
                },
            ],
            ..Default::default()
        };

        for lang in [Lang::SimplifiedChinese, Lang::French, Lang::Russian] {
            for scale in [1.42f32, 1.5f32] {
                crate::builtin::with_language(lang, || {
                    let gui = egui::Context::default();
                    ui::install_fonts(&gui);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let theme = ui::Theme::daylight();
                    let local = local::LocalState::default();
                    let mut registry = extensions::Registry::default();
                    let mut actions = Vec::new();
                    let mut state = fixture(500_000);
                    let report = make_report();
                    let (mut lib, mut rx, client) = setup_cloud_browser_visit(
                        &gui,
                        &mut textures,
                        screen,
                        scale,
                        &mut state,
                        &report,
                        &dir,
                        now_unix,
                    );
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    admit_requested_fixture(&mut lib, &mut state, &report, &dir, std::time::Instant::now());

                    let mut step = |lib: &mut super::Library, state: &State, events: Vec<egui::Event>| -> egui::FullOutput {
                        let mut out = gui.run_ui(cloud_raw_input(screen, scale, events), |ui| {
                            let mut ctx = extensions::Ctx::new(
                                state,
                                &local,
                                &theme,
                                scale,
                                &client,
                                &mut registry,
                                &mut actions,
                            );
                            paint_admitted_comparison(ui, &theme, &mut ctx, lib, &dir, now_unix);
                        });
                        textures.finish(&mut out);
                        out
                    };

                    // Initial list render: verify duplicate names remain non-actionable for Delete.
                    let _ = step(&mut lib, &state, vec![]);
                    let view = &lib.props.as_ref().unwrap().cloud_view;
                    assert_eq!(view.last_rendered_rows, 6);
                    assert!(view.last_trash_enabled.iter().any(|(raw, en)| raw == "a//slot_alpha" && *en));
                    assert!(view.last_trash_enabled.iter().any(|(raw, en)| raw == "e1//dup" && !*en));
                    assert!(view.last_trash_enabled.iter().any(|(raw, en)| raw == "e2//dup" && !*en));
                    let (_, detail_a_id, detail_a_rect) = view
                        .last_detail_buttons
                        .iter()
                        .find(|(raw, _, _)| raw == "a//slot_alpha")
                        .cloned()
                        .unwrap();
                    let (_, detail_b_id, _) = view
                        .last_detail_buttons
                        .iter()
                        .find(|(raw, _, _)| raw == "b//slot_beta")
                        .cloned()
                        .unwrap();
                    let (_, detail_c_id, _) = view
                        .last_detail_buttons
                        .iter()
                        .find(|(raw, _, _)| raw == "c//unknown")
                        .cloned()
                        .unwrap();
                    let (_, detail_d_id, _) = view
                        .last_detail_buttons
                        .iter()
                        .find(|(raw, _, _)| raw == "d//future")
                        .cloned()
                        .unwrap();
                    let (_, detail_e_id, _) = view
                        .last_detail_buttons
                        .iter()
                        .find(|(raw, _, _)| raw == "e1//dup")
                        .cloned()
                        .unwrap();

                    // Touch/pointer tap on row A's Details button opens read-only detail with full name + exact UTC seconds.
                    let _ = step(&mut lib, &state, tap_events(detail_a_rect.center(), true));
                    let _ = step(&mut lib, &state, tap_events(detail_a_rect.center(), false));
                    let out_a = step(&mut lib, &state, vec![]);
                    let text_a = all_painted_text(&out_a);
                    let utc_a = ui::utc_timestamp(time_a, lang, true);
                    let utc_b = ui::utc_timestamp(time_b, lang, true);
                    assert_ne!(utc_a, utc_b);
                    assert!(text_a.contains(&name_a), "full wrappable path of row A must be readable");
                    assert!(text_a.contains(&utc_a), "row A detail must show explicit UTC timestamp: {utc_a}");
                    let close_rect = lib.props.as_ref().unwrap().cloud_view.last_detail_close_rect.unwrap();
                    assert!(screen.contains_rect(close_rect), "Close button must stay inside 490x280 at {scale}x");

                    // Touch/pointer tap on Close returns focus to row A's Details button without deleting.
                    let _ = step(&mut lib, &state, tap_events(close_rect.center(), true));
                    let _ = step(&mut lib, &state, tap_events(close_rect.center(), false));
                    let _ = step(&mut lib, &state, vec![]);
                    assert!(!lib.props.as_ref().unwrap().cloud_view.has_detail());
                    assert_eq!(gui.memory(|m| m.focused()), Some(detail_a_id));

                    // Gamepad/keyboard focus + Enter on row B shows distinct suffix & distinct UTC seconds, Escape returns focus.
                    gui.memory_mut(|m| m.request_focus(detail_b_id));
                    let _ = step(&mut lib, &state, vec![]);
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Enter)]);
                    let out_b = step(&mut lib, &state, vec![]);
                    let text_b = all_painted_text(&out_b);
                    assert!(text_b.contains(&name_b), "full wrappable path of row B must be readable");
                    assert!(text_b.contains(&utc_b), "row B detail must show distinct UTC timestamp: {utc_b}");
                    assert!(!text_b.contains(&utc_a));
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Escape)]);
                    let _ = step(&mut lib, &state, vec![]);
                    assert!(!lib.props.as_ref().unwrap().cloud_view.has_detail());
                    assert_eq!(gui.memory(|m| m.focused()), Some(detail_b_id));

                    // Zero timestamp & unreported size remain Unknown in details.
                    gui.memory_mut(|m| m.request_focus(detail_c_id));
                    let _ = step(&mut lib, &state, vec![]);
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Enter)]);
                    let out_c = step(&mut lib, &state, vec![]);
                    let text_c = all_painted_text(&out_c);
                    assert!(text_c.contains("unknown_meta.sav"));
                    assert!(text_c.contains(t!("Unknown")));
                    assert!(!text_c.contains("1970"));
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Escape)]);
                    let _ = step(&mut lib, &state, vec![]);

                    // Future timestamp remains Unknown in details.
                    gui.memory_mut(|m| m.request_focus(detail_d_id));
                    let _ = step(&mut lib, &state, vec![]);
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Enter)]);
                    let out_d = step(&mut lib, &state, vec![]);
                    let text_d = all_painted_text(&out_d);
                    assert!(text_d.contains("future_clock.sav"));
                    assert!(text_d.contains(t!("Unknown")));
                    assert!(!text_d.contains(&ui::utc_timestamp(time_future, lang, true)));
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Escape)]);
                    let _ = step(&mut lib, &state, vec![]);

                    // Ambiguous duplicate row stays readable via details and reports ambiguity, Trash stays disabled.
                    gui.memory_mut(|m| m.request_focus(detail_e_id));
                    let _ = step(&mut lib, &state, vec![]);
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Enter)]);
                    let out_e = step(&mut lib, &state, vec![]);
                    let text_e = all_painted_text(&out_e);
                    assert!(text_e.contains("ambiguous_dup.sav"));
                    assert!(text_e.contains(t!("Ambiguous cloud path")));
                    let _ = step(&mut lib, &state, vec![key_press(egui::Key::Escape)]);
                    let _ = step(&mut lib, &state, vec![]);

                    assert!(
                        rx.try_recv().is_err(),
                        "read-only cloud browsing and detail inspection must emit zero delete/sync commands"
                    );
                });
            }
        }
    }

    #[test]
    fn w53_cloud_browse_render_count_is_bounded_and_preserves_tail() {
        use i18n::{Lang, t};
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(490.0, 280.0));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cloud_fixture = tempfile::tempdir().expect("isolated empty comparison root");
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let dir = cloud_fixture.path().to_owned();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dir = std::path::PathBuf::from("/fixture/steamapps/common/BigCloud");
        let base_now = super::now_unix_secs().max(1_735_689_600);
        let future_time = base_now + 120;

        for (total_rows, lang, scale) in [
            (800usize, Lang::SimplifiedChinese, 1.42f32),
            (5000usize, Lang::French, 1.5f32),
            (800usize, Lang::Russian, 1.5f32),
        ] {
            crate::builtin::with_language(lang, || {
                let gui = egui::Context::default();
                ui::install_fonts(&gui);
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::daylight();
                let local = local::LocalState::default();
                let mut registry = extensions::Registry::default();
                let mut actions = Vec::new();
                let mut state = fixture(500_000_000);

                // Include known descending times, a future-time boundary entry, and a zero-time tail entry.
                let mut files = Vec::with_capacity(total_rows);
                for i in 0..(total_rows - 2) {
                    files.push(model::CloudFile {
                        raw: format!("slot//{i:05}.sav"),
                        name: format!("slot/{i:05}.sav"),
                        size: 1024 + i as u64,
                        time: base_now.saturating_sub((i as u64) + 10),
                        size_reported: true,
                    });
                }
                let future_raw = "slot//future_boundary.sav".to_owned();
                files.push(model::CloudFile {
                    raw: future_raw.clone(),
                    name: "slot/future_boundary.sav".into(),
                    size: 2048,
                    time: future_time,
                    size_reported: true,
                });
                let tail_raw = "slot//zzz_tail_zero_time.sav".to_owned();
                files.push(model::CloudFile {
                    raw: tail_raw.clone(),
                    name: "slot/zzz_tail_zero_time.sav".into(),
                    size: 512,
                    time: 0,
                    size_reported: true,
                });
                let report = CloudReport {
                    app_id: APP,
                    finished: base_now,
                    cloud_files: files.len() as u32,
                    files,
                    ..Default::default()
                };

                let (mut lib, mut rx, client) = setup_cloud_browser_visit(
                    &gui,
                    &mut textures,
                    screen,
                    scale,
                    &mut state,
                    &report,
                    &dir,
                    base_now,
                );
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                admit_requested_fixture(&mut lib, &mut state, &report, &dir, std::time::Instant::now());

                let mut step = |lib: &mut super::Library, state: &State, now_unix: u64, events: Vec<egui::Event>| -> egui::FullOutput {
                    let mut out = gui.run_ui(cloud_raw_input(screen, scale, events), |ui| {
                        let mut ctx = extensions::Ctx::new(
                            state,
                            &local,
                            &theme,
                            scale,
                            &client,
                            &mut registry,
                            &mut actions,
                        );
                        paint_admitted_comparison(ui, &theme, &mut ctx, lib, &dir, now_unix);
                    });
                    textures.finish(&mut out);
                    out
                };

                // Frame 1 & Frame 2: bounded row construction + sort cache hit on steady frames.
                let out1 = step(&mut lib, &state, base_now, vec![]);
                let text1 = all_painted_text(&out1);
                assert!(text1.contains(&t!("Files in the cloud ({n})", n = total_rows)));
                {
                    let view = &lib.props.as_ref().unwrap().cloud_view;
                    assert_eq!(view.last_rendered_rows, super::CLOUD_LIST_PAGE_SIZE);
                    assert_eq!(view.sort_builds, 1);
                    assert_eq!(view.last_detail_buttons[0].0, "slot//00000.sav");
                }
                let _ = step(&mut lib, &state, base_now, vec![]);
                assert_eq!(lib.props.as_ref().unwrap().cloud_view.sort_builds, 1, "steady frame must reuse sort cache");
                assert_eq!(lib.props.as_ref().unwrap().cloud_view.last_rendered_rows, super::CLOUD_LIST_PAGE_SIZE);

                // Pager Next -> Page 2, Previous -> Page 1, always bounded.
                let next_rect = lib.props.as_ref().unwrap().cloud_view.last_pager_next.unwrap();
                let _ = step(&mut lib, &state, base_now, tap_events(next_rect.center(), true));
                let _ = step(&mut lib, &state, base_now, tap_events(next_rect.center(), false));
                let _ = step(&mut lib, &state, base_now, vec![]);
                assert_eq!(lib.props.as_ref().unwrap().cloud_view.page, 1);
                assert_eq!(lib.props.as_ref().unwrap().cloud_view.last_rendered_rows, super::CLOUD_LIST_PAGE_SIZE);
                assert_eq!(
                    lib.props.as_ref().unwrap().cloud_view.last_detail_buttons[0].0,
                    format!("slot//{:05}.sav", super::CLOUD_LIST_PAGE_SIZE)
                );
                let prev_rect = lib.props.as_ref().unwrap().cloud_view.last_pager_prev.unwrap();
                let _ = step(&mut lib, &state, base_now, tap_events(prev_rect.center(), true));
                let _ = step(&mut lib, &state, base_now, tap_events(prev_rect.center(), false));
                let _ = step(&mut lib, &state, base_now, vec![]);
                assert_eq!(lib.props.as_ref().unwrap().cloud_view.page, 0);

                // Crossing the future-time boundary invalidates the sort cache and promotes the entry to row 0.
                let _ = step(&mut lib, &state, future_time, vec![]);
                {
                    let view = &lib.props.as_ref().unwrap().cloud_view;
                    assert_eq!(view.sort_builds, 2, "crossing future timestamp boundary must rebuild sort order");
                    assert_eq!(view.last_detail_buttons[0].0, future_raw);
                }

                // Refresh anchor targeting the exact tail row jumps directly to the last page & preserves the tail row.
                let tail_file = report.files.last().unwrap().clone();
                let now_inst = std::time::Instant::now();
                let mut refreshed = report.clone();
                refreshed.finished += 1;
                refreshed.files.rotate_left(123);
                {
                    let browser = &mut lib.props.as_mut().unwrap().browser;
                    browser.remember_visible_row(&tail_file);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        browser.refresh(now_inst);
                        state.apply(&Event::CloudSyncing { app_id: APP });
                        browser.started_scoped(&state, APP, now_inst);
                        state.apply(&Event::CloudReport { report: refreshed.clone(), held_launch: None });
                        browser.finished_scoped(&state, &refreshed);
                    }
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                admit_requested_fixture(&mut lib, &mut state, &refreshed, &dir, now_inst);
                let _ = step(&mut lib, &state, future_time, vec![]);
                let expected_last_page = total_rows.div_ceil(super::CLOUD_LIST_PAGE_SIZE) - 1;
                let tail_detail_id = {
                    let view = &lib.props.as_ref().unwrap().cloud_view;
                    assert_eq!(view.page, expected_last_page);
                    assert!(view.last_rendered_rows > 0 && view.last_rendered_rows <= super::CLOUD_LIST_PAGE_SIZE);
                    let last_entry = view.last_detail_buttons.last().unwrap();
                    assert_eq!(last_entry.0, tail_raw, "last row on final page must be the exact tail entry");
                    last_entry.1
                };

                // Gamepad/keyboard open & close detail on the tail row without deleting or syncing.
                gui.memory_mut(|m| m.request_focus(tail_detail_id));
                let _ = step(&mut lib, &state, future_time, vec![]);
                let _ = step(&mut lib, &state, future_time, vec![key_press(egui::Key::Enter)]);
                let out_tail = step(&mut lib, &state, future_time, vec![]);
                let tail_text = all_painted_text(&out_tail);
                assert!(tail_text.contains("zzz_tail_zero_time.sav"));
                assert!(tail_text.contains(t!("Unknown")));
                let _ = step(&mut lib, &state, future_time, vec![key_press(egui::Key::Escape)]);
                let _ = step(&mut lib, &state, future_time, vec![]);
                assert!(!lib.props.as_ref().unwrap().cloud_view.has_detail());
                assert_eq!(gui.memory(|m| m.focused()), Some(tail_detail_id));

                assert!(
                    rx.try_recv().is_err(),
                    "bounded paging, cache rebuild, and tail inspection must emit zero delete/sync commands"
                );
            });
        }
    }

    #[test]
    fn w53_desktop_props_verify_ui_states_cancel_ticket_and_compat_path() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use super::{DesktopVerifyStage, project_desktop_scoped_verify, render_desktop_scoped_verify};
        use client::{Command, IntegrityVerifyProgress as Progress};
        use i18n::t;

        // 1. Scoped Linux/aarch64 projection: Pending -> Running (unknown & known total) -> CancelRequested -> Terminals & Rejected.
        let waiting = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::Waiting);
        assert_eq!(waiting.status, t!("Waiting for verification acceptance"));
        assert_eq!(waiting.fraction, None);
        assert!(waiting.cancel_ticket.is_none() && waiting.cancel_button_label.is_none());

        let rejected = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::Rejected {
            reason: "/private/path/busy".into(),
        });
        assert!(rejected.status.contains(t!("Verification unavailable")));
        assert!(!rejected.status.contains("/private/path"), "raw paths must be redacted");
        assert_eq!(rejected.fraction, None);
        assert!(rejected.cancel_ticket.is_none());

        for unknown_total in [None, Some(0)] {
            let running_unknown = project_desktop_scoped_verify(DesktopVerifyStage::Running {
                progress: Progress { done_bytes: 2048, total_bytes: unknown_total },
                ticket: 77u64,
                cancel_sent: false,
            });
            assert!(running_unknown.status.contains(t!("Total unknown")));
            assert!(!running_unknown.status.contains("0%"), "unknown total must not fabricate 0%");
            assert_eq!(running_unknown.fraction, None);
            assert_eq!(running_unknown.cancel_ticket, Some(77));
            assert_eq!(running_unknown.cancel_button_label.as_deref(), Some(t!("Cancel verification")));
            assert!(running_unknown.cancel_enabled);
        }

        let running_known = project_desktop_scoped_verify(DesktopVerifyStage::Running {
            progress: Progress { done_bytes: 256, total_bytes: Some(1024) },
            ticket: 77u64,
            cancel_sent: false,
        });
        assert!(running_known.status.contains("25%"));
        assert_eq!(running_known.fraction, Some(0.25));
        assert_eq!(running_known.cancel_ticket, Some(77));
        assert!(running_known.cancel_enabled);

        let running_cancel_sent = project_desktop_scoped_verify(DesktopVerifyStage::Running {
            progress: Progress { done_bytes: 256, total_bytes: Some(1024) },
            ticket: 77u64,
            cancel_sent: true,
        });
        assert!(running_cancel_sent.status.contains(t!("Cancellation requested. Waiting for confirmation.")));
        assert!(running_cancel_sent.cancel_ticket.is_none());
        assert!(!running_cancel_sent.cancel_enabled);

        let cancel_req = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::CancelRequested {
            progress: Progress { done_bytes: 512, total_bytes: Some(1024) },
        });
        assert!(cancel_req.status.contains(t!("Cancelling verification")));
        assert!(cancel_req.cancel_ticket.is_none());
        assert!(!cancel_req.cancel_enabled);

        let mut report = local::manage::VerifyReport::default();
        report.files = 10;
        report.ok = 10;
        let passed = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::Passed { report });
        assert!(passed.status.contains(t!("Verification completed")) && passed.status.contains("10/10"));
        assert!(passed.fraction.is_none() && passed.manual_review_report.is_none());

        let mut report = local::manage::VerifyReport::default();
        report.files = 10;
        report.ok = 8;
        report.missing.push("a.pak".into());
        report.corrupt.push("b.pak".into());
        let needs_review =
            project_desktop_scoped_verify::<u64>(DesktopVerifyStage::NeedsReview { report });
        assert!(needs_review.status.contains(t!("Review required")));
        assert!(needs_review.manual_review_report.is_some());

        let cancelled = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::Cancelled);
        assert_eq!(cancelled.status, t!("Verification cancelled"));

        let failed = project_desktop_scoped_verify::<u64>(DesktopVerifyStage::Failed {
            reason: "disk error".into(),
        });
        assert!(failed.status.contains(t!("Verification failed")));

        // Exercise interactive cancel click & exact ticket emission via headless egui + FrameTextures.
        let gui = egui::Context::default();
        ui::install_fonts(&gui);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::daylight();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 360.0));
        let mut cancelled_tickets = Vec::new();
        let mut out0 = gui.run_ui(cloud_raw_input(screen, 1.0, vec![]), |ui| {
            render_desktop_scoped_verify(ui, &theme, &running_known, |t| cancelled_tickets.push(t), |_, _| {});
        });
        textures.finish(&mut out0);
        let cancel_center = find_painted_text_center(&out0.shapes, t!("Cancel verification")).unwrap();
        let mut out1 = gui.run_ui(cloud_raw_input(screen, 1.0, tap_events(cancel_center, true)), |ui| {
            render_desktop_scoped_verify(ui, &theme, &running_known, |t| cancelled_tickets.push(t), |_, _| {});
        });
        textures.finish(&mut out1);
        let mut out2 = gui.run_ui(cloud_raw_input(screen, 1.0, tap_events(cancel_center, false)), |ui| {
            render_desktop_scoped_verify(ui, &theme, &running_known, |t| cancelled_tickets.push(t), |_, _| {});
        });
        textures.finish(&mut out2);
        assert_eq!(cancelled_tickets, vec![77u64], "Cancel verification must emit exact scoped ticket");

        // Disabled CancelRequested state never emits a duplicate cancel.
        let mut out3 = gui.run_ui(cloud_raw_input(screen, 1.0, tap_events(cancel_center, true)), |ui| {
            render_desktop_scoped_verify(ui, &theme, &cancel_req, |t| cancelled_tickets.push(t), |_, _| {});
        });
        textures.finish(&mut out3);
        let mut out4 = gui.run_ui(cloud_raw_input(screen, 1.0, tap_events(cancel_center, false)), |ui| {
            render_desktop_scoped_verify(ui, &theme, &cancel_req, |t| cancelled_tickets.push(t), |_, _| {});
        });
        textures.finish(&mut out4);
        assert_eq!(cancelled_tickets, vec![77u64]);

        // 2. Compat DownloadPhase::Verifying in tab_files must NOT fall into Installing/Pause/CancelDownload.
        let compat_gui = egui::Context::default();
        ui::install_fonts(&compat_gui);
        let mut compat_textures = crate::test_textures::FrameTextures::default();
        let mut state = fixture(500_000);
        state.downloads.insert(
            APP,
            model::DownloadStatus {
                app_id: APP,
                phase: model::DownloadPhase::Verifying,
                disk_done: 512,
                disk_total: 0,
                ..Default::default()
            },
        );
        let game = model::InstalledGame {
            app_id: APP,
            name: "TUNIC".into(),
            library: "/fixture/lib".into(),
            install_dir: "/fixture/lib/steamapps/common/TUNIC".into(),
            size_on_disk: 4096,
            last_updated: Some(10),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let local = local::LocalState {
            games: vec![game.clone()],
            ..Default::default()
        };
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut lib = super::Library::default();

        let mut draw_files = |events: Vec<egui::Event>, st: &State| -> egui::FullOutput {
            let mut out = compat_gui.run_ui(cloud_raw_input(screen, 1.0, events), |ui| {
                let mut ctx = extensions::Ctx::new(st, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.tab_files(ui, &theme, &mut ctx, APP, Some(&game));
            });
            compat_textures.finish(&mut out);
            out
        };

        let compat_unknown = draw_files(vec![], &state);
        let compat_text = all_painted_text(&compat_unknown);
        assert!(!compat_text.contains("Installing"), "Verifying must not fall into Installing");
        assert!(!compat_text.contains(t!("Pause download")));
        assert!(!compat_text.contains(t!("Cancel download")));
        assert!(!compat_text.contains("0%"), "unknown total bytes must not fabricate 0%");
        assert!(compat_text.contains(t!("Verifying files")));
        assert!(compat_text.contains(t!("Total unknown")));
        let compat_cancel_pos = find_painted_text_center(&compat_unknown.shapes, t!("Cancel verification")).unwrap();

        let _ = draw_files(tap_events(compat_cancel_pos, true), &state);
        let _ = draw_files(tap_events(compat_cancel_pos, false), &state);
        assert!(
            matches!(rx.try_recv(), Ok(Command::CancelVerify { app_id }) if app_id == APP),
            "compat verifying cancel button must send Command::CancelVerify, not CancelDownload"
        );
        assert!(rx.try_recv().is_err());

        // Known total in compat Verifying renders percentage.
        state.downloads.get_mut(&APP).unwrap().disk_total = 1024;
        let compat_known = draw_files(vec![], &state);
        let known_text = all_painted_text(&compat_known);
        assert!(known_text.contains("50%"));
        assert!(!known_text.contains("Installing"));
        });
    }
}

#[cfg(test)]
mod props_notes_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempNotesDir(std::path::PathBuf);

    impl TempNotesDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aurora-props-notes-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp notes dir");
            Self(path)
        }
    }

    impl Drop for TempNotesDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn notes_dirty_debounce_and_atomic_save_state_transitions() {
        let dir = TempNotesDir::new("dirty-save");
        let store = local::notes::NotesStore::new(&dir.0);
        let steam_id = 76561198000000042;
        let app_id = 730;

        let mut state = PropsNotesState::default();
        state.ensure_loaded(&store, steam_id, app_id);
        assert_eq!(state.status, NotesSaveStatus::Idle);
        assert!(!state.dirty);
        assert!(state.game_notes.as_ref().unwrap().is_empty());

        let t0 = std::time::Instant::now();
        state.draft_title = "Boss route".into();
        state.draft_body = "Parry on phase 2".into();
        state.mark_dirty(t0);
        assert!(state.dirty);
        assert_eq!(state.status, NotesSaveStatus::Dirty);
        assert!(!state.should_flush(t0 + std::time::Duration::from_millis(200)));
        assert!(state.should_flush(t0 + NOTES_DEBOUNCE));

        assert!(state.flush_save(&store));
        assert!(!state.dirty);
        assert_eq!(state.status, NotesSaveStatus::Saved);

        // Reload in a fresh state verifies persistence & account/app scoping.
        let mut reloaded = PropsNotesState::default();
        reloaded.ensure_loaded(&store, steam_id, app_id);
        assert_eq!(reloaded.status, NotesSaveStatus::Idle);
        assert_eq!(reloaded.draft_title, "Boss route");
        assert_eq!(reloaded.draft_body, "Parry on phase 2");

        // Pin & delete transitions persist cleanly.
        assert!(reloaded.toggle_selected_pinned(&store));
        assert!(reloaded.game_notes.as_ref().unwrap().notes[0].pinned);
        assert!(reloaded.delete_selected(&store));
        assert!(reloaded.game_notes.as_ref().unwrap().is_empty());
        assert_eq!(reloaded.status, NotesSaveStatus::Saved);
    }

    #[test]
    fn notes_save_failure_and_corrupt_recovery_transitions() {
        let dir = TempNotesDir::new("fail-recover");
        let store = local::notes::NotesStore::new(&dir.0);

        // Invalid steam_id == 0 transitions cleanly to Failed without panicking.
        let mut bad = PropsNotesState::default();
        bad.ensure_loaded(&store, 0, 730);
        bad.draft_body = "unsavable".into();
        bad.mark_dirty(std::time::Instant::now());
        assert!(!bad.flush_save(&store));
        assert!(!bad.dirty);
        assert_eq!(bad.status, NotesSaveStatus::Failed);

        // Corrupt JSON is quarantined by load_or_recover and starts clean.
        let steam_id = 76561198000000099;
        let app_id = 570;
        let path = store.game_path(steam_id, app_id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not valid json").unwrap();

        let mut recovered = PropsNotesState::default();
        recovered.ensure_loaded(&store, steam_id, app_id);
        assert!(recovered.corrupt_recovered);
        assert_eq!(recovered.status, NotesSaveStatus::Idle);
        assert!(recovered.game_notes.as_ref().unwrap().is_empty());
    }
}
