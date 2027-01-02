//! Cross-compositor Quick Access Menu (QAM) gamepad chord bridge, debounce,
//! and compositor environment contract.
//!
//! Shared across standalone Sway Vulkan (`--odin-sway`), standalone KWin
//! Wayland (`--odin-kwin`), and the in-game `zwlr_layer_shell_v1` overlay
//! (`aurora-game-menu`) without Gamescope or official Steam.

use std::ffi::OsStr;
/// Maximum separation for two button reports to count as one physical shortcut.
pub(crate) const GUIDE_CHORD_WINDOW: std::time::Duration = std::time::Duration::from_millis(120);
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::time::{Duration, Instant};

/// Maximum accepted latency of the verified InterceptMode=3 round trip.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const CAPTURE_ACK_LIMIT: Duration = Duration::from_secs(1);

/// Environment variable that enables the in-game InputPlumber menu controller
/// guard (`--odin-menu-guard`) in dedicated DRM sessions.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MENU_CONTROLLER_ENV: &str = "AURORA_MENU_CONTROLLER";

/// Environment variable naming the active standalone compositor (`kwin`, `sway`, `sway-vk`).
pub(crate) const COMPOSITOR_ENV: &str = "AURORA_COMPOSITOR";

/// Environment variable set by `--odin-sway` identifying the Sway compositor PID.
pub(crate) const SWAY_PID_ENV: &str = "AURORA_SWAY_PID";

/// Minimum separation between repeated activations of the same chord trigger
/// (Guide, Guide+A / QuickAccess, or Guide+X / Keyboard) to suppress hardware
/// switch bounce without slowing down intentional cross-trigger transitions.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const CHORD_DEBOUNCE: Duration = Duration::from_millis(180);

/// Maximum time pad capture may remain in the draining state waiting for held
/// chord buttons (`Guide`, `A`, `B`, `QuickAccess`) to release before forcing
/// release back to the game.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const RELEASE_DRAIN_LIMIT: Duration = Duration::from_millis(850);

/// Decide whether `AURORA_MENU_CONTROLLER=1` should be exported to the Aurora
/// session.
///
/// - Real `--drm` sessions enable the in-game Guide / Guide+A chord bridge by
///   default unless explicitly opted out via `AURORA_MENU_CONTROLLER=0`.
/// - Headless `--virtual` probes ALWAYS disable and strip it so render-node
///   sandboxes never touch InputPlumber or `/dev/input`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn menu_controller_env(headless: bool, override_val: Option<&OsStr>) -> Option<&'static str> {
    if headless {
        return None;
    }
    (override_val != Some(OsStr::new("0"))).then_some("1")
}

/// Decide whether the background Big Picture root viewport must suppress a
/// repeat `Fullscreen(true)` request in a dedicated Odin session.
///
/// Both standalone Sway (`AURORA_SWAY_PID`) and standalone KWin
/// (`AURORA_COMPOSITOR=kwin`) defer the launcher behind fullscreen games; a
/// second fullscreen request from the launcher would steal fullscreen back
/// from the game and break direct scanout.
pub(crate) fn should_suppress_repeat_fullscreen(
    sway_pid: Option<&OsStr>,
    compositor: Option<&OsStr>,
    viewport_focused: bool,
) -> bool {
    sway_pid.is_some_and(|v| !v.is_empty())
        || compositor == Some(OsStr::new("kwin"))
        || !viewport_focused
}

/// Logical in-game chord trigger emitted by the controller bridge.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChordTrigger {
    Guide,
    QuickAccess,
    Keyboard,
    Screenshot,
    SaveClip,
}

/// A native Guide capture may produce one replay chord, and only for the
/// publication already visible when TAKING arrived. None is a real observation:
/// enabling recording while a button is down must not arm that old gesture.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(crate) struct ReplayGuardHold(Option<u64>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ReplayGuardHold {
    pub(crate) fn taking(&mut self, publication: Option<u64>) {
        self.0 = publication;
    }

    pub(crate) fn take(&mut self, capture_live: bool) -> Option<u64> {
        self.0.take().filter(|_| capture_live)
    }
}

/// A retiring drawer and a logged Guide press belong to the same InputPlumber
/// stream as its held chords. A new owner must inherit none of these clocks.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn interrupt_session(retiring: &mut bool, guide_down: &mut bool, invalidate: impl FnOnce()) {
    invalidate();
    *retiring = false;
    *guide_down = false;
}

/// Per-trigger debounce guard that rejects microswitch contact bounce and
/// accidental rapid double-triggers on the same chord while allowing immediate
/// intentional transitions to a different chord (e.g. Guide -> Guide+X or
/// closing Guide and opening QuickAccess).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChordDebouncer {
    last_guide: Option<Instant>,
    last_quick: Option<Instant>,
    last_keyboard: Option<Instant>,
    last_screenshot: Option<Instant>,
    last_save_clip: Option<Instant>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ChordDebouncer {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn slot(&self, trigger: ChordTrigger) -> Option<Instant> {
        match trigger {
            ChordTrigger::Guide => self.last_guide,
            ChordTrigger::QuickAccess => self.last_quick,
            ChordTrigger::Keyboard => self.last_keyboard,
            ChordTrigger::Screenshot => self.last_screenshot,
            ChordTrigger::SaveClip => self.last_save_clip,
        }
    }

    fn slot_mut(&mut self, trigger: ChordTrigger) -> &mut Option<Instant> {
        match trigger {
            ChordTrigger::Guide => &mut self.last_guide,
            ChordTrigger::QuickAccess => &mut self.last_quick,
            ChordTrigger::Keyboard => &mut self.last_keyboard,
            ChordTrigger::Screenshot => &mut self.last_screenshot,
            ChordTrigger::SaveClip => &mut self.last_save_clip,
        }
    }

    /// Check whether `trigger` is outside its debounce window without recording
    /// a new activation.
    pub(crate) fn can_accept(&self, trigger: ChordTrigger, now: Instant) -> bool {
        self.slot(trigger)
            .is_none_or(|prev| now.saturating_duration_since(prev) >= CHORD_DEBOUNCE)
    }

    /// Attempt to accept `trigger` at `now`. Returns `true` and updates the
    /// timestamp when accepted; returns `false` if suppressed as bounce.
    pub(crate) fn try_accept(&mut self, trigger: ChordTrigger, now: Instant) -> bool {
        if !self.can_accept(trigger, now) {
            return false;
        }
        *self.slot_mut(trigger) = Some(now);
        true
    }
}

// On Windows the Odin runtime is not compiled. Exercise its actual pure input
// gate here without D-Bus or a second implementation of the state machine.
#[cfg(all(test, target_os = "windows"))]
#[path = "../odin/gate.rs"]
mod windows_input_gate;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn w53_interrupted_qam_drain_does_not_donate_an_old_release_to_the_next_visit() {
        use super::windows_input_gate::{Gate, Key, Step};

        for old_guide_up_first in [false, true] {
            for long_reopen in [false, true] {
                let mut gate = Gate::default();
                let start = Instant::now();
                let t = |ms| start + Duration::from_millis(ms);

                // A late South belongs to the short Guide tap and opens QAM,
                // not the plain menu; a dedicated shortcut echo must not
                // queue another activation before the first frame maps.
                assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(0), None), Step::Acquire);
                assert_eq!(gate.captured_chord(t(1)), Step::Ignore);
                assert_eq!(gate.profile_event("ui_guide", 0., t(20)), Step::Ignore);
                assert_eq!(gate.profile_event("ui_accept", 1., t(24)), Step::Key(Key::Quick));
                assert_eq!(gate.target_south_shadow(true, t(25)), Step::Ignore);
                assert_eq!(gate.profile_event("ui_quick", 1., t(26)), Step::Ignore);
                assert_eq!(gate.profile_event("ui_quick", 0., t(27)), Step::Ignore);
                gate.mapped();
                gate.ack();
                assert_eq!(gate.profile_event("ui_guide", 1., t(50)), Step::Ignore);
                assert_eq!(gate.closed(t(60)), Step::Ignore);
                assert!(gate.draining());

                // The real bridge invalidates the gate when the owner changes.
                // Neither the original tap timer nor the already pending drain
                // can act on the next owner, even if their old ups arrive late.
                let (mut retiring, mut guide_down) = (true, true);
                interrupt_session(&mut retiring, &mut guide_down, || gate.invalidate());
                assert!(!retiring && !guide_down && !gate.is_captured());
                assert_eq!(gate.deadline(), None);
                assert_eq!(gate.due(t(20) + GUIDE_CHORD_WINDOW), Step::Ignore);
                // The new stream starts before the old drain deadline. It
                // must not borrow the previous owner's still-high South level.
                assert_eq!(gate.profile_event_with_target_chords(
                    "ui_guide", 1., t(150), Some((false, true, false)),
                ), Step::Ignore);
                let releases = if old_guide_up_first {
                    ["ui_guide", "ui_accept"]
                } else {
                    ["ui_accept", "ui_guide"]
                };
                for (i, key) in releases.into_iter().enumerate() {
                    assert_eq!(gate.profile_event(key, 0., t(160 + i as u64)), Step::Ignore);
                }
                assert_eq!(gate.profile_event("ui_quick", 0., t(165)), Step::Ignore);

                assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(200), Some((false, true, false))), Step::Acquire);
                assert_eq!(gate.captured_chord(t(201)), Step::Ignore);
                // The old virtual-target level was still high through capture.
                // Its eventual release cannot supply a new South action.
                assert_eq!(gate.target_south_shadow(false, t(202)), Step::Ignore);
                let (opened, key) = if long_reopen {
                    assert_eq!(gate.profile_event("ui_guide", 0., t(630)), Step::Key(Key::Guide));
                    (t(630), Key::Guide)
                } else {
                    assert_eq!(gate.profile_event("ui_guide", 0., t(220)), Step::Ignore);
                    assert_eq!(gate.profile_event("ui_accept", 1., t(224)), Step::Key(Key::Quick));
                    (t(224), Key::Quick)
                };
                gate.mapped();
                gate.ack();
                assert_eq!(gate.profile_event("ui_guide", 0., opened), Step::Ignore);
                assert_eq!(gate.profile_event("ui_quick", 0., opened), Step::Ignore);
                assert_eq!(gate.due(t(60) + RELEASE_DRAIN_LIMIT), Step::Ignore);
                assert_eq!(gate.closed(t(920)), if key == Key::Quick { Step::Ignore } else { Step::Release });
                assert_eq!(gate.profile_event("ui_accept", 0., t(921)), if key == Key::Quick { Step::Release } else { Step::Ignore });
                assert_eq!(gate.profile_event("ui_accept", 0., t(922)), Step::Ignore);
                assert!(!gate.is_captured());
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn m54m_cancel_before_capture_ack_retires_shadow_and_both_release_orders() {
        use super::windows_input_gate::{Gate, Key, Step};
        for guide_up_first in [false, true] {
            let mut gate = Gate::default();
            let start = Instant::now();
            let t = |ms| start + Duration::from_millis(ms);
            assert_eq!(gate.profile_event_with_target_chords("ui_guide",1.,t(0),None),Step::Acquire);
            assert_eq!(gate.target_south_shadow(true,t(1)),Step::Ignore);
            // Back before the grab acknowledgement cancels the pending chord.
            assert_eq!(gate.profile_event("ui_back",1.,t(2)),Step::Ignore);
            assert!(gate.draining());
            assert_eq!(gate.captured_chord(t(3)),Step::Ignore);
            gate.mapped();
            gate.ack();
            assert_eq!(gate.profile_event("ui_guide",1.,t(4)),Step::Ignore);
            let order = if guide_up_first { ["ui_guide","ui_back"] } else { ["ui_back","ui_guide"] };
            assert_eq!(gate.profile_event(order[0],0.,t(5)),Step::Ignore);
            assert_eq!(gate.profile_event(order[1],0.,t(6)),Step::Release);
            assert_eq!(gate.target_south_shadow(false,t(7)),Step::Ignore);
            assert_eq!(gate.deadline(),None);
            assert_eq!(gate.due(t(2)+RELEASE_DRAIN_LIMIT),Step::Ignore);
            assert!(!gate.is_captured());
            // A genuine dedicated QAM press after cancel is still eligible.
            assert_eq!(gate.profile_event("ui_quick",1.,t(900)),Step::Acquire);
            assert_eq!(gate.captured_chord(t(901)),Step::Ignore);
            assert_eq!(gate.profile_event("ui_quick",0.,t(905)),Step::Key(Key::Quick));
            gate.mapped();
            gate.ack();
            assert_eq!(gate.profile_event("ui_quick",0.,t(906)),Step::Ignore);
            assert_eq!(gate.closed(t(907)),Step::Release);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn m54m_new_foreground_does_not_consume_old_quick_release_or_held_repeat() {
        use super::windows_input_gate::{Gate, Key, Step};
        let mut gate = Gate::default();
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let (mut retiring,mut guide_logged_down) = (true,true);
        assert_eq!(gate.profile_event("ui_quick",1.,t(0)),Step::Acquire);
        assert_eq!(gate.captured_chord(t(1)),Step::Ignore);
        interrupt_session(&mut retiring,&mut guide_logged_down,|| gate.invalidate());
        assert!(!retiring && !guide_logged_down && !gate.is_captured());
        assert_eq!(gate.deadline(),None);
        // A late mapped/ACK from the old owner cannot recreate that capture.
        gate.mapped(); gate.ack();
        assert_eq!(gate.due(t(4_000)),Step::Ignore);
        assert_eq!(gate.acquire(t(4_010)),Step::Acquire);
        gate.mapped(); gate.ack();
        // Repeat from the still-held old key is not a fresh contact, even
        // long after its time-only debounce could otherwise have elapsed.
        assert_eq!(gate.profile_event("ui_quick",1.,t(4_500)),Step::Ignore);
        assert_eq!(gate.profile_event("ui_quick",0.,t(4_501)),Step::Ignore);
        assert_eq!(gate.profile_event("ui_quick",0.,t(4_502)),Step::Ignore);
        assert_eq!(gate.profile_event("ui_quick",1.,t(4_503)),Step::Ignore);
        assert_eq!(gate.profile_event("ui_quick",1.,t(4_900)),Step::Ignore);
        assert_eq!(gate.profile_event("ui_quick",0.,t(4_901)),Step::Key(Key::Quick));
        gate.ack();
        assert_eq!(gate.profile_event("ui_quick",0.,t(4_902)),Step::Ignore);
        assert_eq!(gate.closed(t(4_903)),Step::Release);
        assert!(!gate.is_captured());
    }



    #[cfg(target_os = "windows")]
    #[test]
    fn m54q_back_after_guide_release_cancels_only_unsent_unmapped_tap() {
        use super::windows_input_gate::{Gate, Key, Step};
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);

        // Replay the original RED 60/61: Guide up has armed the 120ms
        // transport window, but there is no visible or emitted drawer.
        let mut gate = Gate::default();
        assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(0), None), Step::Acquire);
        assert_eq!(gate.captured_chord(t(1)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_guide", 0., t(20)), Step::Ignore);
        assert_eq!(gate.deadline(), Some(t(140)));
        assert_eq!(gate.profile_event("ui_back", 1., t(24)), Step::Ignore);
        let released = gate.profile_event("ui_back", 0., t(25));
        assert_eq!(gate.due(t(140)), Step::Ignore, "cancelled Guide must not open at its old deadline");
        assert_eq!(released, Step::Release);
        assert_eq!(gate.deadline(), None);
        assert!(!gate.is_captured());
        assert_eq!(gate.due(t(24) + RELEASE_DRAIN_LIMIT), Step::Ignore);

        // The same cancel before capture ACK must retire pending capture and
        // drain every edge, even if Back stays down across the old deadline.
        let mut gate = Gate::default();
        assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(0), None), Step::Acquire);
        assert_eq!(gate.profile_event("ui_guide", 0., t(20)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 1., t(24)), Step::Ignore);
        assert!(gate.draining());
        assert_eq!(gate.captured_chord(t(25)), Step::Ignore);
        gate.mapped();
        gate.ack();
        assert_eq!(gate.profile_event("ui_back", 1., t(26)), Step::Ignore);
        assert_eq!(gate.due(t(140)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 0., t(150)), Step::Release);
        assert_eq!(gate.profile_event("ui_back", 0., t(151)), Step::Ignore);
        assert_eq!(gate.deadline(), None);
        assert_eq!(gate.due(t(24) + RELEASE_DRAIN_LIMIT), Step::Ignore);
        assert!(!gate.is_captured());

        // A fresh Guide tap is still allowed, and after its open is
        // emitted the not-yet-mapped drawer must not be treated as pending.
        assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(1_000), None), Step::Acquire);
        assert_eq!(gate.captured_chord(t(1_001)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_guide", 0., t(1_020)), Step::Ignore);
        assert_eq!(gate.due(t(1_140)), Step::Key(Key::Guide));
        assert_eq!(gate.profile_event("ui_back", 1., t(1_141)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 0., t(1_142)), Step::Ignore);
        assert!(gate.is_captured() && !gate.draining());
        gate.mapped();
        gate.ack();

        // A visible drawer admits Back normally; it still cancels its
        // own pending Guide, and the existing 80ms Back bounce guard holds.
        assert_eq!(gate.profile_event("ui_guide", 1., t(1_350)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_guide", 0., t(1_370)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 1., t(1_374)), Step::Key(Key::East));
        gate.ack();
        assert_eq!(gate.profile_event("ui_back", 0., t(1_375)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 1., t(1_376)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 0., t(1_377)), Step::Ignore);
        assert_eq!(gate.due(t(1_490)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 1., t(1_491)), Step::Key(Key::East));
        assert_eq!(gate.closed(t(1_492)), Step::Ignore);
        assert_eq!(gate.profile_event("ui_back", 0., t(1_493)), Step::Release);
        assert_eq!(gate.deadline(), None);

        // Default late face-button chords retain their precedence; the
        // delayed plain Guide must never race or replace them.
        for (action, key) in [("ui_accept", Key::Quick), ("ui_action", Key::Keyboard)] {
            let mut gate = Gate::default();
            assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t(0), None), Step::Acquire);
            assert_eq!(gate.captured_chord(t(1)), Step::Ignore);
            assert_eq!(gate.profile_event("ui_guide", 0., t(20)), Step::Ignore);
            assert_eq!(gate.profile_event(action, 1., t(24)), Step::Key(key));
            assert_eq!(gate.due(t(140)), Step::Ignore);
            gate.mapped();
            gate.ack();
            assert_eq!(gate.closed(t(141)), Step::Ignore);
            assert_eq!(gate.profile_event(action, 0., t(142)), Step::Release);
            assert_eq!(gate.deadline(), None);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn m57e_cancel_pending_media_chord_rejects_old_ack_and_rearms_next_contact() {
        use super::windows_input_gate::{Gate, Key, Step};

        // Unlike keyboard/drawer chords, these two outputs would request a
        // capture from the host. Assert only the real Gate actions, without
        // calling a recorder, screenshot service, or input device.
        for (partner, raw, expected) in [
            ("ui_r1", false, Key::Screenshot),
            ("ui_r1", true, Key::Screenshot),
            ("ui_select", false, Key::SaveClip),
        ] {
            let edge = |g: &mut Gate, down, now| {
                if raw { g.target_tr_shadow(down, now) }
                else { g.profile_event(partner, if down { 1.0 } else { 0.0 }, now) }
            };
            for first_up in [35, 500] {
                for interruption in 0..3 {
                    let start = Instant::now();
                    let t = |ms| start + Duration::from_millis(ms);
                    let mut g = Gate::default();
                    assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t(0), None), Step::Acquire);
                    assert_eq!(edge(&mut g, true, t(5)), Step::Ignore);
                    assert_eq!(edge(&mut g, true, t(10)), Step::Ignore); // repeat before ACK

                    // Keep the profile partner (or the raw shadow level) down
                    // across the handoff after the Guide contact comes up.
                    assert_eq!(g.profile_event("ui_guide", 0.0, t(first_up)), Step::Ignore);
                    let handoff = first_up + 1;
                    match interruption {
                        0 => assert_eq!(g.closed(t(handoff)), if raw { Step::Release } else { Step::Ignore }),
                        1 => {
                            assert_eq!(g.acquire(t(handoff)), Step::Ignore);
                            g.mapped();
                        }
                        _ => {
                            let (mut retiring, mut guide_logged) = (true, true);
                            interrupt_session(&mut retiring, &mut guide_logged, || g.invalidate());
                            assert!(!retiring && !guide_logged);
                        }
                    }
                    assert_eq!(g.captured_chord(t(handoff + 1)), Step::Ignore, "old capture ACK dispatched {expected:?}");
                    assert_eq!(edge(&mut g, true, t(handoff + 2)), Step::Ignore, "old held partner became input");
                    let old_up = edge(&mut g, false, t(handoff + 3));
                    assert_eq!(old_up, if interruption == 0 && !raw { Step::Release } else { Step::Ignore });
                    assert_eq!(edge(&mut g, false, t(handoff + 4)), Step::Ignore);
                    assert_eq!(g.due(t(handoff + 5)), Step::Ignore);
                    if interruption == 1 {
                        assert_eq!(g.closed(t(handoff + 6)), Step::Release);
                    }
                    assert_eq!(g.due(t(1_400)), Step::Ignore);
                    assert!(!g.is_captured());
                    assert_eq!(g.deadline(), None);

                    // This ACK and both contacts belong to a fresh capture.
                    // The old partner must neither fire late nor eat this one.
                    assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t(1_500), None), Step::Acquire);
                    assert_eq!(edge(&mut g, true, t(1_505)), Step::Ignore);
                    assert_eq!(g.captured_chord(t(1_510)), Step::Key(expected));
                    assert_eq!(g.captured_chord(t(1_511)), Step::Ignore);
                    assert_eq!(edge(&mut g, true, t(1_512)), Step::Ignore);
                    assert_eq!(edge(&mut g, false, t(1_513)), Step::Ignore);
                    assert_eq!(g.profile_event("ui_guide", 0.0, t(1_514)), Step::Release);
                    assert!(!g.is_captured());
                    assert_eq!(g.deadline(), None);
                }
            }
        }
    }

    #[test]
    fn interrupt_clears_retirement_and_guide_and_does_not_replay_a_chord() {
        let now = Instant::now();
        let (mut retiring, mut guide) = (true, true);
        let mut d = ChordDebouncer::new();
        assert!(d.try_accept(ChordTrigger::Guide, now));
        assert!(!d.try_accept(ChordTrigger::Guide, now));
        interrupt_session(&mut retiring, &mut guide, || d.reset());
        assert!(!retiring && !guide);
        assert!(d.try_accept(ChordTrigger::Guide, now));
        assert!(!d.try_accept(ChordTrigger::Guide, now));
        assert!(d.try_accept(ChordTrigger::QuickAccess, now));
    }

    #[test]
    fn menu_controller_env_enabled_for_drm_and_stripped_for_virtual() {
        assert_eq!(menu_controller_env(false, None), Some("1"));
        assert_eq!(menu_controller_env(false, Some(OsStr::new("1"))), Some("1"));
        assert_eq!(menu_controller_env(false, Some(OsStr::new("0"))), None);
        assert_eq!(menu_controller_env(true, None), None);
        assert_eq!(menu_controller_env(true, Some(OsStr::new("1"))), None);
    }

    #[test]
    fn repeat_fullscreen_suppressed_under_sway_kwin_or_unfocused() {
        assert!(should_suppress_repeat_fullscreen(
            Some(OsStr::new("4242")),
            None,
            true
        ));
        assert!(should_suppress_repeat_fullscreen(
            None,
            Some(OsStr::new("kwin")),
            true
        ));
        assert!(should_suppress_repeat_fullscreen(None, None, false));
        assert!(!should_suppress_repeat_fullscreen(None, None, true));
    }

    #[test]
    fn w52_replay_publication_goes_to_the_fake_dispatcher_only_once_per_capture() {
        let mut guard = ReplayGuardHold::default();
        let mut emitted = Vec::new();
        let mut dispatch = |trigger, live, guard: &mut ReplayGuardHold| {
            if trigger == ChordTrigger::SaveClip && let Some(publication) = guard.take(live) {
                emitted.push(publication);
            }
        };

        // No capture permission at Guide down; a later successful capture is
        // not a reason to borrow another recording publication.
        guard.taking(None);
        dispatch(ChordTrigger::SaveClip, true, &mut guard);
        guard.taking(Some(7));
        dispatch(ChordTrigger::Guide, true, &mut guard);
        dispatch(ChordTrigger::QuickAccess, true, &mut guard);
        dispatch(ChordTrigger::SaveClip, true, &mut guard);
        dispatch(ChordTrigger::SaveClip, true, &mut guard);

        // A revoked hold spends its queued edge even when rejected; a late
        // repeat cannot become eligible after capture is restored.
        guard.taking(Some(8));
        dispatch(ChordTrigger::SaveClip, false, &mut guard);
        dispatch(ChordTrigger::SaveClip, true, &mut guard);
        guard.taking(Some(9));
        dispatch(ChordTrigger::SaveClip, true, &mut guard);
        assert_eq!(emitted, [7, 9]);
    }

    #[test]
    fn w52_save_clip_drop_out_of_order_echo_without_retiring_new_press() {
        let mut debounce = ChordDebouncer::new();
        let older = Instant::now();
        let accepted = older + Duration::from_millis(40);
        assert!(debounce.try_accept(ChordTrigger::SaveClip, accepted));
        // The native and SDL transports may deliver the old edge after the
        // new edge or echo the same stamp. Neither can rewind the fence.
        assert!(!debounce.try_accept(ChordTrigger::SaveClip, older));
        assert!(!debounce.try_accept(ChordTrigger::SaveClip, accepted));
        assert!(debounce.try_accept(ChordTrigger::QuickAccess, accepted));
        assert!(!debounce.try_accept(
            ChordTrigger::SaveClip,
            accepted + CHORD_DEBOUNCE - Duration::from_millis(1),
        ));
        assert!(debounce.try_accept(ChordTrigger::SaveClip, accepted + CHORD_DEBOUNCE));
    }

    #[test]
    fn chord_debouncer_rejects_same_trigger_bounce_but_allows_cross_trigger() {
        let mut debouncer = ChordDebouncer::new();
        let t0 = Instant::now();

        assert!(debouncer.try_accept(ChordTrigger::Guide, t0));
        assert!(!debouncer.can_accept(ChordTrigger::Guide, t0 + Duration::from_millis(50)));
        assert!(!debouncer.try_accept(ChordTrigger::Guide, t0 + Duration::from_millis(50)));

        // Cross-trigger transition is accepted immediately.
        assert!(debouncer.try_accept(ChordTrigger::QuickAccess, t0 + Duration::from_millis(50)));
        assert!(debouncer.try_accept(ChordTrigger::Keyboard, t0 + Duration::from_millis(60)));
        assert!(debouncer.try_accept(ChordTrigger::Screenshot, t0 + Duration::from_millis(70)));
        assert!(debouncer.try_accept(ChordTrigger::SaveClip, t0 + Duration::from_millis(80)));
        assert!(!debouncer.try_accept(ChordTrigger::SaveClip, t0 + Duration::from_millis(120)));
        assert!(debouncer.try_accept(ChordTrigger::SaveClip, t0 + Duration::from_millis(80) + CHORD_DEBOUNCE));

        // Same trigger is accepted again once CHORD_DEBOUNCE elapses.
        assert!(debouncer.try_accept(ChordTrigger::Guide, t0 + CHORD_DEBOUNCE));

        debouncer.reset();
        assert!(debouncer.try_accept(ChordTrigger::Guide, t0 + CHORD_DEBOUNCE + Duration::from_millis(1)));
    }

    #[test]
    fn w53_qam_replay_cross_source_cover_retires_pending_press_not_original_admission() {
        use crate::bigpicture::system::recording::RecordingScope;
        use crate::bigpicture::{ReplayQueueOwner, ReplayQueueTarget, recording_batch_entry_allowed};

        let game = ReplayQueueTarget {
            scope: RecordingScope {
                account: 11,
                app_id: 22,
                session: 33,
                output: "synthetic".into(),
            },
            launch_epoch: 44,
            login_generation: 55,
            game_instance: 66,
        };
        let t0 = Instant::now();

        // An opener must win even if a valid native edge or a compositor
        // key was queued first. Independently check that the cover fence,
        // not the debounce clock, rejects delayed copies after the return.
        for keyboard_first in [false, true] {
            let mut queue = ReplayQueueOwner::default();
            let mut hold = ReplayGuardHold::default();
            let mut admitted = Vec::new();
            queue.publish(Some(game.clone()));
            let before = queue.guard_publication().unwrap();
            hold.taking(Some(before));
            let first = queue.stamp_guard_hold(hold.take(true).unwrap(), t0).unwrap();
            assert!(recording_batch_entry_allowed(true, false, false));
            assert!(queue.admit(&first, Some(&game), t0));
            admitted.push(first.sequence);
            assert_eq!(hold.take(true), None);

            let same_frame = t0 + CHORD_DEBOUNCE;
            hold.taking(Some(before));
            let (pad, key) = if keyboard_first {
                let key = queue.stamp_registered_key(before, false, same_frame).unwrap();
                let pad = queue.stamp_guard_hold(hold.take(true).unwrap(), same_frame).unwrap();
                (pad, key)
            } else {
                let pad = queue.stamp_guard_hold(hold.take(true).unwrap(), same_frame).unwrap();
                let key = queue.stamp_registered_key(before, false, same_frame).unwrap();
                (pad, key)
            };
            let batch = if keyboard_first { [&key, &pad] } else { [&pad, &key] };
            // Neither debounce nor a prior consumption would reject the
            // first stamp here. Only the batch cover prevents admission.
            assert!(queue.debounce.can_accept(ChordTrigger::SaveClip, same_frame));
            assert!(batch.iter().all(|stamp| stamp.sequence > first.sequence));
            let covered_batch = recording_batch_entry_allowed(true, true, false);
            for stamp in batch {
                if covered_batch && queue.admit(stamp, Some(&game), same_frame) {
                    admitted.push(stamp.sequence);
                }
            }
            assert_eq!(admitted, [first.sequence]);
            assert_eq!(hold.take(true), None);

            queue.publish(None); // synchronous production QAM cover fence
            assert!(queue.stamp_registered_key(before, false, same_frame).is_none());
            queue.publish(Some(game.clone())); // same identity, new publication
            let after = queue.guard_publication().unwrap();
            assert_ne!(before, after);
            let resumed = same_frame + CHORD_DEBOUNCE;
            assert!(recording_batch_entry_allowed(true, false, false));
            for old in [first, pad, key] {
                assert!(!queue.admit(&old, Some(&game), resumed));
            }
            hold.taking(Some(after));
            let fresh = queue.stamp_guard_hold(hold.take(true).unwrap(), resumed).unwrap();
            let echo = queue.stamp_registered_key(after, false, resumed).unwrap();
            assert!(queue.admit(&fresh, Some(&game), resumed));
            admitted.push(fresh.sequence);
            assert!(!queue.admit(&echo, Some(&game), resumed + CHORD_DEBOUNCE));
            assert!(!queue.admit(&fresh, Some(&game), resumed + CHORD_DEBOUNCE));
            assert_eq!(hold.take(true), None);
            assert_eq!(admitted.len(), 2);
        }
    }

    #[test]
    fn w53_qam_late_replay_receipt_requires_new_visit_and_fresh_input() {
        use super::super::{ReplayNavGesture, ReplayNavRowKey};
        use crate::app::{NativeReplayView, ReplayFeedbackKey};

        let original = ReplayFeedbackKey::new(11, 22, 33, 44, 101);
        let live_view = NativeReplayView {
            instance: 5,
            input_epoch: 6,
            owner: 11,
            login: 7,
            launch_epoch: 44,
            app: 22,
            session: 33,
        };
        let old = ReplayNavRowKey {
            receipt: original,
            native: Some(live_view),
            drawer: 8,
            visit: 9,
            page: 10,
            viewport: egui::ViewportId::ROOT,
            rect: [1, 2, 3, 4],
        };
        let mut gesture = ReplayNavGesture::default();
        assert!(!gesture.observe(Some(old), 40));
        assert!(gesture.gate.presented(40, true, true));
        assert!(gesture.observe(Some(old), 41));
        gesture.pointer = Some(old);
        gesture.focused = Some((old, 41));

        assert!(!gesture.observe(None, 42)); // close while the old edge is held
        let reopened = ReplayNavRowKey {
            native: Some(NativeReplayView { input_epoch: 7, ..live_view }),
            drawer: 11,
            visit: 12,
            ..old
        };
        // The exact same receipt arrives after close/reopen. It can still
        // describe the original job, but may not inherit navigation intent.
        assert!(!gesture.observe(Some(reopened), 43));
        assert!(gesture.pointer.is_none() && gesture.focused.is_none());
        assert!(!gesture.gate.presented(43, true, false)); // old release
        assert!(!gesture.observe(Some(reopened), 44));
        assert!(gesture.gate.presented(44, true, true));
        assert!(!gesture.observe(Some(reopened), 44)); // same-frame extra pass
        assert!(gesture.observe(Some(reopened), 45));
        gesture.gate.spend(45);
        assert!(!gesture.observe(Some(reopened), 45)); // consume once
        assert!(!gesture.observe(Some(reopened), 46)); // held repeat not neutral
        assert!(!gesture.gate.presented(46, true, false));

        let different_job = ReplayNavRowKey {
            receipt: ReplayFeedbackKey::new(11, 22, 33, 44, 102),
            ..reopened
        };
        assert!(!gesture.observe(Some(different_job), 47));
        assert!(!gesture.gate.presented(47, true, false));
        assert_ne!(different_job.receipt, original);
    }
}
