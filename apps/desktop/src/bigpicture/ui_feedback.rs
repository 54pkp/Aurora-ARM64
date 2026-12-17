#![allow(dead_code)]

//! Coordinated UI sound & haptic feedback bridge for Steam Game Mode / Big Picture.
//!
//! Translates high-level Big Picture interaction events ([`UiFeedbackEvent`]) into
//! synchronized audio cues ([`SoundCueId`]) and calibrated controller/handheld haptic
//! pulses ([`HapticPulse`]) while:
//! - Rate-limiting rapid scrolling (`FocusMove`, `SliderTick`) so fast D-pad or
//!   thumbstick navigation never audio-clips or floods controller haptics.
//! - Honoring `ui_sounds_enabled == false` (muting UI navigation/toast audio while
//!   preserving haptics when enabled) and `do_not_disturb == true` (suppressing
//!   `ToastArrive` audio).
//! - Allowing deliberate `ScreenshotShutter` capture feedback to bypass UI-sound
//!   mute, Do Not Disturb, and scroll cooldowns.

/// Default cooldown (in milliseconds) between rapid scroll ticks (`FocusMove` / `SliderTick`).
pub const DEFAULT_SCROLL_COOLDOWN_MS: u64 = 45;

/// Default burst-suppression cooldown (in milliseconds) for identical consecutive
/// non-scroll events (e.g., rapid `BoundaryBump` or `ToastArrive` bursts).
/// `ScreenshotShutter` always bypasses this cooldown.
pub const DEFAULT_SAME_EVENT_BURST_MS: u64 = 30;

/// Maximum supported haptic intensity tier (`0 = Off`, `1 = Light`, `2 = Medium`, `3 = Strong`).
pub const MAX_HAPTICS_LEVEL: u8 = 3;

/// High-level Big Picture / Game Mode UI interaction events that produce
/// coordinated audio and/or haptic feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiFeedbackEvent {
    FocusMove,
    Confirm,
    Back,
    TabSwitch,
    MenuOpen,
    MenuClose,
    SliderTick,
    ToggleOn,
    ToggleOff,
    BoundaryBump,
    ToastArrive,
    ScreenshotShutter,
}

impl UiFeedbackEvent {
    /// All supported UI feedback events in declaration order.
    pub const ALL: [Self; 12] = [
        Self::FocusMove,
        Self::Confirm,
        Self::Back,
        Self::TabSwitch,
        Self::MenuOpen,
        Self::MenuClose,
        Self::SliderTick,
        Self::ToggleOn,
        Self::ToggleOff,
        Self::BoundaryBump,
        Self::ToastArrive,
        Self::ScreenshotShutter,
    ];

    /// Returns `true` for high-frequency scroll/scrub events subject to cooldown throttling.
    pub const fn is_scroll_throttled(self) -> bool {
        matches!(self, Self::FocusMove | Self::SliderTick)
    }
}

/// Distinct logical audio cue identifiers for Steam Game Mode UI feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SoundCueId {
    FocusTick,
    ConfirmChime,
    BackThud,
    TabSwitchPip,
    MenuOpenWhoosh,
    MenuCloseWhoosh,
    SliderDetent,
    ToggleOnClick,
    ToggleOffClick,
    BoundaryBump,
    ToastChime,
    ScreenshotShutter,
}

impl SoundCueId {
    /// Stable string identifier for logging, telemetry, or sound-pack lookup.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FocusTick => "focus_tick",
            Self::ConfirmChime => "confirm_chime",
            Self::BackThud => "back_thud",
            Self::TabSwitchPip => "tab_switch_pip",
            Self::MenuOpenWhoosh => "menu_open_whoosh",
            Self::MenuCloseWhoosh => "menu_close_whoosh",
            Self::SliderDetent => "slider_detent",
            Self::ToggleOnClick => "toggle_on_click",
            Self::ToggleOffClick => "toggle_off_click",
            Self::BoundaryBump => "boundary_bump",
            Self::ToastChime => "toast_chime",
            Self::ScreenshotShutter => "screenshot_shutter",
        }
    }

    /// Maps this cue onto the built-in synthesized [`super::nav_sound::Cue`] where applicable.
    pub const fn nav_sound_cue(self) -> Option<super::nav_sound::Cue> {
        match self {
            Self::FocusTick | Self::SliderDetent => Some(super::nav_sound::Cue::FocusMove),
            Self::ConfirmChime | Self::ToggleOnClick => Some(super::nav_sound::Cue::Confirm),
            Self::BackThud | Self::ToggleOffClick | Self::BoundaryBump => {
                Some(super::nav_sound::Cue::Back)
            }
            Self::TabSwitchPip | Self::MenuOpenWhoosh | Self::MenuCloseWhoosh => {
                Some(super::nav_sound::Cue::TabSwitch)
            }
            Self::ToastChime | Self::ScreenshotShutter => None,
        }
    }
}

/// A calibrated controller/handheld LRA haptic pulse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HapticPulse {
    /// Pulse duration in milliseconds.
    pub duration_ms: u16,
    /// Pulse intensity percentage (`0..=100`).
    pub intensity_pct: u8,
}

/// Coordinated audio and haptic feedback emitted by [`UiFeedbackRouter`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FeedbackOutput {
    pub sound: Option<SoundCueId>,
    pub haptic: Option<HapticPulse>,
}

impl FeedbackOutput {
    /// Empty feedback output (both sound and haptic suppressed).
    pub const NONE: Self = Self {
        sound: None,
        haptic: None,
    };

    /// Returns `true` when neither a sound cue nor a haptic pulse was emitted.
    pub const fn is_empty(self) -> bool {
        self.sound.is_none() && self.haptic.is_none()
    }
}

/// Maps a [`UiFeedbackEvent`] to its canonical [`SoundCueId`].
pub const fn sound_cue_for(event: UiFeedbackEvent) -> SoundCueId {
    match event {
        UiFeedbackEvent::FocusMove => SoundCueId::FocusTick,
        UiFeedbackEvent::Confirm => SoundCueId::ConfirmChime,
        UiFeedbackEvent::Back => SoundCueId::BackThud,
        UiFeedbackEvent::TabSwitch => SoundCueId::TabSwitchPip,
        UiFeedbackEvent::MenuOpen => SoundCueId::MenuOpenWhoosh,
        UiFeedbackEvent::MenuClose => SoundCueId::MenuCloseWhoosh,
        UiFeedbackEvent::SliderTick => SoundCueId::SliderDetent,
        UiFeedbackEvent::ToggleOn => SoundCueId::ToggleOnClick,
        UiFeedbackEvent::ToggleOff => SoundCueId::ToggleOffClick,
        UiFeedbackEvent::BoundaryBump => SoundCueId::BoundaryBump,
        UiFeedbackEvent::ToastArrive => SoundCueId::ToastChime,
        UiFeedbackEvent::ScreenshotShutter => SoundCueId::ScreenshotShutter,
    }
}

/// Returns the calibrated full-strength (level 3) Steam Deck-like [`HapticPulse`]
/// profile for `event`.
pub const fn base_haptic_for(event: UiFeedbackEvent) -> HapticPulse {
    match event {
        UiFeedbackEvent::FocusMove => HapticPulse {
            duration_ms: 8,
            intensity_pct: 28,
        },
        UiFeedbackEvent::SliderTick => HapticPulse {
            duration_ms: 10,
            intensity_pct: 32,
        },
        UiFeedbackEvent::TabSwitch => HapticPulse {
            duration_ms: 14,
            intensity_pct: 44,
        },
        UiFeedbackEvent::ToggleOn => HapticPulse {
            duration_ms: 16,
            intensity_pct: 52,
        },
        UiFeedbackEvent::ToggleOff => HapticPulse {
            duration_ms: 14,
            intensity_pct: 40,
        },
        UiFeedbackEvent::Confirm => HapticPulse {
            duration_ms: 20,
            intensity_pct: 64,
        },
        UiFeedbackEvent::Back => HapticPulse {
            duration_ms: 18,
            intensity_pct: 50,
        },
        UiFeedbackEvent::MenuOpen => HapticPulse {
            duration_ms: 24,
            intensity_pct: 68,
        },
        UiFeedbackEvent::MenuClose => HapticPulse {
            duration_ms: 20,
            intensity_pct: 54,
        },
        UiFeedbackEvent::BoundaryBump => HapticPulse {
            duration_ms: 28,
            intensity_pct: 76,
        },
        UiFeedbackEvent::ToastArrive => HapticPulse {
            duration_ms: 16,
            intensity_pct: 48,
        },
        UiFeedbackEvent::ScreenshotShutter => HapticPulse {
            duration_ms: 30,
            intensity_pct: 84,
        },
    }
}

/// Scales a base (level 3) [`HapticPulse`] according to `haptics_level` (`0..=3`).
///
/// - `0`: disabled (`None`)
/// - `1`: light (45% of base intensity)
/// - `2`: medium (75% of base intensity)
/// - `3` (or higher, clamped): strong (100% of base intensity)
pub const fn scale_haptic(base: HapticPulse, haptics_level: u8) -> Option<HapticPulse> {
    let pct_scale: u16 = match haptics_level {
        0 => return None,
        1 => 45,
        2 => 75,
        _ => 100,
    };
    let scaled = (base.intensity_pct as u16 * pct_scale + 50) / 100;
    let intensity_pct = if scaled == 0 {
        1
    } else if scaled > 100 {
        100
    } else {
        scaled as u8
    };
    Some(HapticPulse {
        duration_ms: base.duration_ms,
        intensity_pct,
    })
}

/// Stateful router that coordinates Big Picture UI sound cues and controller haptics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiFeedbackRouter {
    scroll_cooldown_ms: u64,
    same_event_burst_ms: u64,
    last_scroll_ms: Option<u64>,
    last_same_event: Option<(UiFeedbackEvent, u64)>,
}

impl Default for UiFeedbackRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl UiFeedbackRouter {
    /// Creates a router with the default 45 ms rapid-scroll cooldown and 30 ms same-event burst guard.
    pub const fn new() -> Self {
        Self {
            scroll_cooldown_ms: DEFAULT_SCROLL_COOLDOWN_MS,
            same_event_burst_ms: DEFAULT_SAME_EVENT_BURST_MS,
            last_scroll_ms: None,
            last_same_event: None,
        }
    }

    /// Creates a router with a custom rapid-scroll cooldown (in milliseconds).
    pub const fn with_scroll_cooldown_ms(scroll_cooldown_ms: u64) -> Self {
        Self {
            scroll_cooldown_ms,
            same_event_burst_ms: DEFAULT_SAME_EVENT_BURST_MS,
            last_scroll_ms: None,
            last_same_event: None,
        }
    }

    /// Returns the configured rapid-scroll cooldown in milliseconds.
    pub const fn scroll_cooldown_ms(&self) -> u64 {
        self.scroll_cooldown_ms
    }

    /// Clears rate-limiter timestamps (e.g. when entering or leaving Big Picture).
    pub fn reset(&mut self) {
        self.last_scroll_ms = None;
        self.last_same_event = None;
    }

    /// Routes an [`super::action_feedback::ImmediateAck`] through the burst-safe
    /// audio/haptic router so async action acknowledgments share identical cooldown
    /// and mute/haptic policies with navigation cues.
    pub fn route_action_ack(
        &mut self,
        ack: super::action_feedback::ImmediateAck,
        now_ms: u64,
        ui_sounds_enabled: bool,
        haptics_level: u8,
        do_not_disturb: bool,
    ) -> FeedbackOutput {
        self.route(
            ack.ui_feedback_event(),
            now_ms,
            ui_sounds_enabled,
            haptics_level,
            do_not_disturb,
        )
    }

    /// Routes a [`UiFeedbackEvent`] at timestamp `now_ms` into a coordinated
    /// [`FeedbackOutput`].
    ///
    /// - `FocusMove` and `SliderTick` are rate-limited by `scroll_cooldown_ms`
    ///   (both sound and haptic are dropped during cooldown).
    /// - `ui_sounds_enabled == false` suppresses UI navigation and toast audio
    ///   while still allowing haptics when `haptics_level > 0`.
    /// - `do_not_disturb == true` suppresses `ToastArrive` audio.
    /// - `ScreenshotShutter` bypasses scroll cooldowns, `do_not_disturb`, and
    ///   `ui_sounds_enabled == false` so capture confirmation always fires.
    /// - `haptics_level` (`0..=3`, clamped above `3`) scales haptic intensity or
    ///   disables haptics when `0`.
    pub fn route(
        &mut self,
        event: UiFeedbackEvent,
        now_ms: u64,
        ui_sounds_enabled: bool,
        haptics_level: u8,
        do_not_disturb: bool,
    ) -> FeedbackOutput {
        if event.is_scroll_throttled() {
            if matches!(
                self.last_scroll_ms,
                Some(last_ms) if now_ms.saturating_sub(last_ms) < self.scroll_cooldown_ms
            ) {
                return FeedbackOutput::NONE;
            }
            self.last_scroll_ms = Some(now_ms);
        } else if event != UiFeedbackEvent::ScreenshotShutter {
            if matches!(
                self.last_same_event,
                Some((last_ev, last_ms))
                    if last_ev == event
                        && now_ms.saturating_sub(last_ms) < self.same_event_burst_ms
            ) {
                return FeedbackOutput::NONE;
            }
            self.last_same_event = Some((event, now_ms));
        }

        let cue = sound_cue_for(event);
        let sound = match event {
            UiFeedbackEvent::ScreenshotShutter => Some(cue),
            UiFeedbackEvent::ToastArrive => {
                if ui_sounds_enabled && !do_not_disturb {
                    Some(cue)
                } else {
                    None
                }
            }
            _ => {
                if ui_sounds_enabled {
                    Some(cue)
                } else {
                    None
                }
            }
        };

        let haptic = scale_haptic(base_haptic_for(event), haptics_level);

        FeedbackOutput { sound, haptic }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_event_maps_to_a_distinct_sound_cue_and_valid_haptic() {
        let mut router = UiFeedbackRouter::new();
        let mut seen_cues = HashSet::new();
        let mut seen_cue_names = HashSet::new();

        for (idx, event) in UiFeedbackEvent::ALL.iter().copied().enumerate() {
            let now_ms = (idx as u64) * 100;
            let out = router.route(event, now_ms, true, 3, false);

            let cue = out.sound.expect("sound cue should be present when enabled");
            assert!(
                seen_cues.insert(cue),
                "duplicate SoundCueId {cue:?} for {event:?}"
            );
            assert!(
                seen_cue_names.insert(cue.as_str()),
                "duplicate cue name {} for {event:?}",
                cue.as_str()
            );

            let haptic = out.haptic.expect("haptic should be present at level 3");
            assert!((8..=40).contains(&haptic.duration_ms));
            assert!((1..=100).contains(&haptic.intensity_pct));
            assert!(!out.is_empty());
        }

        assert_eq!(seen_cues.len(), UiFeedbackEvent::ALL.len());
    }

    #[test]
    fn key_action_events_have_distinct_cues_and_calibrated_haptics() {
        let mut router = UiFeedbackRouter::new();
        let key_events = [
            UiFeedbackEvent::Confirm,
            UiFeedbackEvent::Back,
            UiFeedbackEvent::MenuOpen,
            UiFeedbackEvent::MenuClose,
            UiFeedbackEvent::ScreenshotShutter,
            UiFeedbackEvent::BoundaryBump,
        ];

        let mut cues = HashSet::new();
        let mut pulses = HashSet::new();
        for (idx, event) in key_events.iter().copied().enumerate() {
            let out = router.route(event, (idx as u64) * 10, true, 3, false);
            assert!(cues.insert(out.sound.unwrap()));
            assert!(pulses.insert(out.haptic.unwrap()));
        }

        // Verify expected relative tactile weight: FocusMove < Confirm < BoundaryBump < ScreenshotShutter.
        let focus = base_haptic_for(UiFeedbackEvent::FocusMove);
        let confirm = base_haptic_for(UiFeedbackEvent::Confirm);
        let boundary = base_haptic_for(UiFeedbackEvent::BoundaryBump);
        let shutter = base_haptic_for(UiFeedbackEvent::ScreenshotShutter);
        assert!(focus.intensity_pct < confirm.intensity_pct);
        assert!(confirm.intensity_pct < boundary.intensity_pct);
        assert!(boundary.intensity_pct < shutter.intensity_pct);
        assert!(focus.duration_ms < confirm.duration_ms);
        assert!(confirm.duration_ms < boundary.duration_ms);
        assert!(boundary.duration_ms < shutter.duration_ms);
    }

    #[test]
    fn rapid_scroll_cooldown_throttles_focus_move_and_slider_tick() {
        let mut router = UiFeedbackRouter::new();
        assert_eq!(router.scroll_cooldown_ms(), DEFAULT_SCROLL_COOLDOWN_MS);

        // First FocusMove at t=100 fires both sound and haptic.
        let first = router.route(UiFeedbackEvent::FocusMove, 100, true, 2, false);
        assert_eq!(first.sound, Some(SoundCueId::FocusTick));
        assert!(first.haptic.is_some());

        // Inside 45 ms cooldown (t=110, t=144): suppressed completely.
        assert_eq!(
            router.route(UiFeedbackEvent::FocusMove, 110, true, 2, false),
            FeedbackOutput::NONE
        );
        assert_eq!(
            router.route(UiFeedbackEvent::FocusMove, 144, true, 2, false),
            FeedbackOutput::NONE
        );
        // SliderTick shares the scroll cooldown window so stick/slider spam cannot interleave.
        assert_eq!(
            router.route(UiFeedbackEvent::SliderTick, 144, true, 2, false),
            FeedbackOutput::NONE
        );

        // Exactly at t = 100 + 45 = 145: allowed again.
        let next = router.route(UiFeedbackEvent::SliderTick, 145, true, 2, false);
        assert_eq!(next.sound, Some(SoundCueId::SliderDetent));
        assert!(next.haptic.is_some());

        // Non-scroll action immediately after scroll (t=150) is NOT blocked by scroll cooldown.
        let confirm = router.route(UiFeedbackEvent::Confirm, 150, true, 2, false);
        assert_eq!(confirm.sound, Some(SoundCueId::ConfirmChime));
        assert!(confirm.haptic.is_some());

        // Next FocusMove is still throttled until t=145+45=190.
        assert_eq!(
            router.route(UiFeedbackEvent::FocusMove, 189, true, 2, false),
            FeedbackOutput::NONE
        );
        let allowed = router.route(UiFeedbackEvent::FocusMove, 190, true, 2, false);
        assert_eq!(allowed.sound, Some(SoundCueId::FocusTick));
        assert!(allowed.haptic.is_some());
    }

    #[test]
    fn non_monotonic_timestamp_does_not_underflow_and_reset_clears_cooldown() {
        let mut router = UiFeedbackRouter::new();
        let first = router.route(UiFeedbackEvent::FocusMove, 500, true, 2, false);
        assert!(!first.is_empty());

        // Backwards timestamp safely saturates elapsed to 0 and throttles instead of panicking.
        assert_eq!(
            router.route(UiFeedbackEvent::FocusMove, 400, true, 2, false),
            FeedbackOutput::NONE
        );

        // After reset(), even an earlier timestamp fires immediately.
        router.reset();
        let after_reset = router.route(UiFeedbackEvent::FocusMove, 400, true, 2, false);
        assert_eq!(after_reset.sound, Some(SoundCueId::FocusTick));
        assert!(after_reset.haptic.is_some());
    }

    #[test]
    fn ui_sounds_disabled_suppresses_ui_audio_but_preserves_haptics() {
        let mut router = UiFeedbackRouter::new();
        for (idx, event) in UiFeedbackEvent::ALL.iter().copied().enumerate() {
            if event == UiFeedbackEvent::ScreenshotShutter {
                continue;
            }
            let out = router.route(event, (idx as u64) * 100, false, 2, false);
            assert_eq!(
                out.sound, None,
                "ui_sounds_enabled=false must suppress sound for {event:?}"
            );
            assert!(
                out.haptic.is_some(),
                "ui_sounds_enabled=false must still allow haptics for {event:?}"
            );
        }
    }

    #[test]
    fn do_not_disturb_suppresses_toast_arrive_audio_only() {
        let mut router = UiFeedbackRouter::new();

        let toast_dnd = router.route(UiFeedbackEvent::ToastArrive, 0, true, 2, true);
        assert_eq!(toast_dnd.sound, None);
        assert!(toast_dnd.haptic.is_some());

        let toast_normal = router.route(UiFeedbackEvent::ToastArrive, 50, true, 2, false);
        assert_eq!(toast_normal.sound, Some(SoundCueId::ToastChime));
        assert!(toast_normal.haptic.is_some());

        // Regular interactive UI events still play audio in DND when ui_sounds_enabled is true.
        let confirm_dnd = router.route(UiFeedbackEvent::Confirm, 60, true, 2, true);
        assert_eq!(confirm_dnd.sound, Some(SoundCueId::ConfirmChime));
        assert!(confirm_dnd.haptic.is_some());
    }

    #[test]
    fn haptic_strength_scaling_across_levels_0_1_2_3_and_clamping() {
        let mut router = UiFeedbackRouter::new();

        for (idx, event) in UiFeedbackEvent::ALL.iter().copied().enumerate() {
            let base_t = (idx as u64) * 1_000;
            let l0 = router.route(event, base_t, true, 0, false).haptic;
            let l1 = router.route(event, base_t + 100, true, 1, false).haptic;
            let l2 = router.route(event, base_t + 200, true, 2, false).haptic;
            let l3 = router.route(event, base_t + 300, true, 3, false).haptic;
            let l_over = router.route(event, base_t + 400, true, 99, false).haptic;

            assert_eq!(l0, None, "level 0 must disable haptics for {event:?}");
            let p1 = l1.expect("level 1 must emit haptic");
            let p2 = l2.expect("level 2 must emit haptic");
            let p3 = l3.expect("level 3 must emit haptic");
            let p_over = l_over.expect("clamped level must emit haptic");

            // Duration stays calibrated per event across all non-zero levels.
            assert_eq!(p1.duration_ms, p2.duration_ms);
            assert_eq!(p2.duration_ms, p3.duration_ms);
            // Intensity scales strictly monotonically with tier 1 < 2 < 3.
            assert!(
                p1.intensity_pct < p2.intensity_pct && p2.intensity_pct < p3.intensity_pct,
                "expected strict scaling for {event:?}, got L1={} L2={} L3={}",
                p1.intensity_pct,
                p2.intensity_pct,
                p3.intensity_pct
            );
            assert_eq!(p3, base_haptic_for(event));
            assert_eq!(p_over, p3);
        }
    }

    #[test]
    fn screenshot_shutter_bypasses_mute_dnd_and_scroll_cooldown() {
        let mut router = UiFeedbackRouter::new();

        // Trigger a scroll tick at t=1000 so scroll cooldown is active.
        let scroll = router.route(UiFeedbackEvent::FocusMove, 1_000, true, 2, false);
        assert_eq!(scroll.sound, Some(SoundCueId::FocusTick));

        // Immediately at t=1001 with ui_sounds_enabled=false and do_not_disturb=true:
        // ScreenshotShutter must still emit its shutter sound and calibrated haptic.
        let shot1 = router.route(UiFeedbackEvent::ScreenshotShutter, 1_001, false, 3, true);
        assert_eq!(shot1.sound, Some(SoundCueId::ScreenshotShutter));
        assert_eq!(shot1.haptic, Some(base_haptic_for(UiFeedbackEvent::ScreenshotShutter)));

        // Rapid consecutive screenshot at t=1005 also bypasses cooldown.
        let shot2 = router.route(UiFeedbackEvent::ScreenshotShutter, 1_005, false, 2, true);
        assert_eq!(shot2.sound, Some(SoundCueId::ScreenshotShutter));
        assert_eq!(
            shot2.haptic,
            scale_haptic(base_haptic_for(UiFeedbackEvent::ScreenshotShutter), 2)
        );

        // Haptics level 0 still disables haptic motor output while keeping shutter audio.
        let shot_no_haptic =
            router.route(UiFeedbackEvent::ScreenshotShutter, 1_010, false, 0, true);
        assert_eq!(shot_no_haptic.sound, Some(SoundCueId::ScreenshotShutter));
        assert_eq!(shot_no_haptic.haptic, None);
    }

    #[test]
    fn identical_non_scroll_burst_is_throttled_while_distinct_events_pass() {
        let mut router = UiFeedbackRouter::new();
        let first = router.route(UiFeedbackEvent::BoundaryBump, 1_000, true, 2, false);
        assert_eq!(first.sound, Some(SoundCueId::BoundaryBump));
        assert!(first.haptic.is_some());

        // Identical BoundaryBump within 30ms burst window is suppressed.
        assert_eq!(
            router.route(UiFeedbackEvent::BoundaryBump, 1_015, true, 2, false),
            FeedbackOutput::NONE
        );
        // Distinct event (Confirm) immediately passes without waiting.
        let confirm = router.route(UiFeedbackEvent::Confirm, 1_020, true, 2, false);
        assert_eq!(confirm.sound, Some(SoundCueId::ConfirmChime));
        assert!(confirm.haptic.is_some());

        // After 30ms burst window, identical event fires again cleanly.
        let second_confirm = router.route(UiFeedbackEvent::Confirm, 1_050, true, 2, false);
        assert_eq!(second_confirm.sound, Some(SoundCueId::ConfirmChime));
    }

    #[test]
    fn action_ack_routes_consistently_with_burst_protection() {
        let mut router = UiFeedbackRouter::new();
        let busy1 = router.route_action_ack(
            super::super::action_feedback::ImmediateAck::busy_guard(),
            2_000,
            true,
            2,
            false,
        );
        assert_eq!(busy1.sound, Some(SoundCueId::BoundaryBump));
        assert!(busy1.haptic.is_some());

        // Rapid duplicate busy_guard within burst window is suppressed.
        assert_eq!(
            router.route_action_ack(
                super::super::action_feedback::ImmediateAck::busy_guard(),
                2_010,
                true,
                2,
                false,
            ),
            FeedbackOutput::NONE
        );

        let ok = router.route_action_ack(
            super::super::action_feedback::ImmediateAck::succeeded(),
            2_015,
            true,
            2,
            false,
        );
        assert_eq!(ok.sound, Some(SoundCueId::ConfirmChime));
        assert!(ok.haptic.is_some());
    }
}
