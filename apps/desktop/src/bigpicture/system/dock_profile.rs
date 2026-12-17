//! Stage-2 Steam Game Mode Docked / External Display Profile Manager.
//!
//! Models separate Handheld (`DSI-1`, `1920x1080@120Hz` / `60Hz`, built-in speaker audio)
//! and Docked External Display (`HDMI` / `DP` keyed by EDID or connector ID, resolution,
//! refresh rate, scaling mode, overscan `0..=10%`, HDR, VRR, and HDMI audio preference)
//! profiles. [`DockStateMachine::on_outputs_changed`] automatically activates the
//! remembered external profile on dock hotplug and cleanly restores the exact handheld
//! internal profile and audio sink on unplug while strictly preserving existing docked
//! graphics and Auto-HDR settings without overwriting them.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Default internal handheld display connector (e.g. Steam Deck / Odin handheld DSI panel).
pub(crate) const HANDHELD_CONNECTOR: &str = "DSI-1";
/// Real-hardware Odin 3 USB-C DisplayPort alt-mode dock DRM connector.
pub(crate) const DOCK_DP_CONNECTOR: &str = "card1-DP-1";
/// Default handheld panel width in pixels.
pub(crate) const HANDHELD_DEFAULT_WIDTH: u32 = 1920;
/// Default handheld panel height in pixels.
pub(crate) const HANDHELD_DEFAULT_HEIGHT: u32 = 1080;
/// High-refresh handheld panel rate in Hz.
pub(crate) const HANDHELD_REFRESH_120_HZ: u32 = 120;
/// Standard handheld panel rate in Hz.
pub(crate) const HANDHELD_REFRESH_60_HZ: u32 = 60;
/// Default handheld built-in speaker audio sink identifier.
pub(crate) const HANDHELD_DEFAULT_AUDIO_SINK: &str = "built-in-speakers";
/// Maximum permitted overscan compensation percentage (`0..=10%`).
pub(crate) const MAX_OVERSCAN_PERCENT: u8 = 10;
/// Minimum safe display width in pixels for docked external modes.
pub(crate) const MIN_DISPLAY_WIDTH: u32 = 640;
/// Minimum safe display height in pixels for docked external modes.
pub(crate) const MIN_DISPLAY_HEIGHT: u32 = 480;
/// Maximum safe display width in pixels for `card1-DP-1` dock alt-mode (4K UHD).
pub(crate) const MAX_DOCK_WIDTH: u32 = 3840;
/// Maximum safe display height in pixels for `card1-DP-1` dock alt-mode (4K UHD).
pub(crate) const MAX_DOCK_HEIGHT: u32 = 2160;
/// Minimum safe refresh rate in Hz.
pub(crate) const MIN_REFRESH_HZ: u32 = 24;
/// Maximum safe refresh rate in Hz for docked external outputs.
pub(crate) const MAX_DOCK_REFRESH_HZ: u32 = 120;

static DOCK_PROFILE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const fn clamp_u32(val: u32, min: u32, max: u32) -> u32 {
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

/// Strip an optional Linux DRM card prefix (`card<N>-`, e.g. `card1-DP-1` ->
/// `DP-1`, `card1-DSI-1` -> `DSI-1`) and trim surrounding whitespace.
pub(crate) fn canonical_connector_name(name: &str) -> &str {
    let trimmed = name.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() > 6 && bytes[..4].eq_ignore_ascii_case(b"card") {
        let mut idx = 4;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > 4 && idx + 1 < bytes.len() && bytes[idx] == b'-' {
            return &trimmed[idx + 1..];
        }
    }
    trimmed
}

/// Physical connector class for a display output.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) enum DisplayConnectorKind {
    InternalDsi,
    Hdmi,
    DisplayPort,
    Other,
}

impl DisplayConnectorKind {
    /// Classify a DRM/Wayland connector name (e.g. `DSI-1`, `card1-DSI-1`,
    /// `HDMI-A-1`, `DP-1`, `card1-DP-1`).
    pub(crate) fn from_connector_name(name: &str) -> Self {
        let lower = canonical_connector_name(name).to_ascii_lowercase();
        if lower.starts_with("dsi") || lower.starts_with("edp") {
            Self::InternalDsi
        } else if lower.starts_with("hdmi") {
            Self::Hdmi
        } else if lower.starts_with("dp") || lower.contains("displayport") {
            Self::DisplayPort
        } else {
            Self::Other
        }
    }

    pub(crate) const fn is_external(self) -> bool {
        !matches!(self, Self::InternalDsi)
    }
}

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
    pub(crate) const HANDHELD_1080P_60: Self =
        Self::new(HANDHELD_DEFAULT_WIDTH, HANDHELD_DEFAULT_HEIGHT, HANDHELD_REFRESH_60_HZ);
    pub(crate) const EXTERNAL_DEFAULT_1080P_60: Self = Self::new(1920, 1080, 60);

    pub(crate) const fn new(width: u32, height: u32, refresh_hz: u32) -> Self {
        Self { width, height, refresh_hz }
    }

    pub(crate) const fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0 && self.refresh_hz > 0
    }

    /// Clamp a display mode into safe dock DP/HDMI bounds
    /// (`640x480@24Hz`..=`3840x2160@120Hz`), falling back to `1920x1080@60Hz`
    /// when invalid (`0` width, height, or refresh).
    pub(crate) const fn clamped_for_dock(self) -> Self {
        if !self.is_valid() {
            return Self::EXTERNAL_DEFAULT_1080P_60;
        }
        Self {
            width: clamp_u32(self.width, MIN_DISPLAY_WIDTH, MAX_DOCK_WIDTH),
            height: clamp_u32(self.height, MIN_DISPLAY_HEIGHT, MAX_DOCK_HEIGHT),
            refresh_hz: clamp_u32(self.refresh_hz, MIN_REFRESH_HZ, MAX_DOCK_REFRESH_HZ),
        }
    }

    /// Clamp `self` against an explicit upper-bound mode (e.g. an output's
    /// maximum supported mode), while preserving safe dock floor/ceiling bounds.
    pub(crate) const fn clamp_to_bounds(self, max_mode: Self) -> Self {
        let m = self.clamped_for_dock();
        let cap = max_mode.clamped_for_dock();
        Self {
            width: clamp_u32(m.width, MIN_DISPLAY_WIDTH, cap.width),
            height: clamp_u32(m.height, MIN_DISPLAY_HEIGHT, cap.height),
            refresh_hz: clamp_u32(m.refresh_hz, MIN_REFRESH_HZ, cap.refresh_hz),
        }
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

/// Stable lookup key for an external display profile.
///
/// Prefers an EDID-derived identifier (`edid:<id>`) so the same monitor keeps its
/// remembered settings even if moved between `HDMI` and `DP` ports, and falls back
/// to connector ID (`conn:<connector>`) when EDID is unavailable.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub(crate) struct ExternalDisplayKey(String);

impl ExternalDisplayKey {
    pub(crate) fn edid(edid_id: &str) -> Self {
        Self(format!("edid:{}", edid_id.trim()))
    }

    pub(crate) fn connector(connector_id: &str) -> Self {
        Self(format!("conn:{}", canonical_connector_name(connector_id)))
    }

    pub(crate) fn from_output(output: &ConnectedOutput) -> Self {
        if let Some(edid) = output.edid_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Self::edid(edid)
        } else {
            Self::connector(&output.connector_id)
        }
    }

    pub(crate) fn is_edid(&self) -> bool {
        self.0.starts_with("edid:")
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Audio routing preference while docked to an external display.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum AudioRoutingPreference {
    /// Route audio to the connected external display's HDMI/DP sink when present.
    #[default]
    HdmiPreferred,
    /// Route audio to a specific user-chosen sink (e.g. USB DAC or Bluetooth headset).
    ExplicitSink(String),
    /// Keep audio on the handheld's built-in speakers even while docked.
    KeepHandheldSpeakers,
}

/// Snapshot of a display output reported by a hotplug / output-change event.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ConnectedOutput {
    pub connector_id: String,
    pub edid_id: Option<String>,
    pub friendly_name: Option<String>,
    pub connected: bool,
    pub internal: bool,
    pub preferred_mode: Option<DisplayMode>,
    pub supports_hdr: bool,
    pub supports_vrr: bool,
    pub audio_sink: Option<String>,
}

impl ConnectedOutput {
    pub(crate) fn handheld_dsi_120() -> Self {
        Self {
            connector_id: HANDHELD_CONNECTOR.to_string(),
            edid_id: None,
            friendly_name: Some("Internal Display".to_string()),
            connected: true,
            internal: true,
            preferred_mode: Some(DisplayMode::HANDHELD_1080P_120),
            supports_hdr: false,
            supports_vrr: false,
            audio_sink: Some(HANDHELD_DEFAULT_AUDIO_SINK.to_string()),
        }
    }

    pub(crate) fn external(connector_id: impl Into<String>, edid_id: Option<&str>) -> Self {
        Self {
            connector_id: connector_id.into(),
            edid_id: edid_id.map(str::to_string),
            friendly_name: None,
            connected: true,
            internal: false,
            preferred_mode: Some(DisplayMode::EXTERNAL_DEFAULT_1080P_60),
            supports_hdr: false,
            supports_vrr: false,
            audio_sink: None,
        }
    }

    /// Convenience constructor for Odin 3's USB-C DisplayPort alt-mode dock
    /// output (`card1-DP-1`).
    pub(crate) fn external_dp_card1(
        edid_id: Option<&str>,
        preferred_mode: Option<DisplayMode>,
        audio_sink: Option<&str>,
    ) -> Self {
        Self {
            connector_id: DOCK_DP_CONNECTOR.to_string(),
            edid_id: edid_id.map(str::to_string),
            friendly_name: Some("USB-C Dock DisplayPort".to_string()),
            connected: true,
            internal: false,
            preferred_mode: preferred_mode.map(DisplayMode::clamped_for_dock),
            supports_hdr: false,
            supports_vrr: false,
            audio_sink: audio_sink.map(str::to_string),
        }
    }

    pub(crate) fn connector_kind(&self) -> DisplayConnectorKind {
        DisplayConnectorKind::from_connector_name(&self.connector_id)
    }

    pub(crate) fn is_external_connected(&self) -> bool {
        self.connected && !self.internal && !self.connector_id.trim().is_empty()
    }

    pub(crate) fn is_internal_connected(&self) -> bool {
        self.connected && self.internal && !self.connector_id.trim().is_empty()
    }

    pub(crate) fn profile_key(&self) -> ExternalDisplayKey {
        ExternalDisplayKey::from_output(self)
    }
}

/// Handheld internal display & audio profile (`DSI-1`, `1920x1080@120Hz` / `60Hz`, built-in speakers).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct HandheldProfile {
    pub connector_id: String,
    pub mode: DisplayMode,
    pub scaling: ScalingMode,
    pub audio_sink: String,
    pub hdr_enabled: bool,
    pub vrr_enabled: bool,
}

impl Default for HandheldProfile {
    fn default() -> Self {
        Self {
            connector_id: HANDHELD_CONNECTOR.to_string(),
            mode: DisplayMode::HANDHELD_1080P_120,
            scaling: ScalingMode::Auto,
            audio_sink: HANDHELD_DEFAULT_AUDIO_SINK.to_string(),
            hdr_enabled: false,
            vrr_enabled: false,
        }
    }
}

impl HandheldProfile {
    pub(crate) fn with_refresh_hz(mut self, refresh_hz: u32) -> Self {
        if refresh_hz > 0 {
            self.mode.refresh_hz = refresh_hz;
        }
        self
    }

    pub(crate) fn with_audio_sink(mut self, sink: impl Into<String>) -> Self {
        let sink = sink.into();
        if !sink.trim().is_empty() {
            self.audio_sink = sink;
        }
        self
    }
}

/// Per-display docked external profile (`HDMI` / `DP`), keyed by EDID or connector ID.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExternalDisplayProfile {
    pub key: ExternalDisplayKey,
    pub connector_id: String,
    pub mode: DisplayMode,
    pub scaling: ScalingMode,
    /// Overscan compensation percentage, strictly clamped to `0..=10%`.
    pub overscan_percent: u8,
    pub hdr_enabled: bool,
    pub vrr_enabled: bool,
    pub audio_preference: AudioRoutingPreference,
}

impl ExternalDisplayProfile {
    /// Clamp an overscan percentage to the supported `0..=10%` range.
    pub(crate) const fn clamp_overscan(percent: u8) -> u8 {
        if percent > MAX_OVERSCAN_PERCENT {
            MAX_OVERSCAN_PERCENT
        } else {
            percent
        }
    }

    pub(crate) fn new(
        key: ExternalDisplayKey,
        connector_id: impl Into<String>,
        mode: DisplayMode,
    ) -> Self {
        Self {
            key,
            connector_id: connector_id.into(),
            mode: mode.clamped_for_dock(),
            scaling: ScalingMode::Auto,
            overscan_percent: 0,
            hdr_enabled: false,
            vrr_enabled: false,
            audio_preference: AudioRoutingPreference::HdmiPreferred,
        }
    }

    pub(crate) fn set_overscan_percent(&mut self, percent: u8) {
        self.overscan_percent = Self::clamp_overscan(percent);
    }

    pub(crate) fn sanitized(mut self) -> Self {
        self.overscan_percent = Self::clamp_overscan(self.overscan_percent);
        self.mode = self.mode.clamped_for_dock();
        self
    }

    /// Build an initial profile for a previously unseen external output using the
    /// output's reported capabilities and read-only user dock graphics defaults.
    pub(crate) fn from_output_and_defaults(
        output: &ConnectedOutput,
        preserved: &PreservedDockGraphics,
    ) -> Self {
        let mode = preserved
            .dock_mode_override()
            .or_else(|| output.preferred_mode.filter(|m| m.is_valid()).map(DisplayMode::clamped_for_dock))
            .unwrap_or(DisplayMode::EXTERNAL_DEFAULT_1080P_60)
            .clamped_for_dock();
        Self {
            key: output.profile_key(),
            connector_id: output.connector_id.clone(),
            mode,
            scaling: ScalingMode::Auto,
            overscan_percent: 0,
            hdr_enabled: output.supports_hdr && (preserved.hdr_output_enabled || preserved.auto_hdr),
            vrr_enabled: output.supports_vrr,
            audio_preference: AudioRoutingPreference::HdmiPreferred,
        }
    }
}

/// Existing user docked graphics & Auto-HDR configuration that hotplug/unplug
/// transitions must strictly preserve without overwriting or resetting.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct PreservedDockGraphics {
    pub auto_hdr: bool,
    pub hdr_output_enabled: bool,
    pub dock_resolution: Option<(u32, u32)>,
    pub dock_refresh_hz: Option<u32>,
}

impl PreservedDockGraphics {
    pub(crate) fn dock_mode_override(&self) -> Option<DisplayMode> {
        let (width, height) = self.dock_resolution?;
        if width == 0 || height == 0 {
            return None;
        }
        let refresh_hz = self.dock_refresh_hz.filter(|&hz| hz > 0).unwrap_or(60);
        Some(DisplayMode::new(width, height, refresh_hz).clamped_for_dock())
    }
}

/// Current operating mode of the dock profile state machine.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum DockMode {
    Handheld,
    Docked { key: ExternalDisplayKey, connector_id: String },
}

/// Concrete display and audio configuration to apply for the current mode.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ActiveOutputPlan {
    pub mode_state: DockMode,
    pub connector_id: String,
    pub display_mode: DisplayMode,
    pub scaling: ScalingMode,
    pub overscan_percent: u8,
    pub hdr_enabled: bool,
    pub vrr_enabled: bool,
    pub audio_sink: String,
    /// Mirrors [`PreservedDockGraphics::auto_hdr`] without modifying it.
    pub auto_hdr_preserved: bool,
}

/// Result returned by [`DockStateMachine::on_outputs_changed`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DockTransition {
    pub previous_mode: DockMode,
    pub current_mode: DockMode,
    pub changed: bool,
    pub active_plan: ActiveOutputPlan,
}

/// Manages transitions between Handheld and Docked External Display profiles.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct DockStateMachine {
    handheld_profile: HandheldProfile,
    saved_handheld_snapshot: Option<HandheldProfile>,
    external_profiles: BTreeMap<ExternalDisplayKey, ExternalDisplayProfile>,
    preserved_graphics: PreservedDockGraphics,
    mode: DockMode,
    active_plan: ActiveOutputPlan,
}

impl DockStateMachine {
    pub(crate) fn new(
        handheld_profile: HandheldProfile,
        preserved_graphics: PreservedDockGraphics,
    ) -> Self {
        let active_plan = Self::plan_for_handheld(
            &handheld_profile,
            &handheld_profile.connector_id,
            preserved_graphics.auto_hdr,
        );
        Self {
            handheld_profile,
            saved_handheld_snapshot: None,
            external_profiles: BTreeMap::new(),
            preserved_graphics,
            mode: DockMode::Handheld,
            active_plan,
        }
    }

    pub(crate) fn with_defaults() -> Self {
        Self::new(HandheldProfile::default(), PreservedDockGraphics::default())
    }

    pub(crate) fn mode(&self) -> &DockMode {
        &self.mode
    }

    pub(crate) fn is_docked(&self) -> bool {
        matches!(self.mode, DockMode::Docked { .. })
    }

    pub(crate) fn handheld_profile(&self) -> &HandheldProfile {
        &self.handheld_profile
    }

    pub(crate) fn preserved_graphics(&self) -> &PreservedDockGraphics {
        &self.preserved_graphics
    }

    pub(crate) fn active_plan(&self) -> &ActiveOutputPlan {
        &self.active_plan
    }

    pub(crate) fn external_profile(
        &self,
        key: &ExternalDisplayKey,
    ) -> Option<&ExternalDisplayProfile> {
        self.external_profiles.get(key)
    }

    pub(crate) fn external_profiles(
        &self,
    ) -> &BTreeMap<ExternalDisplayKey, ExternalDisplayProfile> {
        &self.external_profiles
    }

    /// Update the handheld profile. If currently in Handheld mode, immediately
    /// refreshes the active plan.
    pub(crate) fn set_handheld_profile(&mut self, profile: HandheldProfile) {
        self.handheld_profile = profile;
        if !self.is_docked() {
            self.active_plan = Self::plan_for_handheld(
                &self.handheld_profile,
                &self.handheld_profile.connector_id,
                self.preserved_graphics.auto_hdr,
            );
        }
    }

    /// Insert or update a remembered external display profile, clamping overscan
    /// to `0..=10%`. Never modifies `preserved_graphics`.
    pub(crate) fn upsert_external_profile(&mut self, profile: ExternalDisplayProfile) {
        let profile = profile.sanitized();
        let key = profile.key.clone();
        self.external_profiles.insert(key.clone(), profile.clone());

        if let DockMode::Docked { key: active_key, connector_id } = &self.mode
            && *active_key == key
        {
            let audio_sink = Self::resolve_docked_audio_sink(
                &profile.audio_preference,
                None,
                &self.active_plan.audio_sink,
                &self.handheld_profile.audio_sink,
            );
            self.active_plan = Self::plan_for_external(
                &profile,
                connector_id,
                audio_sink,
                self.preserved_graphics.auto_hdr,
            );
        }
    }

    /// Adjust overscan for a remembered external display, clamping to `0..=10%`.
    /// Returns the clamped overscan percentage if the profile exists.
    pub(crate) fn set_external_overscan(
        &mut self,
        key: &ExternalDisplayKey,
        percent: u8,
    ) -> Option<u8> {
        let clamped = ExternalDisplayProfile::clamp_overscan(percent);
        let profile = self.external_profiles.get_mut(key)?;
        profile.overscan_percent = clamped;
        if let DockMode::Docked { key: active_key, .. } = &self.mode
            && active_key == key
        {
            self.active_plan.overscan_percent = clamped;
        }
        Some(clamped)
    }

    /// Reconcile the active display & audio profile when connected outputs change.
    ///
    /// - On dock hotplug: snapshots the exact handheld profile (if transitioning from
    ///   Handheld), looks up or initializes the external profile keyed by EDID (or
    ///   connector ID fallback), and activates it with its remembered resolution,
    ///   refresh rate, scaling, clamped overscan, HDR, VRR, and audio routing.
    /// - On dock unplug (no connected external outputs): cleanly restores the exact
    ///   handheld internal profile and built-in audio sink.
    /// - Strictly preserves [`PreservedDockGraphics`] (Auto-HDR & dock graphics
    ///   settings) read-only across every transition.
    pub(crate) fn on_outputs_changed(
        &mut self,
        connected_outputs: &[ConnectedOutput],
    ) -> DockTransition {
        let previous_mode = self.mode.clone();
        let previous_plan = self.active_plan.clone();

        if let Some(external) = self.select_external_output(connected_outputs) {
            if !self.is_docked() {
                self.saved_handheld_snapshot = Some(self.handheld_profile.clone());
            }

            let key = external.profile_key();
            let profile = if let Some(remembered) = self.external_profiles.get_mut(&key) {
                remembered.overscan_percent =
                    ExternalDisplayProfile::clamp_overscan(remembered.overscan_percent);
                remembered.mode = remembered.mode.clamped_for_dock();
                remembered.clone()
            } else {
                let created = ExternalDisplayProfile::from_output_and_defaults(
                    external,
                    &self.preserved_graphics,
                )
                .sanitized();
                self.external_profiles.insert(key.clone(), created.clone());
                created
            };

            let audio_sink = Self::resolve_docked_audio_sink(
                &profile.audio_preference,
                external.audio_sink.as_deref(),
                &self.handheld_profile.audio_sink,
                &self.handheld_profile.audio_sink,
            );

            let new_mode =
                DockMode::Docked { key, connector_id: external.connector_id.clone() };
            let mut new_plan = Self::plan_for_external(
                &profile,
                &external.connector_id,
                audio_sink,
                self.preserved_graphics.auto_hdr,
            );
            // Gate active HDR/VRR output on the connected display's actual
            // capabilities without mutating the remembered profile.
            new_plan.hdr_enabled = profile.hdr_enabled && external.supports_hdr;
            new_plan.vrr_enabled = profile.vrr_enabled && external.supports_vrr;

            self.mode = new_mode;
            self.active_plan = new_plan;
        } else {
            if let Some(snapshot) = self.saved_handheld_snapshot.take() {
                self.handheld_profile = snapshot;
            }
            if !self.handheld_profile.mode.is_valid() {
                self.handheld_profile.mode = DisplayMode::HANDHELD_1080P_120;
            }
            if self.handheld_profile.connector_id.trim().is_empty() {
                self.handheld_profile.connector_id = HANDHELD_CONNECTOR.to_string();
            }

            let connector_id = connected_outputs
                .iter()
                .find(|o| o.is_internal_connected())
                .map(|o| o.connector_id.as_str())
                .unwrap_or(&self.handheld_profile.connector_id);

            self.mode = DockMode::Handheld;
            self.active_plan = Self::plan_for_handheld(
                &self.handheld_profile,
                connector_id,
                self.preserved_graphics.auto_hdr,
            );
        }

        let changed = previous_mode != self.mode || previous_plan != self.active_plan;
        DockTransition {
            previous_mode,
            current_mode: self.mode.clone(),
            changed,
            active_plan: self.active_plan.clone(),
        }
    }

    fn select_external_output<'a>(
        &self,
        outputs: &'a [ConnectedOutput],
    ) -> Option<&'a ConnectedOutput> {
        let externals: Vec<&'a ConnectedOutput> =
            outputs.iter().filter(|o| o.is_external_connected()).collect();
        if externals.is_empty() {
            return None;
        }

        // Keep the currently active external display stable if it is still connected.
        if let DockMode::Docked { key, connector_id } = &self.mode {
            if let Some(same_key) = externals.iter().copied().find(|o| o.profile_key() == *key) {
                return Some(same_key);
            }
            if let Some(same_conn) = externals.iter().copied().find(|o| {
                canonical_connector_name(&o.connector_id) == canonical_connector_name(connector_id)
            }) {
                return Some(same_conn);
            }
        }

        // Otherwise prefer an external display that already has a remembered profile.
        if let Some(remembered) =
            externals.iter().copied().find(|o| self.external_profiles.contains_key(&o.profile_key()))
        {
            return Some(remembered);
        }

        externals.into_iter().next()
    }

    fn resolve_docked_audio_sink(
        preference: &AudioRoutingPreference,
        output_audio_sink: Option<&str>,
        current_sink_fallback: &str,
        handheld_sink: &str,
    ) -> String {
        let cleaned_output = output_audio_sink.map(str::trim).filter(|s| !s.is_empty());
        match preference {
            AudioRoutingPreference::HdmiPreferred => {
                cleaned_output.unwrap_or(current_sink_fallback).to_string()
            }
            AudioRoutingPreference::ExplicitSink(sink) => {
                let trimmed = sink.trim();
                if !trimmed.is_empty() {
                    trimmed.to_string()
                } else {
                    cleaned_output.unwrap_or(handheld_sink).to_string()
                }
            }
            AudioRoutingPreference::KeepHandheldSpeakers => handheld_sink.to_string(),
        }
    }

    fn plan_for_handheld(
        profile: &HandheldProfile,
        connector_id: &str,
        auto_hdr_preserved: bool,
    ) -> ActiveOutputPlan {
        ActiveOutputPlan {
            mode_state: DockMode::Handheld,
            connector_id: connector_id.to_string(),
            display_mode: profile.mode,
            scaling: profile.scaling,
            overscan_percent: 0,
            hdr_enabled: profile.hdr_enabled,
            vrr_enabled: profile.vrr_enabled,
            audio_sink: profile.audio_sink.clone(),
            auto_hdr_preserved,
        }
    }

    fn plan_for_external(
        profile: &ExternalDisplayProfile,
        connector_id: &str,
        audio_sink: String,
        auto_hdr_preserved: bool,
    ) -> ActiveOutputPlan {
        ActiveOutputPlan {
            mode_state: DockMode::Docked {
                key: profile.key.clone(),
                connector_id: connector_id.to_string(),
            },
            connector_id: connector_id.to_string(),
            display_mode: profile.mode.clamped_for_dock(),
            scaling: profile.scaling,
            overscan_percent: ExternalDisplayProfile::clamp_overscan(profile.overscan_percent),
            hdr_enabled: profile.hdr_enabled,
            vrr_enabled: profile.vrr_enabled,
            audio_sink,
            auto_hdr_preserved,
        }
    }

    /// Atomically persist the dock profile state machine to `path` (write to
    /// sibling temporary file, `sync_all`, rename) so hotplug profiles survive
    /// sudden power loss or compositor restarts.
    pub(crate) fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let payload = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let pid = std::process::id();
        let seq = DOCK_PROFILE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dock_profiles.json");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));

        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        #[cfg(windows)]
        {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }

        #[cfg(not(windows))]
        {
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }

        Ok(())
    }

    /// Load a persisted [`DockStateMachine`] from `path` and sanitize all
    /// remembered external profiles (clamping out-of-range resolutions, refresh
    /// rates, and overscan percentages).
    pub(crate) fn load_from_path(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        let mut machine: Self = serde_json::from_str(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        for profile in machine.external_profiles.values_mut() {
            profile.overscan_percent =
                ExternalDisplayProfile::clamp_overscan(profile.overscan_percent);
            profile.mode = profile.mode.clamped_for_dock();
        }
        if !machine.handheld_profile.mode.is_valid() {
            machine.handheld_profile.mode = DisplayMode::HANDHELD_1080P_120;
        }
        if machine.handheld_profile.connector_id.trim().is_empty() {
            machine.handheld_profile.connector_id = HANDHELD_CONNECTOR.to_string();
        }
        if matches!(machine.mode, DockMode::Docked { .. }) {
            machine.active_plan.display_mode = machine.active_plan.display_mode.clamped_for_dock();
            machine.active_plan.overscan_percent =
                ExternalDisplayProfile::clamp_overscan(machine.active_plan.overscan_percent);
        }
        Ok(machine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdmi_tv(connector: &str, edid: &str, audio_sink: &str) -> ConnectedOutput {
        ConnectedOutput {
            connector_id: connector.to_string(),
            edid_id: Some(edid.to_string()),
            friendly_name: Some("Living Room TV".to_string()),
            connected: true,
            internal: false,
            preferred_mode: Some(DisplayMode::new(3840, 2160, 60)),
            supports_hdr: true,
            supports_vrr: true,
            audio_sink: Some(audio_sink.to_string()),
        }
    }

    #[test]
    fn dock_hotplug_activates_remembered_external_profile() {
        let mut machine = DockStateMachine::with_defaults();
        assert!(!machine.is_docked());
        assert_eq!(machine.active_plan().connector_id, HANDHELD_CONNECTOR);
        assert_eq!(machine.active_plan().display_mode, DisplayMode::HANDHELD_1080P_120);
        assert_eq!(machine.active_plan().audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);

        let tv_key = ExternalDisplayKey::edid("LG-OLED-C3-9F2A");
        let mut tv_profile = ExternalDisplayProfile::new(
            tv_key.clone(),
            "HDMI-A-1",
            DisplayMode::new(3840, 2160, 120),
        );
        tv_profile.scaling = ScalingMode::Integer;
        tv_profile.set_overscan_percent(3);
        tv_profile.hdr_enabled = true;
        tv_profile.vrr_enabled = true;
        tv_profile.audio_preference = AudioRoutingPreference::HdmiPreferred;
        machine.upsert_external_profile(tv_profile);

        let outputs = [
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "LG-OLED-C3-9F2A", "alsa_output.hdmi-stereo"),
        ];
        let transition = machine.on_outputs_changed(&outputs);

        assert!(transition.changed);
        assert_eq!(transition.previous_mode, DockMode::Handheld);
        assert_eq!(
            transition.current_mode,
            DockMode::Docked { key: tv_key, connector_id: "HDMI-A-1".to_string() }
        );
        assert_eq!(transition.active_plan.connector_id, "HDMI-A-1");
        assert_eq!(transition.active_plan.display_mode, DisplayMode::new(3840, 2160, 120));
        assert_eq!(transition.active_plan.scaling, ScalingMode::Integer);
        assert_eq!(transition.active_plan.overscan_percent, 3);
        assert!(transition.active_plan.hdr_enabled);
        assert!(transition.active_plan.vrr_enabled);
        assert_eq!(transition.active_plan.audio_sink, "alsa_output.hdmi-stereo");
    }

    #[test]
    fn unplug_restores_exact_handheld_profile_and_audio_sink() {
        let handheld = HandheldProfile::default()
            .with_refresh_hz(HANDHELD_REFRESH_60_HZ)
            .with_audio_sink("alsa_output.platform-sound.stereo-fallback");
        let mut handheld = handheld;
        handheld.scaling = ScalingMode::Fit;

        let mut machine = DockStateMachine::new(handheld.clone(), PreservedDockGraphics::default());

        // Hotplug external HDMI monitor.
        let docked_outputs = [
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "SAMSUNG-S90C-11", "alsa_output.hdmi-0"),
        ];
        let dock_tx = machine.on_outputs_changed(&docked_outputs);
        assert!(dock_tx.changed);
        assert!(machine.is_docked());
        assert_eq!(dock_tx.active_plan.audio_sink, "alsa_output.hdmi-0");

        // Unplug external monitor -> exact handheld profile + audio sink restored.
        let handheld_only = [ConnectedOutput::handheld_dsi_120()];
        let unplug_tx = machine.on_outputs_changed(&handheld_only);
        assert!(unplug_tx.changed);
        assert!(!machine.is_docked());
        assert_eq!(unplug_tx.current_mode, DockMode::Handheld);
        assert_eq!(unplug_tx.active_plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(unplug_tx.active_plan.display_mode, DisplayMode::HANDHELD_1080P_60);
        assert_eq!(unplug_tx.active_plan.scaling, ScalingMode::Fit);
        assert_eq!(unplug_tx.active_plan.overscan_percent, 0);
        assert_eq!(
            unplug_tx.active_plan.audio_sink,
            "alsa_output.platform-sound.stereo-fallback"
        );
        assert_eq!(machine.handheld_profile(), &handheld);

        // Transient empty output list during unplug also restores handheld cleanly without panic.
        let _ = machine.on_outputs_changed(&docked_outputs);
        let empty_tx = machine.on_outputs_changed(&[]);
        assert!(!machine.is_docked());
        assert_eq!(empty_tx.active_plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(empty_tx.active_plan.display_mode, DisplayMode::HANDHELD_1080P_60);
        assert_eq!(
            empty_tx.active_plan.audio_sink,
            "alsa_output.platform-sound.stereo-fallback"
        );
    }

    #[test]
    fn multiple_distinct_external_monitors_remembered_by_edid_key() {
        let mut machine = DockStateMachine::with_defaults();

        let living_room_key = ExternalDisplayKey::edid("SONY-XR-65A95L");
        let mut living_room = ExternalDisplayProfile::new(
            living_room_key.clone(),
            "HDMI-A-1",
            DisplayMode::new(3840, 2160, 60),
        );
        living_room.scaling = ScalingMode::Fill;
        living_room.set_overscan_percent(4);
        living_room.hdr_enabled = true;
        living_room.vrr_enabled = false;
        living_room.audio_preference = AudioRoutingPreference::HdmiPreferred;
        machine.upsert_external_profile(living_room);

        let desk_key = ExternalDisplayKey::edid("DELL-AW3423DW");
        let mut desk = ExternalDisplayProfile::new(
            desk_key.clone(),
            "DP-1",
            DisplayMode::new(3440, 1440, 120),
        );
        desk.scaling = ScalingMode::Native;
        desk.set_overscan_percent(0);
        desk.hdr_enabled = true;
        desk.vrr_enabled = true;
        desk.audio_preference =
            AudioRoutingPreference::ExplicitSink("alsa_output.usb-dac".to_string());
        machine.upsert_external_profile(desk);

        // Dock to Living Room TV on HDMI-A-1.
        let tx_tv = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "SONY-XR-65A95L", "alsa_output.hdmi-tv"),
        ]);
        assert_eq!(tx_tv.active_plan.display_mode, DisplayMode::new(3840, 2160, 60));
        assert_eq!(tx_tv.active_plan.overscan_percent, 4);
        assert_eq!(tx_tv.active_plan.scaling, ScalingMode::Fill);
        assert_eq!(tx_tv.active_plan.audio_sink, "alsa_output.hdmi-tv");

        // Unplug, then dock to Desk monitor on the SAME HDMI-A-1 port (different EDID).
        let _ = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120()]);
        let tx_desk = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "DELL-AW3423DW", "alsa_output.hdmi-desk"),
        ]);
        assert_eq!(
            tx_desk.current_mode,
            DockMode::Docked { key: desk_key, connector_id: "HDMI-A-1".to_string() }
        );
        assert_eq!(tx_desk.active_plan.display_mode, DisplayMode::new(3440, 1440, 120));
        assert_eq!(tx_desk.active_plan.overscan_percent, 0);
        assert_eq!(tx_desk.active_plan.scaling, ScalingMode::Native);
        assert!(tx_desk.active_plan.vrr_enabled);
        assert_eq!(tx_desk.active_plan.audio_sink, "alsa_output.usb-dac");

        // Plug Living Room TV into DP-2 (different port, same EDID) -> profile still recalled.
        let _ = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120()]);
        let tx_tv_dp = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("DP-2", "SONY-XR-65A95L", "alsa_output.dp-tv"),
        ]);
        assert_eq!(
            tx_tv_dp.current_mode,
            DockMode::Docked { key: living_room_key, connector_id: "DP-2".to_string() }
        );
        assert_eq!(tx_tv_dp.active_plan.connector_id, "DP-2");
        assert_eq!(tx_tv_dp.active_plan.display_mode, DisplayMode::new(3840, 2160, 60));
        assert_eq!(tx_tv_dp.active_plan.overscan_percent, 4);
        assert_eq!(tx_tv_dp.active_plan.audio_sink, "alsa_output.dp-tv");
    }

    #[test]
    fn overscan_is_clamped_to_zero_through_ten_percent() {
        assert_eq!(ExternalDisplayProfile::clamp_overscan(0), 0);
        assert_eq!(ExternalDisplayProfile::clamp_overscan(5), 5);
        assert_eq!(ExternalDisplayProfile::clamp_overscan(10), 10);
        assert_eq!(ExternalDisplayProfile::clamp_overscan(11), 10);
        assert_eq!(ExternalDisplayProfile::clamp_overscan(255), 10);

        let mut machine = DockStateMachine::with_defaults();
        let key = ExternalDisplayKey::edid("OVERSCAN-TV-01");
        let mut profile =
            ExternalDisplayProfile::new(key.clone(), "HDMI-A-1", DisplayMode::new(1920, 1080, 60));
        profile.overscan_percent = 37;
        machine.upsert_external_profile(profile);

        assert_eq!(machine.external_profile(&key).unwrap().overscan_percent, 10);

        let _ = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "OVERSCAN-TV-01", "alsa_output.hdmi-0"),
        ]);
        assert_eq!(machine.active_plan().overscan_percent, 10);

        assert_eq!(machine.set_external_overscan(&key, 99), Some(10));
        assert_eq!(machine.active_plan().overscan_percent, 10);

        assert_eq!(machine.set_external_overscan(&key, 6), Some(6));
        assert_eq!(machine.active_plan().overscan_percent, 6);

        assert_eq!(machine.set_external_overscan(&key, 0), Some(0));
        assert_eq!(machine.active_plan().overscan_percent, 0);
    }

    #[test]
    fn auto_hdr_and_dock_graphics_strictly_preserved_across_hotplug_cycles() {
        let initial_graphics = PreservedDockGraphics {
            auto_hdr: true,
            hdr_output_enabled: true,
            dock_resolution: Some((3840, 2160)),
            dock_refresh_hz: Some(60),
        };
        let mut machine =
            DockStateMachine::new(HandheldProfile::default(), initial_graphics.clone());

        // 1. Dock to an SDR-only external display: HDR output is off for this monitor,
        //    but user's Auto-HDR and dock graphics preferences must NOT be overwritten.
        let sdr_monitor = ConnectedOutput {
            connector_id: "DP-1".to_string(),
            edid_id: Some("OLD-SDR-MON".to_string()),
            friendly_name: Some("SDR Monitor".to_string()),
            connected: true,
            internal: false,
            preferred_mode: Some(DisplayMode::new(1920, 1080, 60)),
            supports_hdr: false,
            supports_vrr: false,
            audio_sink: None,
        };
        let tx1 = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120(), sdr_monitor]);
        assert!(!tx1.active_plan.hdr_enabled);
        assert!(tx1.active_plan.auto_hdr_preserved);
        assert_eq!(machine.preserved_graphics(), &initial_graphics);

        // 2. Unplug back to handheld.
        let tx2 = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120()]);
        assert!(!machine.is_docked());
        assert!(tx2.active_plan.auto_hdr_preserved);
        assert_eq!(machine.preserved_graphics(), &initial_graphics);

        // 3. Dock to an HDR-capable TV: inherits dock_resolution/refresh & HDR from preserved
        //    graphics without mutating preserved_graphics.
        let tx3 = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "HDR-TV-NEW", "alsa_output.hdmi-hdr"),
        ]);
        assert!(tx3.active_plan.hdr_enabled);
        assert_eq!(tx3.active_plan.display_mode, DisplayMode::new(3840, 2160, 60));
        assert!(tx3.active_plan.auto_hdr_preserved);
        assert_eq!(machine.preserved_graphics(), &initial_graphics);

        // 4. Transient empty output list.
        let tx4 = machine.on_outputs_changed(&[]);
        assert!(tx4.active_plan.auto_hdr_preserved);
        assert_eq!(machine.preserved_graphics(), &initial_graphics);
    }

    #[test]
    fn connector_key_fallback_and_audio_preferences_work_cleanly() {
        assert_eq!(
            DisplayConnectorKind::from_connector_name("DSI-1"),
            DisplayConnectorKind::InternalDsi
        );
        assert_eq!(
            DisplayConnectorKind::from_connector_name("eDP-1"),
            DisplayConnectorKind::InternalDsi
        );
        assert_eq!(
            DisplayConnectorKind::from_connector_name("HDMI-A-1"),
            DisplayConnectorKind::Hdmi
        );
        assert_eq!(
            DisplayConnectorKind::from_connector_name("DP-2"),
            DisplayConnectorKind::DisplayPort
        );

        let mut machine = DockStateMachine::with_defaults();
        let no_edid_output = ConnectedOutput::external("DP-2", None);
        assert!(!no_edid_output.profile_key().is_edid());
        assert_eq!(no_edid_output.profile_key(), ExternalDisplayKey::connector("DP-2"));

        // No HDMI audio sink reported -> falls back cleanly to handheld speakers.
        let tx = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120(), no_edid_output]);
        assert_eq!(tx.active_plan.audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);

        // KeepHandheldSpeakers stays on built-in speakers even when HDMI audio exists.
        let key = ExternalDisplayKey::edid("QUIET-MONITOR");
        let mut quiet =
            ExternalDisplayProfile::new(key, "HDMI-A-1", DisplayMode::new(2560, 1440, 60));
        quiet.audio_preference = AudioRoutingPreference::KeepHandheldSpeakers;
        machine.upsert_external_profile(quiet);

        let _ = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120()]);
        let tx_quiet = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "QUIET-MONITOR", "alsa_output.hdmi-ignored"),
        ]);
        assert_eq!(tx_quiet.active_plan.audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);
    }

    #[test]
    fn serde_json_roundtrip_preserves_state_machine() {
        let mut machine = DockStateMachine::new(
            HandheldProfile::default().with_refresh_hz(60),
            PreservedDockGraphics {
                auto_hdr: true,
                hdr_output_enabled: false,
                dock_resolution: Some((2560, 1440)),
                dock_refresh_hz: Some(120),
            },
        );
        let _ = machine.on_outputs_changed(&[
            ConnectedOutput::handheld_dsi_120(),
            hdmi_tv("HDMI-A-1", "JSON-TEST-EDID", "alsa_output.hdmi-0"),
        ]);

        let json = serde_json::to_string(&machine).expect("serialize DockStateMachine");
        let decoded: DockStateMachine =
            serde_json::from_str(&json).expect("deserialize DockStateMachine");
        assert_eq!(decoded, machine);
    }

    #[test]
    fn card1_dp1_connector_classification_and_canonical_key() {
        assert_eq!(canonical_connector_name("card1-DP-1"), "DP-1");
        assert_eq!(canonical_connector_name("card1-DSI-1"), "DSI-1");
        assert_eq!(canonical_connector_name("card0-HDMI-A-1"), "HDMI-A-1");
        assert_eq!(canonical_connector_name("DP-2"), "DP-2");
        assert_eq!(canonical_connector_name("card-bad"), "card-bad");

        assert_eq!(
            DisplayConnectorKind::from_connector_name(DOCK_DP_CONNECTOR),
            DisplayConnectorKind::DisplayPort
        );
        assert!(DisplayConnectorKind::from_connector_name(DOCK_DP_CONNECTOR).is_external());
        assert_eq!(
            DisplayConnectorKind::from_connector_name("card1-DSI-1"),
            DisplayConnectorKind::InternalDsi
        );
        assert!(!DisplayConnectorKind::from_connector_name("card1-DSI-1").is_external());
        assert_eq!(
            DisplayConnectorKind::from_connector_name("card0-HDMI-A-1"),
            DisplayConnectorKind::Hdmi
        );

        // DRM `card1-DP-1` and Wayland `DP-1` resolve to the same fallback profile key.
        assert_eq!(
            ExternalDisplayKey::connector("card1-DP-1"),
            ExternalDisplayKey::connector("DP-1")
        );
    }

    #[test]
    fn dock_resolution_and_refresh_clamp_prevents_out_of_range_modes() {
        // 8K@240Hz is clamped to 4K@120Hz.
        assert_eq!(
            DisplayMode::new(7680, 4320, 240).clamped_for_dock(),
            DisplayMode::new(MAX_DOCK_WIDTH, MAX_DOCK_HEIGHT, MAX_DOCK_REFRESH_HZ)
        );
        // Tiny/bogus mode is clamped up to 640x480@24Hz.
        assert_eq!(
            DisplayMode::new(100, 50, 5).clamped_for_dock(),
            DisplayMode::new(MIN_DISPLAY_WIDTH, MIN_DISPLAY_HEIGHT, MIN_REFRESH_HZ)
        );
        // Zero dimension falls back to 1080p@60Hz.
        assert_eq!(
            DisplayMode::new(0, 1080, 60).clamped_for_dock(),
            DisplayMode::EXTERNAL_DEFAULT_1080P_60
        );
        // Explicit output upper-bound clamping.
        assert_eq!(
            DisplayMode::new(3840, 2160, 120).clamp_to_bounds(DisplayMode::new(2560, 1440, 60)),
            DisplayMode::new(2560, 1440, 60)
        );

        // PreservedDockGraphics with out-of-range 8K@240Hz returns clamped override without mutation.
        let preserved = PreservedDockGraphics {
            auto_hdr: true,
            hdr_output_enabled: false,
            dock_resolution: Some((7680, 4320)),
            dock_refresh_hz: Some(240),
        };
        assert_eq!(
            preserved.dock_mode_override(),
            Some(DisplayMode::new(3840, 2160, 120))
        );
    }

    #[test]
    fn card1_dp1_hotplug_profile_save_restore_and_atomic_persistence() {
        let mut machine = DockStateMachine::with_defaults();
        let dp_key = ExternalDisplayKey::connector(DOCK_DP_CONNECTOR);
        let mut dp_profile = ExternalDisplayProfile::new(
            dp_key.clone(),
            DOCK_DP_CONNECTOR,
            DisplayMode::new(7680, 4320, 144), // must clamp to 3840x2160@120
        );
        dp_profile.set_overscan_percent(25); // must clamp to 10
        dp_profile.hdr_enabled = true;
        dp_profile.vrr_enabled = true;
        machine.upsert_external_profile(dp_profile);

        // Hotplug an SDR/non-VRR monitor on card1-DP-1 with no EDID.
        let dp_out = ConnectedOutput::external_dp_card1(
            None,
            Some(DisplayMode::new(2560, 1440, 60)),
            Some("alsa_output.dp-1"),
        );
        let dock_tx = machine.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120(), dp_out]);
        assert!(dock_tx.changed);
        assert_eq!(dock_tx.active_plan.connector_id, DOCK_DP_CONNECTOR);
        assert_eq!(dock_tx.active_plan.display_mode, DisplayMode::new(3840, 2160, 120));
        assert_eq!(dock_tx.active_plan.overscan_percent, 10);
        // Active plan gates HDR/VRR on display capability without erasing remembered profile.
        assert!(!dock_tx.active_plan.hdr_enabled);
        assert!(!dock_tx.active_plan.vrr_enabled);
        assert!(machine.external_profile(&dp_key).unwrap().hdr_enabled);

        // Atomic save and reload preserves profile and sanitizes cleanly.
        let dir = tempfile::tempdir().unwrap();
        let save_path = dir.path().join("state").join("dock_profiles.json");
        machine.save_to_path(&save_path).unwrap();
        let mut reloaded = DockStateMachine::load_from_path(&save_path).unwrap();
        assert_eq!(reloaded, machine);

        // Unplug card1-DP-1 -> restores exact handheld DSI-1 1080p@120Hz profile & speakers.
        let unplug_tx = reloaded.on_outputs_changed(&[ConnectedOutput::handheld_dsi_120()]);
        assert!(unplug_tx.changed);
        assert!(!reloaded.is_docked());
        assert_eq!(unplug_tx.active_plan.connector_id, HANDHELD_CONNECTOR);
        assert_eq!(unplug_tx.active_plan.display_mode, DisplayMode::HANDHELD_1080P_120);
        assert_eq!(unplug_tx.active_plan.audio_sink, HANDHELD_DEFAULT_AUDIO_SINK);
    }
}
