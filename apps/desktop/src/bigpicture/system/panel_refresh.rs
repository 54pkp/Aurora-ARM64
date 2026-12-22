//! Odin 3 panel calibration status & Sway DSI-1 60/120Hz refresh switcher.
//!
//! Verified Odin 3 hardware facts (`card1-DSI-1`):
//! - Native modes: `1080x1920@120Hz` (267843 kHz) and `1080x1920@60Hz` (267911 kHz)
//! - Panel orientation: `3` (right), no `VRR_CAPABLE`
//! - Calibration helper: `/usr/libexec/armada/panel-calibration status`

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
#[cfg(any(test, target_os = "linux"))]
use serde_json::Value;

/// Path to the Armada panel-calibration helper on Odin 3.
#[cfg(target_os = "linux")]
pub(crate) const PANEL_CALIBRATION_BIN: &str = "/usr/libexec/armada/panel-calibration";

/// Sway output name corresponding to `card1-DSI-1`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_SWAY_OUTPUT: &str = "DSI-1";

/// Native panel width in pixels (pre-rotation portrait framebuffer).
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NATIVE_WIDTH: u32 = 1080;

/// Native panel height in pixels (pre-rotation portrait framebuffer).
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NATIVE_HEIGHT: u32 = 1920;

/// Default launcher baseline refresh rate on Odin 3.
pub(crate) const ODIN3_LAUNCHER_BASELINE_RATE: OdinRefreshRate = OdinRefreshRate::Hz120;

/// Filename for persisted panel refresh baseline & per-game overrides.
const PANEL_REFRESH_FILENAME: &str = "panel_refresh.json";

/// Upper sanity bound for refresh rates in Hz.
#[cfg(any(test, target_os = "linux"))]
const MAX_SANE_REFRESH_HZ: u32 = 480;

/// Upper sanity bound for mode dimensions in pixels.
#[cfg(any(test, target_os = "linux"))]
const MAX_SANE_DIMENSION_PX: u32 = 16_384;

/// Maximum allowed length for a Sway output identifier.
#[cfg(any(test, target_os = "linux"))]
const MAX_OUTPUT_NAME_LEN: usize = 64;

/// Parsed output of `/usr/libexec/armada/panel-calibration status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelCalibrationStatus {
    pub(crate) supported: bool,
    pub(crate) saved_120: Option<u32>,
    pub(crate) saved_60: Option<u32>,
    pub(crate) live_120: Option<u32>,
    pub(crate) live_60: Option<u32>,
}

impl PanelCalibrationStatus {
    /// Parse `/usr/libexec/armada/panel-calibration status` JSON safely.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn parse_json(raw: &str) -> Result<Self, &'static str> {
        let root: Value =
            serde_json::from_str(raw).map_err(|_| "invalid panel-calibration status JSON")?;
        let obj = root
            .as_object()
            .ok_or("panel-calibration status root must be a JSON object")?;

        let supported = obj
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (saved_120, saved_60) = extract_frame_len_pair(obj.get("saved"));
        let (live_120, live_60) = extract_frame_len_pair(obj.get("live"));

        Ok(Self {
            supported,
            saved_120,
            saved_60,
            live_120,
            live_60,
        })
    }

    /// True if either saved 120Hz or 60Hz calibration overrides are present.
    pub(crate) const fn has_saved_overrides(&self) -> bool {
        self.saved_120.is_some() || self.saved_60.is_some()
    }

    /// Format effective 120Hz/60Hz frame-length calibration values for UI display.
    ///
    /// Resolves `saved` overrides ahead of `live` values and never emits raw Rust
    /// `Debug` strings (`Some(...)` / `None`).
    pub(crate) fn format_timing_summary(&self) -> Option<String> {
        let v120 = self.saved_120.or(self.live_120);
        let v60 = self.saved_60.or(self.live_60);
        match (v120, v60) {
            (Some(a), Some(b)) => Some(format!("120Hz {a} / 60Hz {b}")),
            (Some(a), None) => Some(format!("120Hz {a}")),
            (None, Some(b)) => Some(format!("60Hz {b}")),
            (None, None) => None,
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn extract_frame_len_pair(section: Option<&Value>) -> (Option<u32>, Option<u32>) {
    let Some(map) = section.and_then(Value::as_object) else {
        return (None, None);
    };
    let v120 = map
        .get("frame_len_120")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let v60 = map
        .get("frame_len_60")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    (v120, v60)
}

/// Query `/usr/libexec/armada/panel-calibration status` directly without a shell.
#[cfg(target_os = "linux")]
pub(crate) fn query_panel_calibration_status() -> Result<PanelCalibrationStatus, &'static str> {
    let output = std::process::Command::new(PANEL_CALIBRATION_BIN)
        .arg("status")
        .output()
        .map_err(|_| "failed to execute panel-calibration helper")?;
    if !output.status.success() {
        return Err("panel-calibration status exited with non-zero status");
    }
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|_| "panel-calibration status output is not valid UTF-8")?;
    PanelCalibrationStatus::parse_json(stdout)
}

/// Supported discrete refresh rates on the Odin 3 DSI-1 panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OdinRefreshRate {
    Hz60,
    #[default]
    Hz120,
}

impl OdinRefreshRate {
    /// Numeric refresh rate in Hz.
    pub(crate) const fn as_hz(self) -> u32 {
        match self {
            Self::Hz60 => 60,
            Self::Hz120 => 120,
        }
    }

    /// Map a discrete refresh rate in Hz (`60` or `120`) to [`OdinRefreshRate`].
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) const fn from_hz(hz: u32) -> Option<Self> {
        match hz {
            59..=61 => Some(Self::Hz60),
            115..=125 => Some(Self::Hz120),
            _ => None,
        }
    }

    /// Map a Sway millihertz refresh value (e.g. `60000`, `120000`) to [`OdinRefreshRate`].
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) const fn from_mhz(mhz: u32) -> Option<Self> {
        Self::from_hz(mhz.saturating_add(500) / 1000)
    }

    /// Human-readable label for UI display.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Hz60 => "60 Hz",
            Self::Hz120 => "120 Hz",
        }
    }
}

impl fmt::Display for OdinRefreshRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}Hz", self.as_hz())
    }
}

/// Validate a Sway output identifier against command injection and flag spoofing.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn validate_sway_output_name(output_name: &str) -> Result<(), &'static str> {
    if output_name.is_empty() {
        return Err("sway output name must not be empty");
    }
    if output_name.len() > MAX_OUTPUT_NAME_LEN {
        return Err("sway output name exceeds maximum length");
    }
    let bytes = output_name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("sway output name must start with an ASCII alphanumeric character");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return Err("sway output name contains disallowed characters");
    }
    Ok(())
}

/// Build an exact Sway IPC mode command: `output <NAME> mode <W>x<H>@<HZ>Hz`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_sway_output_mode_cmd(
    output_name: &str,
    width: u32,
    height: u32,
    hz: u32,
) -> Result<String, &'static str> {
    validate_sway_output_name(output_name)?;
    if width == 0 || height == 0 {
        return Err("mode dimensions must be non-zero");
    }
    if width > MAX_SANE_DIMENSION_PX || height > MAX_SANE_DIMENSION_PX {
        return Err("mode dimensions out of range");
    }
    if hz == 0 || hz > MAX_SANE_REFRESH_HZ {
        return Err("refresh rate out of range");
    }
    Ok(format!("output {output_name} mode {width}x{height}@{hz}Hz"))
}

/// Build the exact Sway IPC mode command for Odin 3's internal `DSI-1` panel.
#[cfg(test)]
pub(crate) fn build_odin3_sway_mode_cmd(rate: OdinRefreshRate) -> String {
    format!(
        "output {ODIN3_SWAY_OUTPUT} mode {ODIN3_NATIVE_WIDTH}x{ODIN3_NATIVE_HEIGHT}@{}Hz",
        rate.as_hz()
    )
}

/// Backend interface for applying a discrete [`OdinRefreshRate`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) trait RefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str>;
}

/// Live Sway IPC refresh applier invoking `swaymsg -- <cmd>` without a shell.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwayRefreshApplier {
    output_name: String,
    width: u32,
    height: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl SwayRefreshApplier {
    /// Create an applier targeting Odin 3's verified `DSI-1` `1080x1920` panel.
    pub(crate) fn odin3() -> Self {
        Self {
            output_name: ODIN3_SWAY_OUTPUT.to_owned(),
            width: ODIN3_NATIVE_WIDTH,
            height: ODIN3_NATIVE_HEIGHT,
        }
    }

    /// Build the exact Sway IPC command string for `rate`.
    pub(crate) fn command_for(&self, rate: OdinRefreshRate) -> Result<String, &'static str> {
        build_sway_output_mode_cmd(&self.output_name, self.width, self.height, rate.as_hz())
    }
}

// swaymsg can exit successfully while returning a negative per-command receipt.
#[cfg(any(test, target_os = "linux"))]
fn sway_mode_accepted(raw: &[u8]) -> bool {
    serde_json::from_slice::<Value>(raw).ok().is_some_and(|reply|
        reply.as_array().is_some_and(|rows| rows.len() == 1
            && rows[0].get("success").and_then(Value::as_bool) == Some(true)))
}

#[cfg(any(test, target_os = "linux"))]
impl RefreshApplier for SwayRefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        let cmd = self.command_for(rate)?;
        #[cfg(target_os = "linux")]
        {
            let reply = std::process::Command::new("swaymsg")
                .args(["-r", "--"])
                .arg(&cmd)
                .output()
                .map_err(|_| "failed to spawn swaymsg")?;
            if reply.status.success() && sway_mode_accepted(&reply.stdout) {
                Ok(())
            } else {
                Err("swaymsg rejected output mode command")
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cmd;
            Err("sway output switching is only supported on Linux")
        }
    }
}

/// Build a validated `kscreen-doctor` output mode argument:
/// `output.<NAME>.mode.<W>x<H>@<HZ>`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn build_kscreen_doctor_mode_arg(
    output_name: &str,
    width: u32,
    height: u32,
    hz: u32,
) -> Result<String, &'static str> {
    validate_sway_output_name(output_name)?;
    if width == 0 || height == 0 {
        return Err("mode dimensions must be non-zero");
    }
    if width > MAX_SANE_DIMENSION_PX || height > MAX_SANE_DIMENSION_PX {
        return Err("mode dimensions out of range");
    }
    if hz == 0 || hz > MAX_SANE_REFRESH_HZ {
        return Err("refresh rate out of range");
    }
    Ok(format!("output.{output_name}.mode.{width}x{height}@{hz}"))
}

/// Fallback KWin/Plasma refresh applier invoking `kscreen-doctor` directly without a shell
/// when `SWAYSOCK` is unset.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KScreenDoctorRefreshApplier {
    output_name: String,
    width: u32,
    height: u32,
}

#[cfg(any(test, target_os = "linux"))]
impl KScreenDoctorRefreshApplier {
    /// Create a KWin applier targeting Odin 3's `DSI-1` `1080x1920` panel.
    pub(crate) fn odin3() -> Self {
        Self {
            output_name: ODIN3_SWAY_OUTPUT.to_owned(),
            width: ODIN3_NATIVE_WIDTH,
            height: ODIN3_NATIVE_HEIGHT,
        }
    }

    /// Build the exact `kscreen-doctor` argv token for `rate`.
    pub(crate) fn mode_arg_for(&self, rate: OdinRefreshRate) -> Result<String, &'static str> {
        build_kscreen_doctor_mode_arg(&self.output_name, self.width, self.height, rate.as_hz())
    }
}

#[cfg(any(test, target_os = "linux"))]
impl RefreshApplier for KScreenDoctorRefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        let arg = self.mode_arg_for(rate)?;
        #[cfg(target_os = "linux")]
        {
            let status = std::process::Command::new("kscreen-doctor")
                .arg(&arg)
                .status()
                .map_err(|_| "failed to spawn kscreen-doctor")?;
            if status.success() {
                Ok(())
            } else {
                Err("kscreen-doctor rejected output mode command")
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = arg;
            Err("kscreen-doctor output switching is only supported on Linux")
        }
    }
}

/// Parse `swaymsg -t get_outputs -r` JSON to detect the active refresh rate of `output_name`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_sway_get_outputs_refresh(
    raw: &str,
    output_name: &str,
) -> Option<OdinRefreshRate> {
    let root: Value = serde_json::from_str(raw).ok()?;
    let outputs = root.as_array()?;
    for out in outputs {
        let obj = out.as_object()?;
        if obj.get("name").and_then(Value::as_str) != Some(output_name) {
            continue;
        }
        if obj.get("active").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let refresh_mhz = obj
            .get("current_mode")
            .and_then(Value::as_object)
            .and_then(|m| m.get("refresh"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())?;
        return OdinRefreshRate::from_mhz(refresh_mhz);
    }
    None
}

/// Strip ANSI CSI escape sequences (`\x1b[...m`) emitted by `kscreen-doctor -o`.
#[cfg(any(test, target_os = "linux"))]
fn strip_ansi_csi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parse `kscreen-doctor -o` output to detect the active (`*`) refresh rate of `output_name`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_kscreen_doctor_outputs_refresh(
    raw: &str,
    output_name: &str,
) -> Option<OdinRefreshRate> {
    let clean = strip_ansi_csi(raw);
    let mut in_target = false;
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Output:") {
            in_target = trimmed.split_whitespace().any(|tok| tok == output_name);
            continue;
        }
        if !in_target {
            continue;
        }
        for token in trimmed.split_whitespace() {
            if !token.contains('*') {
                continue;
            }
            let Some((_, after_at)) = token.split_once('@') else {
                continue;
            };
            let hz_str: String = after_at
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if let Ok(hz_f) = hz_str.parse::<f32>()
                && hz_f.is_finite()
                && hz_f > 0.0
            {
                if let Some(rate) = OdinRefreshRate::from_hz(hz_f.round() as u32) {
                    return Some(rate);
                }
            }
        }
    }
    None
}

/// Probe the live Odin 3 `DSI-1` refresh rate read-only via Sway `GET_OUTPUTS`
/// when `SWAYSOCK` is set, or `kscreen-doctor -o` under Plasma/KWin.
pub(crate) fn probe_live_odin3_refresh_rate() -> Option<OdinRefreshRate> {
    #[cfg(target_os = "linux")]
    {
        let has_sway = std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty());
        if has_sway {
            let output = std::process::Command::new("swaymsg")
                .args(["-t", "get_outputs", "-r"])
                .output()
                .ok()?;
            if output.status.success() {
                let stdout = std::str::from_utf8(&output.stdout).ok()?;
                return parse_sway_get_outputs_refresh(stdout, ODIN3_SWAY_OUTPUT);
            }
            return None;
        }
        let output = std::process::Command::new("kscreen-doctor")
            .arg("-o")
            .output()
            .ok()?;
        if output.status.success() {
            let stdout = std::str::from_utf8(&output.stdout).ok()?;
            return parse_kscreen_doctor_outputs_refresh(stdout, ODIN3_SWAY_OUTPUT);
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Apply `rate` to Odin 3 `DSI-1` using Sway IPC when `SWAYSOCK` is set, or
/// validated `kscreen-doctor` fallback when running under Plasma/KWin.
#[cfg(target_os = "linux")]
pub(crate) fn apply_odin3_refresh_rate(rate: OdinRefreshRate) -> Result<(), &'static str> {
    let has_sway = std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty());
    if has_sway {
        SwayRefreshApplier::odin3().apply_rate(rate)
    } else {
        KScreenDoctorRefreshApplier::odin3().apply_rate(rate)
    }
}

/// Persisted global baseline refresh rate plus optional per-game `AppId` overrides
/// (`$XDG_CONFIG_HOME/aurora/panel_refresh.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PanelRefreshConfig {
    pub baseline: OdinRefreshRate,
    pub per_game: BTreeMap<u32, OdinRefreshRate>,
}

impl Default for PanelRefreshConfig {
    fn default() -> Self {
        Self {
            baseline: ODIN3_LAUNCHER_BASELINE_RATE,
            per_game: BTreeMap::new(),
        }
    }
}

/// Process-wide persisted panel refresh store shared between QAM, Settings,
/// and post-wake reconciliation.
#[derive(Clone, Debug)]
pub(crate) struct PanelRefreshStore {
    path: PathBuf,
    config: PanelRefreshConfig,
    baseline_user_modified: bool,
    #[cfg(any(test, target_os = "linux"))]
    last_active_app: Option<u32>,
}

static PANEL_REFRESH_STORE: OnceLock<Mutex<PanelRefreshStore>> = OnceLock::new();

fn save_json_atomic(path: &Path, json: &str) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes())?;
    std::fs::rename(&tmp, path)
}

impl PanelRefreshStore {
    /// Returns the process-wide singleton store backed by
    /// `$XDG_CONFIG_HOME/aurora/panel_refresh.json`.
    ///
    /// When `panel_refresh.json` does not yet exist (or is corrupt), this
    /// initializes immediately with [`ODIN3_LAUNCHER_BASELINE_RATE`] without
    /// blocking the UI thread and spawns a single detached
    /// `aurora-refresh-probe` background thread to detect the live panel rate.
    pub(crate) fn global() -> &'static Mutex<Self> {
        let mut needs_probe = false;
        let store = PANEL_REFRESH_STORE.get_or_init(|| {
            let path = client::store::config_dir().join(PANEL_REFRESH_FILENAME);
            let loaded = Self::load_or_init_from_path(path, || {
                needs_probe = true;
                None
            });
            Mutex::new(loaded)
        });
        if needs_probe {
            spawn_background_refresh_probe(store);
        }
        store
    }

    /// Load `panel_refresh.json` from `path`, or initialize from `live_probe`
    /// when absent/corrupt (falling back to [`ODIN3_LAUNCHER_BASELINE_RATE`]).
    pub(crate) fn load_or_init_from_path(
        path: PathBuf,
        live_probe: impl FnOnce() -> Option<OdinRefreshRate>,
    ) -> Self {
        let persisted = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PanelRefreshConfig>(&raw).ok());
        let (config, baseline_user_modified) = match persisted {
            Some(cfg) => (cfg, true),
            None => (
                PanelRefreshConfig {
                    baseline: live_probe().unwrap_or(ODIN3_LAUNCHER_BASELINE_RATE),
                    per_game: BTreeMap::new(),
                },
                false,
            ),
        };
        Self {
            path,
            config,
            baseline_user_modified,
            #[cfg(any(test, target_os = "linux"))]
            last_active_app: None,
        }
    }

    /// Global launcher baseline refresh rate (`60 Hz` or `120 Hz`).
    pub(crate) fn baseline(&self) -> OdinRefreshRate {
        self.config.baseline
    }

    /// Effective refresh rate for `active_app`, honoring per-game overrides when set.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn effective_rate(&self, active_app: Option<u32>) -> OdinRefreshRate {
        active_app
            .and_then(|id| self.config.per_game.get(&id).copied())
            .unwrap_or(self.config.baseline)
    }

    /// Effective refresh rate for the most recently observed active game (or baseline).
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn current_target_rate(&self) -> OdinRefreshRate {
        self.effective_rate(self.last_active_app)
    }

    /// Persist a new global baseline refresh rate atomically.
    pub(crate) fn set_baseline(&mut self, rate: OdinRefreshRate) -> Result<(), std::io::Error> {
        self.baseline_user_modified = true;
        self.config.baseline = rate;
        self.save()
    }

    /// Apply a late-arriving detached live probe result unless the baseline was
    /// already explicitly modified via [`Self::set_baseline`] or loaded from a
    /// persisted `panel_refresh.json`.
    pub(crate) fn apply_probed_baseline(&mut self, rate: OdinRefreshRate) -> bool {
        if self.baseline_user_modified {
            return false;
        }
        self.config.baseline = rate;
        true
    }

    /// Persist a per-game refresh override for `app_id` atomically.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn set_game_override(
        &mut self,
        app_id: u32,
        rate: OdinRefreshRate,
    ) -> Result<(), std::io::Error> {
        self.config.per_game.insert(app_id, rate);
        self.save()
    }

    /// Remove a per-game refresh override for `app_id` atomically.
    #[cfg(test)]
    pub(crate) fn clear_game_override(&mut self, app_id: u32) -> Result<(), std::io::Error> {
        self.config.per_game.remove(&app_id);
        self.save()
    }

    /// Read a per-game refresh override if present.
    #[cfg(test)]
    pub(crate) fn game_override(&self, app_id: u32) -> Option<OdinRefreshRate> {
        self.config.per_game.get(&app_id).copied()
    }

    /// Track active game transitions (`None -> Some(id)`, `Some(id) -> None`, or
    /// game switch). Returns `Some(target_rate)` whenever the effective refresh rate
    /// changes (e.g. restoring baseline `120 Hz` when a `60 Hz`-overridden game exits).
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn observe_active_game(&mut self, active_app: Option<u32>) -> Option<OdinRefreshRate> {
        if self.last_active_app == active_app {
            return None;
        }
        let prev = self.effective_rate(self.last_active_app);
        self.last_active_app = active_app;
        let next = self.effective_rate(active_app);
        (prev != next).then_some(next)
    }

    fn save(&self) -> Result<(), std::io::Error> {
        let json = serde_json::to_string_pretty(&self.config)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        save_json_atomic(&self.path, &json)
    }
}

fn spawn_background_refresh_probe(store: &'static Mutex<PanelRefreshStore>) {
    let _ = std::thread::Builder::new()
        .name("aurora-refresh-probe".to_owned())
        .spawn(move || {
            if let Some(rate) = probe_live_odin3_refresh_rate() {
                let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
                guard.apply_probed_baseline(rate);
            }
        });
}

/// Observe active game transitions on Linux and spawn a non-blocking refresh-rate
/// restore/apply whenever the effective target rate changes (e.g. restoring baseline
/// `120 Hz` immediately after a `60 Hz`-overridden game exits).
#[cfg(target_os = "linux")]
pub(crate) fn reconcile_active_game_refresh_background(active_app: Option<u32>) {
    if client::store::preview_root().is_some()
        || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
    { return; }
    let transition = PanelRefreshStore::global().lock().ok().and_then(|mut store| {
        let from = store.last_active_app;
        store.observe_active_game(active_app).map(|rate| (from, rate))
    });
    if let Some((from, expected)) = transition {
        tracing::info!(from_app = ?from, to_app = ?active_app, target_hz = expected.as_hz(),
            "panel refresh transition queued");
        let _ = std::thread::Builder::new()
            .name("aurora-panel-refresh".to_owned())
            .spawn(move || {
                // Serialize mode changes. Drop a superseded event rather than
                // writing it after another game has already been selected.
                static APPLY: Mutex<()> = Mutex::new(());
                let _writer = APPLY.lock().unwrap_or_else(|e| e.into_inner());
                let rate = {
                    let store = PanelRefreshStore::global().lock().unwrap_or_else(|e| e.into_inner());
                    // A -> B -> C can leave B and C with equal rates and only
                    // one queued worker. Always converge on C in that case.
                    store.effective_rate(store.last_active_app)
                };
                match probe_live_odin3_refresh_rate() {
                    Some(live) if live == rate => {
                        tracing::info!(target_hz = rate.as_hz(), "panel already at requested mode");
                        return;
                    }
                    Some(_) => {}
                    None => {
                        tracing::warn!("panel refresh skipped: DSI-1 mode unavailable");
                        return;
                    }
                }
                match apply_odin3_refresh_rate(rate) {
                    Ok(()) if probe_live_odin3_refresh_rate() == Some(rate) =>
                        tracing::info!(target_hz = rate.as_hz(), "panel refresh confirmed"),
                    _ => tracing::warn!(target_hz = rate.as_hz(), "panel refresh not confirmed"),
                }
            }).map_err(|err| tracing::warn!(%err, "could not start panel refresh worker"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_real_odin3_panel_calibration_json() {
        let raw = r#"{"supported": true, "saved": {"frame_len_120": null, "frame_len_60": null}, "live": {"frame_len_120": 56, "frame_len_60": 2006}, "defaults": {"frame_len_120": 56, "frame_len_60": 2006}}"#;
        let parsed = PanelCalibrationStatus::parse_json(raw).expect("real Odin 3 JSON must parse");
        assert_eq!(
            parsed,
            PanelCalibrationStatus {
                supported: true,
                saved_120: None,
                saved_60: None,
                live_120: Some(56),
                live_60: Some(2006),
            }
        );
        assert!(!parsed.has_saved_overrides());
    }

    #[test]
    fn parse_panel_calibration_empty_object_and_invalid_json() {
        let empty = PanelCalibrationStatus::parse_json("{}").expect("empty object should default");
        assert_eq!(empty, PanelCalibrationStatus::default());

        assert!(PanelCalibrationStatus::parse_json("").is_err());
        assert!(PanelCalibrationStatus::parse_json("[]").is_err());
        assert!(PanelCalibrationStatus::parse_json("{not json").is_err());
    }

    #[test]
    fn format_timing_summary_handles_factory_saved_partial_and_empty_states() {
        let factory = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: Some(56),
            live_60: Some(2006),
        };
        let factory_summary = factory
            .format_timing_summary()
            .expect("factory timing summary");
        assert_eq!(factory_summary, "120Hz 56 / 60Hz 2006");
        assert!(!factory_summary.contains("Some(") && !factory_summary.contains("None"));

        let saved_override = PanelCalibrationStatus {
            supported: true,
            saved_120: Some(60),
            saved_60: Some(2012),
            live_120: Some(56),
            live_60: Some(2006),
        };
        assert_eq!(
            saved_override.format_timing_summary().as_deref(),
            Some("120Hz 60 / 60Hz 2012")
        );

        let mixed_override = PanelCalibrationStatus {
            supported: true,
            saved_120: Some(58),
            saved_60: None,
            live_120: Some(56),
            live_60: Some(2006),
        };
        assert_eq!(
            mixed_override.format_timing_summary().as_deref(),
            Some("120Hz 58 / 60Hz 2006")
        );

        let only_120 = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: Some(56),
            live_60: None,
        };
        assert_eq!(only_120.format_timing_summary().as_deref(), Some("120Hz 56"));

        let only_60 = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: Some(2006),
            live_120: None,
            live_60: None,
        };
        assert_eq!(only_60.format_timing_summary().as_deref(), Some("60Hz 2006"));

        let all_none = PanelCalibrationStatus {
            supported: true,
            saved_120: None,
            saved_60: None,
            live_120: None,
            live_60: None,
        };
        assert_eq!(all_none.format_timing_summary(), None);
    }

    #[test]
    fn build_sway_output_mode_cmd_formats_and_validates() {
        assert_eq!(
            build_sway_output_mode_cmd("DSI-1", 1080, 1920, 60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );
        assert_eq!(
            build_odin3_sway_mode_cmd(OdinRefreshRate::Hz120),
            "output DSI-1 mode 1080x1920@120Hz"
        );
        assert_eq!(
            SwayRefreshApplier::odin3().command_for(OdinRefreshRate::Hz60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );

        assert!(build_sway_output_mode_cmd("", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("-DSI-1", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1; exec sh", 1080, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 0, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 1080, 1920, 481).is_err());
    }

    #[test]
    fn kscreen_doctor_argv_validation_and_output_parsing() {
        assert_eq!(
            build_kscreen_doctor_mode_arg("DSI-1", 1080, 1920, 60),
            Ok("output.DSI-1.mode.1080x1920@60".to_owned())
        );
        assert_eq!(
            KScreenDoctorRefreshApplier::odin3().mode_arg_for(OdinRefreshRate::Hz120),
            Ok("output.DSI-1.mode.1080x1920@120".to_owned())
        );
        assert!(build_kscreen_doctor_mode_arg("", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("-DSI-1", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1; rm -rf /", 1080, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1", 0, 1920, 60).is_err());
        assert!(build_kscreen_doctor_mode_arg("DSI-1", 1080, 1920, 481).is_err());

        let kscreen_out = "\x1b[01;32mOutput: \x1b[0;0m1 DSI-1\n\
            \tenabled\n\
            \tModes:  1:1080x1920@120!  2:1080x1920@60* \n";
        assert_eq!(
            parse_kscreen_doctor_outputs_refresh(kscreen_out, "DSI-1"),
            Some(OdinRefreshRate::Hz60)
        );

        let sway_out = r#"[{"name":"DSI-1","active":true,"current_mode":{"width":1080,"height":1920,"refresh":120000}}]"#;
        assert_eq!(
            parse_sway_get_outputs_refresh(sway_out, "DSI-1"),
            Some(OdinRefreshRate::Hz120)
        );
    }

    #[test]
    fn panel_refresh_store_persists_baseline_and_restores_after_per_game_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");

        // Absent file initializes from live probe (60Hz).
        let mut store = PanelRefreshStore::load_or_init_from_path(path.clone(), || {
            Some(OdinRefreshRate::Hz60)
        });
        assert_eq!(store.baseline(), OdinRefreshRate::Hz60);

        // Switching baseline to 120Hz persists atomically across reload.
        store
            .set_baseline(OdinRefreshRate::Hz120)
            .expect("persist baseline");
        store
            .set_game_override(70300, OdinRefreshRate::Hz60)
            .expect("persist per-game override");
        assert_eq!(store.game_override(70300), Some(OdinRefreshRate::Hz60));

        let mut reloaded = PanelRefreshStore::load_or_init_from_path(path, || {
            panic!("live probe should not run when persisted config exists")
        });
        assert_eq!(reloaded.baseline(), OdinRefreshRate::Hz120);
        assert_eq!(reloaded.effective_rate(None), OdinRefreshRate::Hz120);
        assert_eq!(reloaded.effective_rate(Some(70300)), OdinRefreshRate::Hz60);

        // Entering overridden game switches to 60Hz; exiting restores baseline 120Hz.
        assert_eq!(
            reloaded.observe_active_game(Some(70300)),
            Some(OdinRefreshRate::Hz60)
        );
        assert_eq!(reloaded.observe_active_game(Some(70300)), None);
        assert_eq!(
            reloaded.observe_active_game(None),
            Some(OdinRefreshRate::Hz120)
        );

        reloaded
            .clear_game_override(70300)
            .expect("clear per-game override");
        assert_eq!(reloaded.effective_rate(Some(70300)), OdinRefreshRate::Hz120);
    }

    #[test]
    fn user_set_baseline_wins_over_late_background_probe() {
        use std::sync::{Arc, mpsc};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("panel_refresh.json");

        // Unmodified first-boot store defaults immediately to 120Hz and accepts
        // a detached probe result before any explicit user change.
        let mut fresh = PanelRefreshStore::load_or_init_from_path(path.clone(), || None);
        assert_eq!(fresh.baseline(), ODIN3_LAUNCHER_BASELINE_RATE);
        assert!(fresh.apply_probed_baseline(OdinRefreshRate::Hz60));
        assert_eq!(fresh.baseline(), OdinRefreshRate::Hz60);

        // Simulate a late-arriving detached `aurora-refresh-probe` thread racing
        // against an explicit `set_baseline()` call: the user's choice must win.
        let race_path = dir.path().join("panel_refresh_race.json");
        let shared = Arc::new(Mutex::new(PanelRefreshStore::load_or_init_from_path(
            race_path.clone(),
            || None,
        )));
        let (tx, rx) = mpsc::channel::<()>();
        let worker_store = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("aurora-refresh-probe-test".to_owned())
            .spawn(move || {
                rx.recv().expect("release probe");
                let mut guard = worker_store.lock().unwrap_or_else(|e| e.into_inner());
                guard.apply_probed_baseline(OdinRefreshRate::Hz60)
            })
            .expect("spawn probe test thread");

        shared
            .lock()
            .unwrap()
            .set_baseline(OdinRefreshRate::Hz120)
            .expect("persist explicit user baseline");
        tx.send(()).expect("signal probe");

        let applied = worker.join().expect("join probe test thread");
        assert!(!applied, "late probe must not overwrite user-modified baseline");
        assert_eq!(shared.lock().unwrap().baseline(), OdinRefreshRate::Hz120);

        // A store reloaded from an existing persisted config also ignores late probes.
        let mut reloaded = PanelRefreshStore::load_or_init_from_path(race_path, || {
            panic!("live probe must not run when persisted config exists")
        });
        assert!(!reloaded.apply_probed_baseline(OdinRefreshRate::Hz60));
        assert_eq!(reloaded.baseline(), OdinRefreshRate::Hz120);
    }
}

#[cfg(test)]
mod w21_refresh_tests {
    use super::*;
    #[test]
    fn switching_to_an_unconfigured_game_restores_baseline_before_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PanelRefreshStore::load_or_init_from_path(
            dir.path().join("panel_refresh.json"), || Some(OdinRefreshRate::Hz120),
        );
        store.set_game_override(24, OdinRefreshRate::Hz60).unwrap();
        assert_eq!(store.observe_active_game(Some(24)), Some(OdinRefreshRate::Hz60));
        assert_eq!(store.observe_active_game(Some(25)), Some(OdinRefreshRate::Hz120));
        assert_eq!(store.observe_active_game(None), None);
        assert_eq!(store.current_target_rate(), OdinRefreshRate::Hz120);
        // Do not synthesize custom modes missing from the calibrated panel contract.
        assert_eq!(OdinRefreshRate::from_hz(90), None);
    }

    #[test]
    fn require_one_positive_sway_receipt() {
        assert!(sway_mode_accepted(br#"[{"success":true}]"#));
        for raw in [b"".as_slice(), b"[]", br#"[{"success":false}]"#, br#"[{"success":true},{}]"#] {
            assert!(!sway_mode_accepted(raw));
        }
        assert_eq!(OdinRefreshRate::from_mhz(u32::MAX), None);
    }
}
