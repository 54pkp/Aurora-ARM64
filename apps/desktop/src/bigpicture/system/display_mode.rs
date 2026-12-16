//! Hardware-reported display mode filtering and baseline exit/unplug restoration (S03.05, S03.07).
//!
//! Design invariants:
//! - Only modes explicitly reported by the connected display hardware (valid resolution,
//!   refresh rate, and hardware-gated HDR/VRR capability flags) are offered or accepted.
//! - Entering a game display override captures the pre-game baseline once; subsequent
//!   in-game overrides never overwrite the saved baseline.
//! - Exiting a game or unplugging an external display restores the saved baseline mode
//!   cleanly, with deterministic fallback to a hardware-reported safe mode or internal
//!   panel on apply failure, and never leaves stuck session state.

#![allow(dead_code)]

use std::cmp::Reverse;

/// A single hardware-reported display timing and its capability flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DisplayMode {
    pub width: u32,
    pub height: u32,
    /// Refresh rate in millihertz (e.g. `60_000` for 60 Hz, `120_000` for 120 Hz).
    pub refresh_mhz: u32,
    /// Hardware reports HDR output capability for this mode.
    pub hdr_supported: bool,
    /// Hardware reports VRR / adaptive sync capability for this mode.
    pub vrr_supported: bool,
}

impl DisplayMode {
    pub const fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.refresh_mhz > 0
    }

    pub const fn refresh_hz_rounded(&self) -> u32 {
        (self.refresh_mhz + 500) / 1000
    }

    pub const fn same_timing(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.refresh_mhz == other.refresh_mhz
    }

    pub const fn to_request(&self, hdr_enabled: bool, vrr_enabled: bool) -> DisplayModeRequest {
        DisplayModeRequest {
            width: self.width,
            height: self.height,
            refresh_mhz: self.refresh_mhz,
            hdr_enabled: hdr_enabled && self.hdr_supported,
            vrr_enabled: vrr_enabled && self.vrr_supported,
        }
    }
}

/// Hardware-reported output inventory entry with supported modes and HDR/VRR capabilities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayOutputModes {
    pub name: String,
    pub connected: bool,
    pub internal: bool,
    pub hdr_capable: bool,
    pub vrr_capable: bool,
    pub current_mode: Option<DisplayMode>,
    pub modes: Vec<DisplayMode>,
}

/// Requested or applied display mode configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayModeRequest {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub hdr_enabled: bool,
    pub vrr_enabled: bool,
}

/// Pre-game baseline display state captured before any game override is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BaselineDisplayState {
    pub output_name: String,
    pub mode: DisplayModeRequest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModeError {
    UnsupportedMode,
    ApplyFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestoreOutcome {
    NoOp,
    RestoredBaseline {
        output: String,
        mode: DisplayModeRequest,
    },
    FallbackMode {
        output: String,
        mode: DisplayModeRequest,
        reason: String,
    },
    FallbackOutput {
        output: String,
        mode: DisplayModeRequest,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

fn output_is_usable(output: &DisplayOutputModes) -> bool {
    output.connected && !output.name.trim().is_empty()
}

/// Return only valid, deduplicated, hardware-reported modes for `output`, with HDR
/// and VRR flags strictly gated by both the mode and output hardware capabilities.
pub(crate) fn filter_hardware_modes(output: &DisplayOutputModes) -> Vec<DisplayMode> {
    if !output_is_usable(output) {
        return Vec::new();
    }
    let mut filtered: Vec<DisplayMode> = Vec::with_capacity(output.modes.len());
    for raw in &output.modes {
        if !raw.is_valid() {
            continue;
        }
        let clamped = DisplayMode {
            width: raw.width,
            height: raw.height,
            refresh_mhz: raw.refresh_mhz,
            hdr_supported: raw.hdr_supported && output.hdr_capable,
            vrr_supported: raw.vrr_supported && output.vrr_capable,
        };
        if let Some(existing) = filtered.iter_mut().find(|m| m.same_timing(&clamped)) {
            existing.hdr_supported |= clamped.hdr_supported;
            existing.vrr_supported |= clamped.vrr_supported;
        } else {
            filtered.push(clamped);
        }
    }
    filtered.sort_by_key(|m| {
        (
            Reverse(u64::from(m.width) * u64::from(m.height)),
            Reverse(m.width),
            Reverse(m.refresh_mhz),
        )
    });
    filtered
}

/// Strictly validate `req` against `output`'s hardware-reported modes and capability flags.
/// Returns `None` if the timing is not reported by hardware or if HDR/VRR is requested
/// when hardware does not support it.
pub(crate) fn validate_mode_request(
    output: &DisplayOutputModes,
    req: &DisplayModeRequest,
) -> Option<DisplayModeRequest> {
    let modes = filter_hardware_modes(output);
    let matched = modes
        .iter()
        .find(|m| m.width == req.width && m.height == req.height && m.refresh_mhz == req.refresh_mhz)?;
    if (req.hdr_enabled && !matched.hdr_supported) || (req.vrr_enabled && !matched.vrr_supported) {
        return None;
    }
    Some(*req)
}

/// Validate that `req`'s resolution and refresh are hardware-reported on `output`,
/// clamping HDR/VRR flags down to what hardware supports.
pub(crate) fn sanitize_mode_request(
    output: &DisplayOutputModes,
    req: &DisplayModeRequest,
) -> Option<DisplayModeRequest> {
    let modes = filter_hardware_modes(output);
    let matched = modes
        .iter()
        .find(|m| m.width == req.width && m.height == req.height && m.refresh_mhz == req.refresh_mhz)?;
    Some(matched.to_request(req.hdr_enabled, req.vrr_enabled))
}

/// Choose a safe hardware-reported fallback mode for `output` (SDR, VRR off):
/// prefers `output.current_mode` if it is hardware-reported, otherwise the top
/// hardware-reported mode.
fn safe_fallback_mode(output: &DisplayOutputModes) -> Option<DisplayModeRequest> {
    let modes = filter_hardware_modes(output);
    if modes.is_empty() {
        return None;
    }
    if let Some(cur) = output.current_mode
        && let Some(matched) = modes.iter().find(|m| m.same_timing(&cur))
    {
        return Some(matched.to_request(false, false));
    }
    modes.first().map(|m| m.to_request(false, false))
}

/// Tracks a game display mode override session and restores the saved baseline mode
/// cleanly on game exit or external display unplug, with fallback on error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DisplayModeSession {
    baseline: Option<BaselineDisplayState>,
    active_override: Option<(String, DisplayModeRequest)>,
}

impl DisplayModeSession {
    pub(crate) fn baseline(&self) -> Option<&BaselineDisplayState> {
        self.baseline.as_ref()
    }

    pub(crate) fn active_override(&self) -> Option<(&str, DisplayModeRequest)> {
        self.active_override.as_ref().map(|(name, mode)| (name.as_str(), *mode))
    }

    /// Apply a hardware-validated display mode override for a running game, saving
    /// `baseline_mode` once on the first override of the session.
    pub(crate) fn enter_override(
        &mut self,
        output: &DisplayOutputModes,
        baseline_mode: DisplayModeRequest,
        requested: DisplayModeRequest,
        mut apply: impl FnMut(&str, &DisplayModeRequest) -> Result<(), String>,
    ) -> Result<DisplayModeRequest, ModeError> {
        let validated = validate_mode_request(output, &requested).ok_or(ModeError::UnsupportedMode)?;
        let captured_now = self.baseline.is_none();
        if captured_now {
            let safe_baseline = sanitize_mode_request(output, &baseline_mode).unwrap_or(baseline_mode);
            self.baseline = Some(BaselineDisplayState {
                output_name: output.name.clone(),
                mode: safe_baseline,
            });
        }
        if let Err(err) = apply(&output.name, &validated) {
            if captured_now {
                self.baseline = None;
            }
            return Err(ModeError::ApplyFailed(err));
        }
        self.active_override = Some((output.name.clone(), validated));
        Ok(validated)
    }

    /// Restore the saved baseline display mode on game exit or external display unplug.
    /// Always clears active override and baseline state even if every fallback fails so
    /// the session can never become stuck.
    pub(crate) fn restore_on_exit(
        &mut self,
        outputs: &[DisplayOutputModes],
        mut apply: impl FnMut(&str, &DisplayModeRequest) -> Result<(), String>,
    ) -> RestoreOutcome {
        let baseline = self.baseline.take();
        let previous_override = self.active_override.take();
        let Some(baseline) = baseline else {
            let _ = previous_override;
            return RestoreOutcome::NoOp;
        };

        let mut last_error = String::new();

        // 1. Primary path: restore exact saved baseline on the original output if connected.
        if let Some(orig) = outputs
            .iter()
            .find(|o| output_is_usable(o) && o.name == baseline.output_name)
        {
            if let Some(target_req) = sanitize_mode_request(orig, &baseline.mode) {
                match apply(&orig.name, &target_req) {
                    Ok(()) => {
                        return RestoreOutcome::RestoredBaseline {
                            output: orig.name.clone(),
                            mode: target_req,
                        };
                    }
                    Err(err) => {
                        last_error = err;
                    }
                }
            } else {
                last_error = format!("saved baseline mode no longer reported on {}", orig.name);
            }

            // 2. Fallback on the same output: hardware-reported safe SDR/non-VRR mode.
            if let Some(fallback_req) = safe_fallback_mode(orig)
                && fallback_req != baseline.mode
            {
                match apply(&orig.name, &fallback_req) {
                    Ok(()) => {
                        return RestoreOutcome::FallbackMode {
                            output: orig.name.clone(),
                            mode: fallback_req,
                            reason: last_error,
                        };
                    }
                    Err(err) => {
                        last_error = err;
                    }
                }
            }
        } else {
            last_error = format!("baseline output {} disconnected", baseline.output_name);
        }

        // 3. Fallback to internal panel first, then any surviving connected output.
        let mut candidates: Vec<&DisplayOutputModes> = outputs
            .iter()
            .filter(|o| output_is_usable(o) && o.name != baseline.output_name)
            .collect();
        candidates.sort_by_key(|o| !o.internal);

        for candidate in candidates {
            if let Some(fallback_req) = safe_fallback_mode(candidate) {
                match apply(&candidate.name, &fallback_req) {
                    Ok(()) => {
                        return RestoreOutcome::FallbackOutput {
                            output: candidate.name.clone(),
                            mode: fallback_req,
                            reason: last_error,
                        };
                    }
                    Err(err) => {
                        last_error = err;
                    }
                }
            }
        }

        if last_error.is_empty() {
            last_error = "no connected display with hardware-reported modes".to_owned();
        }
        RestoreOutcome::Failed { reason: last_error }
    }

    /// Handle an external display hotplug/unplug event: if the active override or
    /// baseline output is no longer connected, immediately restore a surviving output
    /// (preferring the internal panel) with a hardware-reported safe mode.
    pub(crate) fn handle_external_unplug(
        &mut self,
        outputs: &[DisplayOutputModes],
        apply: impl FnMut(&str, &DisplayModeRequest) -> Result<(), String>,
    ) -> RestoreOutcome {
        let tracked_name = self
            .active_override
            .as_ref()
            .map(|(name, _)| name.as_str())
            .or_else(|| self.baseline.as_ref().map(|b| b.output_name.as_str()));
        let Some(tracked_name) = tracked_name else {
            return RestoreOutcome::NoOp;
        };
        let still_connected = outputs
            .iter()
            .any(|o| output_is_usable(o) && o.name == tracked_name);
        if still_connected {
            return RestoreOutcome::NoOp;
        }
        self.restore_on_exit(outputs, apply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, refresh_mhz: u32, hdr_supported: bool, vrr_supported: bool) -> DisplayMode {
        DisplayMode { width, height, refresh_mhz, hdr_supported, vrr_supported }
    }

    fn internal_panel() -> DisplayOutputModes {
        let m120 = mode(1920, 1080, 120_000, true, true);
        let m60 = mode(1920, 1080, 60_000, true, false);
        DisplayOutputModes {
            name: "DSI-1".into(),
            connected: true,
            internal: true,
            hdr_capable: true,
            vrr_capable: true,
            current_mode: Some(m120),
            modes: vec![m60, m120],
        }
    }

    fn external_hdmi() -> DisplayOutputModes {
        let m4k60 = mode(3840, 2160, 60_000, true, true);
        let m1080p120 = mode(1920, 1080, 120_000, true, true);
        DisplayOutputModes {
            name: "HDMI-A-1".into(),
            connected: true,
            internal: false,
            hdr_capable: true,
            vrr_capable: true,
            current_mode: Some(m4k60),
            modes: vec![m1080p120, m4k60],
        }
    }

    #[test]
    fn s03_hardware_mode_filtering_rejects_invalid_and_clamps_hdr_vrr_flags() {
        let output = DisplayOutputModes {
            name: "DP-1".into(),
            connected: true,
            internal: false,
            hdr_capable: false,
            vrr_capable: true,
            current_mode: None,
            modes: vec![
                mode(0, 1080, 60_000, true, true),
                mode(1920, 0, 60_000, true, true),
                mode(1920, 1080, 0, true, true),
                mode(1920, 1080, 60_000, true, false),
                mode(1920, 1080, 60_000, true, true), // duplicate timing merges VRR flag
                mode(2560, 1440, 120_000, true, true),
            ],
        };

        let filtered = filter_hardware_modes(&output);
        assert_eq!(filtered.len(), 2);
        // Sorted deterministically: highest resolution first.
        assert_eq!(filtered[0], mode(2560, 1440, 120_000, false, true));
        assert_eq!(filtered[1], mode(1920, 1080, 60_000, false, true));
        assert_eq!(filtered[0].refresh_hz_rounded(), 120);
        assert_eq!(filtered[1].refresh_hz_rounded(), 60);

        // Disconnected or blank-name outputs offer zero modes.
        let mut disconnected = output.clone();
        disconnected.connected = false;
        assert!(filter_hardware_modes(&disconnected).is_empty());
        let mut blank = output;
        blank.name = "   ".into();
        assert!(filter_hardware_modes(&blank).is_empty());
    }

    #[test]
    fn s03_mode_validation_rejects_unreported_modes_and_unsupported_hdr_vrr() {
        let mut panel = internal_panel();
        panel.hdr_capable = false;

        // Unreported resolution or refresh rate is strictly rejected.
        let bogus_res = DisplayModeRequest {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            hdr_enabled: false,
            vrr_enabled: false,
        };
        assert_eq!(validate_mode_request(&panel, &bogus_res), None);
        assert_eq!(sanitize_mode_request(&panel, &bogus_res), None);

        let bogus_hz = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 90_000,
            hdr_enabled: false,
            vrr_enabled: false,
        };
        assert_eq!(validate_mode_request(&panel, &bogus_hz), None);

        // HDR requested when output hardware is not HDR-capable is rejected by strict validation,
        // and clamped to hdr_enabled=false by sanitize_mode_request.
        let hdr_req = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: true,
            vrr_enabled: true,
        };
        assert_eq!(validate_mode_request(&panel, &hdr_req), None);
        assert_eq!(
            sanitize_mode_request(&panel, &hdr_req),
            Some(DisplayModeRequest {
                width: 1920,
                height: 1080,
                refresh_mhz: 120_000,
                hdr_enabled: false,
                vrr_enabled: true,
            })
        );

        // VRR requested on a 60 Hz mode whose hardware flag is vrr_supported=false is rejected.
        let vrr_60 = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            hdr_enabled: false,
            vrr_enabled: true,
        };
        assert_eq!(validate_mode_request(&panel, &vrr_60), None);

        // Hardware-supported 1080p120 SDR + VRR passes cleanly.
        let valid_vrr = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: false,
            vrr_enabled: true,
        };
        assert_eq!(validate_mode_request(&panel, &valid_vrr), Some(valid_vrr));
    }

    #[test]
    fn s03_game_exit_restores_saved_baseline_mode_across_multiple_overrides() {
        let panel = internal_panel();
        let baseline = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: false,
            vrr_enabled: false,
        };
        let game_mode_1 = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: true,
            vrr_enabled: true,
        };
        let game_mode_2 = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            hdr_enabled: true,
            vrr_enabled: false,
        };

        let mut applied: Vec<(String, DisplayModeRequest)> = Vec::new();
        let mut session = DisplayModeSession::default();

        // Unsupported mode fails without mutating session or invoking apply.
        let unsupported = DisplayModeRequest {
            width: 1280,
            height: 720,
            refresh_mhz: 144_000,
            hdr_enabled: false,
            vrr_enabled: false,
        };
        assert_eq!(
            session.enter_override(&panel, baseline, unsupported, |out, req| {
                applied.push((out.to_owned(), *req));
                Ok(())
            }),
            Err(ModeError::UnsupportedMode)
        );
        assert!(applied.is_empty());
        assert_eq!(session.baseline(), None);

        // First override saves baseline; second override preserves original baseline.
        assert_eq!(
            session.enter_override(&panel, baseline, game_mode_1, |out, req| {
                applied.push((out.to_owned(), *req));
                Ok(())
            }),
            Ok(game_mode_1)
        );
        assert_eq!(
            session.enter_override(&panel, game_mode_1, game_mode_2, |out, req| {
                applied.push((out.to_owned(), *req));
                Ok(())
            }),
            Ok(game_mode_2)
        );
        assert_eq!(session.baseline().unwrap().mode, baseline);
        assert_eq!(session.active_override(), Some(("DSI-1", game_mode_2)));

        // Game exit restores the original pre-game baseline and clears session state.
        let outcome = session.restore_on_exit(&[panel], |out, req| {
            applied.push((out.to_owned(), *req));
            Ok(())
        });
        assert_eq!(
            outcome,
            RestoreOutcome::RestoredBaseline { output: "DSI-1".into(), mode: baseline }
        );
        assert_eq!(session.baseline(), None);
        assert_eq!(session.active_override(), None);
        assert_eq!(applied.last(), Some(&("DSI-1".to_owned(), baseline)));
    }

    #[test]
    fn s03_exit_restore_falls_back_cleanly_when_baseline_apply_fails() {
        let panel = internal_panel();
        let baseline = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: true,
            vrr_enabled: true,
        };
        let game_mode = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            hdr_enabled: false,
            vrr_enabled: false,
        };

        let mut session = DisplayModeSession::default();
        session.enter_override(&panel, baseline, game_mode, |_, _| Ok(())).unwrap();

        // Simulate HDR+VRR restore failing on exit; falls back to safe SDR/non-VRR mode on same output.
        let outcome = session.restore_on_exit(&[panel], |_out, req| {
            if req.hdr_enabled || req.vrr_enabled {
                Err("compositor rejected HDR+VRR restore".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(
            outcome,
            RestoreOutcome::FallbackMode {
                output: "DSI-1".into(),
                mode: DisplayModeRequest {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 120_000,
                    hdr_enabled: false,
                    vrr_enabled: false,
                },
                reason: "compositor rejected HDR+VRR restore".into(),
            }
        );
        assert_eq!(session.baseline(), None);
        assert_eq!(session.active_override(), None);
    }

    #[test]
    fn s03_external_display_unplug_restores_internal_panel_safe_mode_with_error_fallback() {
        let internal = internal_panel();
        let hdmi = external_hdmi();
        let hdmi_baseline = DisplayModeRequest {
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            hdr_enabled: true,
            vrr_enabled: false,
        };
        let hdmi_game = DisplayModeRequest {
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            hdr_enabled: true,
            vrr_enabled: true,
        };

        let mut session = DisplayModeSession::default();
        session.enter_override(&hdmi, hdmi_baseline, hdmi_game, |_, _| Ok(())).unwrap();

        // While HDMI is still connected, unplug handler is a no-op.
        let docked = [internal.clone(), hdmi.clone()];
        assert_eq!(session.handle_external_unplug(&docked, |_, _| Ok(())), RestoreOutcome::NoOp);
        assert_eq!(session.active_override(), Some(("HDMI-A-1", hdmi_game)));

        // Unplugging HDMI restores the internal panel with a hardware-reported safe mode.
        let mut hdmi_unplugged = hdmi;
        hdmi_unplugged.connected = false;
        let undocked = [hdmi_unplugged.clone(), internal.clone()];
        let outcome = session.handle_external_unplug(&undocked, |_, _| Ok(()));
        assert_eq!(
            outcome,
            RestoreOutcome::FallbackOutput {
                output: "DSI-1".into(),
                mode: DisplayModeRequest {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 120_000,
                    hdr_enabled: false,
                    vrr_enabled: false,
                },
                reason: "baseline output HDMI-A-1 disconnected".into(),
            }
        );
        assert_eq!(session.baseline(), None);
        assert_eq!(session.active_override(), None);

        // If every apply fails during unplug restore, session still clears cleanly without panic.
        let mut failing_session = DisplayModeSession::default();
        failing_session
            .enter_override(&internal, hdmi_baseline, DisplayModeRequest {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                hdr_enabled: false,
                vrr_enabled: false,
            }, |_, _| Ok(()))
            .unwrap();
        let failed = failing_session.restore_on_exit(&[hdmi_unplugged], |_, _| Err("ipc down".into()));
        assert!(matches!(failed, RestoreOutcome::Failed { .. }));
        assert_eq!(failing_session.baseline(), None);
        assert_eq!(failing_session.active_override(), None);
    }
}
