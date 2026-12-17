//! Odin 3 panel calibration status & Sway DSI-1 60/120Hz refresh switcher.
//!
//! Verified Odin 3 hardware facts (`card1-DSI-1`):
//! - Native modes: `1080x1920@120Hz` (267843 kHz) and `1080x1920@60Hz` (267911 kHz)
//! - Panel orientation: `3` (right), no `VRR_CAPABLE`
//! - Calibration helper: `/usr/libexec/armada/panel-calibration status`

use std::fmt;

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

#[cfg(any(test, target_os = "linux"))]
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
}
