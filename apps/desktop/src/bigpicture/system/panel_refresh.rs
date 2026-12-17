//! Odin 3 panel calibration status & Sway DSI-1 60/120Hz refresh switcher.
//!
//! Verified Odin 3 hardware facts (`card1-DSI-1`):
//! - Native modes: `1080x1920@120Hz` (267843 kHz) and `1080x1920@60Hz` (267911 kHz)
//! - Panel orientation: `3` (right), no `VRR_CAPABLE`
//! - Calibration helper: `/usr/libexec/armada/panel-calibration status`
//!
//! Pure parsing, mode filtering, Sway IPC command validation, and RAII refresh
//! restore logic compile and test portably across Linux ARM64 and Windows.

#![allow(dead_code)]

use std::fmt;

use serde_json::Value;

/// Path to the Armada panel-calibration helper on Odin 3.
pub(crate) const PANEL_CALIBRATION_BIN: &str = "/usr/libexec/armada/panel-calibration";

/// Linux DRM connector name for the Odin 3 internal panel.
pub(crate) const ODIN3_DSI_CONNECTOR: &str = "card1-DSI-1";

/// Sway output name corresponding to `card1-DSI-1`.
pub(crate) const ODIN3_SWAY_OUTPUT: &str = "DSI-1";

/// Native panel width in pixels (pre-rotation portrait framebuffer).
pub(crate) const ODIN3_NATIVE_WIDTH: u32 = 1080;

/// Native panel height in pixels (pre-rotation portrait framebuffer).
pub(crate) const ODIN3_NATIVE_HEIGHT: u32 = 1920;

/// Default launcher baseline refresh rate on Odin 3.
pub(crate) const ODIN3_LAUNCHER_BASELINE_RATE: OdinRefreshRate = OdinRefreshRate::Hz120;

/// Verified DRM panel orientation property value (`3` = right).
pub(crate) const ODIN3_PANEL_ORIENTATION_RIGHT: u8 = 3;

/// Odin 3 DSI-1 does not advertise `VRR_CAPABLE`.
pub(crate) const ODIN3_VRR_CAPABLE: bool = false;

/// Upper sanity bound for refresh rates in Hz.
const MAX_SANE_REFRESH_HZ: u32 = 480;

/// Upper sanity bound for mode dimensions in pixels.
const MAX_SANE_DIMENSION_PX: u32 = 16_384;

/// Maximum allowed length for a Sway output identifier.
const MAX_OUTPUT_NAME_LEN: usize = 64;

/// Parsed output of `/usr/libexec/armada/panel-calibration status`.
///
/// Example real Odin 3 JSON payload:
/// ```json
/// {
///   "supported": true,
///   "saved": {"frame_len_120": null, "frame_len_60": null},
///   "live": {"frame_len_120": 56, "frame_len_60": 2006},
///   "defaults": {"frame_len_120": 56, "frame_len_60": 2006}
/// }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelCalibrationStatus {
    pub(crate) supported: bool,
    pub(crate) saved_120: Option<u32>,
    pub(crate) saved_60: Option<u32>,
    pub(crate) live_120: Option<u32>,
    pub(crate) live_60: Option<u32>,
    pub(crate) default_120: Option<u32>,
    pub(crate) default_60: Option<u32>,
}

impl PanelCalibrationStatus {
    /// Parse `/usr/libexec/armada/panel-calibration status` JSON safely.
    ///
    /// Missing sections, `null` values, wrong-typed optional fields, and extra
    /// unknown keys are tolerated without failing. Only malformed JSON or a
    /// non-object root returns `Err`.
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
        let (default_120, default_60) = extract_frame_len_pair(obj.get("defaults"));

        Ok(Self {
            supported,
            saved_120,
            saved_60,
            live_120,
            live_60,
            default_120,
            default_60,
        })
    }

    /// True if either saved 120Hz or 60Hz calibration overrides are present.
    pub(crate) const fn has_saved_overrides(&self) -> bool {
        self.saved_120.is_some() || self.saved_60.is_some()
    }
}

/// Convenience wrapper for [`PanelCalibrationStatus::parse_json`].
pub(crate) fn parse_panel_calibration_status(
    raw: &str,
) -> Result<PanelCalibrationStatus, &'static str> {
    PanelCalibrationStatus::parse_json(raw)
}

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum OdinRefreshRate {
    Hz60,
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

    /// Convert a numeric Hz value to an [`OdinRefreshRate`] if exact.
    pub(crate) const fn from_hz(hz: u32) -> Option<Self> {
        match hz {
            60 => Some(Self::Hz60),
            120 => Some(Self::Hz120),
            _ => None,
        }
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

/// Strictly constrain selectable refresh rates to modes actually advertised by DRM.
///
/// Returns unique, valid (`1..=480` Hz) rates sorted ascending. Never fabricates
/// unsupported rates (such as 90Hz or 40Hz) unless they are actually present in
/// `drm_modes_hz`.
pub(crate) fn filter_supported_rates(drm_modes_hz: &[u32]) -> Vec<u32> {
    let mut rates: Vec<u32> = drm_modes_hz
        .iter()
        .copied()
        .filter(|hz| (1..=MAX_SANE_REFRESH_HZ).contains(hz))
        .collect();
    rates.sort_unstable();
    rates.dedup();
    rates
}

/// Filter advertised DRM refresh rates down to known [`OdinRefreshRate`] variants.
pub(crate) fn filter_supported_odin_rates(drm_modes_hz: &[u32]) -> Vec<OdinRefreshRate> {
    filter_supported_rates(drm_modes_hz)
        .into_iter()
        .filter_map(OdinRefreshRate::from_hz)
        .collect()
}

/// Return true if `hz` is actually advertised in `drm_modes_hz` and valid.
pub(crate) fn is_rate_supported(drm_modes_hz: &[u32], hz: u32) -> bool {
    (1..=MAX_SANE_REFRESH_HZ).contains(&hz) && drm_modes_hz.contains(&hz)
}

/// Validate a Sway output identifier against command injection and flag spoofing.
///
/// Only non-empty ASCII `[A-Za-z0-9_-]` names starting with an ASCII alphanumeric
/// character and up to 64 bytes long are accepted (e.g. `DSI-1`, `HDMI-A-1`, `DP-1`).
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
///
/// Validates `output_name` against command/flag injection and ensures dimensions
/// and refresh rate are within sane non-zero bounds.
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
pub(crate) fn build_odin3_sway_mode_cmd(rate: OdinRefreshRate) -> String {
    format!(
        "output {ODIN3_SWAY_OUTPUT} mode {ODIN3_NATIVE_WIDTH}x{ODIN3_NATIVE_HEIGHT}@{}Hz",
        rate.as_hz()
    )
}

/// Single display mode parsed from `swaymsg -t get_outputs` (`refresh` is in millihertz).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SwayOutputMode {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) refresh_mhz: u32,
}

impl SwayOutputMode {
    /// Round millihertz (e.g. `59997`, `60004`, `119982`, `120000`) to nearest integer Hz.
    pub(crate) const fn rounded_hz(self) -> u32 {
        self.refresh_mhz.saturating_add(500) / 1000
    }

    /// Map this mode to a discrete [`OdinRefreshRate`] (`60Hz` or `120Hz`) if exact after rounding.
    pub(crate) const fn as_odin_rate(self) -> Option<OdinRefreshRate> {
        OdinRefreshRate::from_hz(self.rounded_hz())
    }
}

/// Parsed output descriptor from `swaymsg -t get_outputs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwayOutputInfo {
    pub(crate) name: String,
    pub(crate) active: bool,
    pub(crate) current_mode: Option<SwayOutputMode>,
    pub(crate) modes: Vec<SwayOutputMode>,
}

impl SwayOutputInfo {
    /// Currently active [`OdinRefreshRate`], if `current_mode` maps to 60Hz or 120Hz.
    pub(crate) fn current_odin_rate(&self) -> Option<OdinRefreshRate> {
        self.current_mode.and_then(SwayOutputMode::as_odin_rate)
    }

    /// Supported [`OdinRefreshRate`] values advertised by this output's `modes` list,
    /// deduplicated and sorted ascending. Never fabricates unadvertised rates.
    pub(crate) fn supported_odin_rates(&self) -> Vec<OdinRefreshRate> {
        let hz_list: Vec<u32> = self
            .modes
            .iter()
            .map(|m| m.rounded_hz())
            .collect();
        filter_supported_odin_rates(&hz_list)
    }

    /// Resolve `requested` against this output's advertised modes with safe fallback:
    /// 1. `requested` if advertised,
    /// 2. `Hz60` if advertised (universal safe fallback),
    /// 3. `Hz120` if advertised,
    /// 4. `current_odin_rate()` if present.
    pub(crate) fn resolve_rate_or_fallback(
        &self,
        requested: OdinRefreshRate,
    ) -> Option<OdinRefreshRate> {
        let supported = self.supported_odin_rates();
        if supported.contains(&requested) {
            return Some(requested);
        }
        if supported.contains(&OdinRefreshRate::Hz60) {
            return Some(OdinRefreshRate::Hz60);
        }
        if supported.contains(&OdinRefreshRate::Hz120) {
            return Some(OdinRefreshRate::Hz120);
        }
        self.current_odin_rate()
    }

    /// Resolve `requested` (with fallback) and build a validated Sway IPC mode command.
    pub(crate) fn build_mode_cmd_with_fallback(
        &self,
        requested: OdinRefreshRate,
    ) -> Result<(OdinRefreshRate, String), &'static str> {
        validate_sway_output_name(&self.name)?;
        let resolved = self
            .resolve_rate_or_fallback(requested)
            .ok_or("output does not advertise a supported 60Hz or 120Hz mode")?;

        let (width, height) = self
            .modes
            .iter()
            .find(|m| {
                m.as_odin_rate() == Some(resolved)
                    && self
                        .current_mode
                        .is_none_or(|cur| cur.width == m.width && cur.height == m.height)
            })
            .or_else(|| self.modes.iter().find(|m| m.as_odin_rate() == Some(resolved)))
            .or(self.current_mode.as_ref())
            .map_or((ODIN3_NATIVE_WIDTH, ODIN3_NATIVE_HEIGHT), |m| {
                (m.width, m.height)
            });

        let cmd = build_sway_output_mode_cmd(&self.name, width, height, resolved.as_hz())?;
        Ok((resolved, cmd))
    }
}

fn parse_sway_output_mode(val: &Value) -> Option<SwayOutputMode> {
    let obj = val.as_object()?;
    let width = u32::try_from(obj.get("width")?.as_u64()?).ok()?;
    let height = u32::try_from(obj.get("height")?.as_u64()?).ok()?;
    let refresh_mhz = u32::try_from(obj.get("refresh")?.as_u64()?).ok()?;
    if width == 0
        || height == 0
        || width > MAX_SANE_DIMENSION_PX
        || height > MAX_SANE_DIMENSION_PX
    {
        return None;
    }
    let hz = refresh_mhz.saturating_add(500) / 1000;
    if hz == 0 || hz > MAX_SANE_REFRESH_HZ {
        return None;
    }
    Some(SwayOutputMode {
        width,
        height,
        refresh_mhz,
    })
}

/// Safely parse `swaymsg -t get_outputs` JSON into validated [`SwayOutputInfo`] entries.
///
/// Entries with missing or unsafe output names (failing [`validate_sway_output_name`])
/// and malformed/out-of-range modes are skipped without failing the whole snapshot.
pub(crate) fn parse_sway_outputs_json(raw: &str) -> Result<Vec<SwayOutputInfo>, &'static str> {
    let root: Value =
        serde_json::from_str(raw).map_err(|_| "invalid swaymsg get_outputs JSON")?;
    let arr = root
        .as_array()
        .ok_or("swaymsg get_outputs root must be a JSON array")?;

    let mut outputs = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        if validate_sway_output_name(name).is_err() {
            continue;
        }
        let active = obj.get("active").and_then(Value::as_bool).unwrap_or(false);
        let current_mode = obj.get("current_mode").and_then(parse_sway_output_mode);
        let modes = obj
            .get("modes")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(parse_sway_output_mode)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        outputs.push(SwayOutputInfo {
            name: name.to_owned(),
            active,
            current_mode,
            modes,
        });
    }

    Ok(outputs)
}

/// Select the primary Odin 3 output from parsed `swaymsg -t get_outputs` entries:
/// prefers active `DSI-1`, then any `DSI-1`, then first active output, then first output.
pub(crate) fn find_primary_odin_output(outputs: &[SwayOutputInfo]) -> Option<&SwayOutputInfo> {
    outputs
        .iter()
        .find(|o| o.name == ODIN3_SWAY_OUTPUT && o.active)
        .or_else(|| outputs.iter().find(|o| o.name == ODIN3_SWAY_OUTPUT))
        .or_else(|| outputs.iter().find(|o| o.active))
        .or_else(|| outputs.first())
}

/// Resolve a requested [`OdinRefreshRate`] against parsed Sway outputs, falling back
/// safely to [`OdinRefreshRate::Hz60`] when no output or matching mode is advertised.
pub(crate) fn resolve_odin3_refresh_rate(
    requested: OdinRefreshRate,
    outputs: &[SwayOutputInfo],
) -> OdinRefreshRate {
    find_primary_odin_output(outputs)
        .and_then(|o| o.resolve_rate_or_fallback(requested))
        .unwrap_or(OdinRefreshRate::Hz60)
}

/// Backend interface for applying a discrete [`OdinRefreshRate`].
pub(crate) trait RefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str>;
}

/// Live Sway IPC refresh applier invoking `swaymsg -- <cmd>` without a shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwayRefreshApplier {
    output_name: String,
    width: u32,
    height: u32,
}

impl SwayRefreshApplier {
    /// Create an applier targeting Odin 3's verified `DSI-1` `1080x1920` panel.
    pub(crate) fn odin3() -> Self {
        Self {
            output_name: ODIN3_SWAY_OUTPUT.to_owned(),
            width: ODIN3_NATIVE_WIDTH,
            height: ODIN3_NATIVE_HEIGHT,
        }
    }

    /// Create an applier for an arbitrary validated Sway output and resolution.
    pub(crate) fn new(
        output_name: impl Into<String>,
        width: u32,
        height: u32,
    ) -> Result<Self, &'static str> {
        let output_name = output_name.into();
        // Validate output name and dimensions upfront.
        let _ = build_sway_output_mode_cmd(&output_name, width, height, 60)?;
        Ok(Self {
            output_name,
            width,
            height,
        })
    }

    /// Build the exact Sway IPC command string for `rate`.
    pub(crate) fn command_for(&self, rate: OdinRefreshRate) -> Result<String, &'static str> {
        build_sway_output_mode_cmd(&self.output_name, self.width, self.height, rate.as_hz())
    }
}

impl RefreshApplier for SwayRefreshApplier {
    fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
        let cmd = self.command_for(rate)?;
        #[cfg(target_os = "linux")]
        {
            let status = std::process::Command::new("swaymsg")
                .arg("--")
                .arg(&cmd)
                .status()
                .map_err(|_| "failed to spawn swaymsg")?;
            if status.success() {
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

/// Lifecycle state of [`GameRefreshGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshGuardState {
    /// Launcher is at its baseline refresh rate; no game override is active.
    LauncherBaseline,
    /// A game session is active with its per-game target refresh rate applied.
    GameActive { target: OdinRefreshRate },
    /// The game exited (or the guard dropped) and the baseline rate was restored.
    Restored,
}

/// RAII state machine that applies a per-game refresh rate (60Hz or 120Hz) and
/// unconditionally restores the launcher baseline rate (120Hz) on game exit or crash.
pub(crate) struct GameRefreshGuard<A: RefreshApplier> {
    baseline: OdinRefreshRate,
    current: OdinRefreshRate,
    state: RefreshGuardState,
    applier: A,
}

impl<A: RefreshApplier> GameRefreshGuard<A> {
    /// Create a new guard with an explicit launcher baseline refresh rate.
    pub(crate) fn new(baseline: OdinRefreshRate, applier: A) -> Self {
        Self {
            baseline,
            current: baseline,
            state: RefreshGuardState::LauncherBaseline,
            applier,
        }
    }

    /// Create a new guard using Odin 3's default 120Hz launcher baseline.
    pub(crate) fn with_odin3_baseline(applier: A) -> Self {
        Self::new(ODIN3_LAUNCHER_BASELINE_RATE, applier)
    }

    /// Launcher baseline rate that will be restored when the game exits.
    pub(crate) fn baseline(&self) -> OdinRefreshRate {
        self.baseline
    }

    /// Most recently applied refresh rate.
    pub(crate) fn current_rate(&self) -> OdinRefreshRate {
        self.current
    }

    /// Current guard state.
    pub(crate) fn state(&self) -> RefreshGuardState {
        self.state
    }

    /// Borrow the underlying applier.
    pub(crate) fn applier(&self) -> &A {
        &self.applier
    }

    /// Mutably borrow the underlying applier.
    pub(crate) fn applier_mut(&mut self) -> &mut A {
        &mut self.applier
    }

    /// Apply the per-game target refresh rate (`Hz60` or `Hz120`) and arm RAII restore.
    pub(crate) fn enter_game(&mut self, target: OdinRefreshRate) -> Result<(), &'static str> {
        self.applier.apply_rate(target)?;
        self.current = target;
        self.state = RefreshGuardState::GameActive { target };
        Ok(())
    }

    /// Unconditionally restore the launcher baseline rate on normal or abnormal game exit.
    ///
    /// If the restore call succeeds, the guard transitions to [`RefreshGuardState::Restored`]
    /// so subsequent `Drop` will not issue a duplicate command. If it fails, the guard
    /// remains armed so `Drop` gets one final best-effort restore attempt.
    pub(crate) fn exit_game(&mut self) -> Result<(), &'static str> {
        self.applier.apply_rate(self.baseline)?;
        self.current = self.baseline;
        self.state = RefreshGuardState::Restored;
        Ok(())
    }
}

impl<A: RefreshApplier> Drop for GameRefreshGuard<A> {
    fn drop(&mut self) {
        if matches!(self.state, RefreshGuardState::GameActive { .. }) {
            let _ = self.applier.apply_rate(self.baseline);
            self.current = self.baseline;
            self.state = RefreshGuardState::Restored;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Test double that records every applied refresh rate and can optionally fail.
    #[derive(Clone, Default)]
    struct MockApplier {
        calls: Arc<Mutex<Vec<OdinRefreshRate>>>,
        fail_next: Arc<Mutex<bool>>,
    }

    impl MockApplier {
        fn new() -> Self {
            Self::default()
        }

        fn recorded(&self) -> Vec<OdinRefreshRate> {
            self.calls.lock().unwrap().clone()
        }

        fn set_fail_next(&self, fail: bool) {
            *self.fail_next.lock().unwrap() = fail;
        }
    }

    impl RefreshApplier for MockApplier {
        fn apply_rate(&mut self, rate: OdinRefreshRate) -> Result<(), &'static str> {
            let mut fail = self.fail_next.lock().unwrap();
            if *fail {
                *fail = false;
                return Err("mock apply failure");
            }
            drop(fail);
            self.calls.lock().unwrap().push(rate);
            Ok(())
        }
    }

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
                default_120: Some(56),
                default_60: Some(2006),
            }
        );
        assert!(!parsed.has_saved_overrides());
    }

    #[test]
    fn parse_panel_calibration_tolerates_missing_and_extra_fields() {
        let raw = r#"{
            "supported": true,
            "extra_top": "ignored",
            "saved": {"frame_len_120": 60, "unknown_key": 999},
            "live": null,
            "defaults": {"frame_len_60": "wrong_type", "frame_len_120": 56}
        }"#;
        let parsed = parse_panel_calibration_status(raw).expect("tolerant parse should succeed");
        assert_eq!(
            parsed,
            PanelCalibrationStatus {
                supported: true,
                saved_120: Some(60),
                saved_60: None,
                live_120: None,
                live_60: None,
                default_120: Some(56),
                default_60: None,
            }
        );
        assert!(parsed.has_saved_overrides());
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
    fn filter_supported_rates_strictly_matches_dsi1_drm_modes() {
        // Real Odin 3 card1-DSI-1 modes: 120Hz and 60Hz only.
        let rates = filter_supported_rates(&[120, 60]);
        assert_eq!(rates, vec![60, 120]);
        assert!(!rates.contains(&90));
        assert!(!rates.contains(&40));
        assert!(is_rate_supported(&[120, 60], 60));
        assert!(is_rate_supported(&[120, 60], 120));
        assert!(!is_rate_supported(&[120, 60], 90));
        assert!(!is_rate_supported(&[120, 60], 40));

        // Deduplicates and drops invalid 0Hz / out-of-range values.
        assert_eq!(filter_supported_rates(&[120, 60, 120, 0, 9999]), vec![60, 120]);

        // Never fabricates rates when DRM reports empty or single mode.
        assert_eq!(filter_supported_rates(&[]), Vec::<u32>::new());
        assert_eq!(filter_supported_rates(&[60]), vec![60]);

        // Only allows 90Hz/40Hz if DRM actually advertises them.
        assert_eq!(filter_supported_rates(&[120, 90, 60, 40]), vec![40, 60, 90, 120]);

        // OdinRefreshRate filtering.
        assert_eq!(
            filter_supported_odin_rates(&[120, 90, 60, 40]),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );
    }

    #[test]
    fn build_sway_output_mode_cmd_formats_exact_command() {
        assert_eq!(
            build_sway_output_mode_cmd("DSI-1", 1080, 1920, 60),
            Ok("output DSI-1 mode 1080x1920@60Hz".to_owned())
        );
        assert_eq!(
            build_sway_output_mode_cmd("DSI-1", 1080, 1920, 120),
            Ok("output DSI-1 mode 1080x1920@120Hz".to_owned())
        );
        assert_eq!(
            build_odin3_sway_mode_cmd(OdinRefreshRate::Hz60),
            "output DSI-1 mode 1080x1920@60Hz"
        );
        assert_eq!(
            build_odin3_sway_mode_cmd(OdinRefreshRate::Hz120),
            "output DSI-1 mode 1080x1920@120Hz"
        );
    }

    #[test]
    fn build_sway_output_mode_cmd_rejects_injection_and_invalid_inputs() {
        let bad_names = [
            "",
            "*",
            "-DSI-1",
            "--custom",
            "DSI-1; exec sh",
            "DSI-1, exec id",
            "DSI-1 mode 1x1",
            "DSI-1\nexec pwn",
            "DSI-1\r\n",
            "DSI-1\0",
            "\"DSI-1\"",
            "'DSI-1'",
            "DSI-1`id`",
            "DSI-1$(id)",
            "DSI-1|cat",
            "DSI-1/../../etc",
        ];
        for name in bad_names {
            assert!(
                build_sway_output_mode_cmd(name, 1080, 1920, 60).is_err(),
                "expected injection/invalid output name {name:?} to be rejected"
            );
        }

        let too_long = "A".repeat(MAX_OUTPUT_NAME_LEN + 1);
        assert!(build_sway_output_mode_cmd(&too_long, 1080, 1920, 60).is_err());

        // Invalid dimensions and refresh rates.
        assert!(build_sway_output_mode_cmd("DSI-1", 0, 1920, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 1080, 0, 60).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 1080, 1920, 0).is_err());
        assert!(build_sway_output_mode_cmd("DSI-1", 1080, 1920, 481).is_err());
    }

    #[test]
    fn game_refresh_guard_switches_and_restores_on_explicit_exit() {
        let mock = MockApplier::new();
        let mut guard = GameRefreshGuard::with_odin3_baseline(mock.clone());

        assert_eq!(guard.baseline(), OdinRefreshRate::Hz120);
        assert_eq!(guard.current_rate(), OdinRefreshRate::Hz120);
        assert_eq!(guard.state(), RefreshGuardState::LauncherBaseline);

        guard.enter_game(OdinRefreshRate::Hz60).expect("enter 60Hz game");
        assert_eq!(guard.current_rate(), OdinRefreshRate::Hz60);
        assert_eq!(
            guard.state(),
            RefreshGuardState::GameActive { target: OdinRefreshRate::Hz60 }
        );

        guard.exit_game().expect("restore 120Hz baseline");
        assert_eq!(guard.current_rate(), OdinRefreshRate::Hz120);
        assert_eq!(guard.state(), RefreshGuardState::Restored);

        // Dropping after explicit exit_game must not issue a duplicate restore.
        drop(guard);
        assert_eq!(
            mock.recorded(),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );
    }

    #[test]
    fn game_refresh_guard_raii_restores_on_drop_and_crash_unwind() {
        // Case 1: Normal scope drop without calling exit_game().
        let mock = MockApplier::new();
        {
            let mut guard = GameRefreshGuard::with_odin3_baseline(mock.clone());
            guard.enter_game(OdinRefreshRate::Hz60).expect("enter 60Hz");
        }
        assert_eq!(
            mock.recorded(),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );

        // Case 2: Panic/crash unwind while game is active (even for 120Hz target).
        let crash_mock = MockApplier::new();
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut guard = GameRefreshGuard::with_odin3_baseline(crash_mock.clone());
            guard.enter_game(OdinRefreshRate::Hz60).expect("enter 60Hz");
            panic!("simulated game launcher crash");
        }));
        assert!(panic_res.is_err());
        assert_eq!(
            crash_mock.recorded(),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );

        // Case 3: Unused guard dropped in LauncherBaseline does not emit commands.
        let idle_mock = MockApplier::new();
        {
            let _guard = GameRefreshGuard::with_odin3_baseline(idle_mock.clone());
        }
        assert!(idle_mock.recorded().is_empty());

        // Case 4: Failed exit_game keeps guard armed so Drop retries baseline restore.
        let retry_mock = MockApplier::new();
        {
            let mut guard = GameRefreshGuard::with_odin3_baseline(retry_mock.clone());
            guard.enter_game(OdinRefreshRate::Hz60).expect("enter 60Hz");
            retry_mock.set_fail_next(true);
            assert!(guard.exit_game().is_err());
            assert_eq!(
                guard.state(),
                RefreshGuardState::GameActive { target: OdinRefreshRate::Hz60 }
            );
        }
        assert_eq!(
            retry_mock.recorded(),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );
    }

    #[test]
    fn parse_sway_outputs_json_extracts_dsi1_modes_and_skips_unsafe_names() {
        let raw = r#"[
            {
                "name": "DSI-1; exec pwn",
                "active": true,
                "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
                "modes": [{"width": 1080, "height": 1920, "refresh": 120000}]
            },
            {
                "name": "HDMI-A-1",
                "active": false,
                "current_mode": null,
                "modes": [
                    {"width": 1920, "height": 1080, "refresh": 60000}
                ]
            },
            {
                "name": "DSI-1",
                "active": true,
                "current_mode": {"width": 1080, "height": 1920, "refresh": 119982},
                "modes": [
                    {"width": 1080, "height": 1920, "refresh": 119982},
                    {"width": 1080, "height": 1920, "refresh": 60004},
                    {"width": 0, "height": 1920, "refresh": 60000},
                    {"width": 1080, "height": 1920, "refresh": 9999999}
                ]
            }
        ]"#;

        let outputs = parse_sway_outputs_json(raw).expect("valid Sway outputs JSON must parse");
        assert_eq!(outputs.len(), 2);

        let primary = find_primary_odin_output(&outputs).expect("DSI-1 must be selected");
        assert_eq!(primary.name, "DSI-1");
        assert_eq!(primary.current_odin_rate(), Some(OdinRefreshRate::Hz120));
        assert_eq!(
            primary.supported_odin_rates(),
            vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]
        );
        assert_eq!(
            primary.build_mode_cmd_with_fallback(OdinRefreshRate::Hz60),
            Ok((
                OdinRefreshRate::Hz60,
                "output DSI-1 mode 1080x1920@60Hz".to_owned()
            ))
        );
        assert_eq!(
            primary.build_mode_cmd_with_fallback(OdinRefreshRate::Hz120),
            Ok((
                OdinRefreshRate::Hz120,
                "output DSI-1 mode 1080x1920@120Hz".to_owned()
            ))
        );

        assert!(parse_sway_outputs_json("{}").is_err());
        assert!(parse_sway_outputs_json("not json").is_err());
    }

    #[test]
    fn sway_output_fallback_handles_60hz_only_120hz_only_and_empty_outputs() {
        // 60Hz-only docked HDMI display: requesting 120Hz safely falls back to 60Hz.
        let docked_60 = r#"[{
            "name": "HDMI-A-1",
            "active": true,
            "current_mode": {"width": 1920, "height": 1080, "refresh": 59997},
            "modes": [{"width": 1920, "height": 1080, "refresh": 59997}]
        }]"#;
        let outputs_60 = parse_sway_outputs_json(docked_60).unwrap();
        assert_eq!(
            resolve_odin3_refresh_rate(OdinRefreshRate::Hz120, &outputs_60),
            OdinRefreshRate::Hz60
        );
        assert_eq!(
            outputs_60[0].build_mode_cmd_with_fallback(OdinRefreshRate::Hz120),
            Ok((
                OdinRefreshRate::Hz60,
                "output HDMI-A-1 mode 1920x1080@60Hz".to_owned()
            ))
        );

        // 120Hz-only output: requesting 60Hz falls back to 120Hz.
        let panel_120_only = r#"[{
            "name": "DSI-1",
            "active": true,
            "current_mode": {"width": 1080, "height": 1920, "refresh": 120000},
            "modes": [{"width": 1080, "height": 1920, "refresh": 120000}]
        }]"#;
        let outputs_120 = parse_sway_outputs_json(panel_120_only).unwrap();
        assert_eq!(
            resolve_odin3_refresh_rate(OdinRefreshRate::Hz60, &outputs_120),
            OdinRefreshRate::Hz120
        );

        // Empty/headless outputs safely fall back to 60Hz.
        assert_eq!(
            resolve_odin3_refresh_rate(OdinRefreshRate::Hz120, &[]),
            OdinRefreshRate::Hz60
        );
    }
}
