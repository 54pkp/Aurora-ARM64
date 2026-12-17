//! Stage-2 Steam Game Mode Docked / External Display Profile Manager.
//!
//! Models the active handheld (`DSI-1`, `1920x1080@120Hz`, built-in speaker audio)
//! and docked external display output plan surfaced in Settings -> Display.

use serde::{Deserialize, Serialize};

/// Default internal handheld display connector (Odin handheld DSI panel).
pub(crate) const HANDHELD_CONNECTOR: &str = "DSI-1";
/// Default handheld panel width in pixels.
pub(crate) const HANDHELD_DEFAULT_WIDTH: u32 = 1920;
/// Default handheld panel height in pixels.
pub(crate) const HANDHELD_DEFAULT_HEIGHT: u32 = 1080;
/// High-refresh handheld panel rate in Hz.
pub(crate) const HANDHELD_REFRESH_120_HZ: u32 = 120;
/// Default handheld built-in speaker audio sink identifier.
pub(crate) const HANDHELD_DEFAULT_AUDIO_SINK: &str = "built-in-speakers";

/// Resolution and refresh rate mode for a display.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

impl DisplayMode {
    pub(crate) const HANDHELD_1080P_120: Self =
        Self::new(HANDHELD_DEFAULT_WIDTH, HANDHELD_DEFAULT_HEIGHT, HANDHELD_REFRESH_120_HZ);

    pub(crate) const fn new(width: u32, height: u32, refresh_hz: u32) -> Self {
        Self { width, height, refresh_hz }
    }
}

/// Scaling mode for Gamescope / Big Picture presentation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) enum ScalingMode {
    #[default]
    Auto,
    Integer,
    Fit,
    Fill,
    Stretch,
    Native,
}

/// Current operating mode of the dock profile state machine.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum DockMode {
    Handheld,
    Docked { connector_id: String },
}

/// Concrete display and audio configuration to apply for the current mode.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ActiveOutputPlan {
    pub mode_state: DockMode,
    pub connector_id: String,
    pub display_mode: DisplayMode,
    pub scaling: ScalingMode,
    pub audio_sink: String,
    /// Mirrors Auto-HDR preservation without modifying it.
    pub auto_hdr_preserved: bool,
}

/// Manages active Handheld / Docked External Display output plan.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct DockStateMachine {
    active_plan: ActiveOutputPlan,
}

impl DockStateMachine {
    pub(crate) fn with_defaults() -> Self {
        Self {
            active_plan: ActiveOutputPlan {
                mode_state: DockMode::Handheld,
                connector_id: HANDHELD_CONNECTOR.to_string(),
                display_mode: DisplayMode::HANDHELD_1080P_120,
                scaling: ScalingMode::Auto,
                audio_sink: HANDHELD_DEFAULT_AUDIO_SINK.to_string(),
                auto_hdr_preserved: false,
            },
        }
    }

    pub(crate) fn active_plan(&self) -> &ActiveOutputPlan {
        &self.active_plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_initialize_handheld_1080p_120hz_plan() {
        let machine = DockStateMachine::with_defaults();
        let plan = machine.active_plan();
        assert_eq!(plan.mode_state, DockMode::Handheld);
        assert_eq!(plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(plan.display_mode, DisplayMode::HANDHELD_1080P_120);
        assert_eq!(plan.scaling, ScalingMode::Auto);
        assert_eq!(plan.audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);
        assert!(!plan.auto_hdr_preserved);
    }

    #[test]
    fn serde_round_trip_preserves_plan() {
        let machine = DockStateMachine::with_defaults();
        let json = serde_json::to_string(&machine).expect("serialize DockStateMachine");
        let decoded: DockStateMachine =
            serde_json::from_str(&json).expect("deserialize DockStateMachine");
        assert_eq!(decoded, machine);
    }
}
