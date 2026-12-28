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
// the setter's return. Keep one bounded, game-scoped visible failure receipt;
// do not claim that an uncommitted mapping is active.
thread_local! {
    static LAYOUT_SAVE_FAILURE: std::cell::Cell<Option<Visit>> = const { std::cell::Cell::new(None) };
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

pub(in crate::bigpicture) fn layout_save_failed_for(visit: Visit) -> bool {
    LAYOUT_SAVE_FAILURE.get() == Some(visit)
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
fn read_virtual_store_strict(path: &Path) -> std::io::Result<GameVirtualControllerStore> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "virtual controller preferences unavailable");
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(GameVirtualControllerStore::default()),
        Err(err) => return Err(err),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_VIRTUAL_TARGETS_BYTES as u64 {
        return Err(invalid());
    }
    let raw = std::fs::read(path)?;
    if raw.len() > MAX_VIRTUAL_TARGETS_BYTES { return Err(invalid()); }
    let store: GameVirtualControllerStore = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    if store.schema_version != VIRTUAL_TARGETS_SCHEMA_VERSION || store.games.contains_key(&0) {
        return Err(invalid());
    }
    Ok(store)
}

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

fn virtual_store() -> &'static Mutex<GameVirtualControllerStore> {
    static STORE: OnceLock<Mutex<GameVirtualControllerStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(load_virtual_store_from_path(&virtual_targets_path())))
}

// The caller holds the store lock through persistence: do not expose a mapping
// the launcher cannot read if the write fails.
fn commit_virtual_change_at<R>(
    path: &Path,
    live: &mut GameVirtualControllerStore,
    change: impl FnOnce(&mut GameVirtualControllerStore) -> R,
) -> std::io::Result<R> {
    if read_virtual_store_strict(path)? != *live {
        return Err(std::io::Error::other("virtual controller preferences changed"));
    }
    let mut next = live.clone();
    let result = change(&mut next);
    if next != *live {
        save_virtual_store_to_path(path, &next)?;
        if read_virtual_store_strict(path)? != next {
            return Err(std::io::Error::other("virtual controller preference readback differs"));
        }
        *live = next;
    }
    Ok(result)
}

fn commit_virtual_change<R>(change: impl FnOnce(&mut GameVirtualControllerStore) -> R) -> std::io::Result<R> {
    let mut live = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    commit_virtual_change_at(&virtual_targets_path(), &mut live, change)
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
}
impl VirtualReviewSnapshot {
    fn new(store: &GameVirtualControllerStore, app_id: model::AppId) -> Self {
        Self { app_id, pref: store.get(app_id), global_target: store.global_target,
            global_face_layout: store.global_face_layout }
    }
    pub(in crate::bigpicture) fn face_layout(self) -> FaceButtonLayout {
        resolve_face_layout(self.pref.face_layout, self.global_face_layout)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bigpicture) enum VirtualReviewChoice {
    Target(Option<EmulatedDevice>),
    Face(FaceButtonLayout),
}

fn open_virtual_review_at(path: &Path, live: &mut GameVirtualControllerStore, app_id: model::AppId)
    -> std::io::Result<VirtualReviewSnapshot> {
    if app_id == 0 { return Err(std::io::Error::other("invalid game")); }
    // A fresh visit sees actual disk state; no writes on open/cancel.
    *live = read_virtual_store_strict(path)?;
    Ok(VirtualReviewSnapshot::new(live, app_id))
}

pub(in crate::bigpicture) fn virtual_review_snapshot(app_id: model::AppId) -> Option<VirtualReviewSnapshot> {
    let mut live = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    match open_virtual_review_at(&virtual_targets_path(), &mut live, app_id) {
        Ok(snapshot) => Some(snapshot), // Opening is not a successful save receipt.
        Err(error) => game_save_receipt(app_id, Err(error)),
    }
}

fn commit_virtual_review_at(path: &Path, live: &mut GameVirtualControllerStore, app_id: model::AppId,
    expected: VirtualReviewSnapshot, choice: VirtualReviewChoice) -> std::io::Result<()> {
    if app_id == 0 || expected != VirtualReviewSnapshot::new(live, app_id) {
        return Err(std::io::Error::other("stale virtual controller selection"));
    }
    // All writers use the same mutex and disk-CAS helper. One exact value is
    // applied once; no stepping/cycling and no memory publication before reread.
    commit_virtual_change_at(path, live, |next| {
        match choice {
            VirtualReviewChoice::Target(target) => next.set_target_override(app_id, target),
            VirtualReviewChoice::Face(face) => next.set_face_layout(app_id, face),
        }
    }).map(|_| ())
}

pub(in crate::bigpicture) fn commit_virtual_review(app_id: model::AppId, expected: VirtualReviewSnapshot,
    choice: VirtualReviewChoice) -> bool {
    let mut live = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    game_save_receipt(app_id, commit_virtual_review_at(&virtual_targets_path(), &mut live, app_id, expected, choice))
        .is_some()
}

/// Strictly read-only default target read once from `/etc/armada/controller.conf`.
fn armada_default_target() -> EmulatedDevice {
    static DEFAULT_TARGET: OnceLock<EmulatedDevice> = OnceLock::new();
    *DEFAULT_TARGET.get_or_init(|| {
        crate::bigpicture::odin::controller_target::read_default_armada_controller_conf()
            .ok()
            .and_then(|cfg| EmulatedDevice::from_target_id(cfg.controller_type.id_str()))
            .unwrap_or(EmulatedDevice::DeckUhid)
    })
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
    override_target: Option<EmulatedDevice>, global_target: EmulatedDevice, save_failed: bool,
) -> (&'static str, String) {
    let target = override_target.unwrap_or(global_target);
    let value = override_target.map(EmulatedDevice::label).unwrap_or_else(|| t!("Global settings"));
    let mut detail = format!("{}\n{}", format_target_row_value(override_target, global_target),
        target_capability_summary(target));
    let hint = target_capability_hint(target);
    if !detail.contains(hint) {
        detail.push('\n');
        detail.push_str(hint);
    }
    if save_failed {
        detail = format!("{}\n{detail}", t!("Could not save the controller setting. The previous mapping is still active."));
    }
    (value, detail)
}

/// Both parts are derived from one snapshot of the effective controller policy.
/// The shorter row never claims saving succeeded or hides the resolved target.
pub(in crate::bigpicture) fn virtual_target_property_readout(app_id: model::AppId) -> (&'static str, String) {
    let system_default = armada_default_target();
    let guard = virtual_store().lock().unwrap_or_else(|e| e.into_inner());
    let override_target = guard.per_game_target_override(app_id);
    let global_target = guard.effective_global_target(system_default);
    drop(guard);
    format_target_property_readout(override_target, global_target, game_save_failed(app_id))
}

/// Use the ordinary properties description font and unrestricted wrapping.
/// The caller reserves the measured height (not a fixed single-line row).
pub(in crate::bigpicture) fn layout_target_property_detail(
    painter: &egui::Painter, detail: String, scale: f32, width: f32,
) -> std::sync::Arc<egui::Galley> {
    use crate::bigpicture::steam_skin::{SpPalette, SpTypography};
    painter.layout(detail, ui::widgets::font(SpTypography::FIELD_DESC * scale),
        SpPalette::GREYNEUTRAL_12, width)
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

pub(in crate::bigpicture) fn effective_game_face_label(app_id: model::AppId) -> &'static str {
    use client::device_emulation::FaceButtonLayout::{Xbox, Nintendo};
    match client::device_emulation::effective_policy(app_id).face_layout {
        Some(Xbox) => face_layout_label(FaceButtonLayout::XboxABXY),
        Some(Nintendo) => face_layout_label(FaceButtonLayout::NintendoABXY),
        None => face_layout_label(virtual_face_layout(app_id)),
    }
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
    let choice = client::save_custom_layout(account, scope.app, &doc).ok()?;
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
        if self.visit.is_some_and(layout_save_failed_for) {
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

    pub(in crate::bigpicture) fn select_previous(&mut self) -> bool {
        let Some(choice) = self.undo.clone() else { return false };
        self.preview = Some(self.items.iter().find(|e| e.choice == choice).cloned().unwrap_or(Item {
            choice, title: String::new(), kind: String::new(),
        }));
        true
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
            LAYOUT_SAVE_FAILURE.set(Some(visit));
            return false;
        }
        if LAYOUT_SAVE_FAILURE.get() == Some(visit) {
            LAYOUT_SAVE_FAILURE.set(None);
        }
        self.undo = (!restoring && !matches!(self.saved, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)))
            .then(|| self.saved.clone());
        self.saved = item.choice.clone();
        self.preview = None;
        true
    }

    pub(in crate::bigpicture) fn select(&mut self, index: usize) -> bool {
        self.preview = self.items.get(index).cloned();
        self.preview.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(store.cycle_target_override(a, 2), Some(EmulatedDevice::XboxSeries));
        save_virtual_store_to_path(&path, &store).unwrap();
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

        assert!(store.set_face_layout(a, XboxABXY));
        save_virtual_store_to_path(&path, &store).unwrap();
        let mut store = load_virtual_store_from_path(&path);
        assert_eq!(store.get(a).face_layout, Some(XboxABXY));
        assert_eq!(store.effective_face_layout(a), XboxABXY);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(XboxABXY));
        assert_eq!(store.effective_face_layout(b), NintendoABXY);
        assert_eq!(load_saved_face_layout_from_path(&path, b), Some(NintendoABXY));

        assert_eq!(store.cycle_target_override(a, -2), None);
        save_virtual_store_to_path(&path, &store).unwrap();
        let store = load_virtual_store_from_path(&path);
        assert_eq!(store.per_game_target_override(a), None);
        assert_eq!(load_saved_face_layout_from_path(&path, a), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, b), Some(NintendoABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 0), None);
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
                    let (status, detail) = format_target_property_readout(choice, global, false);
                    assert_eq!(status, short);
                    assert!(!status.contains(target.inputplumber_target_id()));
                    assert!(detail.contains(&format_target_row_value(choice, global)));
                    assert!(detail.contains(&target_capability_summary(target)));
                    assert!(detail.contains(target_capability_hint(target)));
                    let failure = t!("Could not save the controller setting. The previous mapping is still active.");
                    assert!(!detail.contains(failure));
                    let (failed_status, failed_detail) = format_target_property_readout(choice, global, true);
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
                    out.textures_delta.clear();
                }
            }
        }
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
}

/// Input/row projection for Steam GameMode Properties > Game Recording. This
/// module has no access to accounts, media, permissions or persistence.
pub(in crate::bigpicture) mod recording_property_input {
    use egui::Id;
    use model::AppId;

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub(in crate::bigpicture) enum RecordingPropertyRow {
        Review, ReviewCancel, Audio, Confirm, AwaitingCancel, Save, Discard, Revoke,
    }

    impl RecordingPropertyRow {
        const ALL: [Self; 8] = [
            Self::Review, Self::ReviewCancel, Self::Audio, Self::Confirm,
            Self::AwaitingCancel, Self::Save, Self::Discard, Self::Revoke,
        ];

        pub(in crate::bigpicture) fn id(self, app_id: AppId) -> Id {
            let tag = match self {
                Self::Review => "bp-game-recording-review",
                Self::ReviewCancel => "bp-game-recording-review-cancel",
                Self::Audio => "bp-game-recording-audio",
                Self::Confirm => "bp-game-recording-confirm",
                Self::AwaitingCancel => "bp-game-recording-awaiting-cancel",
                Self::Save => "bp-game-recording-save-manual",
                Self::Discard => "bp-game-recording-discard-manual",
                Self::Revoke => "bp-game-recording-revoke",
            };
            Id::unique((tag, app_id))
        }
    }

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub(in crate::bigpicture) enum RecordingPropertyRows {
        None,
        Review,
        Confirm { audio_available: bool, audio: bool },
        AwaitingReturn,
        ManualTicket(u64),
        Revoke,
    }

    impl RecordingPropertyRows {
        fn contains(self, row: RecordingPropertyRow) -> bool {
            use RecordingPropertyRow as Row;
            match self {
                Self::None => false,
                Self::Review => row == Row::Review,
                Self::Confirm { audio_available, .. } =>
                    matches!(row, Row::ReviewCancel | Row::Confirm) || audio_available && row == Row::Audio,
                Self::AwaitingReturn => row == Row::AwaitingCancel,
                Self::ManualTicket(_) => matches!(row, Row::Save | Row::Discard),
                Self::Revoke => row == Row::Revoke,
            }
        }

        // A deliberate audio toggle changes what Confirm will grant, so its
        // gesture scope changes, but the still-present Audio row keeps focus.
        pub(in crate::bigpicture) fn focus_scope(self, scope: Id) -> Id {
            scope.with(match self {
                Self::Confirm { audio_available, .. } => Self::Confirm { audio_available, audio: false },
                _ => self,
            })
        }

        pub(in crate::bigpicture) fn should_retire(
            self, focus: Option<Id>, app_id: AppId, previous: Option<Id>, current: Option<Id>,
        ) -> bool {
            RecordingPropertyRow::ALL.into_iter().any(|row| {
                focus == Some(row.id(app_id))
                    && (!self.contains(row) || current.is_none() || previous != current)
            })
        }
    }

    #[derive(Default)]
    pub(in crate::bigpicture) struct RecordingPropertyInput {
        pub current: bool,
        pub manual: bool,
        pub active: bool,
        pub awaiting_return: bool,
        pub confirming: Option<(bool, bool)>,
        pub other_review: bool,
        pub manual_ticket: Option<u64>,
        pub can_revoke: bool,
        pub can_review: bool,
    }

    impl RecordingPropertyInput {
        pub(in crate::bigpicture) fn rows(self) -> RecordingPropertyRows {
            use RecordingPropertyRows as Rows;
            if !self.current {
                Rows::None
            } else if self.awaiting_return {
                // A confirmed return lease is not a new consent prompt.
                Rows::AwaitingReturn
            } else if let Some((audio_available, audio)) = self.confirming {
                Rows::Confirm { audio_available, audio: audio_available && audio }
            } else if let Some(ticket) = self.manual_ticket.filter(|_| self.manual) {
                Rows::ManualTicket(ticket)
            } else if self.can_revoke && (!self.manual || self.active) {
                Rows::Revoke
            } else if self.can_review && !self.active && !self.other_review {
                Rows::Review
            } else {
                Rows::None
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{RecordingPropertyInput as Input, RecordingPropertyRow as Row, RecordingPropertyRows as Rows};
        use egui::Id;

        #[test]
        fn w42_properties_recording_return_and_other_review_never_offer_new_review() {
            assert_eq!(Input { current: true, can_review: true, awaiting_return: true,
                ..Input::default() }.rows(), Rows::AwaitingReturn);
            assert_eq!(Input { current: true, can_review: true, other_review: true,
                ..Input::default() }.rows(), Rows::None);
            assert_eq!(Input { current: true, can_review: true, ..Input::default() }.rows(), Rows::Review);
        }

        #[test]
        fn w42_properties_recording_revocation_then_recovery_never_inherits_active_controls() {
            assert_eq!(Input { manual: true, manual_ticket: Some(7), active: true, can_revoke: true,
                can_review: true, ..Input::default() }.rows(), Rows::None);
            assert_eq!(Input { current: true, manual: true, manual_ticket: Some(7),
                ..Input::default() }.rows(), Rows::ManualTicket(7));
            assert_eq!(Input { current: true, manual: true, can_revoke: true,
                ..Input::default() }.rows(), Rows::None);
            assert_eq!(Input { current: true, manual: true, can_revoke: true, active: true,
                ..Input::default() }.rows(), Rows::Revoke);
            assert_eq!(Input { current: true, can_revoke: true, ..Input::default() }.rows(), Rows::Revoke);
        }

        #[test]
        fn w42_properties_recording_audio_toggle_preserves_focus_but_not_gesture() {
            let scope = Id::new("synthetic-recording-visit");
            let off = Rows::Confirm { audio_available: true, audio: false };
            let on = Rows::Confirm { audio_available: true, audio: true };
            assert_ne!(scope.with(off), scope.with(on));
            assert!(!on.should_retire(Some(Row::Audio.id(42)), 42,
                Some(off.focus_scope(scope)), Some(on.focus_scope(scope))));
        }

        #[test]
        fn w42_properties_recording_retire_only_owned_or_rebound_focus() {
            let old = Some(Id::new((1, Rows::Revoke)));
            let new = Some(Id::new((2, Rows::Revoke)));
            let focus = Some(Row::Revoke.id(42));
            assert!(Rows::None.should_retire(focus, 42, old, None));
            assert!(Rows::Revoke.should_retire(focus, 42, old, new));
            assert!(!Rows::Revoke.should_retire(focus, 42, new, new));
            assert!(!Rows::None.should_retire(focus, 43, old, None));
            assert!(Rows::Confirm { audio_available: false, audio: false }
                .should_retire(Some(Row::Audio.id(42)), 42, new, new));
        }
    }
}
