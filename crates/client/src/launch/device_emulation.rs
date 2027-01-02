//! Per-game handheld device emulation policy for opt-in launch environment
//! overrides.
//!
//! Keeps device emulation strictly opt-in (`NativeOdin3` by default), respects
//! explicit user Launch Options overrides (never clobbering user-supplied
//! `SteamDeck=0`, etc.), leaves `PROTON_USE_WINED3D` and protected graphics /
//! frame-generation / NPU variables untouched, and tracks injected keys in
//! [`DeviceEmulationState`] so exiting or switching games produces zero
//! cross-game bleed.

use super::{UserOptions, is_env_name};
use model::AppId;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const ENV_STEAM_DECK: &str = "SteamDeck";
pub const ENV_STEAM_OS: &str = "SteamOS";
pub const ENV_STEAM_DECK_UPPER: &str = "STEAM_DECK";
pub const ENV_SDL_STEAM_VIRTUAL_PAD: &str = "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD";
pub const ENV_SDL_BUTTON_LABELS: &str = "SDL_GAMECONTROLLER_USE_BUTTON_LABELS";
pub const ENV_PROTON_USE_WINED3D: &str = "PROTON_USE_WINED3D";

/// Exact environment variable names that device emulation must never inject,
/// overwrite, or remove (WineD3D override, Auto-HDR, docked graphics, LSFG-VK,
/// Vela, and NPU controls).
pub const PROTECTED_ENV_VARS: &[&str] = &[
    // WineD3D must remain untouched by device emulation.
    ENV_PROTON_USE_WINED3D,
    // Auto-HDR & docked display graphics variables.
    "DXVK_HDR",
    "PROTON_ENABLE_HDR",
    "ENABLE_HDR_WSI",
    "WINE_ENABLE_HDR",
    "VK_HDR_ENABLE",
    "WAYLANDDRV_PRIMARY_MONITOR",
    "MESA_VK_WSI_PRESENT_MODE",
    "DXVK_FRAME_RATE",
    "DXVK_CONFIG",
    "VKD3D_CONFIG",
    "WINE_FULLSCREEN_FSR",
    "WINE_FULLSCREEN_FSR_STRENGTH",
    "WINE_FULLSCREEN_INTEGER_SCALING",
    "SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY",
    "TU_DEBUG",
    // LSFG-VK / SGSR frame-generation variables.
    "DISABLE_LSFG_SGSR",
    "DISABLE_LSFG_VK",
    "ENABLE_LSFG_VK",
    "ENABLE_LSFG",
    "LSFG_PROCESS",
    "LSFG_MULTIPLIER",
    // Vela frame-generation / upscaling variables.
    "ENABLE_VELA",
    "VELA_ENABLED",
    "VELA_FRAMEGEN",
    "DISABLE_VELA",
    "VELA_MODE",
    // NPU acceleration variables.
    "ENABLE_NPU",
    "DISABLE_NPU",
    "ODIN_NPU_ENABLE",
    "ODIN_NPU_DISABLE",
];

/// Prefix families protected from device emulation injection or removal.
const PROTECTED_ENV_PREFIXES: &[&str] = &["LSFG_", "VELA_", "ODIN_NPU_", "NPU_"];

/// Returns `true` when `key` belongs to the protected set (`PROTON_USE_WINED3D`,
/// Auto-HDR, docked graphics, LSFG-VK, Vela, or NPU variables) and must never
/// be injected, overwritten, or cleared by device emulation.
pub fn is_protected_env_var(key: &str) -> bool {
    PROTECTED_ENV_VARS.contains(&key)
        || PROTECTED_ENV_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

/// Face-button labeling convention mapped to `SDL_GAMECONTROLLER_USE_BUTTON_LABELS`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaceButtonLayout {
    /// Positional Xbox / Steam Deck face layout (`SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0`).
    #[default]
    Xbox,
    /// Physical Nintendo / Odin face labels (`SDL_GAMECONTROLLER_USE_BUTTON_LABELS=1`).
    Nintendo,
}

impl FaceButtonLayout {
    /// Value to assign to `SDL_GAMECONTROLLER_USE_BUTTON_LABELS`.
    pub const fn sdl_button_labels_value(self) -> &'static str {
        match self {
            Self::Xbox => "0",
            Self::Nintendo => "1",
        }
    }
}

/// Per-game handheld device emulation preset.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceEmulationPreset {
    /// Native Odin 3 identity: no Steam Deck / SteamOS spoofing injected.
    #[default]
    NativeOdin3,
    /// Valve Steam Deck OLED identity (`SteamDeck=1`, `SteamOS=1`, `STEAM_DECK=1`).
    SteamDeckOled,
    /// Valve Steam Deck LCD identity (`SteamDeck=1`, `SteamOS=1`, `STEAM_DECK=1`).
    SteamDeckLcd,
    /// Generic Linux handheld identity (`SteamOS=1` without Steam Deck hardware lock-in).
    GenericLinuxHandheld,
    /// User-defined custom key/value emulation overrides.
    Custom,
}

impl DeviceEmulationPreset {
    /// Human-readable label for UI display.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::NativeOdin3 => "Native Odin 3",
            Self::SteamDeckOled => "Steam Deck OLED",
            Self::SteamDeckLcd => "Steam Deck LCD",
            Self::GenericLinuxHandheld => "Generic Linux Handheld",
            Self::Custom => "Custom",
        }
    }

    /// Default face-button layout implied by this preset, if any.
    pub const fn default_face_layout(self) -> Option<FaceButtonLayout> {
        match self {
            Self::NativeOdin3 | Self::Custom => None,
            Self::SteamDeckOled | Self::SteamDeckLcd | Self::GenericLinuxHandheld => {
                Some(FaceButtonLayout::Xbox)
            }
        }
    }

    /// Whether this preset emulates a Valve Steam Deck (`SteamDeck=1`).
    pub const fn is_steam_deck(self) -> bool {
        matches!(self, Self::SteamDeckOled | Self::SteamDeckLcd)
    }

    /// Whether this preset advertises a SteamOS handheld environment (`SteamOS=1`).
    pub const fn emulates_steamos(self) -> bool {
        matches!(
            self,
            Self::SteamDeckOled | Self::SteamDeckLcd | Self::GenericLinuxHandheld
        )
    }

    /// Nominal target display refresh rate (Hz) associated with the emulated device.
    pub const fn target_refresh_hz(self) -> Option<u16> {
        match self {
            Self::SteamDeckOled => Some(90),
            Self::SteamDeckLcd => Some(60),
            Self::NativeOdin3 | Self::GenericLinuxHandheld | Self::Custom => None,
        }
    }
}

/// Per-game handheld device emulation policy.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DeviceEmulationPolicy {
    #[serde(default)]
    pub preset: DeviceEmulationPreset,
    /// Optional face-button label override. When `None`, the preset's
    /// [`DeviceEmulationPreset::default_face_layout`] is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face_layout: Option<FaceButtonLayout>,
    /// Custom environment overrides used when `preset == DeviceEmulationPreset::Custom`.
    /// Protected variables and invalid env names are filtered out during resolution.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_env: BTreeMap<String, String>,
}

impl DeviceEmulationPolicy {
    pub fn native_odin3() -> Self {
        Self::default()
    }

    pub fn from_preset(preset: DeviceEmulationPreset) -> Self {
        Self {
            preset,
            ..Self::default()
        }
    }

    pub fn with_face_layout(mut self, layout: FaceButtonLayout) -> Self {
        self.face_layout = Some(layout);
        self
    }

    pub fn custom(custom_env: BTreeMap<String, String>) -> Self {
        Self {
            preset: DeviceEmulationPreset::Custom,
            face_layout: None,
            custom_env,
        }
    }

    /// Returns `true` when this policy equals the opt-in-off default (`NativeOdin3`
    /// with no face layout or custom env overrides).
    pub fn is_default(&self) -> bool {
        self.preset == DeviceEmulationPreset::NativeOdin3
            && self.face_layout.is_none()
            && self.custom_env.is_empty()
    }

    /// Effective face-button layout for this policy, if any.
    pub fn effective_face_layout(&self) -> Option<FaceButtonLayout> {
        self.face_layout.or_else(|| self.preset.default_face_layout())
    }

    /// Compute the raw opt-in environment overrides for this policy before
    /// filtering against user Launch Options.
    ///
    /// Protected variables (`PROTON_USE_WINED3D`, Auto-HDR, LSFG-VK, Vela, NPU)
    /// and invalid variable names/values are never emitted.
    pub fn base_env_overrides(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        match self.preset {
            DeviceEmulationPreset::NativeOdin3 => {}
            DeviceEmulationPreset::SteamDeckOled | DeviceEmulationPreset::SteamDeckLcd => {
                out.insert(ENV_STEAM_DECK.to_string(), "1".to_string());
                out.insert(ENV_STEAM_OS.to_string(), "1".to_string());
                out.insert(ENV_STEAM_DECK_UPPER.to_string(), "1".to_string());
                out.insert(ENV_SDL_STEAM_VIRTUAL_PAD.to_string(), "1".to_string());
            }
            DeviceEmulationPreset::GenericLinuxHandheld => {
                out.insert(ENV_STEAM_OS.to_string(), "1".to_string());
            }
            DeviceEmulationPreset::Custom => {
                for (key, value) in &self.custom_env {
                    if is_valid_emulation_entry(key, value) {
                        out.insert(key.clone(), value.clone());
                    }
                }
            }
        }

        if let Some(layout) = self.effective_face_layout() {
            // For Custom preset, respect an explicit SDL_GAMECONTROLLER_USE_BUTTON_LABELS
            // in custom_env unless face_layout was explicitly set.
            if self.preset != DeviceEmulationPreset::Custom
                || self.face_layout.is_some()
                || !out.contains_key(ENV_SDL_BUTTON_LABELS)
            {
                out.insert(
                    ENV_SDL_BUTTON_LABELS.to_string(),
                    layout.sdl_button_labels_value().to_string(),
                );
            }
        }

        out
    }

    /// Compute exact opt-in launch environment overrides while respecting
    /// explicit user override keys (e.g. from Launch Options).
    pub fn resolve_env_with_user_overrides(
        &self,
        user_override_keys: &BTreeSet<String>,
    ) -> BTreeMap<String, String> {
        self.base_env_overrides()
            .into_iter()
            .filter(|(key, _)| !user_override_keys.contains(key) && !is_protected_env_var(key))
            .collect()
    }

    /// Compute exact opt-in launch environment overrides while respecting
    /// explicit overrides in a Steam Launch Options string (such as
    /// `SteamDeck=0 %command%` or `env -u SteamDeck %command%`).
    pub fn resolve_env_for_launch_options(
        &self,
        user_launch_options: &str,
    ) -> BTreeMap<String, String> {
        let user_keys = extract_user_override_keys(user_launch_options);
        self.resolve_env_with_user_overrides(&user_keys)
    }
}

fn is_valid_emulation_entry(key: &str, value: &str) -> bool {
    is_env_name(key)
        && !key.chars().any(char::is_control)
        && !value.chars().any(|c| c.is_control() && c != '\t')
        && !matches!(key, "AURORA_ODIN_SESSION" | "AURORA_LAUNCH_REVISION")
        && !key.starts_with("STEAM_COMPAT_")
        && !is_protected_env_var(key)
}

/// Extract all environment variable keys explicitly controlled by a user's
/// Launch Options string, including:
/// - Leading `KEY=VALUE` assignments before `%command%`
/// - Wrapper-embedded `KEY=VALUE` arguments (e.g. `env SteamDeck=0 %command%`)
/// - Explicit `env -u KEY`, `env -uKEY`, or `env --unset=KEY` removals
pub fn extract_user_override_keys(user_launch_options: &str) -> BTreeSet<String> {
    let opts = UserOptions::parse(user_launch_options);
    let mut keys = BTreeSet::new();

    for (key, _) in &opts.env {
        keys.insert(key.clone());
    }

    let mut iter = opts.wrapper.iter().peekable();
    while let Some(arg) = iter.next() {
        if arg == "-u" || arg == "--unset" {
            if let Some(name) = iter.next() {
                if is_env_name(name) {
                    keys.insert(name.clone());
                }
            }
            continue;
        }
        if let Some(name) = arg.strip_prefix("--unset=") {
            if is_env_name(name) {
                keys.insert(name.to_string());
            }
            continue;
        }
        if let Some(name) = arg.strip_prefix("-u") {
            if !name.is_empty() && is_env_name(name) {
                keys.insert(name.to_string());
            }
            continue;
        }
        if let Some((name, _)) = arg.split_once('=') {
            if is_env_name(name) {
                keys.insert(name.to_string());
            }
        }
    }

    keys
}

/// Tracks device-emulation environment keys injected for the currently active
/// game so exiting a game or switching directly to another game cleanly removes
/// (or restores) every injected key with zero cross-game bleed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceEmulationState {
    active_game: Option<String>,
    active_preset: Option<DeviceEmulationPreset>,
    applied_keys: BTreeSet<String>,
    previous_values: BTreeMap<String, Option<String>>,
}

impl DeviceEmulationState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_game(&self) -> Option<&str> {
        self.active_game.as_deref()
    }

    pub fn active_preset(&self) -> Option<DeviceEmulationPreset> {
        self.active_preset
    }

    pub fn applied_keys(&self) -> &BTreeSet<String> {
        &self.applied_keys
    }

    pub fn is_active(&self) -> bool {
        self.active_game.is_some()
    }

    /// Apply `policy` for `game_key` onto `env`, respecting explicit overrides in
    /// `user_launch_options`.
    ///
    /// If another game was previously active, [`Self::clear_from_env`] runs first
    /// so no keys bleed across games. Returns the exact map of keys injected for
    /// this launch.
    pub fn apply_to_env(
        &mut self,
        game_key: impl Into<String>,
        policy: &DeviceEmulationPolicy,
        user_launch_options: &str,
        env: &mut BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.clear_from_env(env);

        let overrides = policy.resolve_env_for_launch_options(user_launch_options);
        for (key, value) in &overrides {
            if is_protected_env_var(key) {
                continue;
            }
            let prev = env.get(key).cloned();
            self.previous_values.insert(key.clone(), prev);
            self.applied_keys.insert(key.clone());
            env.insert(key.clone(), value.clone());
        }

        self.active_game = Some(game_key.into());
        self.active_preset = Some(policy.preset);
        overrides
    }

    /// Convenience wrapper around [`Self::apply_to_env`] for a Steam [`AppId`],
    /// loading the stored per-game policy if none is passed explicitly.
    pub fn apply_for_app_to_env(
        &mut self,
        app_id: AppId,
        policy: &DeviceEmulationPolicy,
        user_launch_options: &str,
        env: &mut BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.apply_to_env(format!("app:{app_id}"), policy, user_launch_options, env)
    }

    /// Cleanly remove all emulation keys previously injected into `env`
    /// (restoring any pre-existing baseline values) and reset active state.
    ///
    /// Protected variables and keys not injected by device emulation are never
    /// modified. Safe to call repeatedly (idempotent).
    pub fn clear_from_env(&mut self, env: &mut BTreeMap<String, String>) {
        for key in &self.applied_keys {
            if is_protected_env_var(key) {
                continue;
            }
            match self.previous_values.get(key) {
                Some(Some(old_value)) => {
                    env.insert(key.clone(), old_value.clone());
                }
                _ => {
                    env.remove(key);
                }
            }
        }
        self.applied_keys.clear();
        self.previous_values.clear();
        self.active_game = None;
        self.active_preset = None;
    }

    /// Apply `policy` onto a child [`Command`], respecting both
    /// `user_launch_options` and any environment variables already configured on
    /// `cmd`.
    ///
    /// Tracks the exact injected keys so [`Self::clear_from_command`] can strip
    /// them if needed.
    pub fn apply_to_command(
        &mut self,
        game_key: impl Into<String>,
        policy: &DeviceEmulationPolicy,
        user_launch_options: &str,
        cmd: &mut Command,
    ) -> BTreeMap<String, String> {
        self.applied_keys.clear();
        self.previous_values.clear();

        let mut blocked = extract_user_override_keys(user_launch_options);
        for (existing_key, _) in cmd.get_envs() {
            if let Some(key_str) = existing_key.to_str() {
                blocked.insert(key_str.to_string());
            }
        }

        let overrides = policy.resolve_env_with_user_overrides(&blocked);
        for (key, value) in &overrides {
            if is_protected_env_var(key) {
                continue;
            }
            cmd.env(key, value);
            self.applied_keys.insert(key.clone());
            self.previous_values.insert(key.clone(), None);
        }

        self.active_game = Some(game_key.into());
        self.active_preset = Some(policy.preset);
        overrides
    }

    /// Remove all tracked emulation keys from `cmd` and reset active state.
    pub fn clear_from_command(&mut self, cmd: &mut Command) {
        for key in &self.applied_keys {
            if !is_protected_env_var(key) {
                cmd.env_remove(key);
            }
        }
        self.applied_keys.clear();
        self.previous_values.clear();
        self.active_game = None;
        self.active_preset = None;
    }
}

/// In-memory store for per-game device emulation policies.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicyStore {
    policies: BTreeMap<AppId, DeviceEmulationPolicy>,
}

impl PolicyStore {
    pub fn load(&mut self, values: BTreeMap<AppId, DeviceEmulationPolicy>) {
        self.policies = values
            .into_iter()
            .filter(|(id, p)| *id != 0 && !p.is_default())
            .collect();
    }

    pub fn save(&self) -> BTreeMap<AppId, DeviceEmulationPolicy> {
        self.policies.clone()
    }

    pub fn get(&self, app_id: AppId) -> DeviceEmulationPolicy {
        self.policies.get(&app_id).cloned().unwrap_or_default()
    }

    /// Update the stored policy for `app_id`. Returns `true` if the effective
    /// policy changed.
    pub fn set(&mut self, app_id: AppId, policy: DeviceEmulationPolicy) -> bool {
        if app_id == 0 {
            return false;
        }
        let prev = if policy.is_default() {
            self.policies.remove(&app_id)
        } else {
            self.policies.insert(app_id, policy.clone())
        };
        prev.unwrap_or_default() != policy
    }
}

/// Aurora-owned JSON filename for per-game device emulation policies.
/// Stored strictly inside Aurora's own config directory (never Steam VDFs).
pub const STORE_FILE_NAME: &str = "device-emulation.json";

const MAX_POLICY_FILE_BYTES: u64 = 256 * 1024;
static POLICY_FILE_LOCK: Mutex<()> = Mutex::new(());

fn is_policy_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn validate_policy_path(path: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let parent = path.parent().ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    for (entry, directory) in [(parent, true), (path, false)] {
        match std::fs::symlink_metadata(entry) {
            Ok(meta) => {
                if is_policy_symlink_or_reparse(&meta)
                    || (if directory { !meta.is_dir() } else { !meta.is_file() })
                {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "invalid device-emulation policy path",
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_policy_document(path: &Path) -> std::io::Result<PolicyDocument> {
    use std::io::{Error, ErrorKind};
    validate_policy_path(path)?;
    #[cfg(unix)]
    let open = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
    };
    #[cfg(not(unix))]
    let open = std::fs::File::open(path);
    let file = match open {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(PolicyDocument::new()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "device-emulation path is not a file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_POLICY_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_POLICY_FILE_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "device-emulation policy file too large"));
    }
    let payload = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(payload).map_err(|e| Error::new(ErrorKind::InvalidData, e))
}

/// The only fields editable by the native device picker. Custom is a saved
/// policy, not a new option that can be re-created without its editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DevicePreferenceChange {
    Preset(DeviceEmulationPreset),
    Face(Option<FaceButtonLayout>),
}

type PolicyDocument = serde_json::Map<String, serde_json::Value>;

fn decode_policy_document(
    doc: &PolicyDocument,
) -> std::io::Result<BTreeMap<AppId, DeviceEmulationPolicy>> {
    use std::io::{Error, ErrorKind};
    let mut policies = BTreeMap::new();
    for (k, v) in doc {
        let app_id = k.parse::<AppId>().map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        let policy = serde_json::from_value(v.clone())
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        if policies.insert(app_id, policy).is_some() {
            return Err(Error::new(ErrorKind::InvalidData, "duplicate device-emulation app id"));
        }
    }
    Ok(policies)
}

fn read_policies_strict(path: &Path) -> std::io::Result<BTreeMap<AppId, DeviceEmulationPolicy>> {
    let mut policies = decode_policy_document(&read_policy_document(path)?)?;
    policies.retain(|id, policy| *id != 0 && !policy.is_default());
    Ok(policies)
}

/// Strict snapshot for an explicit editor. Missing is default; damaged is not.
pub fn read_device_preference_at(path: &Path, app_id: AppId) -> std::io::Result<DeviceEmulationPolicy> {
    if app_id == 0 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let _lock = POLICY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(read_policies_strict(path)?.remove(&app_id).unwrap_or_default())
}

/// Call under POLICY_FILE_LOCK. Edits only the chosen field and reads back the
/// entire atomic write before returning values that can be published.
fn edit_device_preference_locked(
    path: &Path,
    app_id: AppId,
    expected: &DeviceEmulationPolicy,
    change: DevicePreferenceChange,
) -> std::io::Result<(bool, BTreeMap<AppId, DeviceEmulationPolicy>)> {
    use std::io::{Error, ErrorKind};
    if app_id == 0 || change == DevicePreferenceChange::Preset(DeviceEmulationPreset::Custom) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut doc = read_policy_document(path)?;
    let policies = decode_policy_document(&doc)?;
    let actual = policies.get(&app_id).cloned().unwrap_or_default();
    if &actual != expected {
        return Err(Error::new(ErrorKind::WouldBlock, "device-emulation preference changed"));
    }
    let unchanged = match change {
        DevicePreferenceChange::Preset(preset) => actual.preset == preset,
        DevicePreferenceChange::Face(face) => actual.face_layout == face,
    };
    if unchanged {
        return Ok((false, policies));
    }
    let key = doc.keys().find(|k| k.parse::<AppId>() == Ok(app_id))
        .cloned().unwrap_or_else(|| app_id.to_string());
    let entry = doc.entry(key.clone()).or_insert_with(|| serde_json::Value::Object(PolicyDocument::new()))
        .as_object_mut().ok_or_else(|| Error::from(ErrorKind::InvalidData))?;
    // Leave adjacent settings, unknown keys and every other app's entry intact.
    let value = |v| Error::new(ErrorKind::InvalidData, v);
    match change {
        DevicePreferenceChange::Preset(preset) => {
            entry.insert("preset".into(), serde_json::to_value(preset).map_err(value)?);
        }
        DevicePreferenceChange::Face(Some(face)) => {
            entry.insert("face_layout".into(), serde_json::to_value(face).map_err(value)?);
        }
        DevicePreferenceChange::Face(None) => { entry.remove("face_layout"); }
    }
    if entry.is_empty() {
        doc.remove(&key);
    }
    let payload = serde_json::to_vec_pretty(&doc).map_err(value)?;
    if payload.len() as u64 > MAX_POLICY_FILE_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    validate_policy_path(path)?;
    crate::store::write_private(path, &payload)?;
    let verified = read_policy_document(path)?;
    if verified != doc {
        return Err(Error::new(ErrorKind::InvalidData, "device-emulation readback differs"));
    }
    Ok((true, decode_policy_document(&verified)?))
}

/// Save an editor selection against the policy it actually opened on. Contrast
/// with apply_for_launch: this updates saved preferences, not a live process.
pub fn save_device_preference(
    app_id: AppId,
    expected: &DeviceEmulationPolicy,
    change: DevicePreferenceChange,
) -> std::io::Result<bool> {
    let _lock = POLICY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (changed, verified) = edit_device_preference_locked(&store_path(), app_id, expected, change)?;
    POLICIES.lock().unwrap_or_else(|e| e.into_inner()).load(verified);
    if changed {
        crate::preferences_changed();
    }
    Ok(changed)
}


/// Path to Aurora's per-game device emulation JSON store.
pub fn store_path() -> PathBuf {
    crate::store::config_dir().join(STORE_FILE_NAME)
}

/// Read persisted per-game device emulation policies from an Aurora JSON file.
/// Missing or unreadable files gracefully yield an empty map without mutating disk.
pub fn load_policies_from_path(path: &Path) -> BTreeMap<AppId, DeviceEmulationPolicy> {
    read_policies_strict(path).unwrap_or_default()
}

/// Atomically persist per-game device emulation policies to an Aurora JSON file
/// (private permissions, symlink-safe). Never touches Steam VDF files.
pub fn save_policies_to_path(
    path: &Path,
    policies: &BTreeMap<AppId, DeviceEmulationPolicy>,
) -> std::io::Result<()> {
    validate_policy_path(path)?;
    let filtered: BTreeMap<AppId, &DeviceEmulationPolicy> = policies
        .iter()
        .filter(|(id, p)| **id != 0 && !p.is_default())
        .map(|(id, p)| (*id, p))
        .collect();
    let payload = serde_json::to_vec_pretty(&filtered)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::store::write_private(path, &payload)
}

/// Read a single game's persisted policy from `path`, defaulting to `NativeOdin3`.
pub fn persisted_policy_at(path: &Path, app_id: AppId) -> DeviceEmulationPolicy {
    if app_id == 0 {
        return DeviceEmulationPolicy::native_odin3();
    }
    load_policies_from_path(path)
        .remove(&app_id)
        .unwrap_or_default()
}

/// Update and persist a single game's policy in `path`. Returns `Ok(true)` if
/// the stored policy changed. Serializes read-modify-write transactions and
/// fails closed on corrupt existing JSON rather than wiping neighbor entries.
pub fn persist_policy_at(
    path: &Path,
    app_id: AppId,
    value: DeviceEmulationPolicy,
) -> std::io::Result<bool> {
    let _lock = POLICY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = PolicyStore::default();
    store.load(read_policies_strict(path)?);
    let changed = store.set(app_id, value);
    if changed || !path.is_file() {
        save_policies_to_path(path, &store.save())?;
    }
    Ok(changed)
}

#[cfg(test)]
mod w19_device_preference_tests {
    use super::*;

    fn edit(
        path: &Path, app: AppId, expected: &DeviceEmulationPolicy, change: DevicePreferenceChange,
    ) -> std::io::Result<(bool, BTreeMap<AppId, DeviceEmulationPolicy>)> {
        let _lock = POLICY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        edit_device_preference_locked(path, app, expected, change)
    }

    #[test]
    fn w19_device_prefs_scoped_save_cold_read_and_reset_preserve_others() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STORE_FILE_NAME);
        std::fs::write(&path, br#"{
            "42":{"preset":"custom","face_layout":"nintendo","custom_env":{"SYNTHETIC":"1"},"future":"keep"},
            "77":{"preset":"steam_deck_lcd","future":true}
        }"#).unwrap();
        let before = read_device_preference_at(&path, 42).unwrap();
        let (changed, first) = edit(&path, 42, &before, DevicePreferenceChange::Preset(DeviceEmulationPreset::SteamDeckOled)).unwrap();
        assert!(changed);
        assert_eq!(first[&42].face_layout, Some(FaceButtonLayout::Nintendo));
        assert_eq!(first[&42].custom_env, before.custom_env);
        assert_eq!(first[&77].preset, DeviceEmulationPreset::SteamDeckLcd);
        let (_, second) = edit(&path, 42, &first[&42], DevicePreferenceChange::Face(None)).unwrap();
        assert_eq!(second[&42].face_layout, None);
        assert_eq!(second[&42].custom_env, before.custom_env);
        let cold = cold_policy_store(&path);
        assert_eq!(cold.get(42), second[&42]);
        let raw = read_policy_document(&path).unwrap();
        assert_eq!(raw["42"]["future"], serde_json::json!("keep"));
        assert_eq!(raw["77"]["future"], serde_json::json!(true));
        assert!(!raw["42"].as_object().unwrap().contains_key("face_layout"));
    }

    #[test]
    fn w19_device_prefs_damaged_file_and_changed_base_do_not_write() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STORE_FILE_NAME);
        let expected = DeviceEmulationPolicy::default();
        let face = DevicePreferenceChange::Face(Some(FaceButtonLayout::Xbox));
        let bad = br#"{"42":{"bad":"x"},"77":"corrupt"}"#;
        std::fs::write(&path, bad).unwrap();
        assert_eq!(edit(&path, 42, &expected, face).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&path).unwrap(), bad.to_vec());
        std::fs::write(&path, b"{}").unwrap();
        edit(&path, 42, &expected, face).unwrap();
        let good = std::fs::read(&path).unwrap();
        assert_eq!(
            edit(&path, 42, &expected, DevicePreferenceChange::Face(None)).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
        );
        assert_eq!(std::fs::read(&path).unwrap(), good);
        assert_eq!(read_device_preference_at(&path, 42).unwrap().face_layout, Some(FaceButtonLayout::Xbox));
    }

    #[test]
    fn w19_device_prefs_concurrent_same_base_one_wins() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(STORE_FILE_NAME);
        let expected = DeviceEmulationPolicy::default();
        let preset = DevicePreferenceChange::Preset(DeviceEmulationPreset::SteamDeckLcd);
        let face = DevicePreferenceChange::Face(Some(FaceButtonLayout::Nintendo));
        let (one, two) = std::thread::scope(|s| {
            let one = s.spawn(|| edit(&path, 42, &expected, preset));
            let two = s.spawn(|| edit(&path, 42, &expected, face));
            (one.join().unwrap(), two.join().unwrap())
        });
        assert_ne!(one.is_ok(), two.is_ok());
        let winner = if one.is_ok() { preset } else { face };
        let saved = read_device_preference_at(&path, 42).unwrap();
        match winner {
            DevicePreferenceChange::Preset(preset) => assert_eq!(saved.preset, preset),
            DevicePreferenceChange::Face(face) => assert_eq!(saved.face_layout, face),
        }
    }
}

fn cold_policy_store(path: &Path) -> PolicyStore {
    let mut store = PolicyStore::default();
    store.load(load_policies_from_path(path));
    store
}

// Hydrate before the first read *or write*, including launches without an open UI.
// An explicit load after a Preferences save replaces this same in-memory store.
static POLICIES: std::sync::LazyLock<Mutex<PolicyStore>> =
    std::sync::LazyLock::new(|| Mutex::new(cold_policy_store(&store_path())));

static ACTIVE_EMULATION: Mutex<Option<ActiveEmulation>> = Mutex::new(None);
#[cfg(test)]
pub(crate) static EMULATION_TEST_LOCK: Mutex<()> = Mutex::new(());

struct ActiveEmulation {
    state: DeviceEmulationState,
    owner: Option<LaunchOwner>,
}

struct LaunchOwner {
    app: AppId,
    generation: Arc<()>,
    child: Option<u32>,
}

impl LaunchOwner {
    fn new(app: AppId) -> Self {
        Self { app, generation: Arc::new(()), child: None }
    }

    fn owns(&self, generation: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.generation, generation)
    }

    fn claim(&mut self, app: AppId, pid: u32) -> Option<Arc<()>> {
        if self.app != app || self.child != Some(pid) { return None; }
        self.child = None; // The owned Child has one terminal consumer.
        Some(Arc::clone(&self.generation))
    }
}

fn retire_owned(active: &mut Option<ActiveEmulation>, generation: &Arc<()>) {
    if active.as_ref().and_then(|entry| entry.owner.as_ref()).is_some_and(|owner| owner.owns(generation)) {
        *active = None;
    }
}

/// Pre-spawn failures retire this publication. Successful spawns transfer
/// that exact identity to the owned Child waiter.
#[must_use]
pub struct EmulationExit {
    generation: Option<Arc<()>>,
}

impl EmulationExit {
    pub(crate) fn spawned(mut self, child: &std::process::Child) {
        let Some(generation) = self.generation.take() else { return; };
        let mut active = ACTIVE_EMULATION.lock().unwrap();
        if let Some(owner) = active.as_mut().and_then(|entry| entry.owner.as_mut())
            .filter(|owner| owner.owns(&generation))
        {
            owner.child = Some(child.id());
        }
    }

    /// Take only the publication bound to this live, owned Child, before the
    /// waiter can reap it. AppID alone cannot identify a newer same-app run.
    pub fn for_child(app: AppId, child: &std::process::Child) -> Option<Self> {
        let generation = ACTIVE_EMULATION.lock().unwrap().as_mut()?.owner.as_mut()?.claim(app, child.id())?;
        Some(Self { generation: Some(generation) })
    }
}

impl Drop for EmulationExit {
    fn drop(&mut self) {
        if let Some(generation) = self.generation.take() {
            retire_owned(&mut ACTIVE_EMULATION.lock().unwrap(), &generation);
        }
    }
}

pub fn load(values: BTreeMap<AppId, DeviceEmulationPolicy>) {
    POLICIES.lock().unwrap().load(values);
}

pub fn save() -> BTreeMap<AppId, DeviceEmulationPolicy> {
    POLICIES.lock().unwrap().save()
}

pub fn policy(app_id: AppId) -> DeviceEmulationPolicy {
    POLICIES.lock().unwrap().get(app_id)
}

/// Resolve from the lazily hydrated store. Invalid app IDs never touch the filesystem.
pub fn effective_policy(app_id: AppId) -> DeviceEmulationPolicy {
    if app_id == 0 {
        return DeviceEmulationPolicy::native_odin3();
    }
    policy(app_id)
}

pub fn set_policy(app_id: AppId, value: DeviceEmulationPolicy) {
    let _file_lock = POLICY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (prev, snapshot) = {
        let mut guard = POLICIES.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.get(app_id);
        let changed = guard.set(app_id, value);
        (prev, changed.then(|| guard.save()))
    };
    if let Some(snapshot) = snapshot {
        if save_policies_to_path(&store_path(), &snapshot).is_ok() {
            crate::preferences_changed();
        } else {
            // Roll back in-memory state when durable persistence fails so
            // launches never diverge silently from disk.
            let mut guard = POLICIES.lock().unwrap_or_else(|e| e.into_inner());
            guard.set(app_id, prev);
        }
    }
}

pub fn set_preset(app_id: AppId, preset: DeviceEmulationPreset) {
    set_policy(app_id, DeviceEmulationPolicy::from_preset(preset));
}

pub fn clear_policy(app_id: AppId) {
    set_policy(app_id, DeviceEmulationPolicy::native_odin3());
}

/// Apply `policy` onto a game spawn `Command` and record active emulation state
/// for post-exit cleanup. Respects existing `cmd` envs, user Launch Options,
/// and all protected graphics / Auto-HDR / LSFG / Vela / NPU variables.
pub fn apply_for_launch(
    app_id: AppId,
    policy: &DeviceEmulationPolicy,
    user_launch_options: &str,
    cmd: &mut Command,
) -> BTreeMap<String, String> {
    let mut state = DeviceEmulationState::new();
    let injected = state.apply_to_command(
        format!("app:{app_id}"),
        policy,
        user_launch_options,
        cmd,
    );
    *ACTIVE_EMULATION.lock().unwrap() = Some(ActiveEmulation { state, owner: None });
    injected
}

pub(crate) fn apply_for_scoped_launch(
    app_id: AppId, policy: &DeviceEmulationPolicy, user_launch_options: &str, cmd: &mut Command,
) -> EmulationExit {
    let mut state = DeviceEmulationState::new();
    let _ = state.apply_to_command(format!("app:{app_id}"), policy, user_launch_options, cmd);
    let owner = LaunchOwner::new(app_id);
    let generation = Arc::clone(&owner.generation);
    *ACTIVE_EMULATION.lock().unwrap() = Some(ActiveEmulation { state, owner: Some(owner) });
    EmulationExit { generation: Some(generation) }
}

/// Clear active device-emulation launch state after `app_id` exits (or fails to
/// spawn), guaranteeing zero cross-game state bleed.
pub fn clear_after_exit(app_id: AppId) {
    let expected = format!("app:{app_id}");
    let mut guard = ACTIVE_EMULATION.lock().unwrap();
    if guard
        .as_ref()
        .is_some_and(|entry| entry.state.active_game() == Some(expected.as_str()))
    {
        *guard = None;
    }
}

/// Return a snapshot of the currently active device-emulation launch state.
pub fn active_state_snapshot() -> DeviceEmulationState {
    ACTIVE_EMULATION.lock().unwrap().as_ref()
        .map(|entry| entry.state.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;


    #[test]
    fn m54s_scoped_game_to_shortcut_keeps_each_wrapped_command_owned() {
        let _serial = EMULATION_TEST_LOCK.lock().unwrap();
        let mut policies = PolicyStore::default();
        let oled = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let custom = DeviceEmulationPolicy::custom(BTreeMap::from([
            ("SYNTHETIC_GAME_MAPPING".into(), "only-c".into()),
            ("STEAM_COMPAT_DATA_PATH".into(), "must-not-replace".into()),
        ]));
        assert!(policies.set(42, oled.clone()));
        assert!(policies.set(99, custom.clone()));
        let inspect = |cmd: &Command| {
            cmd.get_envs().map(|(k,v)| (k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()))).collect::<BTreeMap<_,_>>()
        };
        let game = |app: u32, name: &str, opts: &str, policy: DeviceEmulationPolicy| {
            let options = UserOptions::parse(opts);
            let dir = PathBuf::from(format!("synthetic/{name}/cwd"));
            let mut command = Command::new(format!("synthetic/{name}/game"));
            command.current_dir(&dir).args(["--existing", "two words"])
                .env("STEAM_COMPAT_DATA_PATH", format!("synthetic/{name}/prefix"))
                .env("DXVK_HDR", "1").env_remove("SYNTHETIC_REMOVED");
            let mut cmd = options.wrap(command);
            let guard = apply_for_scoped_launch(app, &policy, opts, &mut cmd);
            assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
            assert_eq!(cmd.get_program(), OsStr::new("synthetic-wrapper"));
            let argv: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert_eq!(argv, vec![String::from("--local"), format!("synthetic/{name}/game"),
                "--existing".into(), "two words".into()]);
            (cmd, guard)
        };
        let (a, old) = game(42, "a", "SteamOS=0 env_unused=1 synthetic-wrapper --local %command%",
            policies.get(42));
        let a_env = inspect(&a);
        assert_eq!(a_env[ENV_STEAM_OS].as_deref(), Some("0"));
        assert_eq!(a_env[ENV_STEAM_DECK].as_deref(), Some("1"));
        assert_eq!(a_env[ENV_SDL_STEAM_VIRTUAL_PAD].as_deref(), Some("1"));

        // A distinct non-Steam shortcut has no saved device policy. Its own
        // explicit label mapping and prefix are not the previous game's.
        let (b, current) = game(77, "b",
            "SDL_GAMECONTROLLER_USE_BUTTON_LABELS=1 synthetic-wrapper --local %command%",
            policies.get(77));
        let b_env = inspect(&b);
        assert_eq!(b_env, BTreeMap::from([
            ("STEAM_COMPAT_DATA_PATH".into(), Some("synthetic/b/prefix".into())),
            ("DXVK_HDR".into(), Some("1".into())),
            ("SYNTHETIC_REMOVED".into(), None),
            (ENV_SDL_BUTTON_LABELS.into(), Some("1".into())),
        ]));
        assert_eq!(active_state_snapshot().active_game(), Some("app:77"));
        assert!(active_state_snapshot().applied_keys().is_empty());
        drop(old); // Earlier pre-spawn cancellation cannot retire B.
        assert_eq!(active_state_snapshot().active_game(), Some("app:77"));
        assert_eq!(inspect(&a), a_env);
        assert_eq!(inspect(&b), b_env);
        let (c, next) = game(99, "c", "synthetic-wrapper --local %command%",
            policies.get(99));
        assert_eq!(inspect(&c), BTreeMap::from([
            ("STEAM_COMPAT_DATA_PATH".into(), Some("synthetic/c/prefix".into())),
            ("DXVK_HDR".into(), Some("1".into())),
            ("SYNTHETIC_REMOVED".into(), None),
            ("SYNTHETIC_GAME_MAPPING".into(), Some("only-c".into())),
        ]));
        drop(current);
        assert_eq!(active_state_snapshot().active_game(), Some("app:99"));
        assert_eq!(active_state_snapshot().applied_keys(), &BTreeSet::from(["SYNTHETIC_GAME_MAPPING".into()]));
        drop(next);
        assert!(!active_state_snapshot().is_active());
        assert_eq!(inspect(&a), a_env);
        assert_eq!(inspect(&b), b_env);
        assert_eq!(policies.get(42), oled);
        assert_eq!(policies.get(99), custom);
        assert!(policies.get(77).is_default());
    }

    #[test]
    fn m33c_emulation_exit_is_bound_to_the_exact_spawn_in_either_order() {
        let entry = |app, pid| {
            let mut owner = LaunchOwner::new(app);
            owner.child = pid;
            ActiveEmulation { state: DeviceEmulationState::new(), owner: Some(owner) }
        };
        for newer_first in [false, true] {
            let mut old = entry(42, Some(7));
            let old_owner = old.owner.as_mut().unwrap();
            assert!(old_owner.claim(9, 7).is_none());
            assert!(old_owner.claim(42, 8).is_none());
            let old_waiter = old_owner.claim(42, 7).unwrap();
            assert!(old_owner.claim(42, 7).is_none());
            let mut active = Some(entry(42, Some(8)));
            let current = active.as_mut().unwrap().owner.as_mut().unwrap();
            let new_waiter = current.claim(42, 8).unwrap();
            if newer_first {
                retire_owned(&mut active, &new_waiter);
                assert!(active.is_none());
                retire_owned(&mut active, &old_waiter);
            } else {
                retire_owned(&mut active, &old_waiter);
                assert!(active.as_ref().unwrap().owner.as_ref().unwrap().owns(&new_waiter));
                retire_owned(&mut active, &new_waiter);
            }
            assert!(active.is_none());
        }

        let mut active = Some(entry(42, None));
        let before_spawn = active.as_ref().unwrap().owner.as_ref().unwrap().generation.clone();
        retire_owned(&mut active, &before_spawn);
        assert!(active.is_none(), "a failed preflight and failed spawn use the same owner");
        active = Some(entry(99, Some(9)));
        retire_owned(&mut active, &before_spawn);
        assert_eq!(active.unwrap().owner.unwrap().app, 99);
    }

    fn baseline_with_protected_vars() -> BTreeMap<String, String> {
        BTreeMap::from([
            // Auto-HDR & docked graphics
            ("DXVK_HDR".into(), "1".into()),
            ("PROTON_ENABLE_HDR".into(), "1".into()),
            ("ENABLE_HDR_WSI".into(), "1".into()),
            ("WINE_ENABLE_HDR".into(), "1".into()),
            ("VK_HDR_ENABLE".into(), "1".into()),
            // LSFG-VK / SGSR
            ("DISABLE_LSFG_SGSR".into(), "0".into()),
            ("ENABLE_LSFG_VK".into(), "1".into()),
            ("LSFG_MULTIPLIER".into(), "2".into()),
            // Vela
            ("ENABLE_VELA".into(), "1".into()),
            ("VELA_MODE".into(), "performance".into()),
            // NPU
            ("ENABLE_NPU".into(), "1".into()),
            ("ODIN_NPU_ENABLE".into(), "1".into()),
            ("ODIN_NPU_PROFILE".into(), "balanced".into()),
            // WineD3D
            ("PROTON_USE_WINED3D".into(), "1".into()),
            // Ordinary unrelated session var
            ("HOME".into(), "/home/odin".into()),
        ])
    }

    #[test]
    fn native_odin3_preset_is_strictly_opt_in_and_emits_nothing_by_default() {
        let policy = DeviceEmulationPolicy::native_odin3();
        assert!(policy.is_default());
        assert_eq!(policy.preset, DeviceEmulationPreset::NativeOdin3);
        assert!(policy.resolve_env_for_launch_options("").is_empty());

        // Optional Nintendo face layout override works on NativeOdin3 without spoofing Steam Deck.
        let nintendo = policy.with_face_layout(FaceButtonLayout::Nintendo);
        let env = nintendo.resolve_env_for_launch_options("");
        assert_eq!(env.len(), 1);
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );
        assert!(!env.contains_key(ENV_STEAM_DECK));
        assert!(!env.contains_key(ENV_STEAM_OS));
        assert!(!env.contains_key(ENV_STEAM_DECK_UPPER));
        assert!(!env.contains_key(ENV_PROTON_USE_WINED3D));
    }

    #[test]
    fn steam_deck_oled_and_lcd_presets_emit_exact_overrides() {
        for preset in [
            DeviceEmulationPreset::SteamDeckOled,
            DeviceEmulationPreset::SteamDeckLcd,
        ] {
            let policy = DeviceEmulationPolicy::from_preset(preset);
            let env = policy.resolve_env_for_launch_options("");
            assert_eq!(env.get(ENV_STEAM_DECK).map(String::as_str), Some("1"));
            assert_eq!(env.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
            assert_eq!(env.get(ENV_STEAM_DECK_UPPER).map(String::as_str), Some("1"));
            assert_eq!(
                env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
                Some("0")
            );
            assert!(!env.contains_key(ENV_PROTON_USE_WINED3D));
            assert_eq!(env.get(ENV_SDL_STEAM_VIRTUAL_PAD).map(String::as_str), Some("1"));
            assert_eq!(env.len(), 5);
        }

        assert_eq!(DeviceEmulationPreset::SteamDeckOled.target_refresh_hz(), Some(90));
        assert_eq!(DeviceEmulationPreset::SteamDeckLcd.target_refresh_hz(), Some(60));
    }

    #[test]
    fn first_policy_read_preserves_saved_other_titles_and_override_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE_NAME);
        let preset = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        persist_policy_at(&path, 42, preset.clone()).unwrap();
        let fresh = cold_policy_store(&path);
        assert_eq!(fresh.get(42), preset);
        assert_eq!(fresh.get(7), DeviceEmulationPolicy::native_odin3());
        assert!(!preset.resolve_env_for_launch_options("SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD=0 %command%").contains_key(ENV_SDL_STEAM_VIRTUAL_PAD));
    }

    #[test]
    fn generic_linux_handheld_sets_steamos_without_steam_deck_flags() {
        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::GenericLinuxHandheld);
        let env = policy.resolve_env_for_launch_options("");
        assert_eq!(env.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("0")
        );
        assert!(!env.contains_key(ENV_STEAM_DECK));
        assert!(!env.contains_key(ENV_STEAM_DECK_UPPER));
        assert!(!env.contains_key(ENV_PROTON_USE_WINED3D));
        assert_eq!(env.len(), 2);
    }

    #[test]
    fn face_button_layout_switches_between_nintendo_and_xbox_labels() {
        let deck_nintendo = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled)
            .with_face_layout(FaceButtonLayout::Nintendo);
        let env_n = deck_nintendo.resolve_env_for_launch_options("");
        assert_eq!(
            env_n.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );

        let deck_xbox = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled)
            .with_face_layout(FaceButtonLayout::Xbox);
        let env_x = deck_xbox.resolve_env_for_launch_options("");
        assert_eq!(
            env_x.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn custom_preset_emits_valid_keys_and_blocks_protected_and_invalid_entries() {
        let custom_env = BTreeMap::from([
            ("SteamDeck".into(), "1".into()),
            ("CUSTOM_DEVICE_TAG".into(), "odin3-custom".into()),
            // Protected vars must be ignored even in Custom preset:
            ("PROTON_USE_WINED3D".into(), "0".into()),
            ("DXVK_HDR".into(), "0".into()),
            ("PROTON_ENABLE_HDR".into(), "0".into()),
            ("DISABLE_LSFG_SGSR".into(), "1".into()),
            ("LSFG_FLOW_SCALE".into(), "0.5".into()),
            ("ENABLE_VELA".into(), "0".into()),
            ("VELA_QUALITY".into(), "low".into()),
            ("ENABLE_NPU".into(), "0".into()),
            ("ODIN_NPU_MODE".into(), "off".into()),
            // Invalid env names / null bytes must be ignored:
            ("123_INVALID".into(), "x".into()),
            ("BAD\0KEY".into(), "x".into()),
            ("VALID_KEY".into(), "bad\0val".into()),
        ]);
        let policy = DeviceEmulationPolicy::custom(custom_env)
            .with_face_layout(FaceButtonLayout::Nintendo);
        let resolved = policy.resolve_env_for_launch_options("");

        assert_eq!(resolved.get("SteamDeck").map(String::as_str), Some("1"));
        assert_eq!(
            resolved.get("CUSTOM_DEVICE_TAG").map(String::as_str),
            Some("odin3-custom")
        );
        assert_eq!(
            resolved.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );
        assert_eq!(resolved.len(), 3);
    }

    #[test]
    fn user_launch_option_overrides_always_take_precedence() {
        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);

        // Direct leading KEY=VALUE override: SteamDeck=0 must never be clobbered.
        let resolved = policy.resolve_env_for_launch_options(
            "SteamDeck=0 SDL_GAMECONTROLLER_USE_BUTTON_LABELS=1 %command% -fullscreen",
        );
        assert!(!resolved.contains_key(ENV_STEAM_DECK));
        assert!(!resolved.contains_key(ENV_SDL_BUTTON_LABELS));
        assert_eq!(resolved.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(
            resolved.get(ENV_STEAM_DECK_UPPER).map(String::as_str),
            Some("1")
        );

        // Wrapper-embedded KEY=VALUE and env -u / --unset overrides.
        let resolved_wrapper = policy.resolve_env_for_launch_options(
            "env -u SteamOS --unset=STEAM_DECK gamemoderun SteamDeck=0 %command%",
        );
        assert!(!resolved_wrapper.contains_key(ENV_STEAM_DECK));
        assert!(!resolved_wrapper.contains_key(ENV_STEAM_OS));
        assert!(!resolved_wrapper.contains_key(ENV_STEAM_DECK_UPPER));
        assert_eq!(
            resolved_wrapper
                .get(ENV_SDL_BUTTON_LABELS)
                .map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn protected_hdr_lsfg_vela_npu_and_wined3d_vars_are_preserved_across_lifecycle() {
        let baseline = baseline_with_protected_vars();
        let mut env = baseline.clone();
        let mut state = DeviceEmulationState::new();

        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        state.apply_to_env("app:1091500", &policy, "", &mut env);

        // Emulation keys were injected.
        assert_eq!(env.get(ENV_STEAM_DECK).map(String::as_str), Some("1"));
        assert_eq!(env.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(env.get(ENV_STEAM_DECK_UPPER).map(String::as_str), Some("1"));
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("0")
        );

        // Every baseline protected var is preserved intact.
        for (k, v) in &baseline {
            assert_eq!(env.get(k), Some(v), "protected/baseline var {k} altered");
        }

        // Exiting the game removes all injected emulation keys and leaves baseline intact.
        state.clear_from_env(&mut env);
        assert_eq!(env, baseline);
        assert!(!state.is_active());
        assert!(state.applied_keys().is_empty());
    }

    #[test]
    fn switching_games_has_zero_cross_game_bleed() {
        let baseline = baseline_with_protected_vars();
        let mut env = baseline.clone();
        let mut state = DeviceEmulationState::new();

        // Game A: Steam Deck OLED
        let game_a_policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        state.apply_for_app_to_env(1001, &game_a_policy, "", &mut env);
        assert_eq!(state.active_game(), Some("app:1001"));
        assert_eq!(state.active_preset(), Some(DeviceEmulationPreset::SteamDeckOled));
        assert_eq!(env.get(ENV_STEAM_DECK).map(String::as_str), Some("1"));
        assert_eq!(env.get(ENV_STEAM_DECK_UPPER).map(String::as_str), Some("1"));

        // Switch directly to Game B: Generic Linux Handheld (no SteamDeck / STEAM_DECK).
        let game_b_policy =
            DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::GenericLinuxHandheld)
                .with_face_layout(FaceButtonLayout::Nintendo);
        state.apply_for_app_to_env(2002, &game_b_policy, "", &mut env);
        assert_eq!(state.active_game(), Some("app:2002"));
        assert_eq!(
            state.active_preset(),
            Some(DeviceEmulationPreset::GenericLinuxHandheld)
        );
        assert!(!env.contains_key(ENV_STEAM_DECK));
        assert!(!env.contains_key(ENV_STEAM_DECK_UPPER));
        assert_eq!(env.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );

        // Switch directly to Game C: Custom preset with a custom key.
        let game_c_policy = DeviceEmulationPolicy::custom(BTreeMap::from([(
            "HANDHELD_CUSTOM_PROFILE".into(),
            "deck_compat".into(),
        )]));
        state.apply_for_app_to_env(3003, &game_c_policy, "", &mut env);
        assert!(!env.contains_key(ENV_STEAM_OS));
        assert!(!env.contains_key(ENV_SDL_BUTTON_LABELS));
        assert_eq!(
            env.get("HANDHELD_CUSTOM_PROFILE").map(String::as_str),
            Some("deck_compat")
        );

        // Switch directly to Game D: NativeOdin3 -> zero emulation keys remain.
        let game_d_policy = DeviceEmulationPolicy::native_odin3();
        state.apply_for_app_to_env(4004, &game_d_policy, "", &mut env);
        assert_eq!(env, baseline);
        assert!(state.applied_keys().is_empty());

        // Exit Game D (and verify idempotent second clear).
        state.clear_from_env(&mut env);
        state.clear_from_env(&mut env);
        assert_eq!(env, baseline);
        assert!(!state.is_active());
    }

    #[test]
    fn clear_from_env_restores_pre_existing_non_user_baseline_value() {
        let mut env = BTreeMap::from([
            (ENV_SDL_BUTTON_LABELS.to_string(), "1".to_string()),
            ("DXVK_HDR".to_string(), "1".to_string()),
        ]);
        let mut state = DeviceEmulationState::new();
        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckLcd);

        state.apply_to_env("app:500", &policy, "", &mut env);
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("0")
        );
        assert_eq!(env.get(ENV_STEAM_DECK).map(String::as_str), Some("1"));

        state.clear_from_env(&mut env);
        // Restored original baseline value instead of deleting it; removed newly injected keys.
        assert_eq!(
            env.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );
        assert!(!env.contains_key(ENV_STEAM_DECK));
        assert_eq!(env.get("DXVK_HDR").map(String::as_str), Some("1"));
    }

    #[test]
    fn apply_and_clear_on_command_respects_existing_and_user_overrides() {
        let mut cmd = Command::new("/not-run");
        cmd.env("SteamDeck", "0")
            .env("DXVK_HDR", "1")
            .env("PROTON_USE_WINED3D", "1");

        let mut state = DeviceEmulationState::new();
        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let injected = state.apply_to_command("app:777", &policy, "SteamOS=0 %command%", &mut cmd);

        // SteamDeck was already on cmd, SteamOS was in user launch options -> neither clobbered.
        assert!(!injected.contains_key(ENV_STEAM_DECK));
        assert!(!injected.contains_key(ENV_STEAM_OS));
        assert_eq!(
            injected.get(ENV_STEAM_DECK_UPPER).map(String::as_str),
            Some("1")
        );
        assert_eq!(
            injected.get(ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("0")
        );

        let envs: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            envs.get(OsStr::new("SteamDeck")).and_then(|v| v.as_deref()),
            Some(OsStr::new("0"))
        );
        assert_eq!(
            envs.get(OsStr::new("DXVK_HDR")).and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );
        assert_eq!(
            envs.get(OsStr::new("PROTON_USE_WINED3D"))
                .and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );
        assert_eq!(
            envs.get(OsStr::new("STEAM_DECK")).and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );

        // Clearing removes only the keys we injected, never SteamDeck=0 or protected vars.
        state.clear_from_command(&mut cmd);
        let after: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            after.get(OsStr::new("SteamDeck")).and_then(|v| v.as_deref()),
            Some(OsStr::new("0"))
        );
        assert_eq!(
            after.get(OsStr::new("DXVK_HDR")).and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );
        assert_eq!(
            after.get(OsStr::new("STEAM_DECK")).and_then(|v| v.as_deref()),
            None
        );
        assert_eq!(
            after
                .get(OsStr::new("SDL_GAMECONTROLLER_USE_BUTTON_LABELS"))
                .and_then(|v| v.as_deref()),
            None
        );
    }

    #[test]
    fn policy_store_roundtrip_and_serde_serialization() {
        let mut store = PolicyStore::default();
        let oled = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let custom = DeviceEmulationPolicy::custom(BTreeMap::from([(
            "SteamDeck".into(),
            "1".into(),
        )]))
        .with_face_layout(FaceButtonLayout::Nintendo);

        assert!(!store.set(0, oled.clone()));
        assert!(store.set(100, oled.clone()));
        assert!(!store.set(100, oled.clone()));
        assert!(store.set(200, custom.clone()));

        let saved = store.save();
        assert_eq!(saved.len(), 2);

        let json = serde_json::to_string(&saved).expect("serialize policies");
        let decoded: BTreeMap<AppId, DeviceEmulationPolicy> =
            serde_json::from_str(&json).expect("deserialize policies");
        assert_eq!(decoded, saved);

        let mut restored = PolicyStore::default();
        restored.load(decoded);
        assert_eq!(restored.get(100), oled);
        assert_eq!(restored.get(200), custom);
        assert_eq!(restored.get(999), DeviceEmulationPolicy::native_odin3());

        // Resetting back to default removes the entry from storage.
        assert!(restored.set(100, DeviceEmulationPolicy::native_odin3()));
        assert_eq!(restored.save().len(), 1);
    }

    #[test]
    fn aurora_json_store_persists_per_game_presets_without_touching_vdf() {
        let dir = tempfile::tempdir().unwrap();
        let store_file = dir.path().join(STORE_FILE_NAME);
        let vdf_file = dir.path().join("config.vdf");
        let vdf_original = b"\"InstallConfigStore\" { \"Software\" {} }\n";
        std::fs::write(&vdf_file, vdf_original).unwrap();

        // Missing file defaults to NativeOdin3.
        assert_eq!(
            persisted_policy_at(&store_file, 553420),
            DeviceEmulationPolicy::native_odin3()
        );

        let oled = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let lcd = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckLcd);
        let generic =
            DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::GenericLinuxHandheld);

        assert!(persist_policy_at(&store_file, 553420, oled.clone()).unwrap());
        assert!(!persist_policy_at(&store_file, 553420, oled.clone()).unwrap());
        assert!(persist_policy_at(&store_file, 1091500, lcd.clone()).unwrap());
        assert!(persist_policy_at(&store_file, 2002, generic.clone()).unwrap());

        assert_eq!(persisted_policy_at(&store_file, 553420), oled);
        assert_eq!(persisted_policy_at(&store_file, 1091500), lcd);
        assert_eq!(persisted_policy_at(&store_file, 2002), generic);
        assert_eq!(
            persisted_policy_at(&store_file, 999999),
            DeviceEmulationPolicy::native_odin3()
        );

        // Resetting a game back to NativeOdin3 removes only that game's override.
        assert!(
            persist_policy_at(&store_file, 553420, DeviceEmulationPolicy::native_odin3()).unwrap()
        );
        assert_eq!(
            persisted_policy_at(&store_file, 553420),
            DeviceEmulationPolicy::native_odin3()
        );
        assert_eq!(persisted_policy_at(&store_file, 1091500), lcd);
        assert_eq!(load_policies_from_path(&store_file).len(), 2);

        // Steam VDF remains byte-for-byte untouched.
        assert_eq!(std::fs::read(&vdf_file).unwrap(), vdf_original);
    }

    #[test]
    fn all_preserved_graphics_and_auto_hdr_vars_are_protected() {
        for var in [
            "DXVK_HDR",
            "PROTON_ENABLE_HDR",
            "ENABLE_HDR_WSI",
            "WINE_ENABLE_HDR",
            "VK_HDR_ENABLE",
            "WAYLANDDRV_PRIMARY_MONITOR",
            "MESA_VK_WSI_PRESENT_MODE",
            "DXVK_FRAME_RATE",
            "DXVK_CONFIG",
            "VKD3D_CONFIG",
            "WINE_FULLSCREEN_FSR",
            "WINE_FULLSCREEN_FSR_STRENGTH",
            "WINE_FULLSCREEN_INTEGER_SCALING",
            "SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY",
            "TU_DEBUG",
            "PROTON_USE_WINED3D",
        ] {
            assert!(
                is_protected_env_var(var),
                "expected {var} to be protected from device emulation"
            );
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        for var in super::super::odin_display::PRESERVED_GRAPHICS_VARS {
            assert!(
                is_protected_env_var(var),
                "PRESERVED_GRAPHICS_VARS entry {var} must be protected"
            );
        }
    }

    #[test]
    fn apply_for_launch_and_clear_after_exit_tracks_and_resets_state() {
        let _serial = EMULATION_TEST_LOCK.lock().unwrap();
        let mut cmd = Command::new("/not-run");
        cmd.env("DXVK_HDR", "1")
            .env("PROTON_ENABLE_HDR", "1")
            .env("ENABLE_HDR_WSI", "1");

        let policy = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let injected = apply_for_launch(553420, &policy, "", &mut cmd);
        assert_eq!(injected.get(ENV_STEAM_DECK).map(String::as_str), Some("1"));
        assert_eq!(injected.get(ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(
            injected.get(ENV_STEAM_DECK_UPPER).map(String::as_str),
            Some("1")
        );

        let snap = active_state_snapshot();
        assert_eq!(snap.active_game(), Some("app:553420"));
        assert_eq!(snap.active_preset(), Some(DeviceEmulationPreset::SteamDeckOled));

        // Unrelated app exit does not clear active game's state.
        clear_after_exit(999);
        assert_eq!(active_state_snapshot().active_game(), Some("app:553420"));

        // Matching app exit clears active state cleanly.
        clear_after_exit(553420);
        assert!(!active_state_snapshot().is_active());
    }

    #[test]
    fn custom_preset_blocks_session_markers_compat_vars_and_control_chars() {
        let custom = DeviceEmulationPolicy::custom(BTreeMap::from([
            ("AURORA_ODIN_SESSION".into(), "1".into()),
            ("AURORA_LAUNCH_REVISION".into(), "99".into()),
            ("STEAM_COMPAT_DATA_PATH".into(), "/tmp/hijack".into()),
            ("BAD_CONTROL".into(), "line1\nline2".into()),
            ("SAFE_CUSTOM".into(), "ok".into()),
        ]));
        let resolved = custom.resolve_env_for_launch_options("");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved.get("SAFE_CUSTOM").map(String::as_str), Some("ok"));
    }

    #[test]
    fn corrupt_policy_file_fails_closed_on_persist_and_concurrent_updates_keep_all_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let store_file = tmp.path().join(STORE_FILE_NAME);
        let corrupt = b"{truncated-json";
        std::fs::write(&store_file, corrupt).unwrap();

        // Read-only load degrades gracefully without touching the corrupt file.
        assert!(load_policies_from_path(&store_file).is_empty());
        assert_eq!(std::fs::read(&store_file).unwrap(), corrupt);

        // Persisting into a corrupt file fails closed rather than wiping other apps' policies.
        let oled = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckOled);
        let err = persist_policy_at(&store_file, 553420, oled.clone()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&store_file).unwrap(), corrupt);

        // Concurrent persists for distinct AppIDs never clobber each other.
        let clean_file = tmp.path().join("concurrent.json");
        let lcd = DeviceEmulationPolicy::from_preset(DeviceEmulationPreset::SteamDeckLcd);
        std::thread::scope(|scope| {
            let f1 = &clean_file;
            let f2 = &clean_file;
            let p1 = oled.clone();
            let p2 = lcd.clone();
            scope.spawn(move || {
                for _ in 0..8 {
                    persist_policy_at(f1, 553420, p1.clone()).unwrap();
                }
            });
            scope.spawn(move || {
                for _ in 0..8 {
                    persist_policy_at(f2, 3447040, p2.clone()).unwrap();
                }
            });
        });
        assert_eq!(persisted_policy_at(&clean_file, 553420), oled);
        assert_eq!(persisted_policy_at(&clean_file, 3447040), lcd);
    }
}
