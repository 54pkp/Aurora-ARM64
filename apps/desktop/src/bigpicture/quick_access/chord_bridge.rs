//! Cross-compositor Quick Access Menu (QAM) gamepad chord bridge, debounce,
//! show/hide overlay lifecycle, and focus-restoration / direct-scanout
//! preservation invariants.
//!
//! Shared across standalone Sway Vulkan (`--odin-sway`), standalone KWin
//! Wayland (`--odin-kwin`), and the in-game `zwlr_layer_shell_v1` overlay
//! (`aurora-game-menu`) without Gamescope or official Steam.

#![allow(dead_code)]

use std::ffi::OsStr;
use std::time::{Duration, Instant};

/// Environment variable that enables the in-game InputPlumber menu controller
/// guard (`--odin-menu-guard`) in dedicated DRM sessions.
pub(crate) const MENU_CONTROLLER_ENV: &str = "AURORA_MENU_CONTROLLER";

/// Environment variable naming the active standalone compositor (`kwin`, `sway`, `sway-vk`).
pub(crate) const COMPOSITOR_ENV: &str = "AURORA_COMPOSITOR";

/// Environment variable set by `--odin-sway` identifying the Sway compositor PID.
pub(crate) const SWAY_PID_ENV: &str = "AURORA_SWAY_PID";

/// Layer-shell namespace used by the disposable in-game QAM/Guide overlay.
pub(crate) const QAM_LAYER_NAMESPACE: &str = "aurora-game-menu";

/// Minimum separation between repeated activations of the same chord trigger
/// (Guide, Guide+A / QuickAccess, or Guide+X / Keyboard) to suppress hardware
/// switch bounce without slowing down intentional cross-trigger transitions.
pub(crate) const CHORD_DEBOUNCE: Duration = Duration::from_millis(180);

/// Maximum time pad capture may remain in the draining state waiting for held
/// chord buttons (`Guide`, `A`, `B`, `QuickAccess`) to release before forcing
/// release back to the game.
pub(crate) const RELEASE_DRAIN_LIMIT: Duration = Duration::from_millis(850);

/// Standalone compositor backend hosting Aurora Game Mode without Gamescope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompositorBackend {
    SwayVulkan,
    SwayGles,
    KwinWayland,
}

impl CompositorBackend {
    pub(crate) fn env_value(self) -> &'static str {
        match self {
            Self::SwayVulkan => "sway-vk",
            Self::SwayGles => "sway",
            Self::KwinWayland => "kwin",
        }
    }

    pub(crate) fn from_env_values(
        compositor: Option<&OsStr>,
        sway_pid: Option<&OsStr>,
    ) -> Option<Self> {
        match compositor.and_then(OsStr::to_str) {
            Some("kwin") => Some(Self::KwinWayland),
            Some("sway-vk") => Some(Self::SwayVulkan),
            Some("sway") => Some(Self::SwayGles),
            _ if sway_pid.is_some_and(|v| !v.is_empty()) => Some(Self::SwayVulkan),
            _ => None,
        }
    }
}

/// Decide whether `AURORA_MENU_CONTROLLER=1` should be exported to the Aurora
/// session.
///
/// - Real `--drm` sessions enable the in-game Guide / Guide+A chord bridge by
///   default unless explicitly opted out via `AURORA_MENU_CONTROLLER=0`.
/// - Headless `--virtual` probes ALWAYS disable and strip it so render-node
///   sandboxes never touch InputPlumber or `/dev/input`.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChordTrigger {
    Guide,
    QuickAccess,
    Keyboard,
}

/// Per-trigger debounce guard that rejects microswitch contact bounce and
/// accidental rapid double-triggers on the same chord while allowing immediate
/// intentional transitions to a different chord (e.g. Guide -> Guide+X or
/// closing Guide and opening QuickAccess).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChordDebouncer {
    last_guide: Option<Instant>,
    last_quick: Option<Instant>,
    last_keyboard: Option<Instant>,
}

impl ChordDebouncer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn slot(&self, trigger: ChordTrigger) -> Option<Instant> {
        match trigger {
            ChordTrigger::Guide => self.last_guide,
            ChordTrigger::QuickAccess => self.last_quick,
            ChordTrigger::Keyboard => self.last_keyboard,
        }
    }

    fn slot_mut(&mut self, trigger: ChordTrigger) -> &mut Option<Instant> {
        match trigger {
            ChordTrigger::Guide => &mut self.last_guide,
            ChordTrigger::QuickAccess => &mut self.last_quick,
            ChordTrigger::Keyboard => &mut self.last_keyboard,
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

/// Lifecycle phase of the disposable `zwlr_layer_shell_v1` in-game overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OverlayPhase {
    /// No layer surface, no EGL context, no repaint timers: zero background
    /// overhead so direct scanout is active whenever a game is fullscreen.
    #[default]
    Closed,
    /// Trigger accepted; layer-shell worker spawned and awaiting configure +
    /// first buffer map.
    Opening,
    /// Layer surface mapped on `Layer::Overlay` with exclusive keyboard focus
    /// and captured gamepad input. Compositor GPU-composites game + QAM.
    Visible,
    /// Dismiss requested; null-buffer unmap + EGL teardown + pad release drain
    /// in flight.
    Closing,
}

/// Active overlay surface role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayKind {
    QuickAccess,
    GuideMenu,
    GameKeyboard,
}

impl From<ChordTrigger> for OverlayKind {
    fn from(trigger: ChordTrigger) -> Self {
        match trigger {
            ChordTrigger::Guide => Self::GuideMenu,
            ChordTrigger::QuickAccess => Self::QuickAccess,
            ChordTrigger::Keyboard => Self::GameKeyboard,
        }
    }
}

/// Current compositor keyboard/gamepad focus owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusOwner {
    Launcher,
    Game(u64),
    Overlay(OverlayKind),
}

/// Observable resource & direct-scanout invariant snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OverheadSnapshot {
    pub layer_surface_mapped: bool,
    pub egl_context_alive: bool,
    pub repaint_timer_active: bool,
    pub pad_captured: bool,
    pub direct_scanout_eligible: bool,
}

/// Event driving [`QamOverlayLifecycle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleEvent {
    /// A fullscreen game window took ownership of the display output.
    GameEnteredFullscreen { game_window: u64 },
    /// The active fullscreen game closed.
    GameExited { game_window: u64 },
    /// Debounced chord trigger (`Guide`, `Guide+A` / `QuickAccess`, `Guide+X`).
    ChordTriggered { trigger: ChordTrigger, now: Instant },
    /// Compositor configured and mapped the `aurora-game-menu` layer surface.
    LayerMapped,
    /// User dismissed the overlay (`B`, `QuickAccess`, outside tap, or `Return to game`).
    DismissRequested,
    /// Layer worker unmapped (`attach(None)` + `commit()`), destroyed EGL, and exited.
    LayerDestroyed,
    /// All held chord buttons released (or drain timer expired); pad returned to game.
    PadReleased,
    /// Stray focus notification targeting the background launcher window.
    StrayLauncherFocus,
    /// Session boundary (suspend/resume, account switch, or compositor error).
    SessionInvalidated,
}

/// Action emitted by [`QamOverlayLifecycle`] to the compositor / layer host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleAction {
    None,
    /// Spawn the on-demand `aurora-game-menu` layer surface and capture pad input.
    OpenLayer { kind: OverlayKind },
    /// Switch the already-visible overlay between QAM and Guide without recreating the layer.
    SwitchOverlay { kind: OverlayKind },
    /// Unmap the layer surface, destroy EGL, and drain/release gamepad capture.
    CloseLayer,
    /// Teardown finished: return focus + unoccluded direct scanout directly to `game_window`.
    RestoreGameFocus { game_window: u64 },
    /// Game exited: restore the deferred Aurora launcher to fullscreen.
    RestoreLauncherFullscreen,
}

/// Authoritative state machine coordinating in-game QAM show/hide transitions,
/// zero-overhead teardown, and focus-restoration invariants across both
/// `--odin-sway` and `--odin-kwin`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QamOverlayLifecycle {
    backend: CompositorBackend,
    phase: OverlayPhase,
    active_overlay: Option<OverlayKind>,
    active_game: Option<u64>,
    launcher_deferred: bool,
    pad_captured: bool,
    pad_draining: bool,
    egl_alive: bool,
    repaint_timer_active: bool,
    debouncer: ChordDebouncer,
}

impl QamOverlayLifecycle {
    pub(crate) fn new(backend: CompositorBackend) -> Self {
        Self {
            backend,
            phase: OverlayPhase::Closed,
            active_overlay: None,
            active_game: None,
            launcher_deferred: false,
            pad_captured: false,
            pad_draining: false,
            egl_alive: false,
            repaint_timer_active: false,
            debouncer: ChordDebouncer::new(),
        }
    }

    pub(crate) fn backend(&self) -> CompositorBackend {
        self.backend
    }

    pub(crate) fn phase(&self) -> OverlayPhase {
        self.phase
    }

    pub(crate) fn active_overlay(&self) -> Option<OverlayKind> {
        self.active_overlay
    }

    pub(crate) fn launcher_deferred(&self) -> bool {
        self.launcher_deferred
    }

    pub(crate) fn focus_owner(&self) -> FocusOwner {
        if let Some(kind) = self.active_overlay
            && matches!(self.phase, OverlayPhase::Opening | OverlayPhase::Visible)
        {
            return FocusOwner::Overlay(kind);
        }
        match self.active_game {
            Some(game_window) => FocusOwner::Game(game_window),
            None => FocusOwner::Launcher,
        }
    }

    /// Snapshot proving zero background overhead when QAM is closed and
    /// immediate direct-scanout eligibility upon dismissal.
    pub(crate) fn overhead(&self) -> OverheadSnapshot {
        let layer_surface_mapped = matches!(self.phase, OverlayPhase::Visible);
        let direct_scanout_eligible = self.active_game.is_some()
            && self.launcher_deferred
            && self.phase == OverlayPhase::Closed
            && !self.egl_alive
            && !self.repaint_timer_active;
        OverheadSnapshot {
            layer_surface_mapped,
            egl_context_alive: self.egl_alive,
            repaint_timer_active: self.repaint_timer_active,
            pad_captured: self.pad_captured,
            direct_scanout_eligible,
        }
    }

    /// True iff no overlay surface, EGL context, repaint timer, or active pad
    /// capture remains running in the background.
    pub(crate) fn has_zero_background_overhead(&self) -> bool {
        self.phase == OverlayPhase::Closed
            && !self.egl_alive
            && !self.repaint_timer_active
            && !self.pad_captured
            && !self.pad_draining
    }

    pub(crate) fn on_event(&mut self, event: LifecycleEvent) -> LifecycleAction {
        match event {
            LifecycleEvent::GameEnteredFullscreen { game_window } => {
                self.active_game = Some(game_window);
                self.launcher_deferred = true;
                LifecycleAction::None
            }
            LifecycleEvent::GameExited { game_window } => {
                if self.active_game != Some(game_window) {
                    return LifecycleAction::None;
                }
                self.active_game = None;
                if self.phase == OverlayPhase::Closed && self.launcher_deferred {
                    self.launcher_deferred = false;
                    return LifecycleAction::RestoreLauncherFullscreen;
                }
                LifecycleAction::None
            }
            LifecycleEvent::ChordTriggered { trigger, now } => {
                let kind = OverlayKind::from(trigger);
                match self.phase {
                    OverlayPhase::Closed => {
                        if self.active_game.is_none() || !self.debouncer.try_accept(trigger, now) {
                            return LifecycleAction::None;
                        }
                        self.phase = OverlayPhase::Opening;
                        self.active_overlay = Some(kind);
                        self.pad_captured = true;
                        self.pad_draining = false;
                        self.egl_alive = true;
                        self.repaint_timer_active = true;
                        LifecycleAction::OpenLayer { kind }
                    }
                    OverlayPhase::Opening => {
                        // Suppress duplicate triggers before the first frame maps
                        // so a switch bounce cannot dismiss QAM before it appears.
                        LifecycleAction::None
                    }
                    OverlayPhase::Visible => {
                        if !self.debouncer.try_accept(trigger, now) {
                            return LifecycleAction::None;
                        }
                        if self.active_overlay == Some(kind) {
                            // Pressing QAM again while QAM is open toggles it closed.
                            self.begin_close()
                        } else {
                            self.active_overlay = Some(kind);
                            LifecycleAction::SwitchOverlay { kind }
                        }
                    }
                    OverlayPhase::Closing => {
                        // Never accept new chord input until teardown finishes.
                        LifecycleAction::None
                    }
                }
            }
            LifecycleEvent::LayerMapped => {
                if self.phase == OverlayPhase::Opening {
                    self.phase = OverlayPhase::Visible;
                }
                LifecycleAction::None
            }
            LifecycleEvent::DismissRequested => {
                if matches!(self.phase, OverlayPhase::Opening | OverlayPhase::Visible) {
                    return self.begin_close();
                }
                LifecycleAction::None
            }
            LifecycleEvent::LayerDestroyed => {
                if self.phase == OverlayPhase::Closed {
                    return LifecycleAction::None;
                }
                self.phase = OverlayPhase::Closed;
                self.active_overlay = None;
                self.egl_alive = false;
                self.repaint_timer_active = false;
                if self.pad_captured {
                    self.pad_draining = true;
                }
                if let Some(game_window) = self.active_game {
                    LifecycleAction::RestoreGameFocus { game_window }
                } else if self.launcher_deferred {
                    self.launcher_deferred = false;
                    LifecycleAction::RestoreLauncherFullscreen
                } else {
                    LifecycleAction::None
                }
            }
            LifecycleEvent::PadReleased => {
                self.pad_captured = false;
                self.pad_draining = false;
                LifecycleAction::None
            }
            LifecycleEvent::StrayLauncherFocus => {
                // While a fullscreen game is active (with or without QAM open),
                // a stray focus event on the background launcher must NEVER
                // un-defer it or trap focus away from the game.
                if self.active_game.is_some() {
                    return LifecycleAction::None;
                }
                if self.phase == OverlayPhase::Closed {
                    self.launcher_deferred = false;
                }
                LifecycleAction::None
            }
            LifecycleEvent::SessionInvalidated => {
                self.debouncer.reset();
                if self.phase != OverlayPhase::Closed {
                    self.phase = OverlayPhase::Closing;
                    self.active_overlay = None;
                    self.repaint_timer_active = false;
                    self.pad_draining = self.pad_captured;
                    return LifecycleAction::CloseLayer;
                }
                LifecycleAction::None
            }
        }
    }

    fn begin_close(&mut self) -> LifecycleAction {
        self.phase = OverlayPhase::Closing;
        self.active_overlay = None;
        self.repaint_timer_active = false;
        self.pad_draining = self.pad_captured;
        LifecycleAction::CloseLayer
    }
}

/// Three-phase direct-scanout counter contract (`full -> menu -> resumed`),
/// matching the verified `149/149 -> 0/105 -> 213/213` hardware measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanoutPhaseCounts {
    pub presented: u64,
    pub zero_copy: u64,
    pub hardware: u64,
}

impl ScanoutPhaseCounts {
    pub(crate) fn is_full_direct_scanout(self) -> bool {
        self.presented > 0 && self.zero_copy == self.presented && self.hardware == self.presented
    }

    pub(crate) fn is_composited_menu(self) -> bool {
        self.presented > 0 && self.zero_copy == 0
    }
}

/// Verify that direct scanout is 100% active before QAM opens, drops to
/// compositing while QAM is visible, and recovers to 100% direct scanout
/// immediately after QAM closes.
pub(crate) fn verify_direct_scanout_recovery_contract(
    full: ScanoutPhaseCounts,
    menu: ScanoutPhaseCounts,
    resumed: ScanoutPhaseCounts,
) -> bool {
    full.is_full_direct_scanout()
        && menu.is_composited_menu()
        && resumed.is_full_direct_scanout()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_controller_env_enables_drm_by_default_and_blocks_virtual() {
        assert_eq!(menu_controller_env(false, None), Some("1"));
        assert_eq!(menu_controller_env(false, Some(OsStr::new("1"))), Some("1"));
        assert_eq!(menu_controller_env(false, Some(OsStr::new("yes"))), Some("1"));
        assert_eq!(menu_controller_env(false, Some(OsStr::new("0"))), None);

        // Virtual probes must never enable InputPlumber regardless of inherited env.
        assert_eq!(menu_controller_env(true, None), None);
        assert_eq!(menu_controller_env(true, Some(OsStr::new("1"))), None);
        assert_eq!(menu_controller_env(true, Some(OsStr::new("0"))), None);
    }

    #[test]
    fn repeat_fullscreen_suppression_covers_both_sway_and_kwin() {
        assert!(should_suppress_repeat_fullscreen(
            Some(OsStr::new("1234")),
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
        assert!(!should_suppress_repeat_fullscreen(
            Some(OsStr::new("")),
            Some(OsStr::new("desktop")),
            true
        ));
    }

    #[test]
    fn chord_debouncer_suppresses_same_trigger_bounce_but_allows_cross_trigger() {
        let mut debouncer = ChordDebouncer::new();
        let t0 = Instant::now();

        assert!(debouncer.try_accept(ChordTrigger::QuickAccess, t0));
        // Switch bounce within CHORD_DEBOUNCE (180ms) is rejected.
        assert!(!debouncer.can_accept(ChordTrigger::QuickAccess, t0 + Duration::from_millis(40)));
        assert!(!debouncer.try_accept(ChordTrigger::QuickAccess, t0 + Duration::from_millis(179)));
        // A different trigger (e.g. switching from QAM to Guide or Guide+X) is not blocked.
        assert!(debouncer.try_accept(ChordTrigger::Guide, t0 + Duration::from_millis(20)));
        assert!(debouncer.try_accept(ChordTrigger::Keyboard, t0 + Duration::from_millis(25)));
        // At or past CHORD_DEBOUNCE, the same trigger is accepted again.
        assert!(debouncer.try_accept(ChordTrigger::QuickAccess, t0 + CHORD_DEBOUNCE));
        // Reset clears all per-trigger windows (e.g. suspend/resume invalidation).
        debouncer.reset();
        assert!(debouncer.try_accept(ChordTrigger::QuickAccess, t0 + CHORD_DEBOUNCE));
    }

    #[test]
    fn qam_show_hide_transitions_preserve_direct_scanout_and_game_focus_on_sway_and_kwin() {
        for backend in [
            CompositorBackend::SwayVulkan,
            CompositorBackend::SwayGles,
            CompositorBackend::KwinWayland,
        ] {
            let mut lc = QamOverlayLifecycle::new(backend);
            let t0 = Instant::now();

            // 1. Game enters fullscreen -> launcher deferred, zero QAM overhead, direct scanout eligible.
            assert_eq!(
                lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 42 }),
                LifecycleAction::None
            );
            assert_eq!(lc.focus_owner(), FocusOwner::Game(42));
            assert!(lc.has_zero_background_overhead());
            assert!(lc.overhead().direct_scanout_eligible);

            // 2. Guide+A / QuickAccess opens QAM on demand.
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger: ChordTrigger::QuickAccess,
                    now: t0,
                }),
                LifecycleAction::OpenLayer {
                    kind: OverlayKind::QuickAccess,
                }
            );
            assert_eq!(lc.phase(), OverlayPhase::Opening);
            assert_eq!(lc.focus_owner(), FocusOwner::Overlay(OverlayKind::QuickAccess));
            assert!(!lc.overhead().direct_scanout_eligible);
            assert!(lc.launcher_deferred());

            // 3. Duplicate bounce before first frame map is suppressed (cannot auto-dismiss).
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger: ChordTrigger::QuickAccess,
                    now: t0 + Duration::from_millis(30),
                }),
                LifecycleAction::None
            );

            // 4. Compositor maps layer surface.
            assert_eq!(lc.on_event(LifecycleEvent::LayerMapped), LifecycleAction::None);
            assert_eq!(lc.phase(), OverlayPhase::Visible);
            assert!(lc.overhead().layer_surface_mapped);
            assert!(!lc.overhead().direct_scanout_eligible);

            // 5. Rapid bounce right after map is debounced.
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger: ChordTrigger::QuickAccess,
                    now: t0 + Duration::from_millis(100),
                }),
                LifecycleAction::None
            );
            assert_eq!(lc.phase(), OverlayPhase::Visible);

            // 6. Stray focus notification on the background launcher must NOT trap focus or un-defer.
            assert_eq!(lc.on_event(LifecycleEvent::StrayLauncherFocus), LifecycleAction::None);
            assert!(lc.launcher_deferred());
            assert_eq!(lc.focus_owner(), FocusOwner::Overlay(OverlayKind::QuickAccess));

            // 7. Intentional QuickAccess press after debounce dismisses QAM cleanly.
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger: ChordTrigger::QuickAccess,
                    now: t0 + Duration::from_millis(250),
                }),
                LifecycleAction::CloseLayer
            );
            assert_eq!(lc.phase(), OverlayPhase::Closing);
            assert!(!lc.overhead().repaint_timer_active);

            // 8. Layer teardown completes -> game focus restored immediately and direct scanout recovers.
            assert_eq!(
                lc.on_event(LifecycleEvent::LayerDestroyed),
                LifecycleAction::RestoreGameFocus { game_window: 42 }
            );
            assert_eq!(lc.phase(), OverlayPhase::Closed);
            assert_eq!(lc.focus_owner(), FocusOwner::Game(42));
            assert!(lc.launcher_deferred());
            assert!(lc.overhead().direct_scanout_eligible);

            // 9. Held chord buttons finish draining -> pad released, zero background overhead.
            assert_eq!(lc.on_event(LifecycleEvent::PadReleased), LifecycleAction::None);
            assert!(lc.has_zero_background_overhead());
            assert!(lc.overhead().direct_scanout_eligible);

            // 10. Post-close microswitch bounce within CHORD_DEBOUNCE cannot re-open QAM.
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger: ChordTrigger::QuickAccess,
                    now: t0 + Duration::from_millis(320),
                }),
                LifecycleAction::None
            );
            assert!(lc.has_zero_background_overhead());
        }
    }

    #[test]
    fn game_exit_while_qam_open_restores_launcher_without_focus_trap() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::KwinWayland);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 77 });
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
        lc.on_event(LifecycleEvent::LayerMapped);

        // Game crashes or exits while QAM is visible.
        assert_eq!(
            lc.on_event(LifecycleEvent::GameExited { game_window: 77 }),
            LifecycleAction::None
        );
        assert_eq!(lc.focus_owner(), FocusOwner::Overlay(OverlayKind::QuickAccess));

        // Dismissing QAM must cleanly restore launcher fullscreen instead of stranding focus.
        assert_eq!(
            lc.on_event(LifecycleEvent::DismissRequested),
            LifecycleAction::CloseLayer
        );
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreLauncherFullscreen
        );
        assert_eq!(lc.focus_owner(), FocusOwner::Launcher);
        assert!(!lc.launcher_deferred());
        lc.on_event(LifecycleEvent::PadReleased);
        assert!(lc.has_zero_background_overhead());
    }

    #[test]
    fn switching_between_guide_and_qam_keeps_game_return_target_intact() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 101 });
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Guide,
                now: t0,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::GuideMenu,
            }
        );
        lc.on_event(LifecycleEvent::LayerMapped);
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + Duration::from_millis(50),
            }),
            LifecycleAction::SwitchOverlay {
                kind: OverlayKind::QuickAccess,
            }
        );
        assert_eq!(lc.active_overlay(), Some(OverlayKind::QuickAccess));
        assert_eq!(
            lc.on_event(LifecycleEvent::DismissRequested),
            LifecycleAction::CloseLayer
        );
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 101 }
        );
        assert!(lc.overhead().direct_scanout_eligible);
    }

    #[test]
    fn direct_scanout_recovery_contract_matches_149_0_213_measurement() {
        let full = ScanoutPhaseCounts {
            presented: 149,
            zero_copy: 149,
            hardware: 149,
        };
        let menu = ScanoutPhaseCounts {
            presented: 105,
            zero_copy: 0,
            hardware: 105,
        };
        let resumed = ScanoutPhaseCounts {
            presented: 213,
            zero_copy: 213,
            hardware: 213,
        };
        assert!(verify_direct_scanout_recovery_contract(full, menu, resumed));

        // Regressed recovery (e.g. lingering overlay or repaint timer keeping compositing active) fails.
        let regressed = ScanoutPhaseCounts {
            presented: 213,
            zero_copy: 180,
            hardware: 213,
        };
        assert!(!verify_direct_scanout_recovery_contract(full, menu, regressed));
    }
}
