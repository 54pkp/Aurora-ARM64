//! Per-game layout preferences and Aurora-local virtual controller target
//! overrides. Selecting a preview never writes a binding, and per-game virtual
//! controller targets are persisted strictly in Aurora JSON (never Steam VDF).
use client::pads::emulation::{EmulatedDevice, FaceButtonLayout};
use client::pads::virtual_controller_face::{
    FILENAME as VIRTUAL_TARGETS_FILENAME, MAX_BYTES as MAX_VIRTUAL_TARGETS_BYTES,
    SCHEMA_VERSION as VIRTUAL_TARGETS_SCHEMA_VERSION, resolve_face_layout,
};
use client::{BindingChoice, BuiltInTemplate, FamilyToggles, TemplateChoice};
use i18n::t;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

// Some legacy controller-detail surfaces have no action sink here and ignore
// the setter's return. Keep one bounded failure receipt tied to the visit and
// the binding that actually remained saved, and the exact failed catalog item.
// Retire it on selection of a different layout, even if both labels match.
thread_local! {
    static LAYOUT_SAVE_FAILURE: std::cell::RefCell<Option<(Visit, BindingChoice, Item)>> =
        const { std::cell::RefCell::new(None) };
    static GAME_SAVE_FAILURE: std::cell::Cell<Option<model::AppId>> = const { std::cell::Cell::new(None) };
}

fn game_save_receipt<T>(id: model::AppId, result: std::io::Result<T>) -> Option<T> {
    match result {
        Ok(value) => {
            if GAME_SAVE_FAILURE.get() == Some(id) {
                GAME_SAVE_FAILURE.set(None);
            }
            Some(value)
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "could not persist per-game controller settings");
            GAME_SAVE_FAILURE.set(Some(id));
            None
        }
    }
}

fn game_save_failed(id: model::AppId) -> bool {
    GAME_SAVE_FAILURE.get() == Some(id)
}

fn layout_save_failure_current(
    visit: Visit,
    same_saved: impl FnOnce(&BindingChoice) -> bool,
) -> bool {
    LAYOUT_SAVE_FAILURE.with(|receipt| {
        let mut receipt = receipt.borrow_mut();
        let Some((origin, saved, _)) = receipt.as_ref() else { return false };
        if *origin != visit {
            return false;
        }
        if same_saved(saved) {
            return true;
        }
        // Once this visit sees a different value, an eventual return to the
        // same value must not resurrect the old failure receipt.
        *receipt = None;
        false
    })
}

pub(in crate::bigpicture) fn layout_save_failed_for(visit: Visit) -> bool {
    layout_save_failure_current(visit, |saved| client::app_binding(visit.game) == *saved)
}

/// Per-game virtual controller target preference stored strictly in Aurora JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(in crate::bigpicture) struct VirtualControllerPref {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::bigpicture) target: Option<EmulatedDevice>,
    /// Absent (including a new target-only record) means follow global.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::bigpicture) face_layout: Option<FaceButtonLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(in crate::bigpicture) struct GameVirtualControllerStore {
    pub(in crate::bigpicture) schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::bigpicture) global_target: Option<EmulatedDevice>,
    pub(in crate::bigpicture) global_face_layout: FaceButtonLayout,
    pub(in crate::bigpicture) games: BTreeMap<model::AppId, VirtualControllerPref>,
}

impl Default for GameVirtualControllerStore {
    fn default() -> Self {
        Self {
            schema_version: VIRTUAL_TARGETS_SCHEMA_VERSION,
            global_target: None,
            global_face_layout: FaceButtonLayout::default(),
            games: BTreeMap::new(),
        }
    }
}

impl GameVirtualControllerStore {
    pub(in crate::bigpicture) fn get(&self, app_id: model::AppId) -> VirtualControllerPref {
        if app_id == 0 {
            return VirtualControllerPref::default();
        }
        self.games.get(&app_id).copied().unwrap_or_default()
    }

    pub(in crate::bigpicture) fn effective_global_target(
        &self,
        system_default: EmulatedDevice,
    ) -> EmulatedDevice {
        self.global_target.unwrap_or(system_default)
    }

    pub(in crate::bigpicture) fn per_game_target_override(
        &self,
        app_id: model::AppId,
    ) -> Option<EmulatedDevice> {
        if app_id == 0 {
            return None;
        }
        self.games.get(&app_id).and_then(|pref| pref.target)
    }

    pub(in crate::bigpicture) fn resolved_target(
        &self,
        app_id: model::AppId,
        system_default: EmulatedDevice,
    ) -> EmulatedDevice {
        self.per_game_target_override(app_id)
            .unwrap_or_else(|| self.effective_global_target(system_default))
    }

    pub(in crate::bigpicture) fn set_target_override(
        &mut self,
        app_id: model::AppId,
        target: Option<EmulatedDevice>,
    ) -> bool {
        if app_id == 0 {
            return false;
        }
        let entry = self.games.entry(app_id).or_default();
        entry.target = target;
        true
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::bigpicture) fn set_target(
        &mut self,
        app_id: model::AppId,
        target: EmulatedDevice,
    ) -> bool {
        self.set_target_override(app_id, Some(target))
    }

    fn cycle_target_override(&mut self, app_id: model::AppId, delta: isize) -> Option<EmulatedDevice> {
        let next = cycle_optional_target(self.per_game_target_override(app_id), delta);
        self.set_target_override(app_id, next).then_some(next).flatten()
    }

    fn effective_face_layout(&self, app_id: model::AppId) -> FaceButtonLayout {
        resolve_face_layout(self.get(app_id).face_layout, self.global_face_layout)
    }

    pub(in crate::bigpicture) fn set_face_layout(
        &mut self,
        app_id: model::AppId,
        face_layout: FaceButtonLayout,
    ) -> bool {
        if app_id == 0 {
            return false;
        }
        let entry = self.games.entry(app_id).or_default();
        entry.face_layout = Some(face_layout);
        true
    }

    fn clear_face_layout(&mut self, app_id: model::AppId) -> bool {
        // Inheritance is absence, never a copy of today's global label.
        app_id != 0 && self.games.get_mut(&app_id)
            .is_some_and(|row| row.face_layout.take().is_some())
    }
}

fn virtual_targets_path() -> PathBuf {
    client::store::config_dir().join(VIRTUAL_TARGETS_FILENAME)
}

fn load_virtual_store_from_path(path: &Path) -> GameVirtualControllerStore {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return GameVirtualControllerStore::default();
    };
    if !meta.file_type().is_file() || meta.len() as usize > MAX_VIRTUAL_TARGETS_BYTES {
        return GameVirtualControllerStore::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<GameVirtualControllerStore>(&raw).ok())
        .filter(|s| s.schema_version == VIRTUAL_TARGETS_SCHEMA_VERSION)
        .map(|mut s| {
            s.games.remove(&0);
            s
        })
        .unwrap_or_default()
}

// The display loader may fall back for old/corrupt preferences. A transaction
// must instead reject unreadable, foreign-schema or changed disk state.
#[cfg(test)]
fn read_virtual_store_strict(path: &Path) -> std::io::Result<GameVirtualControllerStore> {
    policy_document(path).map(|(_, store)| store)
}

#[cfg(test)]
fn save_virtual_store_to_path(
    path: &Path,
    store: &GameVirtualControllerStore,
) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let json = serde_json::to_vec_pretty(store)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    if json.len() > MAX_VIRTUAL_TARGETS_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "virtual controller preferences exceed read limit"));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&json)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}


// No I/O lock is held by the worker while waiting for the UI's final decision.
// Legacy in-process writers share this serialization boundary but readers only
// need the short-lived in-memory cache lock.
fn policy_writers() -> &'static Mutex<()> {
    static WRITERS: Mutex<()> = Mutex::new(());
    &WRITERS
}

fn policy_error() -> std::io::Error {
    std::io::Error::other("controller policy changed or is no longer available")
}

#[derive(Clone)]
pub(in crate::bigpicture) struct PolicyRead {
    generation: u64,
    bytes: Option<std::sync::Arc<[u8]>>,
    pub(in crate::bigpicture) review: VirtualReviewSnapshot,
    default_target: Option<EmulatedDevice>,
    device: client::device_emulation::DeviceEmulationPolicy,
}
impl PolicyRead {
    pub(in crate::bigpicture) fn target_readout(&self) -> (&'static str, String) {
        // Launch can use a built-in fallback. That is not a verified global
        // preference or evidence of an active device on this properties page.
        format_target_property_readout(
            self.review.pref.target, self.review.global_target.or(self.default_target), false,
        )
    }
    pub(in crate::bigpicture) fn face_scope_label(&self) -> &'static str {
        face_property_scope(self.device_face_override(), self.review.pref.face_layout)
    }
    pub(in crate::bigpicture) fn next_target(&self) -> VirtualReviewChoice {
        VirtualReviewChoice::Target(cycle_optional_target(self.review.pref.target, 1))
    }
    pub(in crate::bigpicture) fn face_reset_choice(&self) -> Option<VirtualReviewChoice> {
        (!self.device_face_override() && self.review.pref.face_layout.is_some())
            .then_some(VirtualReviewChoice::InheritFace)
    }
    pub(in crate::bigpicture) fn effective_face(&self) -> FaceButtonLayout {
        device_face_layout_override(&self.device).unwrap_or_else(|| self.review.face_layout())
    }
    pub(in crate::bigpicture) fn device_face_override(&self) -> bool {
        device_face_layout_override(&self.device).is_some()
    }
}

// Preserve absence as a separate receipt; never collapse unreadable, oversized,
// incompatible, symlink or malformed data into a writable default.
fn policy_document(path: &Path) -> std::io::Result<(Option<std::sync::Arc<[u8]>>, GameVirtualControllerStore)> {
    use std::io::Read;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, Default::default())),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_VIRTUAL_TARGETS_BYTES as u64 {
        return Err(policy_error());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MAX_VIRTUAL_TARGETS_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_VIRTUAL_TARGETS_BYTES { return Err(policy_error()); }
    let store: GameVirtualControllerStore = serde_json::from_slice(&bytes).map_err(|_| policy_error())?;
    if store.schema_version != VIRTUAL_TARGETS_SCHEMA_VERSION || store.games.contains_key(&0) {
        return Err(policy_error());
    }
    Ok((Some(bytes.into()), store))
}

fn read_policy(path: &Path, app: model::AppId) -> std::io::Result<PolicyRead> {
    if app == 0 { return Err(policy_error()); }
    let generation = policy_generation();
    let (bytes, store) = policy_document(path)?;
    Ok(PolicyRead { generation, bytes, review: VirtualReviewSnapshot::new(&store, app),
        default_target: read_system_default_target(), device: client::device_emulation::effective_policy(app) })
}

struct PreparedPolicy {
    staged: Option<tempfile::NamedTempFile>,
    expected: Option<std::sync::Arc<[u8]>>,
    result: Option<std::sync::Arc<[u8]>>,
    store: GameVirtualControllerStore,
}

fn prepare_policy_at(path: &Path, app: model::AppId, before: &PolicyRead, choice: VirtualReviewChoice)
    -> std::io::Result<PreparedPolicy> {
    if app == 0 || before.review.app_id != app { return Err(policy_error()); }
    let (bytes, current) = policy_document(path)?;
    if bytes != before.bytes || VirtualReviewSnapshot::new(&current, app) != before.review {
        return Err(policy_error());
    }
    let mut next = current.clone();
    match choice {
        VirtualReviewChoice::Target(value) => { next.set_target_override(app, value); }
        VirtualReviewChoice::Face(value) => { next.set_face_layout(app, value); }
        VirtualReviewChoice::InheritFace => {
            if before.device_face_override() || !next.clear_face_layout(app) { return Err(policy_error()); }
        }
    }
    stage_policy_change(path, bytes, &current, next)
}

fn patch_optional<T: serde::Serialize>(object: &mut serde_json::Map<String, serde_json::Value>,
    key: &str, value: Option<T>) -> std::io::Result<()> {
    match value {
        Some(value) => { object.insert(key.into(), serde_json::to_value(value).map_err(|_| policy_error())?); }
        None => { object.remove(key); }
    }
    Ok(())
}

/// Shared bounded raw-document patch for staged and immediate legacy edits.
/// Only fields actually changed in the typed projection are rewritten. Never
/// reconstruct an existing root, game row, or unrelated extension from typed
/// data; explicit nulls/aliases in untouched fields stay as they were.
fn stage_policy_change(path: &Path, bytes: Option<std::sync::Arc<[u8]>>,
    current: &GameVirtualControllerStore, next: GameVirtualControllerStore)
    -> std::io::Result<PreparedPolicy> {
    use std::io::Write;
    // In-process callers serialize publish; staging can race an external or
    // staged writer. Recheck original bytes, not just known typed fields.
    let (latest, latest_store) = policy_document(path)?;
    if latest != bytes || latest_store != *current { return Err(policy_error()); }
    if next == *current {
        return Ok(PreparedPolicy { staged: None, result: bytes.clone(), expected: bytes, store: next });
    }
    if next.schema_version != current.schema_version || next.games.contains_key(&0)
        || current.games.keys().any(|app| !next.games.contains_key(app)) {
        return Err(policy_error());
    }
    let mut json = match bytes.as_ref() {
        Some(raw) => serde_json::from_slice::<serde_json::Value>(raw).map_err(|_| policy_error())?,
        None => serde_json::to_value(current).map_err(|_| policy_error())?,
    };
    let root = json.as_object_mut().ok_or_else(policy_error)?;
    if next.global_target != current.global_target {
        patch_optional(root, "global_target", next.global_target)?;
    }
    if next.global_face_layout != current.global_face_layout {
        root.insert("global_face_layout".into(), serde_json::to_value(next.global_face_layout).map_err(|_| policy_error())?);
    }
    if next.games != current.games {
        let games = root.entry("games").or_insert_with(|| serde_json::json!({}))
            .as_object_mut().ok_or_else(policy_error)?;
        for (&app, &after) in &next.games {
            let prior = current.games.get(&app);
            if prior == Some(&after) { continue; }
            let key = app.to_string();
            // A non-canonical numeric key may alias the same typed map slot;
            // do not silently split or overwrite that existing row.
            if games.keys().any(|raw| raw != &key && raw.parse::<model::AppId>().ok() == Some(app)) {
                return Err(policy_error());
            }
            let game = games.entry(key).or_insert_with(|| serde_json::json!({}))
                .as_object_mut().ok_or_else(policy_error)?;
            let prior = prior.copied().unwrap_or_default();
            if prior.target != after.target { patch_optional(game, "target", after.target)?; }
            if prior.face_layout != after.face_layout { patch_optional(game, "face_layout", after.face_layout)?; }
        }
    }
    let json = serde_json::to_vec_pretty(&json).map_err(|_| policy_error())?;
    if json.len() > MAX_VIRTUAL_TARGETS_BYTES
        || serde_json::from_slice::<GameVirtualControllerStore>(&json).map_err(|_| policy_error())? != next {
        return Err(policy_error());
    }
    let parent = path.parent().ok_or_else(policy_error)?;
    std::fs::create_dir_all(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(&json)?;
    stage.as_file().sync_all()?;
    Ok(PreparedPolicy { staged: Some(stage), expected: bytes, result: Some(json.into()), store: next })
}

impl PreparedPolicy {
    // Hold the writer gate only across the final compare, replace and readback.
    // The existing-path replace is serialized against Aurora's other writers;
    // it is not a kernel-level compare-and-swap against arbitrary programs.
    fn publish(self, path: &Path, still_current: impl FnOnce() -> bool) -> std::io::Result<(Option<std::sync::Arc<[u8]>>, GameVirtualControllerStore)> {
        if policy_document(path)?.0 != self.expected || !still_current() { return Err(policy_error()); }
        // The authorization callback is part of the fence, not a reservation
        // of external file state. Recheck once more immediately before replace.
        if policy_document(path)?.0 != self.expected { return Err(policy_error()); }
        if let Some(stage) = self.staged {
            if self.expected.is_some() { stage.persist(path).map_err(|e|e.error)?; }
            else { stage.persist_noclobber(path).map_err(|e|e.error)?; }
            #[cfg(unix)]
            std::fs::File::open(path.parent().ok_or_else(policy_error)?)?.sync_all()?;
        }
        let (bytes, typed) = policy_document(path)?;
        if bytes != self.result || typed != self.store { return Err(policy_error()); }
        Ok((bytes, typed))
    }
}


// One live disk job process-wide, including after a timed-out or hidden visit.
// A stuck syscall cannot accumulate detached workers across reopen/retry.
mod property_io {
    use super::*;
    use std::cell::RefCell;
    use std::sync::{Arc, atomic::{AtomicBool, AtomicU8, Ordering}, mpsc};
    use std::time::{Duration, Instant};

    const LIMIT: Duration = Duration::from_secs(8);
    const HOLD: u8 = 0;
    const OPEN: u8 = 1;
    const CLAIMED: u8 = 2;
    const RETIRED: u8 = 3;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(in crate::bigpicture) struct Scope { pub(in crate::bigpicture) visit: egui::Id,
        pub(in crate::bigpicture) app: model::AppId, pub(in crate::bigpicture) revision: u64 }

    struct Lease { state: AtomicU8, until: Instant }
    impl Lease {
        fn new(until: Instant) -> Self { Self { state: AtomicU8::new(HOLD), until } }
        fn hold(&self) { let _ = self.state.compare_exchange(OPEN, HOLD, Ordering::AcqRel, Ordering::Acquire); }
        fn allow(&self) { let _ = self.state.compare_exchange(HOLD, OPEN, Ordering::AcqRel, Ordering::Acquire); }
        fn claim(&self, now: Instant) -> bool {
            now < self.until && self.state.compare_exchange(OPEN, CLAIMED, Ordering::AcqRel, Ordering::Acquire).is_ok()
        }
        fn retire(&self) { self.state.store(RETIRED, Ordering::Release); }
    }

    static BUSY: AtomicBool = AtomicBool::new(false);
    struct Worker;
    impl Worker {
        fn acquire() -> Option<Self> {
            BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| Self)
        }
    }
    impl Drop for Worker { fn drop(&mut self) { BUSY.store(false, Ordering::Release); } }

    #[derive(Clone)]
    enum Job { Load, Save(Arc<PolicyRead>, VirtualReviewChoice) }
    enum Reply { Prepared, Complete(std::io::Result<Arc<PolicyRead>>) }
    struct Pending {
        lease: Arc<Lease>, replies: mpsc::Receiver<Reply>, authorize: mpsc::SyncSender<()>,
        saving: bool, prepared: bool, released: bool,
    }
    impl Drop for Pending { fn drop(&mut self) { self.lease.retire(); } }
    enum Phase { Waiting(Job, Instant), Running(Pending), Ready(Arc<PolicyRead>), Failed(bool) }
    struct Active {
        scope: Scope, viewport: egui::ViewportId, frame: u64, pass: u64,
        accept_retained: bool, phase: Phase,
    }
    thread_local! { static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) }; }

    // Harness substitutes channels, not the UI decisions or the mailbox reducer.
    // The only entrance is a context populated by this isolated test.
    #[cfg(test)]
    #[derive(Clone, Default)]
    pub(in crate::bigpicture) struct SyntheticPolicy(Arc<Mutex<SyntheticState>>);
    #[cfg(test)]
    #[derive(Default)]
    struct SyntheticState {
        device: u32,
        saves: usize,
        reads: usize,
        pending: Option<(Scope, Job, mpsc::SyncSender<Reply>)>,
        store: GameVirtualControllerStore,
    }
    #[cfg(test)]
    impl SyntheticPolicy {
        fn key() -> egui::Id { egui::Id::new("w53-synthetic-policy-mailbox") }
        pub(in crate::bigpicture) fn install(ctx: &egui::Context) -> Self {
            let instance = Self::default();
            ctx.data_mut(|data| data.insert_temp(Self::key(), instance.clone()));
            instance
        }
        pub(in crate::bigpicture) fn current(ctx: &egui::Context) -> Option<Self> {
            ctx.data(|data| data.get_temp(Self::key()))
        }
        pub(in crate::bigpicture) fn device(&self) -> u32 { self.0.lock().unwrap().device }
        pub(in crate::bigpicture) fn replace_device(&self) {
            self.0.lock().unwrap().device += 1;
        }
        pub(in crate::bigpicture) fn pref_for_test(&self, app: model::AppId) -> VirtualControllerPref {
            self.0.lock().unwrap().store.get(app)
        }
        pub(in crate::bigpicture) fn set_global_face_for_test(&self, value: FaceButtonLayout) {
            self.0.lock().unwrap().store.global_face_layout = value;
        }
        pub(in crate::bigpicture) fn counts(&self) -> (usize, usize) {
            let state = self.0.lock().unwrap();
            (state.saves, state.reads)
        }
        pub(in crate::bigpicture) fn reply(&self, success: bool) -> bool {
            let mut state = self.0.lock().unwrap();
            let Some((scope, job, sender)) = state.pending.take() else { return false; };
            let result = if success {
                let mut store = state.store.clone();
                if let Job::Save(_, choice) = job {
                    match choice {
                        VirtualReviewChoice::Target(value) => store.set_target_override(scope.app, value),
                        VirtualReviewChoice::Face(value) => store.set_face_layout(scope.app, value),
                        VirtualReviewChoice::InheritFace => store.clear_face_layout(scope.app),
                    };
                }
                let read = Self::read(&store, scope.app);
                if sender.try_send(Reply::Complete(Ok(read))).is_err() { return false; }
                state.store = store;
                true
            } else {
                sender.try_send(Reply::Complete(Err(policy_error()))).is_ok()
            };
            result
        }
        fn read(store: &GameVirtualControllerStore, app: model::AppId) -> Arc<PolicyRead> {
            Arc::new(PolicyRead { generation: policy_generation(), bytes: None,
                review: VirtualReviewSnapshot::new(store, app),
                default_target: Some(EmulatedDevice::DeckUhid), device: Default::default() })
        }
        fn start(&self, scope: Scope, job: Job, until: Instant) -> Phase {
            let mut state = self.0.lock().unwrap();
            let saving = matches!(job, Job::Save(..));
            if saving { state.saves += 1; } else { state.reads += 1; }
            let (send, replies) = mpsc::sync_channel(2);
            let (authorize, _gate) = mpsc::sync_channel(1);
            state.pending = Some((scope, job, send));
            Phase::Running(Pending { lease: Arc::new(Lease::new(until)),
                replies, authorize, saving, prepared: false, released: false })
        }
    }

    fn work(scope: Scope, job: Job, lease: &Lease, send: &mpsc::SyncSender<Reply>,
        authorize: &mpsc::Receiver<()>, ctx: &egui::Context) -> std::io::Result<Arc<PolicyRead>> {
        let path = virtual_targets_path();
        if Instant::now() >= lease.until || lease.state.load(Ordering::Acquire) == RETIRED { return Err(policy_error()); }
        let result = if let Job::Save(before, choice) = job {
            let staged = prepare_policy_at(&path, scope.app, &before, choice)?;
            send.send(Reply::Prepared).map_err(|_| policy_error())?;
            ctx.request_repaint();
            // No I/O mutex while staging, waiting for the retained UI pass, or
            // rendering. Drop of the last sender wakes a worker on navigation.
            authorize.recv_timeout(lease.until.saturating_duration_since(Instant::now())).map_err(|_| policy_error())?;
            let _serial = policy_writers().try_lock().map_err(|_| policy_error())?;
            let same_device = client::device_emulation::effective_policy(scope.app) == before.device;
            let same_default = before.review.global_target.is_some() || read_system_default_target() == before.default_target;
            let (bytes, store) = staged.publish(&path, || same_default && same_device && client::preferences_revision() == scope.revision
                && lease.claim(Instant::now()))?;
            // Durable, byte-exact readback succeeded. Publish the actual shared
            // value for legacy readers, separately from this visit's UI receipt.
            let review = VirtualReviewSnapshot::new(&store, scope.app);
            let generation = publish_virtual_cache(store);
            PolicyRead { generation, bytes, review, default_target: before.default_target, device: before.device.clone() }
        } else { read_policy(&path, scope.app)? };
        if client::preferences_revision() != scope.revision { return Err(policy_error()); }
        Ok(Arc::new(result))
    }

    impl Active {
        fn enqueue(&mut self, expected: Option<&Arc<PolicyRead>>, choice: Option<VirtualReviewChoice>) -> bool {
            let job = match (&self.phase, expected, choice) {
                (Phase::Ready(live), Some(expected), Some(choice)) if Arc::ptr_eq(live, expected) && live.generation == policy_generation() => Job::Save(live.clone(), choice),
                (Phase::Failed(_), None, None) => Job::Load,
                _ => return false,
            };
            self.phase = Active::waiting(job);
            true
        }
        fn waiting(job: Job) -> Phase { Phase::Waiting(job, Instant::now() + LIMIT) }
        fn poll(&mut self, ctx: &egui::Context) {
            let now = Instant::now();
            match &mut self.phase {
                Phase::Waiting(job, deadline) => {
                    if now >= *deadline { self.phase = Phase::Failed(matches!(job,Job::Save(..))); return; }
                    #[cfg(test)]
                    if let Some(test) = SyntheticPolicy::current(ctx) {
                        self.phase = test.start(self.scope, job.clone(), *deadline);
                        ctx.request_repaint();
                        return;
                    }
                    let Some(worker) = Worker::acquire() else {
                        ctx.request_repaint_after(Duration::from_millis(120)); return;
                    };
                    let until = *deadline;
                    let scope = self.scope;
                    let job = job.clone();
                    let saving = matches!(job, Job::Save(..));
                    let lease = Arc::new(Lease::new(until));
                    let check = lease.clone();
                    let (send, replies) = mpsc::sync_channel(2);
                    let (authorize, gate) = mpsc::sync_channel(1);
                    let wake = ctx.clone();
                    let spawned = std::thread::Builder::new().name("bp-controller-review".into()).spawn(move || {
                        let outcome = work(scope, job, &check, &send, &gate, &wake);
                        let _ = send.try_send(Reply::Complete(outcome));
                        drop(worker);
                        wake.request_repaint();
                    });
                    self.phase = if spawned.is_ok() { Phase::Running(Pending { lease,
                        replies, authorize, saving, prepared: false, released: false }) } else { Phase::Failed(saving) };
                    ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
                }
                Phase::Running(pending) => {
                    if now >= pending.lease.until { self.phase = Phase::Failed(pending.saving); return; }
                    match pending.replies.try_recv() {
                        Ok(Reply::Prepared) => pending.prepared = true,
                        Ok(Reply::Complete(Ok(data))) if Instant::now() < pending.lease.until => {
                            self.phase = Phase::Ready(data); return;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                        _ => { self.phase = Phase::Failed(pending.saving); return; }
                    }
                    ctx.request_repaint_after(pending.lease.until.saturating_duration_since(Instant::now()));
                }
                _ => {}
            }
        }
    }

    fn hook(ctx: &egui::Context) {
        let key = egui::Id::new("w52-virtual-policy-pass-hooks");
        if ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(key),true)) { return; }
        ctx.on_begin_pass("w52-virtual-policy-hold", Arc::new(|ui| ACTIVE.with(|slot| {
            if let Some(v) = slot.borrow().as_ref().filter(|v| v.viewport == ui.ctx().viewport_id())
                && let Phase::Running(pending) = &v.phase { pending.lease.hold(); }
        })));
        ctx.on_end_pass("w52-virtual-policy-retire", Arc::new(|ui| ACTIVE.with(|slot| {
            let ctx = ui.ctx();
            if ctx.will_discard() { return; }
            let mut slot = slot.borrow_mut();
            let Some(v) = slot.as_mut().filter(|v| v.viewport == ctx.viewport_id()) else { return; };
            if v.frame != ctx.cumulative_frame_nr() || v.pass != ctx.cumulative_pass_nr() {
                slot.take(); return;
            }
            if let Phase::Running(pending) = &mut v.phase
                && pending.prepared && v.accept_retained && Instant::now() < pending.lease.until {
                pending.lease.allow();
                if !pending.released { pending.released = pending.authorize.try_send(()).is_ok(); }
            }
        })));
    }

    #[derive(Default)]
    pub(in crate::bigpicture) struct View {
        pub(in crate::bigpicture) read: Option<Arc<PolicyRead>>,
        pub(in crate::bigpicture) failed: bool,
        pub(in crate::bigpicture) save_failed: bool,
        pub(in crate::bigpicture) saving: bool,
    }
    pub(in crate::bigpicture) fn view(ctx: &egui::Context, scope: Option<Scope>, accept: bool) -> View {
        hook(ctx);
        ACTIVE.with(|cell| {
            let mut cell = cell.borrow_mut();
            let Some(scope) = scope else { cell.take(); return View::default(); };
            let viewport = ctx.viewport_id();
            if !cell.as_ref().is_some_and(|v| v.scope == scope && v.viewport == viewport) {
                *cell = Some(Active { scope, viewport, frame:0, pass:0, accept_retained:false,
                    phase: Active::waiting(Job::Load) });
            }
            let v = cell.as_mut().expect("new or existing visit");
            v.frame = ctx.cumulative_frame_nr(); v.pass = ctx.cumulative_pass_nr(); v.accept_retained = accept;
            v.poll(ctx);
            if matches!(&v.phase, Phase::Ready(data) if data.generation != policy_generation()) {
                // A real in-process edit invalidates the display without a
                // per-frame file check or a periodic job.
                v.phase = Active::waiting(Job::Load);
                ctx.request_repaint();
            }
            View { read: if let Phase::Ready(data) = &v.phase { Some(data.clone()) } else { None },
                failed: matches!(v.phase, Phase::Failed(_)), save_failed: matches!(v.phase, Phase::Failed(true)),
                saving: matches!(&v.phase, Phase::Running(p) if p.saving) || matches!(v.phase, Phase::Waiting(Job::Save(..),_)) }
        })
    }

    // Called only on a fresh, guarded target/face row activation. A retry
    // reloads; it never replays a previous write. Same-frame double taps lose
    // the Ready receipt immediately on the first accepted decision.
    pub(in crate::bigpicture) fn decide(ctx: &egui::Context, scope: Scope,
        expected: Option<&Arc<PolicyRead>>, choice: Option<VirtualReviewChoice>) -> bool {
        ACTIVE.with(|cell| {
            let mut cell = cell.borrow_mut();
            let Some(v) = cell.as_mut().filter(|v| v.scope == scope && v.viewport == ctx.viewport_id()
                && v.accept_retained && v.frame == ctx.cumulative_frame_nr() && v.pass == ctx.cumulative_pass_nr()
                && !ctx.will_discard() && client::preferences_revision() == scope.revision) else { return false; };
            if !v.enqueue(expected, choice) { return false; }
            ctx.request_repaint();
            true
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn m56t_failed_reset_does_not_replay_and_fresh_retry_inherits_current_value() {
            use FaceButtonLayout::{NintendoABXY, XboxABXY};
            let ctx = egui::Context::default();
            let mailbox = SyntheticPolicy::install(&ctx);
            let a = Scope { visit: egui::Id::unique("fixture-game-copy"), app: 42,
                revision: client::preferences_revision() };
            // A reused presentation ID does not make two different apps equivalent.
            let b = Scope { app: 77, ..a };
            {
                let mut state = mailbox.0.lock().unwrap();
                state.store.global_face_layout = NintendoABXY;
                assert!(state.store.set_face_layout(a.app, NintendoABXY));
                assert!(state.store.set_face_layout(b.app, NintendoABXY));
            }
            let paint = |scope, decide_now, read: Option<&Arc<PolicyRead>>, choice| {
                let mut next = None;
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let current = view(ui.ctx(), Some(scope), true);
                    let accepted = decide_now && decide(ui.ctx(), scope, read, choice);
                    next = Some((current, accepted));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                next.unwrap()
            };
            let reset = Some(VirtualReviewChoice::InheritFace);
            assert!(paint(a, false, None, None).0.read.is_none());
            assert!(mailbox.reply(true));
            let old = paint(a, false, None, None).0.read.unwrap();
            assert_eq!(old.review.pref.face_layout, Some(NintendoABXY));
            assert!(paint(a, true, Some(&old), reset).1);
            assert!(paint(a, false, None, None).0.saving);
            assert!(mailbox.reply(false));
            let (failed, retry) = paint(a, true, None, None);
            assert!(failed.failed && failed.save_failed && failed.read.is_none() && retry);
            assert_eq!(mailbox.pref_for_test(a.app).face_layout, Some(NintendoABXY));
            assert!(!paint(a, true, Some(&old), reset).1, "old receipt must not authorize retry");
            let late = mailbox.0.lock().unwrap().pending.as_ref().unwrap().2.clone();
            assert!(paint(b, false, None, None).0.read.is_none());
            assert!(late.try_send(Reply::Complete(Err(policy_error()))).is_err());
            assert!(mailbox.reply(true));
            let sibling = paint(b, false, None, None).0.read.unwrap();
            assert_eq!(sibling.review.app_id, b.app);
            assert_eq!(sibling.review.pref.face_layout, Some(NintendoABXY));
            assert_eq!(mailbox.counts().0, 1, "Retry and navigation never replay the write");

            mailbox.set_global_face_for_test(XboxABXY);
            assert!(paint(a, false, None, None).0.read.is_none());
            assert!(mailbox.reply(true));
            let fresh = paint(a, false, None, None).0.read.unwrap();
            assert_eq!(fresh.review.global_face_layout, XboxABXY);
            assert_eq!(fresh.review.face_layout(), NintendoABXY);
            assert_eq!(fresh.review.pref.face_layout, Some(NintendoABXY));
            assert!(paint(a, true, Some(&fresh), reset).1);
            assert!(paint(a, false, None, None).0.saving);
            assert!(mailbox.reply(true));
            let cleared = paint(a, false, None, None).0.read.unwrap();
            assert_eq!(cleared.review.pref.face_layout, None);
            assert_eq!(cleared.review.face_layout(), XboxABXY);
            assert_eq!(mailbox.pref_for_test(b.app).face_layout, Some(NintendoABXY));
            assert_eq!(mailbox.counts(), (2, 4));
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = view(ui.ctx(), None, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }

        #[test]
        fn slow_failure_wrong_visit_and_double_press_do_not_reissue_or_accept_an_old_reply() {
            let now = Instant::now();
            let ctx = egui::Context::default();
            let scope=Scope{visit:egui::Id::new(("account-a","/copy-a",7u64)),app:42,revision:1};
            let fresh=Arc::new(PolicyRead { generation:policy_generation(), bytes: None, review:VirtualReviewSnapshot::new(&Default::default(),42),
                default_target: Some(EmulatedDevice::DeckUhid), device: Default::default() });
            let other=Arc::new((*fresh).clone());
            let (events, replies)=mpsc::sync_channel(2);
            let (authorize,_gate)=mpsc::sync_channel(1);
            let mut v=Active {scope,viewport:egui::ViewportId::ROOT,frame:4,pass:4,accept_retained:true,
                phase:Phase::Running(Pending{lease:Arc::new(Lease::new(now+LIMIT)),replies,authorize,
                    saving:false,prepared:false,released:false})};
            // No worker or real I/O in this fixture. Polling an empty channel
            // keeps the same in-flight job; it never creates a second load.
            v.poll(&ctx); v.poll(&ctx);
            assert!(matches!(v.phase,Phase::Running(_)));
            assert!(events.send(Reply::Complete(Ok(fresh.clone()))).is_ok()); v.poll(&ctx);
            assert!(matches!(&v.phase,Phase::Ready(data) if Arc::ptr_eq(data,&fresh)));
            let choice=Some(VirtualReviewChoice::Target(Some(EmulatedDevice::DualSense)));
            assert!(!v.enqueue(Some(&other),choice), "same visible values, different receipt");
            assert!(v.enqueue(Some(&fresh),choice)); assert!(!v.enqueue(Some(&fresh),choice));
            assert!(!v.enqueue(None,None), "cannot replay pending save as retry");
            let expired=Arc::new(Lease::new(now)); expired.allow();
            let (events,replies)=mpsc::sync_channel(2); let (authorize,_)=mpsc::sync_channel(1);
            v.phase=Phase::Running(Pending{lease:expired.clone(),replies,authorize,saving:true,prepared:false,released:false});
            assert!(events.send(Reply::Complete(Ok(fresh.clone()))).is_ok());
            v.poll(&ctx); assert!(matches!(v.phase,Phase::Failed(true))); assert!(!expired.claim(now));
            assert!(v.enqueue(None,None)); assert!(matches!(v.phase, Phase::Waiting(Job::Load,_)));
            let (events,replies)=mpsc::sync_channel(2); let (authorize,_)=mpsc::sync_channel(1);
            v.phase=Phase::Running(Pending{lease:Arc::new(Lease::new(now+LIMIT)),replies,authorize,saving:false,prepared:false,released:false});
            assert!(events.send(Reply::Complete(Err(policy_error()))).is_ok()); v.poll(&ctx); assert!(matches!(v.phase,Phase::Failed(false)));
            // Session replacement / exit drops both the channel and its live permit.
            let departing=Arc::new(Lease::new(now+LIMIT)); departing.allow();
            let (events,replies)=mpsc::sync_channel(2); let (authorize,_)=mpsc::sync_channel(1);
            v.phase=Phase::Running(Pending{lease:departing.clone(),replies,authorize,saving:true,prepared:false,released:false});
            let different=Scope{visit:egui::Id::new(("account-b","/copy-b",8u64)),..scope};
            assert!(different != scope); drop(v);
            assert!(events.send(Reply::Complete(Ok(fresh))).is_err()); assert!(!departing.claim(now));
        }

        #[test]
        fn m49b_prepared_save_retires_on_unpainted_frame_and_reloads_current_inheritance() {
            use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
            let ctx = egui::Context::default();
            let mailbox = SyntheticPolicy::install(&ctx);
            let game = 42;
            let sibling = 77;
            let scope = Scope { visit: egui::Id::new(("game-properties", game)), app: game, revision: 1 };
            {
                let mut fixture = mailbox.0.lock().unwrap();
                fixture.store.global_target = Some(Xbox360);
                assert!(fixture.store.set_target(sibling, DualSense));
            }

            let paint = |check: &mut dyn FnMut(View)| {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    check(view(ui.ctx(), Some(scope), true));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
            };
            let enqueue = |read: &Arc<PolicyRead>, target| {
                ACTIVE.with(|slot| slot.borrow_mut().as_mut().unwrap()
                    .enqueue(Some(read), Some(VirtualReviewChoice::Target(target))))
            };
            paint(&mut |v| assert!(v.read.is_none() && !v.saving));
            assert!(mailbox.reply(true));
            let mut old_read = None;
            paint(&mut |v| {
                let read = v.read.unwrap();
                assert_eq!(read.review.pref.target, None);
                assert_eq!(read.review.global_target, Some(Xbox360));
                assert!(enqueue(&read, Some(DeckUhid)));
                old_read = Some(read);
            });
            paint(&mut |v| assert!(v.saving));
            let old_permit = ACTIVE.with(|slot| {
                let slot = slot.borrow();
                let Phase::Running(job) = &slot.as_ref().unwrap().phase else {
                    panic!("expected first save to be running");
                };
                Arc::clone(&job.lease)
            });
            {
                let fixture = mailbox.0.lock().unwrap();
                assert!(fixture.pending.as_ref().unwrap().2.try_send(Reply::Prepared).is_ok());
            }
            paint(&mut |v| assert!(v.saving));
            assert_eq!(old_permit.state.load(Ordering::Acquire), OPEN,
                "test must actually exercise a prepared save on a retained pass");

            // Back, a cover or a device-bound panel being dropped can leave a
            // pass without a Properties call at all, not even view(None).
            let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(!old_permit.claim(Instant::now()));
            assert!(!mailbox.reply(true), "a late success must not mutate the old storage");
            assert!(ACTIVE.with(|slot| slot.borrow().is_none()));
            assert_eq!(mailbox.pref_for_test(game).target, None);
            assert_eq!(mailbox.pref_for_test(sibling).target, Some(DualSense));

            mailbox.0.lock().unwrap().store.global_target = Some(XboxSeries);
            paint(&mut |v| assert!(v.read.is_none() && !v.saving));
            assert_eq!(mailbox.counts(), (1, 2), "reopen reads, never resubmits the old write");
            assert!(mailbox.reply(true));
            paint(&mut |v| {
                let read = v.read.unwrap();
                assert_eq!(read.review.pref.target, None);
                assert_eq!(read.review.global_target, Some(XboxSeries));
                assert!(!enqueue(old_read.as_ref().unwrap(), Some(DeckUhid)));
                assert!(enqueue(&read, Some(Xbox360)));
            });
            paint(&mut |v| assert!(v.saving));
            assert!(mailbox.reply(true));
            paint(&mut |v| {
                let read = v.read.unwrap();
                assert_eq!(read.review.pref.target, Some(Xbox360));
                assert_eq!(read.review.global_target, Some(XboxSeries));
            });
            assert_eq!(mailbox.counts(), (2, 2));
            assert_eq!(mailbox.pref_for_test(sibling).target, Some(DualSense));
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = view(ui.ctx(), None, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }

        #[test]
        fn m49x_switch_and_hotplug_retire_a_prepared_override_before_a_fresh_reset() {
            use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
            let ctx = egui::Context::default();
            let mailbox = SyntheticPolicy::install(&ctx);
            let (a, b) = (42, 77);
            let a_old = Scope {
                visit: egui::Id::new(("fixture-copy", "old-device")),
                app: a,
                revision: client::preferences_revision(),
            };
            // Downstream app fence must work even if a parent reuses a view key.
            let b_scope = Scope { app: b, ..a_old };
            let a_new = Scope {
                visit: a_old.visit.with("replacement-device"),
                ..a_old
            };
            {
                let mut state = mailbox.0.lock().unwrap();
                state.store.global_target = Some(Xbox360);
                assert!(state.store.set_target(a, DualSense));
                assert!(state.store.set_target(b, DeckUhid));
            }
            let frame = |scope, expected: Option<&Arc<PolicyRead>>, choice| {
                let mut observation = None;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let view = view(ui.ctx(), scope, true);
                    let accepted = match (scope, choice) {
                        (Some(scope), Some(choice)) => decide(ui.ctx(), scope, expected, Some(choice)),
                        _ => false,
                    };
                    observation = Some((view, accepted));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                observation.unwrap()
            };
            let prepare_reset = |scope, read: &Arc<PolicyRead>| {
                assert!(frame(Some(scope), Some(read), Some(VirtualReviewChoice::Target(None))).1);
                assert!(frame(Some(scope), None, None).0.saving);
                let (lease, delivery) = ACTIVE.with(|slot| {
                    let slot = slot.borrow();
                    let Phase::Running(pending) = &slot.as_ref().unwrap().phase else {
                        panic!("reset should be staged");
                    };
                    let state = mailbox.0.lock().unwrap();
                    (pending.lease.clone(), state.pending.as_ref().unwrap().2.clone())
                });
                assert!(delivery.try_send(Reply::Prepared).is_ok());
                assert!(frame(Some(scope), None, None).0.saving);
                assert_eq!(lease.state.load(Ordering::Acquire), OPEN);
                (lease, delivery)
            };

            assert!(frame(Some(a_old), None, None).0.read.is_none());
            assert!(mailbox.reply(true));
            let original = frame(Some(a_old), None, None).0.read.unwrap();
            assert_eq!(original.review.pref.target, Some(DualSense));
            let (old, old_delivery) = prepare_reset(a_old, &original);

            assert!(frame(Some(b_scope), None, None).0.read.is_none());
            assert!(!old.claim(Instant::now()), "app switch kept the old prepared permission");
            assert!(old_delivery.try_send(Reply::Complete(Ok(original.clone()))).is_err());
            assert!(mailbox.reply(true));
            let other = frame(Some(b_scope), None, None).0.read.unwrap();
            assert_eq!((other.review.app_id, other.review.pref.target), (b, Some(DeckUhid)));
            assert!(!frame(Some(b_scope), Some(&original), Some(VirtualReviewChoice::Target(None))).1);

            assert!(frame(Some(a_old), None, None).0.read.is_none());
            assert!(mailbox.reply(true));
            let reopened = frame(Some(a_old), None, None).0.read.unwrap();
            assert_eq!(reopened.review.pref.target, Some(DualSense));
            let (hotplug, hotplug_delivery) = prepare_reset(a_old, &reopened);
            mailbox.replace_device();
            mailbox.0.lock().unwrap().store.global_target = Some(XboxSeries);
            assert!(frame(Some(a_new), None, None).0.read.is_none());
            assert!(!hotplug.claim(Instant::now()), "device replacement kept the old prepared permission");
            assert!(hotplug_delivery.try_send(Reply::Complete(Ok(reopened.clone()))).is_err());
            assert!(mailbox.reply(true));

            let fresh = frame(Some(a_new), None, None).0.read.unwrap();
            assert_eq!(fresh.review.global_target, Some(XboxSeries));
            assert_eq!(fresh.review.pref.target, Some(DualSense), "cancel must not persist");
            assert!(!frame(Some(a_new), Some(&reopened), Some(VirtualReviewChoice::Target(None))).1);
            let (_permit, _delivery) = prepare_reset(a_new, &fresh);
            assert!(mailbox.reply(true));
            let saved = frame(Some(a_new), None, None).0.read.unwrap();
            assert_eq!(saved.review.pref.target, None);
            assert_eq!(mailbox.0.lock().unwrap().store.resolved_target(a, DeckUhid), XboxSeries);
            assert_eq!(mailbox.pref_for_test(b).target, Some(DeckUhid));
            assert_eq!(mailbox.counts(), (3, 4), "reopening must never replay a reset");
            let _ = frame(None, None, None);
        }
        #[test]
        fn late_abandoned_and_double_claims_never_consume_a_save() {
            let now=Instant::now();
            let token=Lease::new(now+LIMIT);
            assert!(!token.claim(now));
            token.allow(); token.hold(); assert!(!token.claim(now));
            token.allow(); token.retire(); token.allow(); assert!(!token.claim(now));
            let fresh=Lease::new(now+LIMIT); fresh.allow();
            assert!(fresh.claim(now)); assert!(!fresh.claim(now));
            let late=Lease::new(now+LIMIT); late.allow(); assert!(!late.claim(now+LIMIT));
        }
    }
}
pub(in crate::bigpicture) use property_io::{Scope as PolicyScope, view as property_policy_view,
    decide as decide_property_policy};

#[cfg(test)]
pub(in crate::bigpicture) use property_io::SyntheticPolicy;

fn virtual_store() -> &'static Mutex<GameVirtualControllerStore> {
    static STORE: OnceLock<Mutex<GameVirtualControllerStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(load_virtual_store_from_path(&virtual_targets_path())))
}

static CACHE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn policy_generation() -> u64 { CACHE_GENERATION.load(std::sync::atomic::Ordering::Acquire) }

fn publish_virtual_cache(next: GameVirtualControllerStore) -> u64 {
    let mut old = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    if *old != next {
        *old = next;
        CACHE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel).wrapping_add(1)
    } else { policy_generation() }
}

// Production callers serialize writers, then publish after disk readback;
// the render-visible cache mutex is never held across deferred filesystem I/O.
fn commit_virtual_change_at<R>(
    path: &Path,
    live: &mut GameVirtualControllerStore,
    change: impl FnOnce(&mut GameVirtualControllerStore) -> R,
) -> std::io::Result<R> {
    let (bytes, current) = policy_document(path)?;
    if current != *live {
        return Err(std::io::Error::other("virtual controller preferences changed"));
    }
    commit_virtual_change_from(path, live, bytes, change)
}

// The exact raw revision is captured before the decision/mutation, and the
// same original is carried through staging, final compare and durable reread.
// This also checks unchanged/no-op choices before reporting success.
fn commit_virtual_change_from<R>(path: &Path, live: &mut GameVirtualControllerStore,
    bytes: Option<std::sync::Arc<[u8]>>, change: impl FnOnce(&mut GameVirtualControllerStore) -> R)
    -> std::io::Result<R> {
    let mut next = live.clone();
    let result = change(&mut next);
    let staged = stage_policy_change(path, bytes, live, next)?;
    let (_, verified) = staged.publish(path, || true)?;
    *live = verified;
    Ok(result)
}

fn commit_virtual_change<R>(change: impl FnOnce(&mut GameVirtualControllerStore) -> R) -> std::io::Result<R> {
    let _serial = policy_writers().try_lock().map_err(|_| policy_error())?;
    let mut live = virtual_store().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let result = commit_virtual_change_at(&virtual_targets_path(), &mut live, change)?;
    publish_virtual_cache(live);
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewRawRevision {
    Missing,
    Present([u8; 32]),
}
impl ReviewRawRevision {
    fn from_bytes(bytes: Option<&[u8]>) -> Self {
        use sha2::{Digest, Sha256};
        match bytes {
            Some(raw) => Self::Present(Sha256::digest(raw).into()),
            None => Self::Missing,
        }
    }
}

/// Review snapshot preserves the original explicit/inherited preference, not
/// just its effective label. Changing either field or inherited global value
/// while the chooser is open invalidates the old review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bigpicture) struct VirtualReviewSnapshot {
    app_id: model::AppId,
    pub(in crate::bigpicture) pref: VirtualControllerPref,
    global_target: Option<EmulatedDevice>,
    global_face_layout: FaceButtonLayout,
    // Only the legacy explicit review uses this Copy raw revision. Staged
    // Properties owns exact bytes independently in PolicyRead.
    raw_revision: Option<ReviewRawRevision>,
}
impl VirtualReviewSnapshot {
    fn new(store: &GameVirtualControllerStore, app_id: model::AppId) -> Self {
        Self { app_id, pref: store.get(app_id), global_target: store.global_target,
            global_face_layout: store.global_face_layout, raw_revision: None }
    }
    fn for_document(store: &GameVirtualControllerStore, app_id: model::AppId, bytes: Option<&[u8]>) -> Self {
        Self { raw_revision: Some(ReviewRawRevision::from_bytes(bytes)), ..Self::new(store, app_id) }
    }
    pub(in crate::bigpicture) fn face_layout(self) -> FaceButtonLayout {
        resolve_face_layout(self.pref.face_layout, self.global_face_layout)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bigpicture) enum VirtualReviewChoice {
    Target(Option<EmulatedDevice>),
    Face(FaceButtonLayout),
    InheritFace,
}

fn open_virtual_review_at(path: &Path, live: &mut GameVirtualControllerStore, app_id: model::AppId)
    -> std::io::Result<VirtualReviewSnapshot> {
    if app_id == 0 { return Err(std::io::Error::other("invalid game")); }
    // A fresh visit sees actual disk state; no writes on open/cancel.
    let (bytes, current) = policy_document(path)?;
    let snapshot = VirtualReviewSnapshot::for_document(&current, app_id, bytes.as_deref());
    *live = current;
    Ok(snapshot)
}

pub(in crate::bigpicture) fn virtual_review_snapshot(app_id: model::AppId) -> Option<VirtualReviewSnapshot> {
    let Ok(_serial) = policy_writers().try_lock() else { return game_save_receipt(app_id, Err(policy_error())); };
    let mut live = GameVirtualControllerStore::default();
    match open_virtual_review_at(&virtual_targets_path(), &mut live, app_id) {
        Ok(snapshot) => {
            publish_virtual_cache(live);
            Some(snapshot)
        }, // Opening is not a successful save receipt.
        Err(error) => game_save_receipt(app_id, Err(error)),
    }
}

fn commit_virtual_review_at(path: &Path, live: &mut GameVirtualControllerStore, app_id: model::AppId,
    expected: VirtualReviewSnapshot, choice: VirtualReviewChoice) -> std::io::Result<()> {
    let displayed = VirtualReviewSnapshot { raw_revision: expected.raw_revision, ..VirtualReviewSnapshot::new(live, app_id) };
    if app_id == 0 || expected.raw_revision.is_none() || expected != displayed {
        return Err(std::io::Error::other("stale virtual controller selection"));
    }
    let (bytes, current) = policy_document(path)?;
    if current != *live
        || expected != VirtualReviewSnapshot::for_document(&current, app_id, bytes.as_deref()) {
        return Err(std::io::Error::other("stale virtual controller selection"));
    }
    // Preserve the reviewed original across the whole commit, including a
    // change affecting only unknown fields. Do not take a fresh revision
    // after checking the review or publish memory before exact readback.
    commit_virtual_change_from(path, live, bytes, |next| {
        match choice {
            VirtualReviewChoice::Target(target) => next.set_target_override(app_id, target),
            VirtualReviewChoice::Face(face) => next.set_face_layout(app_id, face),
            VirtualReviewChoice::InheritFace => next.clear_face_layout(app_id),
        }
    }).map(|_| ())
}

pub(in crate::bigpicture) fn commit_virtual_review(app_id: model::AppId, expected: VirtualReviewSnapshot,
    choice: VirtualReviewChoice) -> bool {
    let Ok(_serial) = policy_writers().try_lock() else { return game_save_receipt::<()>(app_id, Err(policy_error())).is_some(); };
    let mut live = virtual_store().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let result = commit_virtual_review_at(&virtual_targets_path(), &mut live, app_id, expected, choice);
    if result.is_ok() { publish_virtual_cache(live); }
    game_save_receipt(app_id, result).is_some()
}

/// Strictly read-only default target read once from `/etc/armada/controller.conf`.
fn armada_default_target() -> EmulatedDevice {
    static DEFAULT_TARGET: OnceLock<EmulatedDevice> = OnceLock::new();
    *DEFAULT_TARGET.get_or_init(|| read_system_default_target().unwrap_or(EmulatedDevice::DeckUhid))
}

fn read_system_default_target() -> Option<EmulatedDevice> {
    crate::bigpicture::odin::controller_target::read_default_armada_controller_conf()
        .ok().and_then(|cfg| EmulatedDevice::from_target_id(cfg.controller_type.id_str()))
}

fn step_wrapped(len: usize, idx: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let step = delta.rem_euclid(len as isize) as usize;
    (idx + step) % len
}

fn cycle_optional_target(
    current: Option<EmulatedDevice>,
    delta: isize,
) -> Option<EmulatedDevice> {
    let options: [Option<EmulatedDevice>; 5] = [
        None,
        Some(EmulatedDevice::ARMADA_IP_TARGETS[0]),
        Some(EmulatedDevice::ARMADA_IP_TARGETS[1]),
        Some(EmulatedDevice::ARMADA_IP_TARGETS[2]),
        Some(EmulatedDevice::ARMADA_IP_TARGETS[3]),
    ];
    let idx = options.iter().position(|opt| *opt == current).unwrap_or(0);
    options[step_wrapped(options.len(), idx, delta)]
}

fn format_target_row_value(
    override_target: Option<EmulatedDevice>,
    global_target: EmulatedDevice,
) -> String {
    // Brand names and InputPlumber IDs stay canonical; the type label and the
    // inherited-value template both use the ordinary locale catalog.
    let label = |target: EmulatedDevice| {
        format!("{}: {} ({})", t!("Controller"), target.label(), target.inputplumber_target_id())
    };
    match override_target {
        Some(target) => label(target),
        None => t!(
            "Follow global ({target})",
            target = label(global_target)
        ),
    }
}

pub(in crate::bigpicture) fn effective_global_target() -> EmulatedDevice {
    let system_default = armada_default_target();
    virtual_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .effective_global_target(system_default)
}

pub(in crate::bigpicture) fn set_global_target(target: EmulatedDevice) -> std::io::Result<()> {
    commit_virtual_change(|store| store.global_target = Some(target))
}

pub(in crate::bigpicture) fn per_game_virtual_target_override(
    app_id: model::AppId,
) -> Option<EmulatedDevice> {
    virtual_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .per_game_target_override(app_id)
}

pub(in crate::bigpicture) fn virtual_target(app_id: model::AppId) -> EmulatedDevice {
    let system_default = armada_default_target();
    virtual_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .resolved_target(app_id, system_default)
}

// The properties selector has a deliberately narrow single-line value well.
// Keep its status short; the adjacent, independently wrapping description
// carries the precise resolved target, scope, capabilities and write failure.
fn format_target_property_readout(
    override_target: Option<EmulatedDevice>, global_target: Option<EmulatedDevice>, save_failed: bool,
) -> (&'static str, String) {
    let value = override_target.map(EmulatedDevice::label).unwrap_or_else(|| t!("Global settings"));
    let mut detail = if let Some(target) = override_target.or(global_target) {
        let configured = format_target_row_value(override_target, target);
        let mut lines = format!("{configured}\n{}", target_capability_summary(target));
        let hint = target_capability_hint(target);
        if !lines.contains(hint) {
            lines.push('\n');
            lines.push_str(hint);
        }
        lines
    } else {
        t!("Follow global ({target})", target = t!("Not verified"))
    };
    if save_failed {
        detail = format!("{}\n{detail}", t!("Could not save the controller setting. The previous mapping is still active."));
    }
    (value, detail)
}

fn face_property_scope(device_override: bool, game_face: Option<FaceButtonLayout>) -> &'static str {
    if device_override || game_face.is_some() { t!("Per-game override") } else { t!("Global settings") }
}

/// Use the ordinary properties description font and unrestricted wrapping.
/// The caller reserves the measured height (not a fixed single-line row).
pub(in crate::bigpicture) fn layout_target_property_detail(
    painter: &egui::Painter, detail: String, scale: f32, width: f32,
) -> std::sync::Arc<egui::Galley> {
    use crate::bigpicture::steam_skin::{SpPalette, SpTypography};
    let mut job = egui::text::LayoutJob::simple(
        detail, ui::widgets::font(SpTypography::FIELD_DESC * scale), SpPalette::GREYNEUTRAL_12, width,
    );
    job.wrap.break_anywhere = true;
    painter.layout_job(job)
}

pub(in crate::bigpicture) fn virtual_target_row_value(app_id: model::AppId) -> String {
    let system_default = armada_default_target();
    let guard = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    let override_target = guard.per_game_target_override(app_id);
    let global_target = guard.effective_global_target(system_default);
    drop(guard);
    let value = format!("{} · {}", format_target_row_value(override_target, global_target),
        target_capability_summary(override_target.unwrap_or(global_target)));
    if game_save_failed(app_id) {
        format!("{} · {value}", t!("Could not save the controller setting. The previous mapping is still active."))
    } else {
        value
    }
}

pub(in crate::bigpicture) fn cycle_virtual_target_with_global(
    app_id: model::AppId,
    delta: isize,
) -> Option<EmulatedDevice> {
    if app_id == 0 {
        return None;
    }
    game_save_receipt(app_id, commit_virtual_change(|store| store.cycle_target_override(app_id, delta)))
        .unwrap_or_else(|| per_game_virtual_target_override(app_id))
}

pub(in crate::bigpicture) fn virtual_face_layout(app_id: model::AppId) -> FaceButtonLayout {
    virtual_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .effective_face_layout(app_id)
}

pub(in crate::bigpicture) fn set_virtual_face_layout(
    app_id: model::AppId,
    layout: FaceButtonLayout,
) -> bool {
    app_id != 0 && game_save_receipt(
        app_id, commit_virtual_change(|store| store.set_face_layout(app_id, layout)),
    ).unwrap_or(false)
}

pub(in crate::bigpicture) fn global_face_layout() -> FaceButtonLayout {
    virtual_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .global_face_layout
}

pub(in crate::bigpicture) fn set_global_face_layout(layout: FaceButtonLayout) -> std::io::Result<()> {
    commit_virtual_change(|store| store.global_face_layout = layout)
}

pub(in crate::bigpicture) fn face_layout_label(layout: FaceButtonLayout) -> &'static str {
    match layout {
        FaceButtonLayout::XboxABXY => "Xbox (ABXY)",
        FaceButtonLayout::NintendoABXY => "Nintendo (BAYX)",
    }
}

// Match the launch policy's precedence without treating preset defaults as
// explicit: the saved face preference still outranks a non-Custom preset default.
// A Custom value is authoritative only when the effective environment emits an
// exact supported SDL convention. Unknown custom values retain the saved readout.
fn device_face_layout_override(
    policy: &client::device_emulation::DeviceEmulationPolicy,
) -> Option<FaceButtonLayout> {
    use client::device_emulation::{
        DeviceEmulationPreset, FaceButtonLayout::{Xbox, Nintendo}, ENV_SDL_BUTTON_LABELS,
    };
    match policy.face_layout {
        Some(Xbox) => Some(FaceButtonLayout::XboxABXY),
        Some(Nintendo) => Some(FaceButtonLayout::NintendoABXY),
        None if policy.preset == DeviceEmulationPreset::Custom => {
            match policy.base_env_overrides().get(ENV_SDL_BUTTON_LABELS).map(String::as_str) {
                Some("0") => Some(FaceButtonLayout::XboxABXY),
                Some("1") => Some(FaceButtonLayout::NintendoABXY),
                _ => None,
            }
        }
        None => None,
    }
}

pub(in crate::bigpicture) fn effective_game_face_label(app_id: model::AppId) -> &'static str {
    let policy = client::device_emulation::effective_policy(app_id);
    face_layout_label(device_face_layout_override(&policy).unwrap_or_else(|| virtual_face_layout(app_id)))
}


/// A preference describes an emulated interface, not an observed physical sensor.
pub(in crate::bigpicture) fn target_capability_hint(target: EmulatedDevice) -> &'static str {
    use crate::bigpicture::odin::controller_target::ArmadaControllerTarget;
    let Some(profile) = ArmadaControllerTarget::from_armada_id(target.inputplumber_target_id()) else {
        return t!("Unknown");
    };
    if !profile.supports_gyro() {
        return profile.gyro_warning(i18n::language()).unwrap_or(t!("No native gyro on this target"));
    }
    if profile == ArmadaControllerTarget::DeckUhid {
        t!("Deck uses hidraw motion; xb360 has no gyro")
    } else {
        t!("Native gyro supported")
    }
}

/// Shared by global and per-game selectors; protocol capability is never a hardware diagnosis.
pub(in crate::bigpicture) fn target_capability_summary(target: EmulatedDevice) -> String {
    use crate::bigpicture::odin::controller_target::ArmadaControllerTarget;
    let Some(profile) = ArmadaControllerTarget::from_armada_id(target.inputplumber_target_id()) else {
        return t!("Unknown").into();
    };
    let motion = if profile == ArmadaControllerTarget::Xb360 {
        t!("The xb360 target has no native gyro. This does not mean the handheld has no sensor.")
    } else if profile.supports_gyro() {
        t!("Native gyro supported")
    } else {
        t!("No native gyro on this target")
    };
    let rumble = if profile.supports_rumble_probe() {
        t!("Vibration probe requires a detected endpoint")
    } else {
        t!("Unsupported")
    };
    format!("{}: {} · {motion} · {rumble}", t!("Rear buttons"), profile.native_paddle_count())
}

pub(in crate::bigpicture) fn virtual_target_summary(app_id: model::AppId) -> String {
    format!("{} · {}", t!("Virtual controller target"), virtual_target_row_value(app_id))
}

fn source(binding: &BindingChoice) -> &'static str {
    match binding {
        BindingChoice::Auto => t!("Automatic (default)"),
        BindingChoice::LocalFile(_) => t!("Local layout file"),
        BindingChoice::Workshop(_) => t!("Workshop"),
        BindingChoice::Community(_) => t!("Community"),
        BindingChoice::Custom(_) => t!("Custom layout"),
        BindingChoice::Template(TemplateChoice::Installed(_)) => t!("Template"),
        BindingChoice::Template(TemplateChoice::BuiltIn(template)) => match template {
            BuiltInTemplate::Gamepad => t!("Gamepad"),
            BuiltInTemplate::Camera => t!("Gamepad + Gyro"),
            BuiltInTemplate::Keyboard => t!("WASD & Mouse"),
            BuiltInTemplate::Precision => t!("Precision Mouse"),
        },
    }
}

/// Effective Steam Input mode for a game, separating active Steam Input
/// translation from direct/native controller input and conflicting states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum InputModeState {
    SteamInputActive,
    DisabledForGame,
    ConflictAllFamiliesOff,
    AllFamiliesOff,
}

impl InputModeState {
    pub(in crate::bigpicture) fn resolve(mode: u8, families: &FamilyToggles) -> Self {
        if mode == 2 {
            Self::DisabledForGame
        } else if client::resolve_steam_input(mode, families).enabled {
            Self::SteamInputActive
        } else if mode == 1 {
            Self::ConflictAllFamiliesOff
        } else {
            Self::AllFamiliesOff
        }
    }

    pub(in crate::bigpicture) fn layout_inactive_note(self) -> Option<&'static str> {
        match self {
            Self::SteamInputActive => None,
            Self::DisabledForGame => Some(t!(
                "Steam Input is off for this game. Direct controller input is used instead of saved layouts."
            )),
            Self::ConflictAllFamiliesOff => Some(t!(
                "Steam Input is enabled for this game, but all controller types are off in Controller settings."
            )),
            Self::AllFamiliesOff => Some(t!(
                "All controller types are off in Controller settings. Saved layouts are inactive."
            )),
        }
    }
}

fn policy(mode: u8, families: &FamilyToggles) -> String {
    if mode == 2 {
        return t!("Steam Input is disabled for this game.").into();
    }
    if !client::resolve_steam_input(mode, families).enabled {
        return t!("All controller types are off in Controller settings.").into();
    }
    let types = [
        (families.xbox, "Xbox"),
        (families.playstation, "PlayStation"),
        (families.switch_pro, "Switch Pro"),
        (families.generic, t!("Generic")),
    ];
    let list = types.iter().filter_map(|&(on, name)| on.then_some(name)).collect::<Vec<_>>().join(" · ");
    t!("Allowed controller types · {types}", types = list)
}

fn describe(binding: &BindingChoice, mode: u8, families: &FamilyToggles) -> String {
    let label = source(binding);
    let saved = t!("Layout preference · {layout}", layout = label);
    let policy = policy(mode, families);
    // Do not infer game support from the saved layout.
    // This is a preference, not a receipt from the game.
    let gap = t!("In-game layout support depends on the game and launch method.");
    let mode_state = InputModeState::resolve(mode, families);
    let extra = match mode_state {
        InputModeState::ConflictAllFamiliesOff => mode_state.layout_inactive_note(),
        InputModeState::DisabledForGame | InputModeState::AllFamiliesOff
            if *binding != BindingChoice::Auto =>
        {
            mode_state.layout_inactive_note()
        }
        _ => None,
    };
    if let Some(extra) = extra {
        format!("{saved}\n{policy}\n{extra}\n{gap}")
    } else {
        format!("{saved}\n{policy}\n{gap}")
    }
}

pub(in crate::bigpicture) fn description(id: model::AppId, mode: u8) -> String {
    let base = describe(&client::app_binding(id), mode, &client::controller_settings().families);
    format!("{base}\n{}", virtual_target_summary(id))
}


/// The game preference is shared by controllers. A device name or list
/// position is never a layout identifier.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::bigpicture) struct Visit {
    pub(in crate::bigpicture) owner: model::SteamId,
    pub(in crate::bigpicture) game: model::AppId,
    pub(in crate::bigpicture) opened: u64,
}

// A personal record is a saved snapshot, not a selected device mapping.
// The only adoption path materializes an exact managed VDF, reparses it and
// returns a real BindingChoice to the existing two-step Selection transaction.
pub(in crate::bigpicture) fn personal_template_document(
    scope: &client::pads::templates::PersonalScope,
    record: &client::pads::templates::PersonalTemplate,
    current: &client::LayoutDocument,
) -> Option<client::LayoutDocument> {
    if &record.scope != scope { return None; }
    let doc = record.document()?;
    let kind = current.mappings().str("controller_type")?;
    (!kind.is_empty() && doc.mappings().str("controller_type") == Some(kind)).then_some(doc)
}

/// Rehydrate the exact managed origin of an unchanged personal snapshot.
/// A new Custom id would orphan its independently scoped native programs.
fn reusable_personal_origin<'a>(
    scope: &client::pads::templates::PersonalScope,
    record: &'a client::pads::templates::PersonalTemplate,
    document: &client::LayoutDocument,
    read_managed: impl FnOnce(&BindingChoice) -> Option<client::LayoutDocument>,
) -> Option<&'a BindingChoice> {
    let origin = &record.origin;
    if &record.scope != scope || !matches!(&origin.choice, BindingChoice::Custom(_))
        || origin.document != document.write()
    {
        return None;
    }
    (read_managed(&origin.choice).as_ref() == Some(document)).then_some(&origin.choice)
}

pub(in crate::bigpicture) fn materialize_personal_choice(
    scope: &client::pads::templates::PersonalScope,
    record: &client::pads::templates::PersonalTemplate,
    current: &client::LayoutDocument,
    expected: &BindingChoice,
    revision: u64,
    root: &Path,
) -> Option<Item> {
    use client::pads::templates::personal_templates;
    if client::app_binding(scope.app) != *expected
        || client::ActionSetSummary::selection_revision(scope.app) != revision
        || !personal_templates(scope).ok()?.contains(record) { return None; }
    let doc = personal_template_document(scope, record, current)?;
    let account = model::account_id(scope.owner);
    let choice = match reusable_personal_origin(scope, record, &doc, |choice|
        client::binding_document(choice, root, account, scope.app)) {
        Some(choice) => choice.clone(),
        None => client::save_custom_layout(account, scope.app, &doc).ok()?,
    };
    if !matches!(&choice, BindingChoice::Custom(_))
        || client::binding_document(&choice, root, account, scope.app).as_ref() != Some(&doc)
        || client::app_binding(scope.app) != *expected
        || client::ActionSetSummary::selection_revision(scope.app) != revision
        || !personal_templates(scope).ok()?.contains(record) { return None; }
    catalog(client::managed_options(root, account, scope.app)).into_iter()
        .find(|item| item.choice == choice && item.matches_header(doc.title(), doc.mappings().str("controller_type")))
}

pub(in crate::bigpicture) fn personal_choice_still_verified(
    scope: &client::pads::templates::PersonalScope,
    record: &client::pads::templates::PersonalTemplate,
    current: &client::LayoutDocument,
    root: &Path,
    choice: &BindingChoice,
) -> bool {
    matches!(choice, BindingChoice::Custom(_))
        && client::pads::templates::personal_templates(scope).ok().is_some_and(|rows| rows.contains(record))
        && personal_template_document(scope, record, current).is_some_and(|doc|
            client::binding_document(choice, root, model::account_id(scope.owner), scope.app).as_ref() == Some(&doc))
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::bigpicture) struct Item {
    pub(in crate::bigpicture) choice: BindingChoice,
    pub(in crate::bigpicture) title: String,
    pub(in crate::bigpicture) kind: String,
}

fn caption(raw: &str) -> String {
    raw.chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
                )
        })
        .skip_while(|ch| ch.is_whitespace())
        .take(80)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::bigpicture) enum CommunityCache { #[default] NotLoaded, Empty, Present, Denied, Unavailable }

pub(in crate::bigpicture) fn community_cache(scope: Visit, items: &[Item]) -> CommunityCache {
    use CommunityCache::*;
    use std::{fs, io::ErrorKind};
    if scope.owner == 0 || scope.game == 0 { return Denied; }
    if items.iter().any(|entry| matches!(entry.choice, BindingChoice::Community(_))) { return Present; }
    // managed_options deliberately hides I/O failures. Distinguish inaccessible data from an
    // empty cache; do not read files or cross links to make this diagnostic.
    let dir = client::managed_bindings_dir(model::account_id(scope.owner), scope.game).join("community");
    let classify = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => Empty, ErrorKind::PermissionDenied => Denied, _ => Unavailable,
    };
    for ancestor in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = match fs::symlink_metadata(ancestor) { Ok(m) => m, Err(e) => return classify(e) };
        if metadata.file_type().is_symlink() || !metadata.is_dir() { return Unavailable; }
        #[cfg(windows)] {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 { return Unavailable; }
        }
    }
    match fs::read_dir(&dir).map(|mut files| files.next()) {
        Ok(None) => Empty, Ok(Some(Ok(_))) => Unavailable,
        Ok(Some(Err(e))) | Err(e) => classify(e),
    }
}

pub(in crate::bigpicture) fn catalog(options: Vec<client::BindingOption>) -> Vec<Item> {
    let mut entries = vec![Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() }];
    for option in options {
        if !matches!(option.choice, BindingChoice::Template(_) | BindingChoice::Custom(_) | BindingChoice::Community(_))
            || entries.iter().any(|entry| entry.choice == option.choice)
        {
            continue;
        }
        // Untitled managed entries fall back to a file basename in
        // input_config. Keep private layout and Workshop IDs out of labels.
        let basename = option.path.as_deref().and_then(|path| path.file_name()).and_then(|s| s.to_str());
        let title = if basename == Some(option.label.as_str()) { String::new() } else { caption(&option.label) };
        entries.push(Item {
            choice: option.choice,
            title,
            kind: caption(&option.controller_type),
        });
    }
    entries
}

impl Item {
    pub(in crate::bigpicture) fn matches_header(&self, title: Option<&str>, kind: Option<&str>) -> bool {
        self.kind == caption(kind.unwrap_or_default()) && self.title == caption(title.unwrap_or_default())
    }

    pub(in crate::bigpicture) fn label(&self) -> String {
        let origin = source(&self.choice);
        if self.title.is_empty() || matches!(self.choice, BindingChoice::Template(TemplateChoice::BuiltIn(_))) {
            origin.to_string()
        } else {
            // Translate known bundled template captions for display only.
            // Selection and verification always use the unmodified VDF title.
            let title = crate::builtin::settings_controller::template_display_title(&self.choice, &self.title);
            format!("{origin} · {title}")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum SavedStatus {
    /// The saved binding is present in the local catalog (including Automatic).
    Listed,
    /// Managed outside the local picker (external .vdf path or Workshop ID).
    External,
    /// A managed template, custom, or community binding whose local file is missing or invalid.
    Missing,
}

#[derive(Default)]
pub(in crate::bigpicture) struct Selection {
    visit: Option<Visit>,
    saved: BindingChoice,
    pub(in crate::bigpicture) undo: Option<BindingChoice>,
    pub(in crate::bigpicture) items: Vec<Item>,
    pub(in crate::bigpicture) preview: Option<Item>,
}

impl Selection {
    pub(in crate::bigpicture) fn bind(&mut self, visit: Visit, saved: &BindingChoice) -> bool {
        if self.visit == Some(visit) && &self.saved == saved {
            return false;
        }
        layout_save_failure_current(visit, |previous| previous == saved);
        *self = Self { visit: Some(visit), saved: saved.clone(), ..Self::default() };
        true
    }

    pub(in crate::bigpicture) fn saved_status(&self, saved: &BindingChoice) -> SavedStatus {
        if self.items.iter().any(|item| &item.choice == saved) {
            SavedStatus::Listed
        } else if matches!(saved, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)) {
            SavedStatus::External
        } else if *saved == BindingChoice::Auto {
            SavedStatus::Listed
        } else {
            SavedStatus::Missing
        }
    }

    pub(in crate::bigpicture) fn select_default(&mut self) -> bool {
        let Some(index) = self.items.iter().position(|item| item.choice == BindingChoice::Auto) else {
            return false;
        };
        self.select(index)
    }

    // Keep the catalog number visible all the way through confirmation.
    // Neither the ordinal nor the translated title participates in a save.
    pub(in crate::bigpicture) fn describe_choice(&self, choice: &BindingChoice) -> String {
        let value = self.choice_caption(choice);
        if self.visit.is_some_and(|visit|
            layout_save_failure_current(visit, |previous| previous == &self.saved))
        {
            format!("{} · {value}", t!("Could not save; the previous binding is unchanged."))
        } else {
            value
        }
    }

    fn choice_caption(&self, choice: &BindingChoice) -> String {
        let Some((index, entry)) = self.items.iter().enumerate().find(|(_, item)| &item.choice == choice) else {
            return source(choice).to_string();
        };
        let mut label = format!("{}. {}", index + 1, entry.label());
        if !entry.kind.is_empty() {
            label.push_str(" · ");
            label.push_str(&entry.kind);
        }
        label
    }

    /// Clear a stale undo target that already matches the currently saved
    /// binding or is an external source `commit` cannot restore.
    pub(in crate::bigpicture) fn prune_stale_undo(&mut self, saved: &BindingChoice) -> bool {
        let stale = self.undo.as_ref().is_some_and(|undo| {
            undo == saved
                || undo == &self.saved
                || matches!(undo, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        });
        if stale {
            self.undo = None;
        }
        stale
    }

    /// True when `item` is an active undo restore target permitted by `commit`
    /// whose choice is absent from the current catalog `items`.
    pub(in crate::bigpicture) fn restoring_uncataloged_preview(&self, item: &Item) -> bool {
        self.undo.as_ref() == Some(&item.choice)
            && item.choice != self.saved
            && !matches!(item.choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
            && !self.items.iter().any(|row| row.choice == item.choice)
    }

    pub(in crate::bigpicture) fn select_previous(&mut self) -> bool {
        let Some(choice) = self.undo.clone() else { return false };
        if choice == self.saved
            || matches!(choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        {
            self.undo = None;
            return false;
        }
        let item = self.items.iter().find(|e| e.choice == choice).cloned().unwrap_or(Item {
            choice, title: String::new(), kind: String::new(),
        });
        self.set_preview(item);
        true
    }

    fn set_preview(&mut self, item: Item) {
        if let Some(visit) = self.visit {
            LAYOUT_SAVE_FAILURE.with(|receipt| {
                let mut receipt = receipt.borrow_mut();
                if receipt.as_ref().is_some_and(|(origin, _, failed)| *origin == visit && *failed != item) {
                    *receipt = None;
                }
            });
        }
        self.preview = Some(item);
    }

    // Capture a display-only failure location, not an undo/commit ticket.
    pub(in crate::bigpicture) fn recovery_saved(&self, visit: Visit, item: &Item) -> Option<BindingChoice> {
        (self.visit == Some(visit) && self.preview.as_ref() == Some(item)
            && item.choice != self.saved
            && !matches!(item.choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)))
            .then(|| self.saved.clone())
    }

    // Called only with a just-read catalog. The old display item must
    // resolve uniquely by its actual key and metadata; never by title/index.
    pub(in crate::bigpicture) fn select_recovery(&mut self, visit: Visit, saved: &BindingChoice, item: &Item) -> bool {
        if self.visit != Some(visit) || &self.saved != saved || self.preview.is_some()
            || &item.choice == saved || matches!(item.choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        { return false; }
        let mut rows = self.items.iter().enumerate().filter(|(_, row)| row.choice == item.choice);
        let Some((index, exact)) = rows.next() else { return false; };
        if exact != item || rows.next().is_some() { return false; }
        self.select(index)
    }

    pub(in crate::bigpicture) fn commit(
        &mut self, visit: Visit, current: &BindingChoice, write: impl FnOnce(&BindingChoice) -> bool,
    ) -> bool {
        let Some(item) = self.preview.as_ref() else { return false };
        if self.visit != Some(visit) || current != &self.saved || item.choice == self.saved
            || matches!(item.choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        {
            return false;
        }
        let restoring = self.undo.as_ref() == Some(&item.choice);
        if !restoring && !self.items.contains(item) {
            return false;
        }
        if !write(&item.choice) {
            LAYOUT_SAVE_FAILURE.replace(Some((visit, self.saved.clone(), item.clone())));
            return false;
        }
        layout_save_failure_current(visit, |_| false);
        self.undo = (!restoring && !matches!(self.saved, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)))
            .then(|| self.saved.clone());
        self.saved = item.choice.clone();
        self.preview = None;
        true
    }

    pub(in crate::bigpicture) fn select(&mut self, index: usize) -> bool {
        let Some(item) = self.items.get(index).cloned() else {
            self.preview = None;
            return false;
        };
        self.set_preview(item);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m56t_same_name_reselection_retires_old_failure_without_writing() {
        let visit = Visit { owner: 1, game: 42, opened: 13 };
        let saved = BindingChoice::Auto;
        let first = Item { choice: BindingChoice::Community(11), title: "Same".into(), kind: "Xbox".into() };
        let next = Item { choice: BindingChoice::Community(12), ..first.clone() };
        let mut state = Selection::default();
        assert!(state.bind(visit, &saved));
        state.items = vec![first.clone(), next.clone()];
        assert!(state.select(0));
        let writes = std::cell::Cell::new(0);
        assert!(!state.commit(visit, &saved, |item| {
            assert_eq!(item, &first.choice);
            writes.set(writes.get() + 1);
            false
        }));
        assert!(state.preview.as_ref().is_some_and(|item| *item == first));
        assert!(layout_save_failure_current(visit, |previous| previous == &saved));

        // The real picker retires the old confirmation document on failure.
        // Re-selecting its exact catalog item keeps the error until retry.
        state.preview = None;
        assert!(state.select(0));
        assert!(layout_save_failure_current(visit, |previous| previous == &saved));
        assert_eq!(writes.get(), 1);

        assert!(state.select(1));
        assert!(!layout_save_failure_current(visit, |_| true));
        assert_eq!(writes.get(), 1);
        assert!(state.preview.as_ref().is_some_and(|item| *item == next));
        assert!(!state.commit(Visit { game: 77, ..visit }, &saved, |_| panic!("old game wrote")));
        assert!(state.commit(visit, &saved, |item| {
            assert_eq!(item, &next.choice);
            writes.set(writes.get() + 1);
            true
        }));
        assert_eq!(writes.get(), 2);
        assert_eq!(state.saved, next.choice);
    }

    #[test]
    fn m56t_failed_layout_keeps_exact_choice_for_explicit_retry() {
        let visit = Visit { owner: 9, game: 99, opened: 15 };
        let saved = BindingChoice::Community(72);
        let choice = Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() };
        let mut state = Selection::default();
        assert!(state.bind(visit, &saved));
        state.items = vec![choice.clone()];
        assert!(state.select(0));
        assert!(!state.commit(visit, &saved, |c| {
            assert_eq!(c, &choice.choice);
            false
        }));
        assert_eq!(state.saved, saved);
        assert!(state.undo.is_none());
        assert!(state.preview.as_ref().is_some_and(|item| *item == choice));
        assert!(state.commit(visit, &saved, |c| *c == choice.choice));
        assert!(!state.commit(visit, &saved, |_| panic!("duplicate retry wrote")));
        assert!(state.undo.as_ref().is_some_and(|old| *old == saved));
        assert!(!layout_save_failure_current(visit, |_| true));
    }

    #[test]
    fn w31_personal_choice_projection_refuses_foreign_device_and_nonlossless_preview() {
        use client::pads::templates::{PersonalScope, PersonalDevice, PersonalTemplate, PersonalOrigin, PersonalContent, ControllerTemplateId, GameControllerLayout};
        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let doc = client::LayoutDocument::automatic();
        let raw = doc.write();
        let mut record = PersonalTemplate { id: 1, revision: 1, scope: scope.clone(),
            origin: PersonalOrigin { choice: BindingChoice::Auto, revision: 0, document: raw.clone() },
            content: PersonalContent::Document(raw) };
        assert_eq!(personal_template_document(&scope, &record, &doc), Some(doc.clone()));
        let mut wrong = scope.clone(); wrong.device.id = "fixture-b".into();
        assert!(personal_template_document(&wrong, &record, &doc).is_none());
        wrong = scope.clone(); wrong.owner += 1;
        assert!(personal_template_document(&wrong, &record, &doc).is_none());
        let incompatible = client::LayoutDocument::parse(r#""controller_mappings" { "controller_type" "controller_ps4" }"#).unwrap();
        assert!(personal_template_document(&scope, &record, &incompatible).is_none());
        record.content = PersonalContent::Preview(GameControllerLayout::for_app(scope.app, ControllerTemplateId::WebBrowser));
        assert!(personal_template_document(&scope, &record, &doc).is_none());
    }


    #[test]
    fn m26j_personal_origin_reuses_only_exact_managed_document() {
        use client::pads::templates::{PersonalContent, PersonalDevice, PersonalOrigin, PersonalScope, PersonalTemplate};

        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2,
        }};
        let doc = client::LayoutDocument::automatic();
        let raw = doc.write();
        let choice = BindingChoice::Custom(client::LayoutId::try_from("1".repeat(32)).unwrap());
        let record = PersonalTemplate {
            id: 1, revision: 1, scope: scope.clone(),
            origin: PersonalOrigin { choice: choice.clone(), revision: 3, document: raw.clone() },
            content: PersonalContent::Document(raw),
        };

        assert_eq!(reusable_personal_origin(&scope, &record, &doc, |id| {
            assert_eq!(id, &choice);
            Some(doc.clone())
        }), Some(&choice));
        assert!(reusable_personal_origin(&scope, &record, &doc, |_| None).is_none());

        let mut edited = doc.clone();
        edited.set_title("Changed snapshot");
        assert!(reusable_personal_origin(&scope, &record, &doc, |_| Some(edited.clone())).is_none());
        assert!(reusable_personal_origin(&scope, &record, &edited, |_| panic!("different bytes")).is_none());
        let mut foreign = scope.clone();
        foreign.device.id = "fixture-b".into();
        assert!(reusable_personal_origin(&foreign, &record, &doc, |_| panic!("foreign scope")).is_none());
        let mut readonly = record.clone();
        readonly.origin.choice = BindingChoice::Auto;
        assert!(reusable_personal_origin(&scope, &readonly, &doc, |_| panic!("readonly origin")).is_none());
    }

    #[test]
    fn shared_target_summary_distinguishes_native_controls_from_conditional_rumble() {
        use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
        for (target, paddles, motion) in [
            (DeckUhid, 4, t!("Native gyro supported")), (DualSense, 0, t!("Native gyro supported")),
            (Xbox360, 0, t!("The xb360 target has no native gyro. This does not mean the handheld has no sensor.")),
            (XboxSeries, 0, t!("No native gyro on this target")),
        ] {
            let value = target_capability_summary(target);
            assert!(value.contains(&format!("{}: {paddles}", t!("Rear buttons"))));
            assert!(value.contains(motion) && value.contains(t!("Vibration probe requires a detected endpoint")));
        }
    }

    #[test]
    fn deck_target_hint_distinguishes_its_motion_path_from_xb360() {
        assert_eq!(target_capability_hint(EmulatedDevice::DeckUhid), t!("Deck uses hidraw motion; xb360 has no gyro"));
        assert_ne!(target_capability_hint(EmulatedDevice::Xbox360), target_capability_hint(EmulatedDevice::DeckUhid));
    }

    #[test]
    fn global_target_and_layout_save_errors_preserve_both_effective_mappings() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"fixture").unwrap();
        let path = blocker.join("controller.json");
        let mut store = GameVirtualControllerStore {
            global_target: Some(EmulatedDevice::Xbox360),
            global_face_layout: FaceButtonLayout::XboxABXY,
            ..Default::default()
        };
        let old = store.clone();
        assert!(commit_virtual_change_at(&path, &mut store, |s| {
            s.global_target = Some(EmulatedDevice::DeckUhid);
        }).is_err());
        assert!(commit_virtual_change_at(&path, &mut store, |s| {
            s.global_face_layout = FaceButtonLayout::NintendoABXY;
        }).is_err());
        assert_eq!(store, old);
        assert_eq!(store.effective_global_target(EmulatedDevice::DeckUhid), EmulatedDevice::Xbox360);
        assert_eq!(store.effective_face_layout(17), FaceButtonLayout::XboxABXY);
    }

    #[test]
    fn ui_w05_c06_cached_community_never_counts_templates_or_guests() {
        let owner = Visit { owner: 1, game: 7, opened: 1 };
        assert!(community_cache(Visit { owner: 0, ..owner }, &[]) == CommunityCache::Denied);
        let cached = Item { choice: BindingChoice::Community(7), title: "Test".into(), kind: "Pad".into() };
        assert!(community_cache(owner, &[cached]) == CommunityCache::Present);
    }

    #[test]
    fn selection_requires_the_original_owner_game_and_preference_and_can_undo_once() {
        let mut state = Selection::default();
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        let old = BindingChoice::Community(8);
        state.bind(visit, &old);
        state.items = catalog(Vec::new());
        assert!(state.select(0));
        for wrong in [Visit { owner: 2, ..visit }, Visit { game: 8, ..visit }, Visit { opened: 43, ..visit }] {
            assert!(!state.commit(wrong, &old, |_| panic!("stale layout write")));
        }
        assert!(!state.commit(visit, &BindingChoice::Community(9), |_| unreachable!()));
        assert!(!state.commit(visit, &old, |_| false));
        assert!(state.undo.is_none());
        assert_eq!(state.saved, old);
        let failure = t!("Could not save; the previous binding is unchanged.");
        assert!(state.describe_choice(&BindingChoice::Auto).starts_with(failure));
        assert!(state.commit(visit, &old, |choice| *choice == BindingChoice::Auto));
        assert!(!state.describe_choice(&BindingChoice::Auto).starts_with(failure));
        assert!(state.select_previous());
        assert!(state.commit(visit, &BindingChoice::Auto, |choice| *choice == old));
        assert!(!state.select_previous() && state.saved == old);
    }

    #[test]
    fn m42l_failed_undo_rebind_retires_old_preview_but_keeps_new_current_undo() {
        let visit = Visit { owner: 45, game: 42, opened: 17 };
        let former = BindingChoice::Community(7);
        let replacement = BindingChoice::Community(19);
        let mut state = Selection::default();
        state.bind(visit, &former);
        state.items = catalog(Vec::new());
        assert!(state.select_default());
        assert!(state.commit(visit, &former, |choice| *choice == BindingChoice::Auto));
        assert!(state.select_previous());
        assert!(!state.commit(visit, &BindingChoice::Auto, |choice| {
            assert_eq!(choice, &former);
            false
        }));

        let failure = t!("Could not save; the previous binding is unchanged.");
        assert!(state.describe_choice(&BindingChoice::Auto).starts_with(failure));
        assert!(!state.bind(visit, &BindingChoice::Auto));
        assert_eq!(state.undo.as_ref(), Some(&former));

        let mut other = Selection::default();
        let next_game = Visit { game: 43, ..visit };
        other.bind(next_game, &BindingChoice::Auto);
        assert!(!other.describe_choice(&BindingChoice::Auto).starts_with(failure));
        assert!(!state.commit(next_game, &BindingChoice::Auto, |_| panic!("old game wrote")));
        assert!(!state.commit(visit, &replacement, |_| panic!("old saved value wrote")));

        // Mirrors the actual picker rebinding to the newly observed value.
        assert!(state.bind(visit, &replacement));
        assert!(state.preview.is_none() && state.undo.is_none());
        assert!(!state.describe_choice(&replacement).starts_with(failure));
        assert!(!layout_save_failure_current(visit, |saved| *saved == BindingChoice::Auto));
        assert!(!state.commit(visit, &replacement, |_| panic!("retired preview wrote")));

        // A fresh action still creates one undo against the replacement.
        state.items = catalog(Vec::new());
        assert!(state.select_default());
        assert!(state.commit(visit, &replacement, |choice| *choice == BindingChoice::Auto));
        assert!(state.select_previous());
        assert!(state.commit(visit, &BindingChoice::Auto, |choice| *choice == replacement));
        assert!(!state.select_previous());
        assert_eq!(state.saved, replacement);
    }

    #[test]
    fn m42l_readonly_failure_receipt_expires_after_observed_replacement() {
        let visit = Visit { owner: 46, game: 42, opened: 17 };
        let mut state = Selection::default();
        let old = BindingChoice::Community(7);
        state.bind(visit, &old);
        state.items = catalog(Vec::new());
        assert!(state.select_default());
        assert!(!state.commit(visit, &old, |_| false));

        assert!(!layout_save_failure_current(Visit { opened: 18, ..visit }, |_| {
            panic!("different visit read a failure")
        }));
        assert!(layout_save_failure_current(visit, |saved| saved == &old));
        assert!(!layout_save_failure_current(visit, |saved| *saved == BindingChoice::Auto));
        assert!(!layout_save_failure_current(visit, |_| panic!("retired receipt returned")));
    }

    #[test]
    fn local_picker_never_rearms_external_files_or_workshop_downloads() {
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        for old in [BindingChoice::Workshop(9), BindingChoice::LocalFile("external".into())] {
            let mut state = Selection::default();
            state.bind(visit, &old);
            state.items = catalog(Vec::new());
            assert!(state.select(0));
            assert!(state.commit(visit, &old, |_| true));
            assert!(state.undo.is_none() && !state.select_previous());
        }
    }

    #[test]
    fn changed_controller_or_title_invalidates_the_catalog_preview() {
        let item = Item { choice: BindingChoice::Community(10), title: "同名".into(), kind: "pad".into() };
        assert!(item.matches_header(Some(" 同名 "), Some("pad")));
        assert!(!item.matches_header(Some("同名"), Some("other")));
        assert!(!item.matches_header(Some("替换"), Some("pad")));
        assert!(!item.matches_header(None, Some("pad")));
    }

    #[test]
    fn same_name_layouts_use_choice_identity_and_are_scoped_to_a_visit() {
        let mut state = Selection::default();
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        state.bind(visit, &BindingChoice::Auto);
        state.items = [11, 12].into_iter().map(|id| Item {
            choice: BindingChoice::Community(id), title: "同名".into(), kind: "pad".into(),
        }).collect();
        let first = state.describe_choice(&BindingChoice::Community(11));
        let second = state.describe_choice(&BindingChoice::Community(12));
        assert!(first.starts_with("1. ") && second.starts_with("2. ") && second.ends_with("pad"));
        assert!(!state.describe_choice(&BindingChoice::LocalFile("private.vdf".into())).contains("private"));
        assert!(state.select(1));
        assert!(matches!(state.preview.as_ref().unwrap().choice, BindingChoice::Community(12)));
        assert_eq!(state.saved, BindingChoice::Auto);
        assert!(state.bind(Visit { owner: 2, ..visit }, &BindingChoice::Auto));
        assert!(state.items.is_empty() && !state.select(1) && state.preview.is_none());
    }

    #[test]
    fn disabled_game_and_empty_global_policy_have_distinct_explanations() {
        let mut families = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        assert_ne!(policy(1, &families), policy(2, &families));
        families.xbox = true;
        assert_eq!(policy(0, &families), policy(1, &families));
        assert!(policy(1, &families).contains("Xbox"));
        assert!(!policy(1, &families).contains("PlayStation"));
        assert!(!policy(2, &families).contains("Xbox"));
    }

    #[test]
    fn installed_templates_keep_their_source_caption_for_verification() {
        let cases: &[(&str, &str, &str)] = &[
            ("pad.vdf", "Gamepad With Camera Controls", t!("Gamepad With Camera Controls")),
            ("pad_lower.vdf", "Gamepad with Camera Controls", t!("Gamepad With Camera Controls")),
            ("fps.vdf", "Gamepad with High Precision Camera/Aim", t!("Gamepad with High Precision Camera/Aim")),
            ("flick.vdf", "Gamepad with Flick Stick", t!("Gamepad with Flick Stick")),
            ("deck_joy.vdf", "Gamepad with Joystick Trackpad", t!("Gamepad with Joystick Trackpad")),
            ("deck_mouse.vdf", "Gamepad with Mouse Trackpad", t!("Gamepad with Mouse Trackpad")),
            ("wasd.vdf", "Keyboard (WASD) and Mouse", t!("Keyboard (WASD) and Mouse")),
            ("mouse.vdf", "Mouse Only", t!("Mouse Only")),
            ("disabled.vdf", "Disabled", t!("Disabled")),
        ];
        let custom_id = BindingChoice::Custom("0123456789abcdef0123456789abcdef".to_owned().try_into().unwrap());
        for &(file, raw, expected) in cases {
            let mut item = Item {
                choice: BindingChoice::Template(TemplateChoice::Installed(String::from(file).try_into().unwrap())),
                title: raw.into(),
                kind: "gamepad".into(),
            };
            assert_eq!(item.label(), format!("{} · {}", t!("Template"), expected));
            assert_eq!(item.title, raw);
            assert!(item.matches_header(Some(raw), Some("gamepad")));
            assert!(!item.matches_header(Some("Different Title"), Some("gamepad")));

            item.choice = BindingChoice::Community(7);
            assert_eq!(item.label(), format!("{} · {raw}", t!("Community")));
            assert!(item.matches_header(Some(raw), Some("gamepad")));

            item.choice = custom_id.clone();
            assert_eq!(item.label(), format!("{} · {raw}", t!("Custom layout")));
            assert!(item.matches_header(Some(raw), Some("gamepad")));
        }

        let custom_template = Item {
            choice: BindingChoice::Template(TemplateChoice::Installed(String::from("vendor.vdf").try_into().unwrap())),
            title: "Vendor Custom Preset".into(),
            kind: "gamepad".into(),
        };
        assert_eq!(custom_template.label(), format!("{} · Vendor Custom Preset", t!("Template")));
        assert!(custom_template.matches_header(Some("Vendor Custom Preset"), Some("gamepad")));
    }

    #[test]
    fn source_exposes_neither_paths_nor_workshop_ids() {
        assert!(!source(&BindingChoice::LocalFile("test-only.vdf".into())).contains("test-only"));
        assert!(!source(&BindingChoice::Workshop(123456)).contains("123456"));
        for item in BuiltInTemplate::ALL {
            let binding = BindingChoice::Template(TemplateChoice::BuiltIn(item));
            assert_ne!(source(&binding), source(&BindingChoice::Auto));
        }
    }

    #[test]
    fn game_override_returning_to_global_reflects_current_families_and_auto_layout() {
        let families = FamilyToggles { xbox: false, playstation: true, switch_pro: true, generic: false };
        let disabled = describe(&BindingChoice::LocalFile("test-only.vdf".into()), 2, &families);
        assert!(disabled.contains(t!("Local layout file")));
        assert!(disabled.contains(t!("Steam Input is disabled for this game.")));
        assert!(!disabled.contains("PlayStation"));

        let global = describe(&BindingChoice::Auto, 0, &families);
        assert!(global.contains(t!("Automatic (default)")));
        assert!(global.contains("PlayStation · Switch Pro"));
        assert!(!global.contains("Xbox"));

        let none = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        let global_off = describe(&BindingChoice::Auto, 0, &none);
        assert!(global_off.contains(t!("All controller types are off in Controller settings.")));
        assert!(!global_off.contains("PlayStation"));
    }

    #[test]
    fn input_mode_state_detects_conflicts_and_disabled_games_cleanly() {
        let off = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        let xbox = FamilyToggles { xbox: true, playstation: false, switch_pro: false, generic: false };

        assert_eq!(InputModeState::resolve(0, &xbox), InputModeState::SteamInputActive);
        assert_eq!(InputModeState::resolve(1, &xbox), InputModeState::SteamInputActive);
        assert_eq!(InputModeState::resolve(99, &xbox), InputModeState::SteamInputActive);
        assert!(InputModeState::SteamInputActive.layout_inactive_note().is_none());

        assert_eq!(InputModeState::resolve(2, &xbox), InputModeState::DisabledForGame);
        assert_eq!(InputModeState::resolve(2, &off), InputModeState::DisabledForGame);
        assert!(InputModeState::DisabledForGame.layout_inactive_note().is_some());

        assert_eq!(InputModeState::resolve(1, &off), InputModeState::ConflictAllFamiliesOff);
        assert_eq!(InputModeState::resolve(0, &off), InputModeState::AllFamiliesOff);
        assert_ne!(
            InputModeState::ConflictAllFamiliesOff.layout_inactive_note(),
            InputModeState::DisabledForGame.layout_inactive_note(),
        );

        let conflict_desc = describe(&BindingChoice::Auto, 1, &off);
        assert!(conflict_desc.contains(InputModeState::ConflictAllFamiliesOff.layout_inactive_note().unwrap()));

        let inactive_template = describe(
            &BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Gamepad)),
            2,
            &xbox,
        );
        assert!(inactive_template.contains(InputModeState::DisabledForGame.layout_inactive_note().unwrap()));
    }

    #[test]
    fn missing_template_status_and_deterministic_per_app_reset_to_default() {
        let missing = BindingChoice::Template(TemplateChoice::Installed(
            String::from("deleted_template.vdf").try_into().unwrap(),
        ));
        let visit_a = Visit { owner: 1, game: 420, opened: 10 };
        let visit_b = Visit { owner: 1, game: 730, opened: 10 };
        let mut state = Selection::default();
        state.bind(visit_a, &missing);
        state.items = catalog(Vec::new());

        assert_eq!(state.saved_status(&missing), SavedStatus::Missing);
        assert_eq!(state.saved_status(&BindingChoice::Auto), SavedStatus::Listed);
        assert_eq!(state.saved_status(&BindingChoice::LocalFile("x.vdf".into())), SavedStatus::External);
        assert_eq!(state.saved_status(&BindingChoice::Workshop(99)), SavedStatus::External);

        assert!(state.select_default());
        assert_eq!(state.preview.as_ref().map(|item| &item.choice), Some(&BindingChoice::Auto));
        // Wrong AppID must be rejected deterministically.
        assert!(!state.commit(visit_b, &missing, |_| panic!("must not write another app")));
        // Matching AppID resets cleanly to Automatic (default).
        let mut written = None;
        assert!(state.commit(visit_a, &missing, |choice| {
            written = Some(choice.clone());
            true
        }));
        assert_eq!(written, Some(BindingChoice::Auto));
        assert_eq!(state.saved, BindingChoice::Auto);
        assert_eq!(state.saved_status(&state.saved), SavedStatus::Listed);
    }

    #[test]
    fn caption_strips_leading_padding_control_and_bidi_characters() {
        let padded = format!("{}\n\u{202e}Odin 3 Layout\u{200f}   ", " ".repeat(90));
        assert_eq!(caption(&padded), "Odin 3 Layout");
        assert_eq!(caption(" \t\r\n\u{2066}\u{2069} "), "");
    }

    #[test]
    fn per_game_virtual_controller_store_persists_in_aurora_json_and_isolates_games() {
        let mut store = GameVirtualControllerStore::default();
        assert_eq!(store.per_game_target_override(730), None);
        assert_eq!(store.resolved_target(730, EmulatedDevice::DeckUhid), EmulatedDevice::DeckUhid);
        assert!(!store.set_target(0, EmulatedDevice::XboxSeries));
        assert!(store.set_target(730, EmulatedDevice::XboxSeries));
        assert!(store.set_target(440, EmulatedDevice::DualSense));
        assert!(store.set_face_layout(440, FaceButtonLayout::NintendoABXY));
        store.global_target = Some(EmulatedDevice::Xbox360);
        store.global_face_layout = FaceButtonLayout::NintendoABXY;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("aurora-vpad-test-{unique}"));
        let path = dir.join(VIRTUAL_TARGETS_FILENAME);
        save_virtual_store_to_path(&path, &store).expect("save aurora json");
        let loaded = load_virtual_store_from_path(&path);
        assert_eq!(loaded.global_target, Some(EmulatedDevice::Xbox360));
        assert_eq!(
            loaded.effective_global_target(EmulatedDevice::DeckUhid),
            EmulatedDevice::Xbox360
        );
        assert_eq!(loaded.global_face_layout, FaceButtonLayout::NintendoABXY);
        assert_eq!(loaded.per_game_target_override(730), Some(EmulatedDevice::XboxSeries));
        let target_730 = loaded.resolved_target(730, EmulatedDevice::DeckUhid);
        assert_eq!(target_730, EmulatedDevice::XboxSeries);
        assert_eq!(target_730.armada_target_devices(), &["xbox-series", "keyboard", "mouse", "touchpad"]);
        assert!(!target_730.is_motion_capable());
        let target_440 = loaded.resolved_target(440, EmulatedDevice::DeckUhid);
        assert_eq!(target_440, EmulatedDevice::DualSense);
        assert!(target_440.is_motion_capable());
        assert_eq!(loaded.get(440).face_layout, Some(FaceButtonLayout::NintendoABXY));
        // Unconfigured game follows global_target (Xbox360), not hardcoded DeckUhid.
        assert_eq!(loaded.per_game_target_override(999), None);
        assert_eq!(loaded.resolved_target(999, EmulatedDevice::DeckUhid), EmulatedDevice::Xbox360);
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn m58k_custom_canonical_device_face_overrides_saved_labels_and_owns_properties() {
        use client::device_emulation::{DeviceEmulationPolicy, ENV_SDL_BUTTON_LABELS};
        use FaceButtonLayout::{NintendoABXY, XboxABXY};
        for (saved, marker, expected) in [
            (NintendoABXY, "0", XboxABXY),
            (XboxABXY, "1", NintendoABXY),
        ] {
            let store = GameVirtualControllerStore {
                global_face_layout: saved,
                ..Default::default()
            };
            for per_game in [false, true] {
                let mut store = store.clone();
                if per_game {
                    assert!(store.set_face_layout(42, saved));
                }
                let device = DeviceEmulationPolicy::custom(BTreeMap::from([
                    (ENV_SDL_BUTTON_LABELS.into(), marker.into()),
                ]));
                assert_eq!(device.base_env_overrides()[ENV_SDL_BUTTON_LABELS], marker);
                let read = PolicyRead {
                    generation: 1, bytes: None,
                    review: VirtualReviewSnapshot::new(&store, 42),
                    default_target: None, device,
                };
                assert_eq!(read.effective_face(), expected);
                assert!(read.device_face_override());
                assert_eq!(read.face_scope_label(), t!("Per-game override"));
                assert_eq!(read.face_reset_choice(), None);
                assert_eq!(read.review.face_layout(), saved, "readout never rewrites the saved choice");
            }
        }
    }

    #[test]
    fn m58k_explicit_layout_and_noncanonical_custom_preserve_previous_authority() {
        use client::device_emulation::{DeviceEmulationPolicy, DeviceEmulationPreset, FaceButtonLayout as DeviceFace, ENV_SDL_BUTTON_LABELS};
        use FaceButtonLayout::{NintendoABXY, XboxABXY};
        for (saved, explicit, expected, owned) in [
            (NintendoABXY, Some(DeviceFace::Xbox), XboxABXY, true),
            (XboxABXY, Some(DeviceFace::Nintendo), NintendoABXY, true),
            (NintendoABXY, None, NintendoABXY, false),
            (XboxABXY, None, XboxABXY, false),
        ] {
            let mut store = GameVirtualControllerStore::default();
            assert!(store.set_face_layout(42, saved));
            let cases = [
                (DeviceEmulationPreset::Custom, Some("01")),
                (DeviceEmulationPreset::Custom, Some(" 1")),
                (DeviceEmulationPreset::Custom, Some("true")),
                (DeviceEmulationPreset::Custom, Some("")),
                (DeviceEmulationPreset::Custom, Some("1\n")),
                (DeviceEmulationPreset::Custom, None),
                (DeviceEmulationPreset::NativeOdin3, Some("0")),
                (DeviceEmulationPreset::SteamDeckOled, Some("1")),
                (DeviceEmulationPreset::SteamDeckLcd, None),
                (DeviceEmulationPreset::GenericLinuxHandheld, None),
            ];
            for (preset, marker) in cases {
                let device = DeviceEmulationPolicy {
                    preset, face_layout: explicit,
                    custom_env: marker.map(|value| BTreeMap::from([
                        (ENV_SDL_BUTTON_LABELS.into(), value.into()),
                    ])).unwrap_or_default(),
                };
                let read = PolicyRead {
                    generation: 1, bytes: None,
                    review: VirtualReviewSnapshot::new(&store, 42),
                    default_target: None, device,
                };
                assert_eq!(read.effective_face(), expected, "{preset:?}/{marker:?}");
                assert_eq!(read.device_face_override(), owned);
                assert_eq!(read.face_reset_choice(), (!owned).then_some(VirtualReviewChoice::InheritFace));
            }
        }
        for (layout, marker, expected) in [
            (DeviceFace::Xbox, "1", XboxABXY),
            (DeviceFace::Nintendo, "0", NintendoABXY),
        ] {
            let device = DeviceEmulationPolicy::custom(BTreeMap::from([
                (ENV_SDL_BUTTON_LABELS.into(), marker.into()),
            ])).with_face_layout(layout);
            assert_eq!(device.base_env_overrides()[ENV_SDL_BUTTON_LABELS], layout.sdl_button_labels_value());
            let read = PolicyRead {
                generation: 1, bytes: None,
                review: VirtualReviewSnapshot::new(&GameVirtualControllerStore::default(), 42),
                default_target: None, device,
            };
            assert_eq!(read.effective_face(), expected);
            assert!(read.device_face_override());
        }
    }


    #[test]
    fn m5_game_face_labels_target_only_edit_and_explicit_override_round_trip_through_launch_loader() {
        use client::pads::virtual_controller_face::load_saved_face_layout_from_path;
        use FaceButtonLayout::{NintendoABXY, XboxABXY};

        let dir = tempfile::tempdir().expect("synthetic controller prefs directory");
        let path = dir.path().join(VIRTUAL_TARGETS_FILENAME);
        let a = 42;
        let b = 77;
        std::fs::write(&path, r#"{"schema_version":1,"global_face_layout":"NintendoABXY","games":{}}"#)
            .unwrap();
        let mut store = load_virtual_store_from_path(&path);
        assert!(!store.games.contains_key(&a));
        assert_eq!(store.effective_face_layout(a), NintendoABXY);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(NintendoABXY));

        // Exercise the exact step used by the desktop target selector and the
        // same JSON write routine it calls, without the real settings singleton.
        assert_eq!(commit_virtual_change_at(&path, &mut store, |s| s.cycle_target_override(a, 2)).unwrap(),
            Some(EmulatedDevice::XboxSeries));
        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["games"]["42"]["target"], "xbox_series");
        assert!(raw["games"]["42"].get("face_layout").is_none(), "target change cannot write a face override");
        let mut store = load_virtual_store_from_path(&path);
        assert_eq!(store.get(a).face_layout, None);
        for app in [a, b] {
            assert_eq!(store.effective_face_layout(app), NintendoABXY);
            assert_eq!(load_saved_face_layout_from_path(&path, app), Some(NintendoABXY));
        }

        // The original writer produced exactly the explicit Xbox shape below.
        // The launch reader still honors that shape; do not silently rewrite it.
        let old_writer_path = dir.path().join("legacy-target-write.json");
        let mut old_writer = raw;
        old_writer["games"]["42"]["face_layout"] = serde_json::json!("XboxABXY");
        std::fs::write(&old_writer_path, old_writer.to_string()).unwrap();
        assert_eq!(load_saved_face_layout_from_path(&old_writer_path, a), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&old_writer_path, b), Some(NintendoABXY));

        assert!(commit_virtual_change_at(&path, &mut store, |s| s.set_face_layout(a, XboxABXY)).unwrap());
        let mut store = load_virtual_store_from_path(&path);
        assert_eq!(store.get(a).face_layout, Some(XboxABXY));
        assert_eq!(store.effective_face_layout(a), XboxABXY);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(XboxABXY));
        assert_eq!(store.effective_face_layout(b), NintendoABXY);
        assert_eq!(load_saved_face_layout_from_path(&path, b), Some(NintendoABXY));

        assert_eq!(commit_virtual_change_at(&path, &mut store, |s| s.cycle_target_override(a, -2)).unwrap(), None);
        let store = load_virtual_store_from_path(&path);
        assert_eq!(store.per_game_target_override(a), None);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, b), Some(NintendoABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 0), None);
        let mut store = load_virtual_store_from_path(&path);
        // Explicitly copying the global value is not reset.
        assert!(commit_virtual_change_at(&path, &mut store, |s| s.set_face_layout(a, NintendoABXY)).unwrap());
        assert_eq!(store.get(a).face_layout, Some(NintendoABXY));
        assert!(commit_virtual_change_at(&path, &mut store, |s| s.clear_face_layout(a)).unwrap());
        assert_eq!(store.get(a).face_layout, None);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(NintendoABXY));
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(json["games"]["42"].get("face_layout").is_none());
        json["global_face_layout"] = serde_json::json!("XboxABXY");
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(XboxABXY));
    }

    #[test]
    fn m5_game_face_labels_legacy_explicit_null_and_bad_documents_keep_existing_policy() {
        use client::pads::virtual_controller_face::load_saved_face_layout_from_path;
        use FaceButtonLayout::{NintendoABXY, XboxABXY};
        let dir = tempfile::tempdir().expect("synthetic controller prefs directory");
        let path = dir.path().join(VIRTUAL_TARGETS_FILENAME);
        std::fs::write(
            &path,
            r#"{
                "schema_version":1,"global_face_layout":"NintendoABXY","extra":true,
                "games":{"42":{"face_layout":"XboxABXY","annotation":"old"},"77":{"face_layout":null},
                         "99":{"face_layout":"NintendoABXY"},"10":{"target":"steam_deck"}}
            }"#,
        ).unwrap();
        let store = load_virtual_store_from_path(&path);
        for (app, explicit, effective) in [
            (42, Some(XboxABXY), XboxABXY),
            (77, None, NintendoABXY),
            (99, Some(NintendoABXY), NintendoABXY),
            (10, None, NintendoABXY),
        ] {
            assert_eq!(store.get(app).face_layout, explicit);
            assert_eq!(store.effective_face_layout(app), effective);
            assert_eq!(load_saved_face_layout_from_path(&path, app), Some(effective));
        }
        assert_eq!(store.per_game_target_override(10), Some(EmulatedDevice::DeckUhid), "old target alias survives");
        for invalid in [
            "{",
            r#"{"schema_version":2,"global_face_layout":"NintendoABXY"}"#,
            r#"{"schema_version":1,"global_face_layout":"UnknownFutureLayout"}"#,
            r#"{"schema_version":1,"global_face_layout":"NintendoABXY","games":{"42":{"face_layout":"UnknownFutureLayout"}}}"#,
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(load_virtual_store_from_path(&path), GameVirtualControllerStore::default());
            assert_eq!(load_saved_face_layout_from_path(&path, 42), None);
            assert_eq!(load_saved_face_layout_from_path(&path, 77), None);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid, "readers never rewrite bad data");
        }
    }

    #[test]
    fn cycle_optional_target_wraps_follow_global_and_four_armada_targets_without_switch_pro() {
        let mut cur = None;
        let expected_forward = [
            Some(EmulatedDevice::DeckUhid),
            Some(EmulatedDevice::XboxSeries),
            Some(EmulatedDevice::Xbox360),
            Some(EmulatedDevice::DualSense),
            None,
        ];
        for expected in expected_forward {
            cur = cycle_optional_target(cur, 1);
            assert_eq!(cur, expected);
            if let Some(dev) = cur {
                assert_ne!(dev.inputplumber_target_id(), "switch-pro");
            }
        }
        assert_eq!(cycle_optional_target(None, -1), Some(EmulatedDevice::DualSense));
        assert_eq!(cycle_optional_target(Some(EmulatedDevice::DeckUhid), -1), None);
        assert_eq!(
            format_target_row_value(None, EmulatedDevice::DeckUhid),
            t!("Follow global ({target})", target = format!("{}: Steam Deck (deck-uhid)", t!("Controller")))
        );
        assert_eq!(
            format_target_row_value(Some(EmulatedDevice::DualSense), EmulatedDevice::DeckUhid),
            format!("{}: DualSense (ds5)", t!("Controller"))
        );
    }


    #[test]
    fn w52_staged_policy_only_replaces_exact_original_and_preserves_the_inherited_document() {
        use EmulatedDevice::{DeckUhid, DualSense, XboxSeries};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("synthetic-controller.json");
        let initial = br#"{"schema_version":1,"future":{"n":1},"global_target":"xbox_series","games":{"42":{"annotation":"keep"},"77":{"tag":"other game"}}}"#;
        std::fs::write(&path, initial).unwrap();
        // Hand-built synthetic receipt: no global singleton, player file,
        // system controller configuration or actual device is opened.
        let receipt = |path: &Path| {
            let (bytes, value) = policy_document(path).unwrap();
            PolicyRead { generation:policy_generation(), bytes, review: VirtualReviewSnapshot::new(&value,42),
                default_target: Some(DeckUhid), device: Default::default() }
        };
        let first = receipt(&path);
        let choice = VirtualReviewChoice::Target(Some(DualSense));
        assert!(prepare_policy_at(&path, 77, &first, choice).is_err());
        let pending = prepare_policy_at(&path, 42, &first, choice).unwrap();
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), initial);
        assert!(pending.publish(&path, || false).is_err(), "lost confirmation/visit");
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), initial);
        let pending = prepare_policy_at(&path, 42, &first, choice).unwrap();
        let mut pretty_only = initial.to_vec(); pretty_only.push(b'\n');
        std::fs::write(&path, &pretty_only).unwrap();
        assert!(pending.publish(&path, || panic!("raw bytes changed before authorization")).is_err());
        assert!(prepare_policy_at(&path, 42, &first, choice).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), pretty_only);
        let fresh = receipt(&path);
        let pending = prepare_policy_at(&path, 42, &fresh, choice).unwrap();
        let mut changed: serde_json::Value = serde_json::from_slice(&pretty_only).unwrap();
        changed["global_target"] = serde_json::to_value(DeckUhid).unwrap();
        std::fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(pending.publish(&path, || true).is_err(), "changed inherited value");
        let fresh = receipt(&path);
        let saved = prepare_policy_at(&path, 42, &fresh, choice).unwrap()
            .publish(&path, || true).unwrap();
        assert_eq!(saved.1.per_game_target_override(42), Some(DualSense));
        assert_eq!(saved.1.global_target, Some(DeckUhid));
        assert_eq!(saved.0.as_deref(),Some(std::fs::read(&path).unwrap().as_slice()));
        let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["future"], changed["future"]);
        assert_eq!(disk["games"]["77"], changed["games"]["77"]);
        assert_eq!(disk["games"]["42"]["annotation"], "keep");
        assert!(disk["games"]["42"].get("face_layout").is_none());
        assert_eq!(load_virtual_store_from_path(&path).resolved_target(42, XboxSeries), DualSense);
        // Route the exact row choice through stage/compare/publish/readback.
        let inherited = receipt(&path);
        assert_eq!(inherited.face_reset_choice(), None);
        prepare_policy_at(&path, 42, &inherited, VirtualReviewChoice::Face(FaceButtonLayout::XboxABXY))
            .unwrap().publish(&path, || true).unwrap();
        let explicit = receipt(&path);
        let reset = explicit.face_reset_choice().unwrap();
        let mut device = explicit.clone();
        device.device.face_layout = Some(client::device_emulation::FaceButtonLayout::Nintendo);
        assert_eq!(device.face_reset_choice(), None);
        assert!(prepare_policy_at(&path,42,&device,reset).is_err());
        assert!(prepare_policy_at(&path,77,&explicit,reset).is_err());
        assert!(prepare_policy_at(&path,42,&explicit,reset).unwrap().publish(&path,||false).is_err());
        let mut external: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        external["future"]["n"] = serde_json::json!(2);
        external["games"]["77"]["face_layout"] = serde_json::json!("NintendoABXY");
        let stale = prepare_policy_at(&path,42,&explicit,reset).unwrap();
        std::fs::write(&path,serde_json::to_vec(&external).unwrap()).unwrap();
        assert!(stale.publish(&path,||true).is_err());
        let fresh = receipt(&path);
        let actual = prepare_policy_at(&path,42,&fresh,fresh.face_reset_choice().unwrap()).unwrap()
            .publish(&path,||true).unwrap();
        external["games"]["42"].as_object_mut().unwrap().remove("face_layout");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(actual.0.as_deref().unwrap()).unwrap(), external);
        assert_eq!(actual.1.per_game_target_override(42),Some(DualSense));
        assert_eq!(receipt(&path).face_reset_choice(),None);
        let missing = directory.path().join("absent.json");
        let fresh = receipt(&missing);
        let pending = prepare_policy_at(&missing, 42, &fresh, choice).unwrap();
        std::fs::write(&missing, b"malformed concurrent edit").unwrap();
        assert!(pending.publish(&missing, || true).is_err());
        assert_eq!(std::fs::read(&missing).unwrap(), b"malformed concurrent edit");
    }

    #[test]
    fn w53_legacy_virtual_edits_preserve_unknown_fields_and_reject_raw_race() {
        use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
        use FaceButtonLayout::{NintendoABXY, XboxABXY};
        use VirtualReviewChoice::{Face, Target};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-controller.json");
        let initial = br#"{"schema_version":1,"future":{"n":1},"global_target":"xbox_series","global_face_layout":"NintendoABXY","games":{"42":{"annotation":{"note":"keep"},"face_layout":null},"77":{"tag":"other game","target":"steam_deck"}}}"#;
        std::fs::write(&path, initial).unwrap();
        let mut live = read_virtual_store_strict(&path).unwrap();
        let mut expected: serde_json::Value = serde_json::from_slice(initial).unwrap();
        let compare = |live: &GameVirtualControllerStore, expected: &serde_json::Value| {
            assert_eq!(read_virtual_store_strict(&path).unwrap(), *live);
            assert_eq!(load_virtual_store_from_path(&path), *live);
            let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(&raw, expected);
            assert_eq!(raw["games"]["77"]["target"], "steam_deck", "untouched legacy alias");
        };
        assert_eq!(live.effective_face_layout(42), NintendoABXY);
        assert_eq!(commit_virtual_change_at(&path, &mut live, |s| s.cycle_target_override(42, 1)).unwrap(), Some(DeckUhid));
        expected["games"]["42"]["target"] = serde_json::to_value(DeckUhid).unwrap();
        compare(&live, &expected);
        assert!(expected["games"]["42"]["face_layout"].is_null(), "untouched explicit null");
        assert!(commit_virtual_change_at(&path, &mut live, |s| s.set_target_override(42, Some(DualSense))).unwrap());
        expected["games"]["42"]["target"] = serde_json::to_value(DualSense).unwrap();
        compare(&live, &expected);
        assert!(commit_virtual_change_at(&path, &mut live, |s| s.set_target_override(42, None)).unwrap());
        expected["games"]["42"].as_object_mut().unwrap().remove("target");
        compare(&live, &expected);
        assert_eq!(live.resolved_target(42, DeckUhid), XboxSeries);
        assert!(commit_virtual_change_at(&path, &mut live, |s| s.set_face_layout(42, XboxABXY)).unwrap());
        expected["games"]["42"]["face_layout"] = serde_json::to_value(XboxABXY).unwrap();
        compare(&live, &expected);
        commit_virtual_change_at(&path, &mut live, |s| s.global_target = Some(Xbox360)).unwrap();
        expected["global_target"] = serde_json::to_value(Xbox360).unwrap();
        compare(&live, &expected);
        commit_virtual_change_at(&path, &mut live, |s| s.global_face_layout = XboxABXY).unwrap();
        expected["global_face_layout"] = serde_json::to_value(XboxABXY).unwrap();
        compare(&live, &expected);
        assert_eq!(live.resolved_target(42, DeckUhid), Xbox360);
        assert_eq!(live.get(42).face_layout, Some(XboxABXY));

        let before = std::fs::read(&path).unwrap();
        commit_virtual_change_at(&path, &mut live, |s| s.global_face_layout = XboxABXY).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before, "no-op does not rewrite raw bytes");
        let review = open_virtual_review_at(&path, &mut live, 42).unwrap();
        commit_virtual_review_at(&path, &mut live, 42, review, Target(Some(XboxSeries))).unwrap();
        expected["games"]["42"]["target"] = serde_json::to_value(XboxSeries).unwrap();
        compare(&live, &expected);
        assert!(commit_virtual_review_at(&path, &mut live, 42, review, Target(None)).is_err());
        let review = open_virtual_review_at(&path, &mut live, 42).unwrap();
        commit_virtual_review_at(&path, &mut live, 42, review, Target(None)).unwrap();
        expected["games"]["42"].as_object_mut().unwrap().remove("target");
        compare(&live, &expected);
        let review = open_virtual_review_at(&path, &mut live, 42).unwrap();
        commit_virtual_review_at(&path, &mut live, 42, review, Face(NintendoABXY)).unwrap();
        expected["games"]["42"]["face_layout"] = serde_json::to_value(NintendoABXY).unwrap();
        compare(&live, &expected);

        // Unknown-only race AFTER a legacy decision reads its original but
        // BEFORE it stages. The typed comparison alone still matches.
        let before_store = live.clone();
        expected["future"]["n"] = serde_json::json!(2);
        let external = serde_json::to_vec(&expected).unwrap();
        assert!(commit_virtual_change_at(&path, &mut live, |s| {
            std::fs::write(&path, &external).unwrap();
            s.set_target_override(42, Some(DualSense))
        }).is_err());
        assert_eq!(live, before_store);
        assert_eq!(std::fs::read(&path).unwrap(), external);
        compare(&live, &expected);

        // The exact same common prepared transaction must reject a raw-only
        // race before publishing its unique stage, including after admission.
        let (original, current) = policy_document(&path).unwrap();
        let mut next = current.clone();
        assert!(next.set_target_override(42, Some(DualSense)));
        let pending = stage_policy_change(&path, original, &current, next.clone()).unwrap();
        expected["games"]["77"]["tag"] = serde_json::json!("changed outside");
        let external = serde_json::to_vec(&expected).unwrap();
        std::fs::write(&path, &external).unwrap();
        assert!(pending.publish(&path, || panic!("raw-only race must prevent admission")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), external);
        compare(&live, &expected);
        let (original, current) = policy_document(&path).unwrap();
        let pending = stage_policy_change(&path, original, &current, next).unwrap();
        expected["games"]["42"]["annotation"]["note"] = serde_json::json!("changed at admission");
        let external = serde_json::to_vec(&expected).unwrap();
        assert!(pending.publish(&path, || {
            std::fs::write(&path, &external).unwrap();
            true
        }).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), external);
        compare(&live, &expected);

        // Explicit review binds raw identity across the whole open/commit
        // interval while retaining its Copy interface for real UI callers.
        let stale = open_virtual_review_at(&path, &mut live, 42).unwrap();
        expected["future"]["n"] = serde_json::json!(3);
        let external = serde_json::to_vec(&expected).unwrap();
        std::fs::write(&path, &external).unwrap();
        assert!(commit_virtual_review_at(&path, &mut live, 42, stale, Face(XboxABXY)).is_err());
        assert_eq!(live, before_store);
        assert_eq!(std::fs::read(&path).unwrap(), external);
        compare(&live, &expected);
        let fresh = open_virtual_review_at(&path, &mut live, 42).unwrap();
        assert_ne!(fresh, stale);
        commit_virtual_review_at(&path, &mut live, 42, fresh, Face(XboxABXY)).unwrap();
        expected["games"]["42"]["face_layout"] = serde_json::to_value(XboxABXY).unwrap();
        compare(&live, &expected);

        // Missing-document revision differs from a newly created (typed
        // default, unknown-bearing) document. Do not clobber it.
        let absent = dir.path().join("absent.json");
        let mut empty = GameVirtualControllerStore::default();
        let missing = open_virtual_review_at(&absent, &mut empty, 42).unwrap();
        let created = br#"{"schema_version":1,"future":{"n":7}}"#;
        std::fs::write(&absent, created).unwrap();
        assert!(commit_virtual_review_at(&absent, &mut empty, 42, missing, Target(Some(DualSense))).is_err());
        assert_eq!(empty, GameVirtualControllerStore::default());
        assert_eq!(std::fs::read(&absent).unwrap(), created);
    }

    #[test]
    fn w34_exact_virtual_review_cas_inheritance_faces_cancel_and_reopen() {
        use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
        use FaceButtonLayout::{NintendoABXY, XboxABXY};
        use VirtualReviewChoice::{Face, Target};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(VIRTUAL_TARGETS_FILENAME);
        let mut live = GameVirtualControllerStore::default();
        live.global_target = Some(Xbox360);
        live.global_face_layout = NintendoABXY;
        assert!(live.set_target(77, DeckUhid));
        save_virtual_store_to_path(&path, &live).unwrap();

        let first = open_virtual_review_at(&path, &mut live, 42).unwrap();
        assert_eq!(first.pref.target, None);
        assert_eq!(first.face_layout(), NintendoABXY);
        let before = std::fs::read(&path).unwrap();
        // Opening a different review (or retiring it with B) never writes.
        let foreign = open_virtual_review_at(&path, &mut live, 77).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(commit_virtual_review_at(&path, &mut live, 42, foreign, Target(Some(DualSense))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Direct arbitrary nth selection, not a cyclic sequence.
        commit_virtual_review_at(&path, &mut live, 42, first, Target(Some(DualSense))).unwrap();
        assert_eq!(read_virtual_store_strict(&path).unwrap(), live);
        assert_eq!(live.get(42).target, Some(DualSense));
        assert_eq!(live.get(42).face_layout, None);
        assert_eq!(live.get(77).target, Some(DeckUhid));
        let written = std::fs::read(&path).unwrap();
        assert!(commit_virtual_review_at(&path, &mut live, 42, first, Target(Some(XboxSeries))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), written);
        let reopen = open_virtual_review_at(&path, &mut live, 42).unwrap();
        assert_eq!(reopen.pref.target, Some(DualSense));
        commit_virtual_review_at(&path, &mut live, 42, reopen, Target(None)).unwrap();
        assert_eq!(live.resolved_target(42, DeckUhid), Xbox360);
        let review = open_virtual_review_at(&path, &mut live, 42).unwrap();
        commit_virtual_review_at(&path, &mut live, 42, review, Face(XboxABXY)).unwrap();
        let review = open_virtual_review_at(&path, &mut live, 42).unwrap();
        assert_eq!(review.face_layout(), XboxABXY);
        commit_virtual_review_at(&path, &mut live, 42, review, Face(NintendoABXY)).unwrap();
        assert_eq!(live.get(42).face_layout, Some(NintendoABXY));
        let stale = open_virtual_review_at(&path, &mut live, 42).unwrap();
        let mut disk = live.clone();
        disk.global_target = Some(XboxSeries);
        save_virtual_store_to_path(&path, &disk).unwrap();
        let external = std::fs::read(&path).unwrap();
        assert!(commit_virtual_review_at(&path, &mut live, 42, stale, Face(XboxABXY)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), external);
        assert_ne!(live, disk);
        let fresh = open_virtual_review_at(&path, &mut live, 42).unwrap();
        assert_eq!(live, disk);
        assert_ne!(fresh, stale);
        std::fs::write(&path, b"invalid").unwrap();
        assert!(commit_virtual_review_at(&path, &mut live, 42, fresh, Face(XboxABXY)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
        assert_eq!(live, disk);
        assert!(open_virtual_review_at(&path, &mut live, 42).is_err());
    }

    #[test]
    fn controller_feedback_is_scoped_to_the_failed_game_and_cleared_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"fixture").unwrap();
        let mut store = GameVirtualControllerStore::default();
        let before = store.clone();
        let change = |s: &mut GameVirtualControllerStore| s.set_face_layout(42, FaceButtonLayout::NintendoABXY);
        assert_eq!(game_save_receipt(42, commit_virtual_change_at(&blocker.join("game.json"), &mut store, change)), None);
        assert!(game_save_failed(42));
        assert_eq!(store, before);
        assert!(!game_save_failed(7));
        assert_eq!(game_save_receipt(7, Ok(())), Some(()));
        assert!(game_save_failed(42));
        assert_eq!(game_save_receipt(42, commit_virtual_change_at(&dir.path().join("game.json"), &mut store, change)), Some(true));
        assert!(!game_save_failed(42));
    }

    #[test]
    fn all_locales_use_the_catalog_for_explicit_and_inherited_controller_targets() {
        // The i18n selector is process-global. Run this one case in its own
        // test process so concurrent UI tests never see a different language.
        const CHILD: &str = "AURORA_TEST_SLOT10_CONTROLLER_LOCALES";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().expect("named test thread").to_owned();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.as_str()]).env(CHILD, "1").output().unwrap();
            assert!(result.status.success(), "{}{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            return;
        }
        let mut categories = std::collections::BTreeSet::new();
        let layout_ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for lang in i18n::Lang::ALL {
            i18n::set_language(lang);
            let category = t!("Controller");
            assert!(categories.insert(category), "missing/distinct category for {}", lang.code());
            for target in EmulatedDevice::ARMADA_IP_TARGETS {
                let value = format!("{category}: {} ({})", target.label(), target.inputplumber_target_id());
                assert_eq!(format_target_row_value(Some(target), EmulatedDevice::DeckUhid), value);
                assert_eq!(format_target_row_value(None, target), t!("Follow global ({target})", target = value));
                for (choice, global, short) in [
                    (Some(target), EmulatedDevice::DeckUhid, target.label()),
                    (None, target, t!("Global settings")),
                ] {
                    let (status, detail) = format_target_property_readout(choice, Some(global), false);
                    assert_eq!(status, short);
                    assert!(!status.contains(target.inputplumber_target_id()));
                    assert!(detail.contains(&format_target_row_value(choice, global)));
                    assert!(detail.contains(&target_capability_summary(target)));
                    assert!(detail.contains(target_capability_hint(target)));
                    let failure = t!("Could not save the controller setting. The previous mapping is still active.");
                    assert!(!detail.contains(failure));
                    let (failed_status, failed_detail) = format_target_property_readout(choice, Some(global), true);
                    assert_eq!(failed_status, status);
                    assert_eq!(failed_detail, format!("{failure}\n{detail}"));
                    // Same measured, unlimited-wrap galley used by the actual
                    // properties body; verify narrow and normal logical widths
                    // and UI scale, including the failure's longer first line.
                    let mut out = layout_ctx.run_ui(egui::RawInput::default(), |ui| {
                        use crate::bigpicture::steam_skin::{SpPalette, SpTypography};
                        for scale in [1.0, 1.25, 1.42, 1.5] {
                            let value = ui.painter().layout_no_wrap(status.to_owned(),
                                ui::widgets::font(SpTypography::FIELD_LABEL * scale), SpPalette::FIELD_LABEL);
                            // 250 logical px well minus its label/glyph padding.
                            assert!(value.size().x <= 202.0 * scale, "short status: {status}");
                            let wide = layout_target_property_detail(ui.painter(), failed_detail.clone(), scale, 1007.0 * scale);
                            let narrow = layout_target_property_detail(ui.painter(), failed_detail.clone(), scale, 200.0 * scale);
                            for galley in [&wide, &narrow] {
                                assert!(!galley.elided);
                                assert_eq!(galley.text(), failed_detail.as_str());
                                assert!(galley.rows.len() >= failed_detail.lines().count());
                                assert!(galley.size().y.is_finite() && galley.size().y > 0.0);
                            }
                            assert!(narrow.size().y >= wide.size().y);
                        }
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn property_labels_distinguish_explicit_equal_value_from_inherited_unknown() {
        let target = EmulatedDevice::DeckUhid;
        let (default, unresolved) = format_target_property_readout(None, None, false);
        assert_eq!(default, t!("Global settings"));
        assert!(unresolved.contains(t!("Not verified")));
        assert!(!unresolved.contains(target.label()));
        let (inherited, resolved) = format_target_property_readout(None, Some(target), false);
        let (explicit, chosen) = format_target_property_readout(Some(target), None, false);
        assert_eq!(inherited, default);
        assert_eq!(explicit, target.label());
        assert!(resolved.contains(target.inputplumber_target_id()));
        assert!(chosen.contains(target.inputplumber_target_id()));
        assert_ne!(resolved, chosen);
        let face = FaceButtonLayout::XboxABXY;
        assert_eq!(face_property_scope(false, None), t!("Global settings"));
        assert_eq!(face_property_scope(false, Some(face)), t!("Per-game override"));
        assert_eq!(face_property_scope(true, None), t!("Per-game override"));
        let ctx = egui::Context::default();
        let detail = format!("{unresolved}\n{}", "LongUnbrokenFixtureDeviceName".repeat(12));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.42, 1.5] {
                let width = 122.0 * scale;
                let g = layout_target_property_detail(ui.painter(), detail.clone(), scale, width);
                assert!(!g.elided && g.size().x <= width + 1.0);
                assert_eq!(g.text(), detail);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn virtual_target_is_read_only_and_does_not_mutate_active_game_app_id() {
        let prev = client::pads::active_game_app_id();
        client::pads::set_active_game_app_id(0);
        let _ = virtual_target(730);
        let _ = virtual_target(440);
        assert_eq!(client::pads::active_game_app_id(), 0);
        client::pads::set_active_game_app_id(570);
        let _ = virtual_target(730);
        assert_eq!(client::pads::active_game_app_id(), 570);
        client::pads::set_active_game_app_id(prev);
    }

    #[test]
    fn w52_global_target_and_face_updates_preserve_per_game_overrides_on_disk() {
        use EmulatedDevice::{DeckUhid, DualSense, Xbox360, XboxSeries};
        use FaceButtonLayout::{NintendoABXY, XboxABXY};

        let dir = tempfile::tempdir().expect("synthetic controller prefs dir");
        let path = dir.path().join(VIRTUAL_TARGETS_FILENAME);
        let mut store = GameVirtualControllerStore {
            global_target: Some(Xbox360),
            global_face_layout: XboxABXY,
            ..Default::default()
        };
        assert!(store.set_target(42, DualSense));
        assert!(store.set_face_layout(42, NintendoABXY));
        save_virtual_store_to_path(&path, &store).expect("initial save");

        commit_virtual_change_at(&path, &mut store, |s| {
            s.global_target = Some(XboxSeries);
            s.global_face_layout = XboxABXY;
        }).expect("global target update");

        let reloaded = load_virtual_store_from_path(&path);
        assert_eq!(reloaded.per_game_target_override(42), Some(DualSense));
        assert_eq!(reloaded.resolved_target(42, DeckUhid), DualSense);
        assert_eq!(reloaded.get(42).face_layout, Some(NintendoABXY));
        assert_eq!(reloaded.effective_face_layout(42), NintendoABXY);
        assert_eq!(reloaded.per_game_target_override(77), None);
        assert_eq!(reloaded.resolved_target(77, DeckUhid), XboxSeries);
        assert_eq!(reloaded.effective_face_layout(77), XboxABXY);

        // Clearing game 42 target falls back to updated global without losing its face override.
        let mut store = reloaded;
        commit_virtual_change_at(&path, &mut store, |s| {
            assert!(s.set_target_override(42, None));
        }).expect("clear per-game target");
        let after_clear = load_virtual_store_from_path(&path);
        assert_eq!(after_clear.per_game_target_override(42), None);
        assert_eq!(after_clear.resolved_target(42, DeckUhid), XboxSeries);
        assert_eq!(after_clear.get(42).face_layout, Some(NintendoABXY));
        assert_eq!(after_clear.effective_face_layout(42), NintendoABXY);
    }

    #[test]
    fn m29r_stale_undo_matching_saved_is_pruned_and_refused_by_select_previous() {
        let visit = Visit { owner: 1, game: 7, opened: 42 };
        let other = BindingChoice::Template(TemplateChoice::Installed(
            "previous.vdf".to_owned().try_into().unwrap(),
        ));
        let mut state = Selection::default();
        state.bind(visit, &BindingChoice::Auto);
        state.items = catalog(Vec::new());

        // Stale undo identical to saved is pruned and refused.
        state.undo = Some(BindingChoice::Auto);
        assert!(state.prune_stale_undo(&BindingChoice::Auto));
        assert!(state.undo.is_none());

        state.undo = Some(BindingChoice::Auto);
        assert!(!state.select_previous());
        assert!(state.undo.is_none() && state.preview.is_none());

        // External LocalFile/Workshop undo targets are never restorable.
        for external in [
            BindingChoice::LocalFile("external.vdf".into()),
            BindingChoice::Workshop(99),
        ] {
            state.undo = Some(external);
            assert!(state.prune_stale_undo(&BindingChoice::Auto));
            assert!(state.undo.is_none());
        }

        // Legitimate uncataloged undo survives pruning and exposes restoring_uncataloged_preview.
        state.undo = Some(other.clone());
        assert!(!state.prune_stale_undo(&BindingChoice::Auto));
        assert!(state.select_previous());
        let item = state.preview.as_ref().unwrap().clone();
        assert!(state.restoring_uncataloged_preview(&item));
        assert!(!state.restoring_uncataloged_preview(&Item {
            choice: BindingChoice::Auto,
            title: String::new(),
            kind: String::new(),
        }));
        // Once the choice appears in items, catalog identity owns it again.
        state.items.push(Item { choice: other, title: "Listed".into(), kind: "Xbox".into() });
        assert!(!state.restoring_uncataloged_preview(&item));
    }

    #[test]
    fn m54m_refreshed_layout_same_choice_cannot_use_repeated_confirm_or_old_visit() {
        let app = Visit { owner: 51, game: 42, opened: 12 };
        let other = Visit { game: 43, opened: 13, ..app };
        let saved = BindingChoice::Auto;
        let choice = BindingChoice::Community(81);
        let first = Item { choice: choice.clone(), title: "Same layout".into(), kind: "pad-a".into() };
        let updated = Item { kind: "pad-b".into(), ..first.clone() };
        let off = FamilyToggles { xbox:false, playstation:false, switch_pro:false, generic:false };
        let on = FamilyToggles { xbox:true, ..off.clone() };
        let mut state = Selection::default();
        assert!(state.bind(app,&saved));
        state.items = vec![first.clone()];
        assert!(state.select(0));
        assert!(state.describe_choice(&choice).ends_with("pad-a"));
        assert_eq!(InputModeState::resolve(1,&off),InputModeState::ConflictAllFamiliesOff);
        assert!(describe(&saved,1,&off).contains(InputModeState::ConflictAllFamiliesOff.layout_inactive_note().unwrap()));

        // Same ordinal, choice ID and visible title, but a newly presented
        // controller kind. Repeated confirmation of the old review cannot
        // commit even when no permission or saved-value change occurred.
        state.items = vec![updated.clone()];
        assert!(state.describe_choice(&choice).ends_with("pad-b"));
        for _ in 0..3 {
            assert!(!state.commit(app,&saved,|_| panic!("old catalog review wrote")));
        }
        assert_eq!(state.saved,saved);
        assert!(state.undo.is_none());
        assert_eq!(state.preview.as_ref().map(|i| i.kind.as_str()),Some("pad-a"));
        assert!(state.bind(other,&saved));
        assert!(state.items.is_empty() && state.preview.is_none());
        assert!(!state.commit(other,&saved,|_| panic!("retired game review wrote")));
        assert!(state.bind(Visit {opened:14,..app},&saved));
        let reopened = Visit {opened:14,..app};
        state.items=vec![updated];
        assert!(state.select(0));
        assert!(!state.commit(app,&saved,|_| panic!("old visit wrote")));
        // A separately reselected live option remains usable, not a newly
        // permanent disabled item. Count actual synthetic writer invocations.
        assert_eq!(InputModeState::resolve(1,&on),InputModeState::SteamInputActive);
        assert!(InputModeState::resolve(1,&on).layout_inactive_note().is_none());
        let writes=std::cell::Cell::new(0);
        assert!(state.commit(reopened,&saved,|desired| {
            assert_eq!(desired,&choice);
            writes.set(writes.get()+1);
            true
        }));
        assert!(!state.commit(reopened,&choice,|_| panic!("duplicate confirm wrote")));
        assert_eq!(writes.get(),1);
        assert!(state.select_previous());
        assert!(state.commit(reopened,&choice,|desired| *desired==saved));
        assert!(!state.select_previous());
        assert_eq!(state.saved,saved);
    }

}
