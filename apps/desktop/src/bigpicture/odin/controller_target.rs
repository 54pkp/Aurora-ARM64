//! Odin 3 InputPlumber v0.83.0 Armada controller target contract.
//!
//! Verified real-hardware contract for Armada on Odin 3:
//! - Only four virtual gamepad target IDs exist in InputPlumber v0.83.0:
//!   `deck-uhid`, `xbox-series`, `xb360`, and `ds5`.
//!   `"switch-pro"` is NOT a valid InputPlumber v0.83.0 target and is rejected.
//! - Face-button label style (`Xbox` vs `Nintendo`) is orthogonal and controlled
//!   via `SDL_GAMECONTROLLER_USE_BUTTON_LABELS` without sending an invalid target.
//! - Only `deck-uhid` and `ds5` expose native HID gyro/motion; `xb360` and
//!   `xbox-series` do not and must surface a clear warning.
//! - Per-game target overrides are persisted as standalone Aurora JSON, strictly
//!   isolated from Steam VDF files.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// InputPlumber system D-Bus service name.
pub const INPUTPLUMBER_BUS: &str = "org.shadowblip.InputPlumber";
/// Default composite device object path on Odin 3.
pub const DEFAULT_COMPOSITE_DEVICE_PATH: &str =
    "/org/shadowblip/InputPlumber/CompositeDevice0";
/// InputPlumber composite device D-Bus interface.
pub const COMPOSITE_DEVICE_INTERFACE: &str = "org.shadowblip.Input.CompositeDevice";
/// InputPlumber method for switching active virtual target devices.
pub const SET_TARGET_DEVICES_METHOD: &str = "SetTargetDevices";
/// Read-only Armada controller configuration file on Odin 3.
pub const ARMADA_CONTROLLER_CONF_PATH: &str = "/etc/armada/controller.conf";
/// SDL environment variable for orthogonal face-button label swapping.
pub const SDL_GAMECONTROLLER_USE_BUTTON_LABELS_ENV: &str =
    "SDL_GAMECONTROLLER_USE_BUTTON_LABELS";

/// Exhaustive allowlist of InputPlumber v0.83.0 Armada target IDs.
pub const ARMADA_IP_TARGETS: [&str; 4] = ["deck-uhid", "xbox-series", "xb360", "ds5"];

const TARGET_ARRAY_DECK_UHID: &[&str] = &["deck-uhid", "keyboard", "mouse"];
const TARGET_ARRAY_DS5: &[&str] = &["ds5", "keyboard", "mouse"];
const TARGET_ARRAY_XB360: &[&str] = &["xb360", "keyboard", "mouse", "touchpad"];
const TARGET_ARRAY_XBOX_SERIES: &[&str] = &["xbox-series", "keyboard", "mouse", "touchpad"];

/// Verified virtual controller targets supported by Odin 3 Armada InputPlumber v0.83.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaControllerTarget {
    /// Steam Deck UHID virtual controller (motion/gyro capable).
    #[serde(rename = "deck-uhid")]
    DeckUhid,
    /// Xbox Series virtual controller (no native HID gyro).
    #[serde(rename = "xbox-series")]
    XboxSeries,
    /// Xbox 360 virtual controller (no native HID gyro).
    #[serde(rename = "xb360")]
    Xb360,
    /// Sony DualSense virtual controller (motion/gyro capable).
    #[serde(rename = "ds5")]
    Ds5,
}

impl ArmadaControllerTarget {
    /// All supported InputPlumber v0.83.0 Armada targets in canonical order.
    pub const ALL: [Self; 4] = [Self::DeckUhid, Self::XboxSeries, Self::Xb360, Self::Ds5];

    /// Canonical InputPlumber v0.83.0 / Armada target identifier.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::DeckUhid => "deck-uhid",
            Self::XboxSeries => "xbox-series",
            Self::Xb360 => "xb360",
            Self::Ds5 => "ds5",
        }
    }

    /// Parse an Armada / InputPlumber v0.83.0 target ID.
    ///
    /// Strictly accepts only `deck-uhid`, `xbox-series`, `xb360`, and `ds5`
    /// (case-insensitive, surrounding ASCII whitespace ignored). Rejects
    /// unsupported IDs such as `"switch-pro"`.
    pub fn from_armada_id(id: &str) -> Option<Self> {
        let trimmed = id.trim();
        if trimmed.eq_ignore_ascii_case("deck-uhid") {
            Some(Self::DeckUhid)
        } else if trimmed.eq_ignore_ascii_case("xbox-series") {
            Some(Self::XboxSeries)
        } else if trimmed.eq_ignore_ascii_case("xb360") {
            Some(Self::Xb360)
        } else if trimmed.eq_ignore_ascii_case("ds5") {
            Some(Self::Ds5)
        } else {
            None
        }
    }

    /// Exact target device array passed to `CompositeDevice.SetTargetDevices`.
    pub const fn dbus_target_array(self) -> &'static [&'static str] {
        match self {
            Self::DeckUhid => TARGET_ARRAY_DECK_UHID,
            Self::Ds5 => TARGET_ARRAY_DS5,
            Self::Xb360 => TARGET_ARRAY_XB360,
            Self::XboxSeries => TARGET_ARRAY_XBOX_SERIES,
        }
    }

    /// Whether this virtual target exposes native HID gyro/motion sensors.
    pub const fn is_motion_capable(self) -> bool {
        matches!(self, Self::DeckUhid | Self::Ds5)
    }

    /// Localized display name in Simplified Chinese (`zh-CN`).
    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::DeckUhid => "Steam Deck 手柄 (deck-uhid)",
            Self::XboxSeries => "Xbox Series 手柄 (xbox-series)",
            Self::Xb360 => "Xbox 360 手柄 (xb360)",
            Self::Ds5 => "DualSense 手柄 (ds5)",
        }
    }

    /// Localized display name in English (`en`).
    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::DeckUhid => "Steam Deck Controller (deck-uhid)",
            Self::XboxSeries => "Xbox Series Controller (xbox-series)",
            Self::Xb360 => "Xbox 360 Controller (xb360)",
            Self::Ds5 => "DualSense Controller (ds5)",
        }
    }

    /// Display name for the given UI language (`zh-CN` or English fallback).
    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }

    /// Gyro/motion warning in Simplified Chinese (`zh-CN`) when the target
    /// cannot expose native motion sensors.
    pub const fn gyro_warning_zh_cn(self) -> Option<&'static str> {
        match self {
            Self::DeckUhid | Self::Ds5 => None,
            Self::Xb360 => Some(
                "Xbox 360 虚拟手柄不支持原生陀螺仪/体感；如需体感瞄准，请切换为 Steam Deck (deck-uhid) 或 DualSense (ds5)。",
            ),
            Self::XboxSeries => Some(
                "Xbox Series 虚拟手柄不支持原生陀螺仪/体感；如需体感瞄准，请切换为 Steam Deck (deck-uhid) 或 DualSense (ds5)。",
            ),
        }
    }

    /// Gyro/motion warning in English (`en`) when the target cannot expose
    /// native motion sensors.
    pub const fn gyro_warning_en(self) -> Option<&'static str> {
        match self {
            Self::DeckUhid | Self::Ds5 => None,
            Self::Xb360 => Some(
                "Xbox 360 virtual controller does not expose native gyro/motion; switch to Steam Deck (deck-uhid) or DualSense (ds5) for gyro input.",
            ),
            Self::XboxSeries => Some(
                "Xbox Series virtual controller does not expose native gyro/motion; switch to Steam Deck (deck-uhid) or DualSense (ds5) for gyro input.",
            ),
        }
    }

    /// Gyro/motion warning for the given UI language (`zh-CN` or English fallback).
    pub fn gyro_warning(self, lang: i18n::Lang) -> Option<&'static str> {
        match lang {
            i18n::Lang::SimplifiedChinese => self.gyro_warning_zh_cn(),
            _ => self.gyro_warning_en(),
        }
    }
}

impl fmt::Display for ArmadaControllerTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id_str())
    }
}

/// Orthogonal face-button label swap style.
///
/// Applied via `SDL_GAMECONTROLLER_USE_BUTTON_LABELS` without sending an invalid
/// InputPlumber target ID (such as `"switch-pro"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaceLabelStyle {
    /// Positional Xbox A/B/X/Y mapping (`SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0`).
    #[default]
    Xbox,
    /// Physical Nintendo B/A/Y/X label mapping (`SDL_GAMECONTROLLER_USE_BUTTON_LABELS=1`).
    Nintendo,
}

impl FaceLabelStyle {
    /// Value assigned to `SDL_GAMECONTROLLER_USE_BUTTON_LABELS`.
    pub const fn sdl_use_button_labels_value(self) -> &'static str {
        match self {
            Self::Xbox => "0",
            Self::Nintendo => "1",
        }
    }

    /// Key-value environment pair for game launch.
    pub const fn sdl_env_pair(self) -> (&'static str, &'static str) {
        (
            SDL_GAMECONTROLLER_USE_BUTTON_LABELS_ENV,
            self.sdl_use_button_labels_value(),
        )
    }

    /// Localized display name in Simplified Chinese (`zh-CN`).
    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::Xbox => "Xbox 布局 (位置优先)",
            Self::Nintendo => "任天堂布局 (按键标签)",
        }
    }

    /// Localized display name in English (`en`).
    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::Xbox => "Xbox Layout (Positional)",
            Self::Nintendo => "Nintendo Layout (Button Labels)",
        }
    }

    /// Display name for the given UI language (`zh-CN` or English fallback).
    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }
}

/// Build the exact `busctl --system call ... SetTargetDevices as <N> <targets...>`
/// argument vector for switching an InputPlumber composite device to `target`.
pub fn build_set_target_devices_argv(
    composite_path: &str,
    target: ArmadaControllerTarget,
) -> Vec<String> {
    build_set_target_devices_argv_from_slice(composite_path, target.dbus_target_array())
}

/// Build the exact `busctl --system call ... SetTargetDevices as <N> <targets...>`
/// argument vector from an arbitrary target slice (used both for switching and
/// for restoring a previously captured target array).
pub fn build_set_target_devices_argv_from_slice<S: AsRef<str>>(
    composite_path: &str,
    targets: &[S],
) -> Vec<String> {
    let trimmed_path = composite_path.trim();
    let path = if trimmed_path.is_empty() {
        DEFAULT_COMPOSITE_DEVICE_PATH
    } else {
        trimmed_path
    };
    let mut argv = Vec::with_capacity(9 + targets.len());
    argv.push("busctl".to_owned());
    argv.push("--system".to_owned());
    argv.push("call".to_owned());
    argv.push(INPUTPLUMBER_BUS.to_owned());
    argv.push(path.to_owned());
    argv.push(COMPOSITE_DEVICE_INTERFACE.to_owned());
    argv.push(SET_TARGET_DEVICES_METHOD.to_owned());
    argv.push("as".to_owned());
    argv.push(targets.len().to_string());
    for target in targets {
        argv.push(target.as_ref().to_owned());
    }
    argv
}

/// Parsed read-only view of `/etc/armada/controller.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmadaControllerConfig {
    /// Validated `controller_type=` entry.
    pub controller_type: ArmadaControllerTarget,
    /// Raw value recorded for `controller_type=` before canonicalization.
    pub raw_controller_type: String,
}

/// Error returned while reading or parsing `/etc/armada/controller.conf`.
#[derive(Debug)]
pub enum ControllerConfError {
    /// Underlying filesystem read failure.
    Io(io::Error),
    /// No `controller_type=` key was present in the file.
    MissingControllerType,
    /// `controller_type=` contained an unsupported value (e.g. `"switch-pro"`).
    InvalidControllerType(String),
}

impl fmt::Display for ControllerConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "failed to read armada controller.conf: {err}"),
            Self::MissingControllerType => {
                f.write_str("missing controller_type entry in armada controller.conf")
            }
            Self::InvalidControllerType(value) => {
                write!(
                    f,
                    "unsupported InputPlumber v0.83.0 controller_type '{value}' (expected one of: deck-uhid, xbox-series, xb360, ds5)"
                )
            }
        }
    }
}

impl std::error::Error for ControllerConfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::MissingControllerType | Self::InvalidControllerType(_) => None,
        }
    }
}

impl From<io::Error> for ControllerConfError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Strip matching surrounding single or double quotes from a config value.
fn unquote_conf_value(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(trimmed)
}

/// Read-only parser for `/etc/armada/controller.conf` (`controller_type=...`).
///
/// Ignores blank lines and `#`/`;` comment lines. If `controller_type=` appears
/// multiple times, the last occurrence wins (matching shell `source` semantics).
pub fn parse_armada_controller_conf(
    contents: &str,
) -> Result<ArmadaControllerConfig, ControllerConfError> {
    let mut found: Option<String> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("controller_type") {
            let cleaned = unquote_conf_value(value).trim();
            found = Some(cleaned.to_owned());
        }
    }
    let Some(raw_controller_type) = found else {
        return Err(ControllerConfError::MissingControllerType);
    };
    let Some(controller_type) = ArmadaControllerTarget::from_armada_id(&raw_controller_type) else {
        return Err(ControllerConfError::InvalidControllerType(
            raw_controller_type,
        ));
    };
    Ok(ArmadaControllerConfig {
        controller_type,
        raw_controller_type,
    })
}

/// Strictly read-only loader for an Armada `controller.conf` file.
pub fn read_armada_controller_conf(
    path: &Path,
) -> Result<ArmadaControllerConfig, ControllerConfError> {
    let contents = std::fs::read_to_string(path)?;
    parse_armada_controller_conf(&contents)
}

/// Strictly read-only loader for `/etc/armada/controller.conf`.
pub fn read_default_armada_controller_conf() -> Result<ArmadaControllerConfig, ControllerConfError>
{
    read_armada_controller_conf(Path::new(ARMADA_CONTROLLER_CONF_PATH))
}

/// Strictly read-only loader returning the configured target from `path`, or
/// falling back to [`ArmadaControllerTarget::DeckUhid`] if unavailable.
pub fn read_previous_target_or_default(path: &Path) -> ArmadaControllerTarget {
    read_armada_controller_conf(path)
        .map(|cfg| cfg.controller_type)
        .unwrap_or(ArmadaControllerTarget::DeckUhid)
}

/// Lifecycle state of a [`TargetSwitchGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSwitchState {
    /// Target has been switched for the active game session and awaits restore.
    Active,
    /// Previous target array has been restored (either via `finish()` or `Drop`).
    Restored,
}

type RestoreHook = Box<dyn FnOnce(&str, &[String]) + Send>;

/// RAII state machine that records the previous InputPlumber target array
/// before switching for a game and unconditionally produces/restores the exact
/// previous target array on [`TargetSwitchGuard::finish`] or [`Drop`] (even if
/// the game crashes or a task unwinds).
pub struct TargetSwitchGuard {
    composite_path: String,
    previous_targets: Vec<String>,
    game_target: ArmadaControllerTarget,
    state: TargetSwitchState,
    on_restore: Option<RestoreHook>,
}

impl fmt::Debug for TargetSwitchGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetSwitchGuard")
            .field("composite_path", &self.composite_path)
            .field("previous_targets", &self.previous_targets)
            .field("game_target", &self.game_target)
            .field("state", &self.state)
            .field("has_restore_hook", &self.on_restore.is_some())
            .finish()
    }
}

impl TargetSwitchGuard {
    /// Create a guard recording `previous_targets` before switching to `game_target`.
    pub fn new<S: Into<String>>(
        composite_path: impl Into<String>,
        previous_targets: impl IntoIterator<Item = S>,
        game_target: ArmadaControllerTarget,
    ) -> Self {
        Self::build(composite_path, previous_targets, game_target, None)
    }

    /// Create a guard with a restore callback invoked once on [`Self::finish`]
    /// or [`Drop`] with `(composite_path, previous_targets)`.
    pub fn with_restore_hook<S, F>(
        composite_path: impl Into<String>,
        previous_targets: impl IntoIterator<Item = S>,
        game_target: ArmadaControllerTarget,
        on_restore: F,
    ) -> Self
    where
        S: Into<String>,
        F: FnOnce(&str, &[String]) + Send + 'static,
    {
        Self::build(
            composite_path,
            previous_targets,
            game_target,
            Some(Box::new(on_restore)),
        )
    }

    /// Convenience constructor when the previous state is a known
    /// [`ArmadaControllerTarget`], automatically capturing its exact D-Bus
    /// target array.
    pub fn from_previous_target<F>(
        composite_path: impl Into<String>,
        previous_target: ArmadaControllerTarget,
        game_target: ArmadaControllerTarget,
        on_restore: F,
    ) -> Self
    where
        F: FnOnce(&str, &[String]) + Send + 'static,
    {
        Self::with_restore_hook(
            composite_path,
            previous_target
                .dbus_target_array()
                .iter()
                .copied()
                .map(str::to_owned),
            game_target,
            on_restore,
        )
    }

    fn build<S: Into<String>>(
        composite_path: impl Into<String>,
        previous_targets: impl IntoIterator<Item = S>,
        game_target: ArmadaControllerTarget,
        on_restore: Option<RestoreHook>,
    ) -> Self {
        let raw_path = composite_path.into();
        let composite_path = if raw_path.trim().is_empty() {
            DEFAULT_COMPOSITE_DEVICE_PATH.to_owned()
        } else {
            raw_path.trim().to_owned()
        };
        let previous_targets: Vec<String> = previous_targets.into_iter().map(Into::into).collect();
        Self {
            composite_path,
            previous_targets,
            game_target,
            state: TargetSwitchState::Active,
            on_restore,
        }
    }

    /// Composite device object path guarded by this instance.
    pub fn composite_path(&self) -> &str {
        &self.composite_path
    }

    /// Exact target array recorded prior to switching for the game.
    pub fn previous_targets(&self) -> &[String] {
        &self.previous_targets
    }

    /// Target switched to for the active game session.
    pub fn game_target(&self) -> ArmadaControllerTarget {
        self.game_target
    }

    /// Exact target array for the active game session.
    pub const fn game_targets(&self) -> &'static [&'static str] {
        self.game_target.dbus_target_array()
    }

    /// Current guard lifecycle state.
    pub const fn state(&self) -> TargetSwitchState {
        self.state
    }

    /// Build the `busctl` argv to apply the game target.
    pub fn switch_argv(&self) -> Vec<String> {
        build_set_target_devices_argv(&self.composite_path, self.game_target)
    }

    /// Build the `busctl` argv to restore the recorded previous target array.
    pub fn restore_argv(&self) -> Vec<String> {
        build_set_target_devices_argv_from_slice(&self.composite_path, &self.previous_targets)
    }

    fn restore_if_active(&mut self) {
        if self.state == TargetSwitchState::Active {
            self.state = TargetSwitchState::Restored;
            if let Some(hook) = self.on_restore.take() {
                hook(&self.composite_path, &self.previous_targets);
            }
        }
    }

    /// Explicitly end the game session, invoke the restore hook once (if any),
    /// and return the exact previous target array to restore.
    pub fn finish(mut self) -> Vec<String> {
        self.restore_if_active();
        std::mem::take(&mut self.previous_targets)
    }
}

impl Drop for TargetSwitchGuard {
    fn drop(&mut self) {
        self.restore_if_active();
    }
}

const DEFAULT_STORE_VERSION: u32 = 1;

const fn default_store_version() -> u32 {
    DEFAULT_STORE_VERSION
}

/// Per-game controller target and face-button label override.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GameControllerOverride {
    /// Optional InputPlumber v0.83.0 target override for this game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ArmadaControllerTarget>,
    /// Optional orthogonal face-button label style (`SDL_GAMECONTROLLER_USE_BUTTON_LABELS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face_labels: Option<FaceLabelStyle>,
}

impl GameControllerOverride {
    /// Returns `true` if neither target nor face-button label style is overridden.
    pub const fn is_empty(&self) -> bool {
        self.target.is_none() && self.face_labels.is_none()
    }

    /// Returns the SDL environment variable pair if a face-button label style is set.
    pub const fn sdl_env(&self) -> Option<(&'static str, &'static str)> {
        match self.face_labels {
            Some(style) => Some(style.sdl_env_pair()),
            None => None,
        }
    }

    /// Returns the localized gyro warning if the configured target lacks native gyro.
    pub fn gyro_warning(&self, lang: i18n::Lang) -> Option<&'static str> {
        self.target.and_then(|t| t.gyro_warning(lang))
    }
}

/// Per-game controller target override store, serialized as standalone Aurora
/// JSON and strictly isolated from Steam VDF files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameControllerTargetMap {
    /// Schema version for forward compatibility.
    #[serde(default = "default_store_version")]
    pub version: u32,
    /// Map from Steam AppID (`u32`) to its controller override.
    #[serde(default)]
    pub games: BTreeMap<u32, GameControllerOverride>,
}

impl Default for GameControllerTargetMap {
    fn default() -> Self {
        Self::new()
    }
}

/// Error returned when loading or saving [`GameControllerTargetMap`].
#[derive(Debug)]
pub enum TargetStoreError {
    /// Filesystem I/O error.
    Io(io::Error),
    /// JSON serialization or deserialization error.
    Json(serde_json::Error),
}

impl fmt::Display for TargetStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "controller target store I/O error: {err}"),
            Self::Json(err) => write!(f, "controller target store JSON error: {err}"),
        }
    }
}

impl std::error::Error for TargetStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
        }
    }
}

impl From<io::Error> for TargetStoreError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for TargetStoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

impl GameControllerTargetMap {
    /// Create an empty per-game controller target override map.
    pub fn new() -> Self {
        Self {
            version: DEFAULT_STORE_VERSION,
            games: BTreeMap::new(),
        }
    }

    /// Number of games with active overrides.
    pub fn len(&self) -> usize {
        self.games.len()
    }

    /// Whether no per-game overrides are stored.
    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }

    /// Look up the full override for `app_id`.
    pub fn get(&self, app_id: u32) -> Option<&GameControllerOverride> {
        self.games.get(&app_id)
    }

    /// Look up the InputPlumber target override for `app_id`.
    pub fn target_for(&self, app_id: u32) -> Option<ArmadaControllerTarget> {
        self.games.get(&app_id).and_then(|entry| entry.target)
    }

    /// Look up the face-button label style override for `app_id`.
    pub fn face_labels_for(&self, app_id: u32) -> Option<FaceLabelStyle> {
        self.games.get(&app_id).and_then(|entry| entry.face_labels)
    }

    /// Insert or update an override for `app_id`; removes the entry if empty.
    pub fn set_override(&mut self, app_id: u32, entry: GameControllerOverride) {
        if entry.is_empty() {
            self.games.remove(&app_id);
        } else {
            self.games.insert(app_id, entry);
        }
    }

    /// Update only the InputPlumber target override for `app_id`.
    pub fn set_target(&mut self, app_id: u32, target: Option<ArmadaControllerTarget>) {
        let mut entry = self.games.get(&app_id).cloned().unwrap_or_default();
        entry.target = target;
        self.set_override(app_id, entry);
    }

    /// Update only the orthogonal face-button label style for `app_id`.
    pub fn set_face_labels(&mut self, app_id: u32, face_labels: Option<FaceLabelStyle>) {
        let mut entry = self.games.get(&app_id).cloned().unwrap_or_default();
        entry.face_labels = face_labels;
        self.set_override(app_id, entry);
    }

    /// Remove all overrides for `app_id`.
    pub fn remove(&mut self, app_id: u32) -> Option<GameControllerOverride> {
        self.games.remove(&app_id)
    }

    /// Serialize to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserialize from JSON, rejecting invalid InputPlumber targets such as `"switch-pro"`.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Load from a standalone JSON file. Returns an empty map if the file does not exist.
    pub fn load_from_path(path: &Path) -> Result<Self, TargetStoreError> {
        match std::fs::read_to_string(path) {
            Ok(contents) => Ok(Self::from_json(&contents)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::new()),
            Err(err) => Err(TargetStoreError::Io(err)),
        }
    }

    /// Atomically persist to a standalone JSON file (never touches Steam VDFs).
    pub fn save_to_path(&self, path: &Path) -> Result<(), TargetStoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let json = self.to_json_pretty()?;
        let tmp_path = temp_sibling_path(path);
        std::fs::write(&tmp_path, json)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn supports_only_the_four_verified_armada_targets() {
        assert_eq!(ArmadaControllerTarget::ALL.len(), 4);
        assert_eq!(ARMADA_IP_TARGETS, ["deck-uhid", "xbox-series", "xb360", "ds5"]);

        assert_eq!(
            ArmadaControllerTarget::from_armada_id("deck-uhid"),
            Some(ArmadaControllerTarget::DeckUhid)
        );
        assert_eq!(
            ArmadaControllerTarget::from_armada_id("xbox-series"),
            Some(ArmadaControllerTarget::XboxSeries)
        );
        assert_eq!(
            ArmadaControllerTarget::from_armada_id("xb360"),
            Some(ArmadaControllerTarget::Xb360)
        );
        assert_eq!(
            ArmadaControllerTarget::from_armada_id("ds5"),
            Some(ArmadaControllerTarget::Ds5)
        );
        // Case-insensitive and whitespace-trimmed parsing.
        assert_eq!(
            ArmadaControllerTarget::from_armada_id("  DECK-UHID \n"),
            Some(ArmadaControllerTarget::DeckUhid)
        );

        for target in ArmadaControllerTarget::ALL {
            assert_eq!(ArmadaControllerTarget::from_armada_id(target.id_str()), Some(target));
            assert_eq!(target.to_string(), target.id_str());
        }
    }

    #[test]
    fn rejects_invalid_switch_pro_and_unknown_targets() {
        assert_eq!(ArmadaControllerTarget::from_armada_id("switch-pro"), None);
        assert_eq!(ArmadaControllerTarget::from_armada_id("SWITCH-PRO"), None);
        assert_eq!(ArmadaControllerTarget::from_armada_id("ds4"), None);
        assert_eq!(ArmadaControllerTarget::from_armada_id("xbox-360"), None);
        assert_eq!(ArmadaControllerTarget::from_armada_id("deck"), None);
        assert_eq!(ArmadaControllerTarget::from_armada_id(""), None);
    }

    #[test]
    fn exact_dbus_target_arrays_match_verified_hardware_contract() {
        assert_eq!(
            ArmadaControllerTarget::DeckUhid.dbus_target_array(),
            &["deck-uhid", "keyboard", "mouse"]
        );
        assert_eq!(
            ArmadaControllerTarget::Ds5.dbus_target_array(),
            &["ds5", "keyboard", "mouse"]
        );
        assert_eq!(
            ArmadaControllerTarget::Xb360.dbus_target_array(),
            &["xb360", "keyboard", "mouse", "touchpad"]
        );
        assert_eq!(
            ArmadaControllerTarget::XboxSeries.dbus_target_array(),
            &["xbox-series", "keyboard", "mouse", "touchpad"]
        );
    }

    #[test]
    fn motion_capability_and_gyro_warnings_are_gated_accurately() {
        assert!(ArmadaControllerTarget::DeckUhid.is_motion_capable());
        assert!(ArmadaControllerTarget::Ds5.is_motion_capable());
        assert!(!ArmadaControllerTarget::Xb360.is_motion_capable());
        assert!(!ArmadaControllerTarget::XboxSeries.is_motion_capable());

        for motion_target in [ArmadaControllerTarget::DeckUhid, ArmadaControllerTarget::Ds5] {
            assert!(motion_target.gyro_warning_zh_cn().is_none());
            assert!(motion_target.gyro_warning_en().is_none());
            assert!(motion_target.gyro_warning(i18n::Lang::SimplifiedChinese).is_none());
            assert!(motion_target.gyro_warning(i18n::Lang::English).is_none());
        }

        for xbox_target in [ArmadaControllerTarget::Xb360, ArmadaControllerTarget::XboxSeries] {
            let zh = xbox_target
                .gyro_warning(i18n::Lang::SimplifiedChinese)
                .expect("zh-CN gyro warning expected");
            let en = xbox_target
                .gyro_warning(i18n::Lang::English)
                .expect("en gyro warning expected");
            assert!(zh.contains("陀螺仪"));
            assert!(en.to_ascii_lowercase().contains("gyro"));
        }

        for target in ArmadaControllerTarget::ALL {
            assert!(!target.display_name(i18n::Lang::SimplifiedChinese).is_empty());
            assert!(!target.display_name(i18n::Lang::English).is_empty());
        }
    }

    #[test]
    fn face_label_style_is_orthogonal_sdl_env() {
        assert_eq!(
            FaceLabelStyle::Xbox.sdl_env_pair(),
            ("SDL_GAMECONTROLLER_USE_BUTTON_LABELS", "0")
        );
        assert_eq!(
            FaceLabelStyle::Nintendo.sdl_env_pair(),
            ("SDL_GAMECONTROLLER_USE_BUTTON_LABELS", "1")
        );
        assert!(!FaceLabelStyle::Xbox.display_name(i18n::Lang::SimplifiedChinese).is_empty());
        assert!(!FaceLabelStyle::Nintendo.display_name(i18n::Lang::English).is_empty());
    }

    #[test]
    fn builds_exact_busctl_set_target_devices_argv() {
        let deck_argv = build_set_target_devices_argv(
            DEFAULT_COMPOSITE_DEVICE_PATH,
            ArmadaControllerTarget::DeckUhid,
        );
        assert_eq!(
            deck_argv,
            vec![
                "busctl",
                "--system",
                "call",
                "org.shadowblip.InputPlumber",
                "/org/shadowblip/InputPlumber/CompositeDevice0",
                "org.shadowblip.Input.CompositeDevice",
                "SetTargetDevices",
                "as",
                "3",
                "deck-uhid",
                "keyboard",
                "mouse",
            ]
        );

        let xbox_argv = build_set_target_devices_argv(
            "/org/shadowblip/InputPlumber/CompositeDevice1",
            ArmadaControllerTarget::XboxSeries,
        );
        assert_eq!(
            xbox_argv,
            vec![
                "busctl",
                "--system",
                "call",
                "org.shadowblip.InputPlumber",
                "/org/shadowblip/InputPlumber/CompositeDevice1",
                "org.shadowblip.Input.CompositeDevice",
                "SetTargetDevices",
                "as",
                "4",
                "xbox-series",
                "keyboard",
                "mouse",
                "touchpad",
            ]
        );

        // Empty path falls back to CompositeDevice0.
        let fallback = build_set_target_devices_argv("   ", ArmadaControllerTarget::Ds5);
        assert_eq!(fallback[4], DEFAULT_COMPOSITE_DEVICE_PATH);
        assert_eq!(fallback[8], "3");
        assert_eq!(&fallback[9..], &["ds5", "keyboard", "mouse"]);
    }

    #[test]
    fn parses_armada_controller_conf_read_only() {
        let valid = "\
# Armada controller config
; comment line
other_key=foo
controller_type=deck-uhid
";
        let cfg = parse_armada_controller_conf(valid).expect("valid conf");
        assert_eq!(cfg.controller_type, ArmadaControllerTarget::DeckUhid);
        assert_eq!(cfg.raw_controller_type, "deck-uhid");

        let quoted = "controller_type = \"xbox-series\"\n";
        let cfg = parse_armada_controller_conf(quoted).expect("quoted conf");
        assert_eq!(cfg.controller_type, ArmadaControllerTarget::XboxSeries);

        let invalid = "controller_type=switch-pro\n";
        match parse_armada_controller_conf(invalid) {
            Err(ControllerConfError::InvalidControllerType(v)) => assert_eq!(v, "switch-pro"),
            other => panic!("expected InvalidControllerType, got {other:?}"),
        }

        let missing = "# no controller_type here\nfoo=bar\n";
        assert!(matches!(
            parse_armada_controller_conf(missing),
            Err(ControllerConfError::MissingControllerType)
        ));
    }

    #[test]
    fn target_switch_guard_restores_on_finish_without_double_restore() {
        let calls: Arc<Mutex<Vec<(String, Vec<String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let guard = TargetSwitchGuard::from_previous_target(
            DEFAULT_COMPOSITE_DEVICE_PATH,
            ArmadaControllerTarget::DeckUhid,
            ArmadaControllerTarget::XboxSeries,
            move |path, targets| {
                calls_ref
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), targets.to_vec()));
            },
        );

        assert_eq!(guard.state(), TargetSwitchState::Active);
        assert_eq!(guard.game_target(), ArmadaControllerTarget::XboxSeries);
        assert_eq!(
            guard.previous_targets(),
            &["deck-uhid".to_owned(), "keyboard".to_owned(), "mouse".to_owned()]
        );
        assert_eq!(
            guard.restore_argv(),
            build_set_target_devices_argv(
                DEFAULT_COMPOSITE_DEVICE_PATH,
                ArmadaControllerTarget::DeckUhid
            )
        );

        let restored = guard.finish();
        assert_eq!(restored, vec!["deck-uhid", "keyboard", "mouse"]);

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, DEFAULT_COMPOSITE_DEVICE_PATH);
        assert_eq!(recorded[0].1, vec!["deck-uhid", "keyboard", "mouse"]);
    }

    #[test]
    fn target_switch_guard_restores_unconditionally_on_drop_and_panic() {
        let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let unwind_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = TargetSwitchGuard::with_restore_hook(
                DEFAULT_COMPOSITE_DEVICE_PATH,
                ["xb360", "keyboard", "mouse", "touchpad"],
                ArmadaControllerTarget::Ds5,
                move |_path, targets| {
                    calls_ref.lock().unwrap().push(targets.to_vec());
                },
            );
            panic!("simulated game crash");
        }));

        assert!(unwind_result.is_err());
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0], vec!["xb360", "keyboard", "mouse", "touchpad"]);
    }

    #[test]
    fn game_controller_target_map_json_round_trip_and_validation() {
        let mut map = GameControllerTargetMap::new();
        map.set_target(1091500, Some(ArmadaControllerTarget::Ds5));
        map.set_face_labels(1091500, Some(FaceLabelStyle::Nintendo));
        map.set_target(1245620, Some(ArmadaControllerTarget::XboxSeries));
        map.set_face_labels(730, Some(FaceLabelStyle::Xbox));

        let json = map.to_json_pretty().expect("serialize");
        let parsed = GameControllerTargetMap::from_json(&json).expect("deserialize");
        assert_eq!(parsed, map);
        assert_eq!(parsed.target_for(1091500), Some(ArmadaControllerTarget::Ds5));
        assert_eq!(parsed.face_labels_for(1091500), Some(FaceLabelStyle::Nintendo));
        assert_eq!(parsed.target_for(1245620), Some(ArmadaControllerTarget::XboxSeries));
        assert!(
            parsed
                .get(1245620)
                .and_then(|o| o.gyro_warning(i18n::Lang::English))
                .is_some()
        );

        // Clearing both fields removes the entry cleanly.
        let mut pruned = parsed;
        pruned.set_face_labels(730, None);
        assert!(pruned.get(730).is_none());

        // Reject invalid "switch-pro" in persisted JSON.
        let bad_json = r#"{"version":1,"games":{"440":{"target":"switch-pro"}}}"#;
        assert!(GameControllerTargetMap::from_json(bad_json).is_err());
    }

    #[test]
    fn game_controller_target_map_disk_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("odin").join("controller_targets.json");

        // Missing file loads cleanly as empty map.
        let empty = GameControllerTargetMap::load_from_path(&path).expect("load missing");
        assert!(empty.is_empty());

        let mut map = GameControllerTargetMap::new();
        map.set_target(570, Some(ArmadaControllerTarget::DeckUhid));
        map.set_face_labels(570, Some(FaceLabelStyle::Nintendo));
        map.save_to_path(&path).expect("save");

        let loaded = GameControllerTargetMap::load_from_path(&path).expect("reload");
        assert_eq!(loaded, map);
    }

    #[test]
    fn armada_ip_targets_strictly_forbid_switch_pro_and_round_trip_every_allowlisted_target() {
        assert_eq!(ARMADA_IP_TARGETS.len(), ArmadaControllerTarget::ALL.len());
        assert!(
            !ARMADA_IP_TARGETS
                .iter()
                .any(|id| id.eq_ignore_ascii_case("switch-pro"))
        );

        for id in ARMADA_IP_TARGETS {
            let target = ArmadaControllerTarget::from_armada_id(id)
                .expect("every ARMADA_IP_TARGETS entry must parse");
            assert_eq!(target.id_str(), id);
            assert!(
                !target
                    .dbus_target_array()
                    .iter()
                    .any(|dev| dev.eq_ignore_ascii_case("switch-pro"))
            );
            let argv = build_set_target_devices_argv(DEFAULT_COMPOSITE_DEVICE_PATH, target);
            assert!(!argv.iter().any(|arg| arg.eq_ignore_ascii_case("switch-pro")));

            let serialized = serde_json::to_string(&target).expect("serialize target");
            assert_eq!(serialized, format!("\"{id}\""));
            let deserialized: ArmadaControllerTarget =
                serde_json::from_str(&serialized).expect("deserialize target");
            assert_eq!(deserialized, target);
        }

        for rejected in [
            "switch-pro",
            "switch_pro",
            "nintendo-switch-pro",
            "pro-controller",
            "joycon",
            "ds4",
            "ds5-edge",
            "hori-steam",
            "xbox-elite",
            "xbox-360",
            "deck",
            "keyboard",
            "mouse",
            "touchpad",
            "",
            "   \t\n ",
        ] {
            assert_eq!(
                ArmadaControllerTarget::from_armada_id(rejected),
                None,
                "target '{rejected}' must be rejected"
            );
            let json = format!("\"{rejected}\"");
            assert!(
                serde_json::from_str::<ArmadaControllerTarget>(&json).is_err(),
                "JSON target '{rejected}' must be rejected"
            );
        }
    }

    #[test]
    fn armada_controller_conf_edge_cases_and_fallback_never_accept_switch_pro() {
        // Last controller_type= wins (matching shell `source` semantics).
        let override_valid = "controller_type=switch-pro\nCONTROLLER_TYPE = '  ds5  '\n";
        let cfg = parse_armada_controller_conf(override_valid).expect("last valid entry wins");
        assert_eq!(cfg.controller_type, ArmadaControllerTarget::Ds5);
        assert_eq!(cfg.raw_controller_type, "ds5");

        let override_invalid = "controller_type=ds5\ncontroller_type=\"switch-pro\"\n";
        assert!(matches!(
            parse_armada_controller_conf(override_invalid),
            Err(ControllerConfError::InvalidControllerType(v)) if v == "switch-pro"
        ));

        // Lines without '=' and comments are ignored; single-quoted xb360 parses cleanly.
        let single_quoted = "\n# header\nmalformed_line_without_equals\ncontroller_type='xb360'\n";
        let cfg2 = parse_armada_controller_conf(single_quoted).expect("single-quoted xb360");
        assert_eq!(cfg2.controller_type, ArmadaControllerTarget::Xb360);

        // read_previous_target_or_default falls back to DeckUhid when missing or invalid switch-pro.
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_path = dir.path().join("missing.conf");
        assert_eq!(
            read_previous_target_or_default(&missing_path),
            ArmadaControllerTarget::DeckUhid
        );

        let bad_path = dir.path().join("bad.conf");
        std::fs::write(&bad_path, "controller_type=switch-pro\n").expect("write bad conf");
        assert_eq!(
            read_previous_target_or_default(&bad_path),
            ArmadaControllerTarget::DeckUhid
        );

        let good_path = dir.path().join("good.conf");
        std::fs::write(&good_path, "controller_type=xbox-series\n").expect("write good conf");
        assert_eq!(
            read_previous_target_or_default(&good_path),
            ArmadaControllerTarget::XboxSeries
        );
    }

    #[test]
    fn target_switch_guard_and_override_edge_cases() {
        // Whitespace composite_path defaults to DEFAULT_COMPOSITE_DEVICE_PATH.
        let guard = TargetSwitchGuard::new(
            "  ",
            ["deck-uhid", "keyboard", "mouse"],
            ArmadaControllerTarget::Ds5,
        );
        assert_eq!(guard.composite_path(), DEFAULT_COMPOSITE_DEVICE_PATH);
        assert_eq!(guard.game_targets(), ArmadaControllerTarget::Ds5.dbus_target_array());
        assert_eq!(
            guard.switch_argv(),
            build_set_target_devices_argv(DEFAULT_COMPOSITE_DEVICE_PATH, ArmadaControllerTarget::Ds5)
        );
        assert_eq!(
            guard.restore_argv(),
            build_set_target_devices_argv(
                DEFAULT_COMPOSITE_DEVICE_PATH,
                ArmadaControllerTarget::DeckUhid
            )
        );
        let restored = guard.finish();
        assert_eq!(restored, vec!["deck-uhid", "keyboard", "mouse"]);

        // Override helpers and map removal invariants.
        let empty_override = GameControllerOverride::default();
        assert!(empty_override.is_empty());
        assert_eq!(empty_override.sdl_env(), None);
        assert_eq!(empty_override.gyro_warning(i18n::Lang::English), None);

        let mut map = GameControllerTargetMap::new();
        map.set_override(42, empty_override);
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);

        map.set_target(42, Some(ArmadaControllerTarget::Xb360));
        map.set_face_labels(42, Some(FaceLabelStyle::Nintendo));
        assert_eq!(map.len(), 1);
        assert_eq!(
            map.get(42).and_then(GameControllerOverride::sdl_env),
            Some((SDL_GAMECONTROLLER_USE_BUTTON_LABELS_ENV, "1"))
        );
        assert!(map.remove(42).is_some());
        assert!(map.is_empty());
    }
}
