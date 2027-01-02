//! Odin 3 InputPlumber v0.83.0 Armada controller target contract.
//!
//! Verified real-hardware contract for Armada on Odin 3:
//! - Only four virtual gamepad target IDs exist in InputPlumber v0.83.0:
//!   `deck-uhid`, `xbox-series`, `xb360`, and `ds5`.
//!   `"switch-pro"` is NOT a valid InputPlumber v0.83.0 target and is rejected.
//! - Face-button label style (`Xbox` vs `Nintendo`) is orthogonal and controlled
//!   via `SDL_GAMECONTROLLER_USE_BUTTON_LABELS` without sending an invalid target.
//! - Only `deck-uhid` and `ds5` expose native HID gyro/motion; `xb360` and
//!   `xbox-series` do not.

use crate::bigpicture::system::accessibility::fixed_label;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::path::Path;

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

/// Exhaustive allowlist of InputPlumber v0.83.0 Armada target IDs.
#[cfg(test)]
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

// Mark a literal for the t! coverage scanner without translating it into the
// process language. The same key feeds the explicit and current-language paths.
macro_rules! catalog_key {
    (t!($key:literal)) => { $key };
}

fn current_or_fixed(lang: i18n::Lang, key: &'static str) -> &'static str {
    if lang == i18n::language() { i18n::tr(key) } else { fixed_label(lang, key) }
}

impl ArmadaControllerTarget {
    /// All supported InputPlumber v0.83.0 Armada targets in canonical order.
    #[cfg(test)]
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

    /// Target device vector for `CompositeDevice.SetTargetDevices`, preserving
    /// `"xb360"` when `--odin-controller-guard` is active so Aurora never
    /// silently drops `"xb360"` from `["deck-uhid", "keyboard", "mouse", "xb360"]`.
    pub fn dbus_target_vec(self, preserve_xb360: bool) -> Vec<String> {
        preserve_xb360_in_targets(self.dbus_target_array(), preserve_xb360)
    }

    /// Whether this virtual target exposes native HID gyro/motion sensors.
    pub const fn is_motion_capable(self) -> bool {
        self.supports_gyro()
    }

    /// Independently addressable rear buttons advertised by the *target*. This is not a
    /// claim that a physical paddle is present or mapped (the plain DS5 is not an Edge).
    pub const fn native_paddle_count(self) -> u8 {
        match self { Self::DeckUhid => 4, Self::Ds5 | Self::Xb360 | Self::XboxSeries => 0 }
    }

    /// Native target capability, independent of sensor permission and runtime calibration.
    pub const fn supports_gyro(self) -> bool {
        matches!(self, Self::DeckUhid | Self::Ds5)
    }

    /// Routing policy, not evidence of a motor: the selected live endpoint must
    /// independently advertise rumble before Aurora may request the bounded probe.
    pub const fn supports_rumble_probe(self) -> bool {
        match self {
            Self::DeckUhid | Self::Ds5 | Self::Xb360 | Self::XboxSeries => true,
        }
    }

    const fn display_key(self) -> &'static str {
        match self {
            Self::DeckUhid => catalog_key!(t!("Steam Deck Controller (deck-uhid)")),
            Self::XboxSeries => catalog_key!(t!("Xbox Series Controller (xbox-series)")),
            Self::Xb360 => catalog_key!(t!("Xbox 360 Controller (xb360)")),
            Self::Ds5 => catalog_key!(t!("DualSense Controller (ds5)")),
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        fixed_label(i18n::Lang::SimplifiedChinese, self.display_key())
    }

    pub const fn display_name_en(self) -> &'static str {
        fixed_label(i18n::Lang::English, self.display_key())
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        current_or_fixed(lang, self.display_key())
    }

    const fn warning_key(self) -> Option<&'static str> {
        match self {
            Self::DeckUhid | Self::Ds5 => None,
            Self::Xb360 => Some(catalog_key!(t!("Xbox 360 virtual controller does not expose native gyro/motion; switch to Steam Deck (deck-uhid) or DualSense (ds5) for gyro input."))),
            Self::XboxSeries => Some(catalog_key!(t!("Xbox Series virtual controller does not expose native gyro/motion; switch to Steam Deck (deck-uhid) or DualSense (ds5) for gyro input."))),
        }
    }

    // A target with no full translation still needs an understandable warning.
    const GYRO_SUMMARY: &'static str = catalog_key!(t!("No native gyro on this target"));

    const fn needs_warning_summary(lang: i18n::Lang, key: &str, translated: &str) -> bool {
        !matches!(lang, i18n::Lang::English) && translated.eq_ignore_ascii_case(key)
    }

    pub const fn gyro_warning_zh_cn(self) -> Option<&'static str> {
        match self.warning_key() {
            Some(key) => {
                let lang = i18n::Lang::SimplifiedChinese;
                let text = fixed_label(lang, key);
                Some(if Self::needs_warning_summary(lang, key, text) {
                    fixed_label(lang, Self::GYRO_SUMMARY)
                } else { text })
            }
            None => None,
        }
    }

    pub const fn gyro_warning_en(self) -> Option<&'static str> { self.warning_key() }

    pub fn gyro_warning(self, lang: i18n::Lang) -> Option<&'static str> {
        self.warning_key().map(|key| {
            let text = current_or_fixed(lang, key);
            if Self::needs_warning_summary(lang, key, text) {
                current_or_fixed(lang, Self::GYRO_SUMMARY)
            } else { text }
        })
    }
}

impl fmt::Display for ArmadaControllerTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id_str())
    }
}

/// Preserve `"xb360"` in a target list when `--odin-controller-guard` is active,
/// preventing per-game target switches or restores from silently dropping `"xb360"`
/// from `["deck-uhid", "keyboard", "mouse", "xb360"]`.
pub fn preserve_xb360_in_targets(targets: &[&str], preserve_xb360: bool) -> Vec<String> {
    let mut out: Vec<String> = targets.iter().map(|s| (*s).to_owned()).collect();
    if preserve_xb360
        && !out.iter().any(|t| t.eq_ignore_ascii_case("xb360"))
    {
        out.push("xb360".to_owned());
    }
    out
}

/// Build the exact `busctl --system call ... SetTargetDevices as <N> <targets...>`
/// argument vector for switching an InputPlumber composite device to `target`.
#[cfg(test)]
pub fn build_set_target_devices_argv(
    composite_path: &str,
    target: ArmadaControllerTarget,
) -> Vec<String> {
    build_set_target_devices_argv_from_slice(composite_path, target.dbus_target_array())
}

/// Build `busctl --system call ... SetTargetDevices` preserving `"xb360"` when
/// `--odin-controller-guard` is active.
pub fn build_set_target_devices_argv_preserving_xb360(
    composite_path: &str,
    target: ArmadaControllerTarget,
    preserve_xb360: bool,
) -> Vec<String> {
    // This is the per-game apply path, not a replay of a captured target list:
    // retain Deck's HID motion endpoint and provide an SDL standard button/stick
    // endpoint even when the short-lived launcher guard did not need to run.
    // Exact restoration continues to use the original target slice unmodified.
    let targets = target.dbus_target_vec(preserve_xb360 || target == ArmadaControllerTarget::DeckUhid);
    build_set_target_devices_argv_from_slice(composite_path, &targets)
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
        composite_path
    };
    // A nonempty invalid path must never be silently mapped to device zero.
    if !valid_object_path(path) { return Vec::new(); }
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

fn valid_object_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|tail| !tail.is_empty() && tail.split('/').all(|part|
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')))
}

/// Parsed read-only view of `/etc/armada/controller.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmadaControllerConfig {
    /// Validated `controller_type=` entry.
    pub controller_type: ArmadaControllerTarget,
    /// Raw value recorded for `controller_type=` before canonicalization.
    #[cfg(test)]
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
        #[cfg(test)]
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
    #[cfg(test)]
    game_target: ArmadaControllerTarget,
    state: TargetSwitchState,
    on_restore: Option<RestoreHook>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) wake: Option<super::plumber::GameTargetWake>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    trial: Option<std::sync::Arc<std::sync::Mutex<Option<RestoreHook>>>>,
}

impl fmt::Debug for TargetSwitchGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("TargetSwitchGuard");
        s.field("composite_path", &self.composite_path)
            .field("previous_targets", &self.previous_targets);
        #[cfg(test)]
        s.field("game_target", &self.game_target);
        s.field("state", &self.state)
            .field("has_restore_hook", &self.on_restore.is_some())
            .finish()
    }
}

impl TargetSwitchGuard {
    /// Create a guard recording `previous_targets` before switching to `game_target`.
    #[cfg(test)]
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
    #[cfg(test)]
    pub fn from_previous_target<F>(
        composite_path: impl Into<String>,
        previous_target: ArmadaControllerTarget,
        game_target: ArmadaControllerTarget,
        on_restore: F,
    ) -> Self
    where
        F: FnOnce(&str, &[String]) + Send + 'static,
    {
        Self::from_previous_target_preserving_xb360(
            composite_path,
            previous_target,
            game_target,
            false,
            on_restore,
        )
    }

    /// Construct a guard from a known previous [`ArmadaControllerTarget`], preserving
    /// `"xb360"` in the restored target array when `--odin-controller-guard` is active.
    pub fn from_previous_target_preserving_xb360<F>(
        composite_path: impl Into<String>,
        previous_target: ArmadaControllerTarget,
        game_target: ArmadaControllerTarget,
        preserve_xb360: bool,
        on_restore: F,
    ) -> Self
    where
        F: FnOnce(&str, &[String]) + Send + 'static,
    {
        let composite_path = composite_path.into();
        // Game-mode settings can override Armada's system default without editing /etc.
        // Snapshot the user's launch default at entry instead of always restoring stock.
        // A short diagnostic overwrites this with the exact live array it captured.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let previous_target = if composite_path == DEFAULT_COMPOSITE_DEVICE_PATH && super::odin_session_active() {
            let global = crate::bigpicture::settings::game_input::effective_global_target();
            ArmadaControllerTarget::from_armada_id(global.inputplumber_target_id()).unwrap_or(previous_target)
        } else { previous_target };
        Self::with_restore_hook(
            composite_path,
            previous_target.dbus_target_vec(preserve_xb360),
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
        let _ = game_target;
        let previous_targets: Vec<String> = previous_targets.into_iter().map(Into::into).collect();
        Self {
            composite_path,
            previous_targets,
            #[cfg(test)]
            game_target,
            state: TargetSwitchState::Active,
            on_restore,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            wake: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            trial: None,
        }
    }

    pub(super) fn is_trial(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.trial.is_some() }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { false }
    }

    // Timer and UI share exactly one restore. Hold the lock through dispatch:
    // the next game's FIFO fence must include a timer which already won the race.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn into_trial(&mut self) -> std::sync::Arc<std::sync::Mutex<Option<RestoreHook>>> {
        self.wake = None;
        let restore = std::sync::Arc::new(std::sync::Mutex::new(self.on_restore.take()));
        let timer = restore.clone();
        self.on_restore = Some(Box::new(move |p, previous| {
            let mut once = restore.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = once.take() { job(p, previous); }
        }));
        self.trial = Some(timer.clone());
        timer
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn mark_trial_for_test(&mut self) { self.into_trial(); }

    /// Composite device object path guarded by this instance.
    #[cfg(test)]
    pub fn composite_path(&self) -> &str {
        &self.composite_path
    }

    /// Exact target array recorded prior to switching for the game.
    #[cfg(test)]
    pub fn previous_targets(&self) -> &[String] {
        &self.previous_targets
    }

    /// Target switched to for the active game session.
    #[cfg(test)]
    pub fn game_target(&self) -> ArmadaControllerTarget {
        self.game_target
    }

    /// Exact target array for the active game session.
    #[cfg(test)]
    pub const fn game_targets(&self) -> &'static [&'static str] {
        self.game_target.dbus_target_array()
    }

    /// Current guard lifecycle state.
    #[cfg(test)]
    pub const fn state(&self) -> TargetSwitchState {
        self.state
    }

    /// Build the `busctl` argv to apply the game target.
    #[cfg(test)]
    pub fn switch_argv(&self) -> Vec<String> {
        build_set_target_devices_argv(&self.composite_path, self.game_target)
    }

    /// Build the `busctl` argv to restore the recorded previous target array.
    #[cfg(test)]
    pub fn restore_argv(&self) -> Vec<String> {
        build_set_target_devices_argv_from_slice(&self.composite_path, &self.previous_targets)
    }

    fn restore_if_active(&mut self) {
        if self.state == TargetSwitchState::Active {
            self.state = TargetSwitchState::Restored;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(wake) = &self.wake { wake.cancel(); }
            if let Some(hook) = self.on_restore.take() {
                hook(&self.composite_path, &self.previous_targets);
            }
        }
    }

    /// Explicitly end the game session, invoke the restore hook once (if any),
    /// and return the exact previous target array to restore.
    #[cfg(test)]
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

/// Preserve every captured auxiliary and companion on restore. Only switch an unambiguous,
/// live Xbox-only controller; never derive a trial plan from a launcher preference.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn xbox_trial_source(types: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    types.iter().all(|t| seen.insert(t.as_str()) && matches!(t.as_str(),
        "xb360" | "mouse" | "keyboard" | "touchpad")) && seen.contains("xb360")
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn diagnostic_target_paths(raw: &str) -> Option<Vec<&str>> {
    let mut words = raw.split_ascii_whitespace();
    if !matches!(words.next(), Some("ao" | "as")) { return None; }
    let count: usize = words.next()?.parse().ok()?;
    if !(1..=8).contains(&count) { return None; }
    let mut paths = Vec::with_capacity(count);
    for word in words {
        let path = word.strip_prefix('"')?.strip_suffix('"')?;
        let leaf = path.strip_prefix("/org/shadowblip/InputPlumber/devices/target/")?;
        if leaf.is_empty() || !leaf.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || paths.len() >= count || paths.contains(&path) { return None; }
        paths.push(path);
    }
    (paths.len() == count).then_some(paths)
}

// TargetDevices is an inventory, not a stable enumeration order. Retain the
// original order in Status (trial restore needs it) but ignore permutations
// when deciding whether the UI needs another hardware sample.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn note_target_change(
    old: Option<&[String]>, new: Option<&[String]>, generation: &std::sync::atomic::AtomicU64,
) {
    if old == new { return; }
    let same = match (old, new) {
        (Some(a), Some(b)) if a.len() == b.len() => {
            let mut a: Vec<_> = a.iter().collect();
            let mut b: Vec<_> = b.iter().collect();
            a.sort_unstable();
            b.sort_unstable();
            a == b
        }
        _ => false,
    };
    if !same {
        generation.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

// Explicit invalidation retires the previously observed endpoint identity
// immediately, even if the next sample later reuses the same path/type.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn retire_target_evidence(endpoints: &mut Option<Vec<String>>, generation: &std::sync::atomic::AtomicU64) {
    note_target_change(endpoints.as_deref(), None, generation);
    *endpoints = None;
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const TARGET_EVIDENCE_TTL: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn target_evidence_fresh(observed: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    observed.and_then(|at| now.checked_duration_since(at))
        .is_some_and(|age| age < TARGET_EVIDENCE_TTL)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scalar(raw: &str) -> Option<&str> { raw.trim().strip_prefix("s \"")?.strip_suffix('"') }
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) struct TargetSnapshot {
    pub(crate) owner: String,
    pub(crate) types: Vec<String>,
    pub(crate) endpoints: Vec<String>,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn read_target_snapshot(read: impl Fn(&[&str]) -> Option<String>) -> Option<TargetSnapshot> {
    let lookup_owner = || read(&["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
        "org.freedesktop.DBus", "GetNameOwner", "s", INPUTPLUMBER_BUS]);
    let response = lookup_owner()?;
    let owner = scalar(&response)?;
    if !owner.starts_with(':') { return None; }
    let property = |path: &str, iface: &str, key: &str| read(&["get-property", owner, path, iface, key]);
    if scalar(&property(DEFAULT_COMPOSITE_DEVICE_PATH, COMPOSITE_DEVICE_INTERFACE, "Name")?)? != "AYN Odin 3" { return None; }
    let inventory = || property(DEFAULT_COMPOSITE_DEVICE_PATH, COMPOSITE_DEVICE_INTERFACE, "TargetDevices");
    let raw = inventory()?;
    let mut paths = diagnostic_target_paths(&raw)?;
    let mut types = Vec::with_capacity(paths.len());
    let mut endpoints = Vec::with_capacity(paths.len());
    for &path in &paths {
        let entry = property(path, "org.shadowblip.Input.Target", "DeviceType")?;
        let kind = scalar(&entry)?;
        if kind.is_empty() || kind.len() > 32 || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') { return None; }
        types.push(kind.to_owned());
        endpoints.push(format!("{owner} {path} {kind}"));
    }
    // Object paths may be reused by a different target mode while the
    // property calls are in flight. A matching path list alone is not a
    // matching capability observation (Deck/DS5 vs Xbox, rear buttons, etc.).
    for (&path, expected) in paths.iter().zip(&types) {
        let entry = property(path, "org.shadowblip.Input.Target", "DeviceType")?;
        if scalar(&entry)? != expected { return None; }
    }
    if scalar(&property(DEFAULT_COMPOSITE_DEVICE_PATH, COMPOSITE_DEVICE_INTERFACE, "Name")?)? != "AYN Odin 3" {
        return None;
    }
    let end = inventory()?;
    let mut end_paths = diagnostic_target_paths(&end)?;
    paths.sort_unstable();
    end_paths.sort_unstable();
    if paths != end_paths || scalar(&lookup_owner()?)? != owner { return None; }
    endpoints.sort_unstable();
    Some(TargetSnapshot { owner: owner.to_owned(), types, endpoints })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod diagnostics {
    use super::*;
    use crate::bigpicture::{BigPicture, Playback};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use std::sync::atomic::{AtomicU64, Ordering};

    static TARGET_GENERATION: AtomicU64 = AtomicU64::new(0);
    // Visible, managed Odin controller UI only. Slow/failing D-Bus calls are
    // still single-flight; the independent device-card burst has a hard end.
    const INVENTORY_TTL: Duration = Duration::from_millis(750);

    pub(crate) fn target_generation() -> u64 {
        TARGET_GENERATION.load(Ordering::Acquire)
    }

    #[derive(Clone, Default)]
    pub(crate) struct Status {
        pub targets: Option<Vec<String>>,
        pub sources: [Option<String>; 2],
        pub ssc: Option<bool>,
    }

    #[derive(Default)]
    struct Cache {
        sampled: Option<Instant>,
        // Separate scheduling from proof age. A refresh may clear sampled;
        // an in-flight check or its later ancillary reads cannot extend this.
        target_observed: Option<Instant>,
        pending: bool,
        superseded: bool,
        endpoints: Option<Vec<String>>,
        wake_epoch: u64,
        status: Status,
    }
    impl Cache {
        fn retire_targets(&mut self) {
            retire_target_evidence(&mut self.endpoints, &TARGET_GENERATION);
            self.target_observed = None;
            self.status.targets = None;
        }

        fn expire_targets(&mut self, now: Instant) {
            if !target_evidence_fresh(self.target_observed, now) {
                self.retire_targets();
            }
        }
    }
    fn cache() -> &'static Mutex<Cache> {
        static C: OnceLock<Mutex<Cache>> = OnceLock::new();
        C.get_or_init(|| Mutex::new(Cache::default()))
    }

    fn read(args: &[&str]) -> Option<String> {
        let out = std::process::Command::new("/usr/bin/busctl").args(["--system", "--no-pager",
            "--auto-start=no", "--allow-interactive-authorization=no", "--timeout=300ms"])
            .args(args).output().ok()?;
        (out.status.success() && out.stdout.len() <= 4096).then(|| String::from_utf8(out.stdout).ok())?
    }
    pub(crate) fn live_targets() -> Option<TargetSnapshot> { read_target_snapshot(read) }
    pub(crate) fn status(ctx: &egui::Context) -> Status {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        let epoch = crate::odin_resume::recovery::global_wake_epoch();
        if c.wake_epoch != epoch {
            c.wake_epoch = epoch;
            c.sampled = None;
            c.superseded = c.pending;
            c.retire_targets();
            c.status = Status::default();
        }
        // Also retire published targets while a successor is in flight.
        c.expire_targets(Instant::now());
        // No bus, sysfs or service check on the frame thread.
        if !c.pending && c.sampled.is_none_or(|t| t.elapsed() >= INVENTORY_TTL) {
            c.pending = true;
            let ctx = ctx.clone();
            if std::thread::Builder::new().name("odin-diag-inventory".into()).spawn(move || {
                // Bound this evidence from the start of the inventory read,
                // not from worker delivery after other telemetry has completed.
                let observed = Instant::now();
                let (types, endpoints) = match live_targets() {
                    Some(live) => (Some(live.types), Some(live.endpoints)),
                    None => (None, None),
                };
                let mut status = Status { targets: types, sources: client::pads::odin_source_paths(),
                    ssc: read(&["get-property", "org.freedesktop.systemd1",
                        "/org/freedesktop/systemd1/unit/armada_2dssc_2eservice", "org.freedesktop.systemd1.Unit", "ActiveState"])
                        .as_deref().and_then(scalar).map(|s| s == "active") };
                let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
                c.pending = false;
                if std::mem::take(&mut c.superseded) || epoch != crate::odin_resume::recovery::global_wake_epoch() {
                    // A hotplug or explicit action arrived while this sample
                    // was in flight. Its completion must not renew the TTL.
                    c.sampled = None;
                } else {
                    let finished = Instant::now();
                    // The panel might not have painted during the gap. A
                    // fresh result for the same names must still retire an
                    // older observation that already crossed its deadline.
                    c.expire_targets(finished);
                    let endpoints = if target_evidence_fresh(Some(observed), finished) {
                        endpoints
                    } else {
                        status.targets = None;
                        None
                    };
                    note_target_change(c.endpoints.as_deref(), endpoints.as_deref(), &TARGET_GENERATION);
                    c.target_observed = endpoints.as_ref().map(|_| observed);
                    c.endpoints = endpoints;
                    c.status = status;
                    c.sampled = Some(finished);
                }
                drop(c);
                ctx.request_repaint();
            }).is_err() {
                c.pending = false;
                c.sampled = Some(Instant::now());
                c.retire_targets();
                c.status = Status::default();
            }
        }
        // A visible panel wakes once at hard expiry even when the next
        // worker is slow. No timer is requested for a retired proof.
        if let Some(at) = c.target_observed {
            ctx.request_repaint_after(TARGET_EVIDENCE_TTL.saturating_sub(at.elapsed()));
        }
        // Completion wakes the UI while in flight; never request an immediate
        // timer repeatedly for an already-expired, still-running probe.
        if !c.pending && let Some(at) = c.sampled {
            ctx.request_repaint_after(INVENTORY_TTL.saturating_sub(at.elapsed()));
        }
        c.status.clone()
    }
    pub(crate) fn invalidate() {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        c.sampled = None;
        c.superseded = c.pending;
        c.retire_targets();
        c.status = Status::default();
    }

    // A scheduled convergence tick may request a fresh sample, but must not
    // cancel an already-running probe simply because it is slow.
    pub(crate) fn refresh_if_idle() {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        if !c.pending { c.sampled = None; }
    }

    pub(crate) fn can_try(status: &Status) -> bool {
        status.targets.as_deref().is_some_and(xbox_trial_source)
    }
    pub(crate) fn active(bp: &BigPicture) -> bool {
        bp.odin.target_guard.as_ref().and_then(|g| g.trial.as_ref())
            .is_some_and(|h| h.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }
    pub(crate) fn begin(bp: &mut BigPicture, target: ArmadaControllerTarget, ctx: &egui::Context) -> bool {
        if !super::super::odin_session_active() || !bp.active || bp.odin.paused || !target.supports_gyro() || bp.in_game()
            || bp.playback != Playback::Idle || bp.odin.game != Playback::Idle || active(bp) { return false; }
        if bp.odin.target_guard.as_ref().is_some_and(|g| !g.is_trial()) { return false; }
        let original = {
            let c = cache().lock().unwrap_or_else(|e| e.into_inner());
            if c.wake_epoch != crate::odin_resume::recovery::global_wake_epoch() || c.pending
                || !target_evidence_fresh(c.target_observed, Instant::now()) { return false; }
            let Some(types) = c.status.targets.as_ref().filter(|v| xbox_trial_source(v)) else { return false; };
            types.clone()
        };
        let mut g = super::super::plumber::apply_virtual_controller_target(target);
        // Restore exactly what the real composite was using, not a built-in default.
        g.previous_targets = original.clone();
        let restore = g.into_trial();
        let ctx = ctx.clone();
        if std::thread::Builder::new().name("odin-diag-restore".into()).spawn(move || {
            std::thread::sleep(Duration::from_secs(30));
            let mut once = restore.lock().unwrap_or_else(|e| e.into_inner());
            let Some(job) = once.take() else { return; };
            job(DEFAULT_COMPOSITE_DEVICE_PATH, &original);
            drop(once); invalidate(); ctx.request_repaint();
        }).is_err() { drop(g); invalidate(); return false; }
        // Existing game transitions drop this exact guard BEFORE the next game switch.
        bp.odin.target_guard = Some(g);
        invalidate();
        true
    }
    pub(crate) fn finish(bp: &mut BigPicture) {
        bp.odin.retire_trial();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_trial_drop_and_timer_share_exactly_one_restore() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for timer_first in [false, true] {
            let count = Arc::new(AtomicUsize::new(0));
            let restored = count.clone();
            let mut guard = TargetSwitchGuard::with_restore_hook("/test", ["xb360"],
                ArmadaControllerTarget::Ds5, move |_, original| {
                    assert_eq!(original, &["xb360".to_owned()]);
                    restored.fetch_add(1, Ordering::SeqCst);
                });
            let timer = guard.into_trial();
            let fire = || {
                let mut once = timer.lock().unwrap();
                if let Some(job) = once.take() { job("/test", &["xb360".into()]); }
            };
            if timer_first { fire(); }
            drop(guard);
            fire();
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
    }


    // Fake bus properties exercise the actual read sequence without a bus/device.
    fn fake_live_targets(
        before: &[&str], after: &[&str], final_name: &str, final_owner: &str,
    ) -> Option<TargetSnapshot> {
        use std::cell::Cell;
        assert_eq!(before.len(), after.len());
        let owner_reads = Cell::new(0);
        let name_reads = Cell::new(0);
        let inv_reads = Cell::new(0);
        let kind_reads: Vec<_> = before.iter().map(|_| Cell::new(0)).collect();
        let paths: Vec<_> = (0..before.len()).map(|i|
            format!("/org/shadowblip/InputPlumber/devices/target/target{i}")).collect();
        read_target_snapshot(|args| {
            let quoted = |x: &str| format!("s \"{x}\"\n");
            match args {
                ["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus", "GetNameOwner", "s", INPUTPLUMBER_BUS] => {
                    let n = owner_reads.get(); owner_reads.set(n + 1);
                    Some(quoted(if n == 0 { ":1.4" } else { final_owner }))
                }
                ["get-property", ":1.4", DEFAULT_COMPOSITE_DEVICE_PATH,
                    COMPOSITE_DEVICE_INTERFACE, "Name"] => {
                    let n = name_reads.get(); name_reads.set(n + 1);
                    Some(quoted(if n == 0 { "AYN Odin 3" } else { final_name }))
                }
                ["get-property", ":1.4", DEFAULT_COMPOSITE_DEVICE_PATH,
                    COMPOSITE_DEVICE_INTERFACE, "TargetDevices"] => {
                    let n = inv_reads.get(); inv_reads.set(n + 1);
                    let mut ordered = paths.clone();
                    if n != 0 { ordered.reverse(); }
                    Some(format!("ao {} {}", ordered.len(), ordered.iter()
                        .map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(" ")))
                }
                ["get-property", ":1.4", path, "org.shadowblip.Input.Target", "DeviceType"] => {
                    let i = paths.iter().position(|p| p.as_str() == *path)?;
                    let n = kind_reads[i].get(); kind_reads[i].set(n + 1);
                    Some(quoted(if n == 0 { before[i] } else { after[i] }))
                }
                _ => panic!("Unexpected diagnostic read: {args:?}"),
            }
        })
    }

    #[test]
    fn m56t_same_name_hotplug_never_borrows_another_composites_target() {
        use std::sync::atomic::{AtomicU64, Ordering};

        // Both composites report the same display name. Model the external
        // one first, as it can enumerate first again after being unplugged.
        const EXTERNAL: &str = "/org/shadowblip/InputPlumber/CompositeDevice1";
        const BASE: &str = "/org/shadowblip/InputPlumber/devices/target/";
        let sample = |built_in: Option<(&str, &str)>, external: Option<(&str, &str)>| {
            let records = [(EXTERNAL, external), (DEFAULT_COMPOSITE_DEVICE_PATH, built_in)];
            let entry = |object: &str| records.iter().find(|(c, _)| *c == object)?.1;
            read_target_snapshot(|args| match args {
                ["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus", "GetNameOwner", "s", INPUTPLUMBER_BUS] =>
                    Some("s \":1.11\"".into()),
                ["get-property", ":1.11", object, COMPOSITE_DEVICE_INTERFACE, "Name"] =>
                    entry(object).map(|_| "s \"AYN Odin 3\"".into()),
                ["get-property", ":1.11", object, COMPOSITE_DEVICE_INTERFACE, "TargetDevices"] =>
                    entry(object).map(|(leaf, _)| format!("ao 1 \"{BASE}{leaf}\"")),
                ["get-property", ":1.11", path, "org.shadowblip.Input.Target", "DeviceType"] => {
                    let leaf = path.strip_prefix(BASE)?;
                    records.iter().filter_map(|(_, pad)| *pad)
                        .find(|(target, _)| *target == leaf).map(|(_, kind)| format!("s \"{kind}\""))
                }
                _ => None,
            })
        };
        let capability = |s: &TargetSnapshot| {
            assert_eq!(s.types.len(), 1);
            let target = ArmadaControllerTarget::from_armada_id(&s.types[0]).unwrap();
            (target.supports_gyro(), target.native_paddle_count())
        };

        let deck = Some(("gamepad0", "deck-uhid"));
        let external_xbox = Some(("gamepad1", "xb360"));
        let both = sample(deck, external_xbox).unwrap();
        let alone = sample(deck, None).unwrap();
        let returned = sample(deck, Some(("gamepad1", "ds5"))).unwrap();
        let generation = AtomicU64::new(0);
        for current in [&both, &alone, &returned] {
            assert_eq!(capability(current), (true, 4));
            assert_eq!(current.endpoints, [format!(":1.11 {BASE}gamepad0 deck-uhid")]);
            note_target_change(Some(&both.endpoints), Some(&current.endpoints), &generation);
        }
        assert_eq!(generation.load(Ordering::Acquire), 0);

        // The external controller now owns the old target path and still
        // reports the handheld's name. It cannot stand in for a missing Odin.
        assert!(sample(None, deck).is_none());
        let rebound = sample(Some(("gamepad2", "ds5")), deck).unwrap();
        assert_eq!(capability(&rebound), (true, 0));
        assert_eq!(rebound.endpoints, [format!(":1.11 {BASE}gamepad2 ds5")]);
        note_target_change(Some(&returned.endpoints), Some(&rebound.endpoints), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 1);
        let xbox = sample(Some(("gamepad2", "xbox-series")), deck).unwrap();
        assert_eq!(capability(&xbox), (false, 0));
    }


    #[test]
    fn m44i_same_path_mode_switch_cannot_publish_old_native_capabilities() {
        let f = |a: &[&str], b: &[&str]| fake_live_targets(a, b, "AYN Odin 3", ":1.4");
        for (a,b) in [("deck-uhid","xb360"), ("ds5","xbox-series"),
            ("xb360","deck-uhid"), ("deck-uhid","unknown"),
            ("ds5","deck-uhid"), ("mouse","ds5")] {
            let old = [a, "keyboard"];
            let new = [b, "keyboard"];
            assert!(f(&old, &new).is_none(), "torn read: {a} -> {b}");
            let fresh = f(&new, &new).expect("stable next sample");
            assert_eq!(fresh.types, new);
        }
        assert!(fake_live_targets(&["ds5"], &["ds5"], "Other device", ":1.4").is_none());
        assert!(fake_live_targets(&["deck-uhid"], &["deck-uhid"], "AYN Odin 3", ":1.5").is_none());
    }

    #[test]
    fn m44i_stable_target_and_exact_restore_keep_trusted_capability() {
        use ArmadaControllerTarget::*;
        let f = |a: &[&str]| fake_live_targets(a, a, "AYN Odin 3", ":1.4").unwrap();
        for (target, gyro, paddles) in [(DeckUhid, true, 4), (Ds5, true, 0),
            (Xb360, false, 0), (XboxSeries, false, 0)] {
            let types = [target.id_str(), "keyboard", "mouse"];
            let snapshot = f(&types);
            assert_eq!(snapshot.types, types);
            assert_eq!(snapshot.owner, ":1.4");
            let parsed = ArmadaControllerTarget::from_armada_id(&snapshot.types[0]).unwrap();
            assert_eq!((parsed.supports_gyro(), parsed.native_paddle_count()), (gyro,paddles));
            assert_eq!(xbox_trial_source(&snapshot.types), target == Xb360);
        }
        let original = ["deck-uhid", "keyboard", "mouse", "xb360"];
        let before = f(&original);
        assert!(!xbox_trial_source(&before.types));
        let guard = TargetSwitchGuard::new("/test", before.types.clone(), Xb360);
        assert_eq!(f(&["xb360", "keyboard", "mouse"]).types[0], "xb360");
        let restored = guard.finish();
        assert_eq!(restored, original);
        let back: Vec<_> = restored.iter().map(String::as_str).collect();
        let returned = f(&back);
        assert_eq!(returned.types, original);
        let deck = ArmadaControllerTarget::from_armada_id(&returned.types[0]).unwrap();
        assert!(deck.supports_gyro());
        assert_eq!(deck.native_paddle_count(), 4);
        let mixed = f(&["xb360", "unknown", "mouse"]);
        assert!(!xbox_trial_source(&mixed.types));
        assert!(ArmadaControllerTarget::from_armada_id(&mixed.types[1]).is_none());
    }

    #[test]
    fn observed_target_generation_counts_real_changes_only() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let generation = AtomicU64::new(0);
        let xbox = ["xb360".to_owned(), "mouse".to_owned()];
        let reversed = ["mouse".to_owned(), "xb360".to_owned()];
        let ds5 = ["ds5".to_owned(), "mouse".to_owned()];
        note_target_change(None, Some(&xbox), &generation);
        note_target_change(Some(&xbox), Some(&reversed), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 1);
        note_target_change(Some(&reversed), Some(&ds5), &generation);
        note_target_change(Some(&ds5), None, &generation);
        note_target_change(None, None, &generation);
        assert_eq!(generation.load(Ordering::Acquire), 3);
    }

    #[test]
    fn m49c_reconnect_snapshot_never_reuses_old_endpoint_ownership() {
        use crate::odin_resume::recovery::{TargetWrite, target_write_plan};
        use std::cell::Cell;
        use std::sync::atomic::{AtomicU64, Ordering};

        // Synthetic transport feeds the actual double-read inventory, type,
        // name and owner checks. Paths may be permuted, removed or duplicated.
        let sample = |owner: &str, start: &[(&str, &str)], end: &[(&str, &str)],
                      unavailable: Option<&str>| {
            let base = "/org/shadowblip/InputPlumber/devices/target/";
            let inventories = Cell::new(0);
            read_target_snapshot(|args| {
                match args {
                    ["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                      "org.freedesktop.DBus", "GetNameOwner", "s", INPUTPLUMBER_BUS] =>
                        Some(format!("s \"{owner}\"")),
                    ["get-property", found, DEFAULT_COMPOSITE_DEVICE_PATH,
                      COMPOSITE_DEVICE_INTERFACE, "Name"] if *found == owner =>
                        Some("s \"AYN Odin 3\"".into()),
                    ["get-property", found, DEFAULT_COMPOSITE_DEVICE_PATH,
                      COMPOSITE_DEVICE_INTERFACE, "TargetDevices"] if *found == owner => {
                        let n = inventories.get();
                        inventories.set(n + 1);
                        let items = if n == 0 { start } else { end };
                        Some(format!("ao {} {}", items.len(), items.iter().map(|(leaf, _)|
                            format!("\"{base}{leaf}\"")).collect::<Vec<_>>().join(" ")))
                    }
                    ["get-property", found, path, "org.shadowblip.Input.Target", "DeviceType"]
                      if *found == owner => {
                        let leaf = path.strip_prefix(base)?;
                        if unavailable == Some(leaf) { return None; }
                        let (_, kind) = start.iter().find(|(p, _)| *p == leaf)?;
                        Some(format!("s \"{kind}\""))
                    }
                    _ => panic!("unexpected or cross-owner read {args:?}"),
                }
            })
        };

        let a = [("gamepad0", "xb360"), ("mouse0", "mouse")];
        let reordered = [a[1], a[0]];
        let duplicate_path = [a[0], a[0]];
        let duplicate_kind = [a[0], ("gamepad1", "xb360")];
        let replaced = [("gamepad1", "xb360"), a[1]];
        let old = sample(":1.4", &a, &reordered, None).unwrap();
        let same = sample(":1.4", &reordered, &a, None).unwrap();
        assert_eq!(old.types, ["xb360", "mouse"]);
        assert_eq!(same.types, ["mouse", "xb360"]);
        assert_eq!(old.endpoints, same.endpoints);
        assert!(xbox_trial_source(&old.types));

        let generation = AtomicU64::new(0);
        let mut endpoints = Some(old.endpoints.clone());
        note_target_change(endpoints.as_deref(), Some(&same.endpoints), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 0);

        assert!(sample(":1.4", &duplicate_path, &duplicate_path, None).is_none());
        assert!(sample(":1.4", &a, &duplicate_path, None).is_none());
        assert!(sample(":1.4", &a, &replaced, None).is_none());
        assert!(sample(":1.4", &a, &a, Some("gamepad0")).is_none());
        assert!(sample(":1.4", &[], &[], None).is_none());
        let ambiguous = sample(":1.4", &duplicate_kind, &duplicate_kind, None).unwrap();
        assert!(!xbox_trial_source(&ambiguous.types),
            "two different paths advertising the same kind cannot start a trial");

        // A failed or unavailable observation retires the published evidence
        // exactly once. Re-observing the same logical names is a new sample.
        retire_target_evidence(&mut endpoints, &generation);
        assert!(endpoints.is_none());
        retire_target_evidence(&mut endpoints, &generation);
        assert_eq!(generation.load(Ordering::Acquire), 1);
        let returned = sample(":1.4", &a, &a, None).unwrap();
        note_target_change(endpoints.as_deref(), Some(&returned.endpoints), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 2);

        let desired = vec!["ds5".to_owned(), "mouse".to_owned()];
        let restored = sample(":1.4", &replaced, &replaced, None).unwrap();
        let restarted = sample(":1.5", &a, &a, None).unwrap();
        assert_eq!(old.types, restored.types);
        assert_eq!(old.types, restarted.types);
        note_target_change(Some(&returned.endpoints), Some(&restored.endpoints), &generation);
        note_target_change(Some(&restored.endpoints), Some(&restarted.endpoints), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 4);

        // This is the existing production write planner used by the switcher:
        // a changed owner or endpoint path cannot inherit a retired restore.
        assert_eq!(target_write_plan(false, Some(&old.endpoints), &old.endpoints,
            &old.types, &desired), TargetWrite::Write);
        for changed in [&restored, &restarted, &ambiguous] {
            assert_eq!(target_write_plan(false, Some(&old.endpoints), &changed.endpoints,
                &changed.types, &desired), TargetWrite::Superseded);
        }
        assert_eq!(target_write_plan(false, Some(&old.endpoints), &same.endpoints,
            &same.types, &old.types), TargetWrite::Unchanged);
    }

    #[test]
    fn w52_target_evidence_hard_expiry_uses_observation_not_delivery() {
        use std::time::{Duration, Instant};
        let observed = Instant::now();
        let just_before = observed + Duration::from_millis(2999);
        let limit = observed + Duration::from_secs(3);
        assert!(!target_evidence_fresh(None, observed));
        assert!(target_evidence_fresh(Some(observed), observed));
        assert!(target_evidence_fresh(Some(observed), just_before));
        assert!(!target_evidence_fresh(Some(observed), limit));
        assert!(!target_evidence_fresh(Some(observed), limit + Duration::from_millis(1)));
        assert!(!target_evidence_fresh(Some(limit), observed));
        // A newly proven same-name endpoint can publish a new observation.
        assert!(target_evidence_fresh(Some(limit), limit));
    }

    #[test]
    fn w52_target_invalidation_retires_known_evidence_once_and_same_path_is_a_new_read() {
        use std::sync::atomic::{AtomicU64,Ordering};
        let generation=AtomicU64::new(14);
        let previous=vec!["synthetic-owner/path ds5".to_owned()];
        let mut endpoints=Some(previous.clone());
        retire_target_evidence(&mut endpoints,&generation);
        assert!(endpoints.is_none());
        assert_eq!(generation.load(Ordering::Acquire),15);
        retire_target_evidence(&mut endpoints,&generation);
        assert_eq!(generation.load(Ordering::Acquire),15);
        note_target_change(endpoints.as_deref(),Some(&previous),&generation);
        assert_eq!(generation.load(Ordering::Acquire),16);
    }

    #[test]
    fn w27_diagnostic_inventory_checks_endpoints_not_only_advertised_types() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let generation = AtomicU64::new(0);
        let a = [":1.3 gamepad0 ds5".to_owned(), ":1.3 mouse0 mouse".to_owned()];
        let mut b = a.clone();
        b.swap(0, 1);
        note_target_change(Some(&a), Some(&b), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 0);
        b[1] = ":1.3 gamepad1 ds5".into();
        note_target_change(Some(&a), Some(&b), &generation);
        let c = [":1.4 mouse0 mouse".to_owned(), ":1.4 gamepad1 ds5".to_owned()];
        note_target_change(Some(&b), Some(&c), &generation);
        assert_eq!(generation.load(Ordering::Acquire), 2);

        let gp = "/org/shadowblip/InputPlumber/devices/target/gamepad0";
        let aux = "/org/shadowblip/InputPlumber/devices/target/mouse0";
        let valid = format!("ao 2 \"{gp}\" \"{aux}\"");
        assert_eq!(diagnostic_target_paths(&valid), Some(vec![gp, aux]));
        for bad in [format!("ao 2 \"{gp}\" \"{gp}\""), format!("ao 2 \"{gp}\""),
            format!("ao 1 \"{gp}\" \"{aux}\""), format!("ao 9 \"{gp}\""),
            format!("ao 1 \"{gp}/child\""), "ao 1 \"/outside/gamepad0\"".to_owned()] {
            assert!(diagnostic_target_paths(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn xbox_diagnostic_only_offers_motion_trials_for_unambiguous_live_targets() {
        let types = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for xs in [&["xb360"][..], &["mouse", "touchpad", "xb360", "keyboard"]] {
            let saved = types(xs);
            assert!(xbox_trial_source(&saved));
            for requested in [ArmadaControllerTarget::DeckUhid, ArmadaControllerTarget::Ds5] {
                assert!(requested.supports_gyro());
                let guard = TargetSwitchGuard::new("/test", saved.clone(), requested);
                assert_eq!(guard.finish(), saved);
            }
        }
        for xs in [&[][..], &["mouse"], &["xb360", "xb360"], &["ds5", "xb360"], &["deck-uhid", "xb360"], &["unknown", "xb360"]] {
            assert!(!xbox_trial_source(&types(xs)));
        }
    }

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
    fn explicit_controller_labels_keep_ids_and_warning_capability_in_all_locales() {
        for target in ArmadaControllerTarget::ALL {
            assert_eq!(target.display_name(i18n::Lang::English), target.display_name_en());
            assert_eq!(target.display_name(i18n::Lang::SimplifiedChinese), target.display_name_zh_cn());
            assert_eq!(target.gyro_warning(i18n::Lang::SimplifiedChinese), target.gyro_warning_zh_cn());
            for lang in i18n::Lang::ALL {
                assert!(target.display_name(lang).contains(target.id_str()), "{lang:?}: {target}");
                assert_eq!(target.gyro_warning(lang).is_none(), target.is_motion_capable());
            }
        }
    }

    #[test]
    fn deck_target_exposes_four_paddles_while_plain_ds5_only_adds_motion() {
        use ArmadaControllerTarget::*;
        for (target, paddles, gyro) in [(DeckUhid, 4, true), (Ds5, 0, true), (Xb360, 0, false), (XboxSeries, 0, false)] {
            assert_eq!((target.native_paddle_count(), target.supports_gyro()), (paddles, gyro));
            assert!(target.supports_rumble_probe()); // independent of the live endpoint
        }
    }

    #[test]
    fn invalid_set_target_object_never_falls_back_to_another_pad() {
        for path in ["/a//b", "relative", "/wrong-name", "/trailing/", "/with space", "/bad.thing", " /pad", "/pad "] {
            assert!(build_set_target_devices_argv_from_slice(path, &["xb360"]).is_empty());
        }
        assert!(!build_set_target_devices_argv_from_slice("/device_1/pad2", &["deck-uhid"]).is_empty());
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
    }

    #[test]
    fn deck_game_apply_has_one_standard_pad_without_rewriting_restore_snapshot() {
        let argv = build_set_target_devices_argv_preserving_xb360(
            DEFAULT_COMPOSITE_DEVICE_PATH, ArmadaControllerTarget::DeckUhid, false);
        assert_eq!(&argv[9..], &["deck-uhid", "keyboard", "mouse", "xb360"]);
        let previous = ["mouse", "deck-uhid", "keyboard"];
        let restore = build_set_target_devices_argv_from_slice(DEFAULT_COMPOSITE_DEVICE_PATH, &previous);
        assert_eq!(&restore[9..], &previous);
        let sony = build_set_target_devices_argv_preserving_xb360(
            DEFAULT_COMPOSITE_DEVICE_PATH, ArmadaControllerTarget::Ds5, false);
        assert!(!sony.iter().any(|arg| arg == "xb360"));
    }

    #[test]
    fn preserving_xb360_never_drops_xb360_from_deck_uhid_or_restore_targets() {
        assert_eq!(
            ArmadaControllerTarget::DeckUhid.dbus_target_vec(true),
            vec!["deck-uhid", "keyboard", "mouse", "xb360"]
        );
        assert_eq!(
            ArmadaControllerTarget::Ds5.dbus_target_vec(true),
            vec!["ds5", "keyboard", "mouse", "xb360"]
        );
        // Xb360 already includes "xb360" and must not duplicate it.
        assert_eq!(
            ArmadaControllerTarget::Xb360.dbus_target_vec(true),
            vec!["xb360", "keyboard", "mouse", "touchpad"]
        );
        let argv = build_set_target_devices_argv_preserving_xb360(
            DEFAULT_COMPOSITE_DEVICE_PATH,
            ArmadaControllerTarget::DeckUhid,
            true,
        );
        assert_eq!(argv[8], "4");
        assert_eq!(&argv[9..], &["deck-uhid", "keyboard", "mouse", "xb360"]);

        let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);
        let guard = TargetSwitchGuard::from_previous_target_preserving_xb360(
            DEFAULT_COMPOSITE_DEVICE_PATH,
            ArmadaControllerTarget::DeckUhid,
            ArmadaControllerTarget::Ds5,
            true,
            move |_path, targets| {
                calls_ref.lock().unwrap().push(targets.to_vec());
            },
        );
        let restored = guard.finish();
        assert_eq!(restored, vec!["deck-uhid", "keyboard", "mouse", "xb360"]);
        assert_eq!(
            calls.lock().unwrap()[0],
            vec!["deck-uhid", "keyboard", "mouse", "xb360"]
        );
    }
}
