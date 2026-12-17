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
    Screenshot,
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
    last_screenshot: Option<Instant>,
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
            ChordTrigger::Screenshot => self.last_screenshot,
        }
    }

    fn slot_mut(&mut self, trigger: ChordTrigger) -> &mut Option<Instant> {
        match trigger {
            ChordTrigger::Guide => &mut self.last_guide,
            ChordTrigger::QuickAccess => &mut self.last_quick,
            ChordTrigger::Keyboard => &mut self.last_keyboard,
            ChordTrigger::Screenshot => &mut self.last_screenshot,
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

impl TryFrom<ChordTrigger> for OverlayKind {
    type Error = ();

    fn try_from(trigger: ChordTrigger) -> Result<Self, Self::Error> {
        match trigger {
            ChordTrigger::Guide => Ok(Self::GuideMenu),
            ChordTrigger::QuickAccess => Ok(Self::QuickAccess),
            ChordTrigger::Keyboard => Ok(Self::GameKeyboard),
            ChordTrigger::Screenshot => Err(()),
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
                if self.active_game != Some(game_window) {
                    // A fresh game gets a clean debounce window and cannot inherit
                    // a stale held-button drain from a previous game.
                    self.debouncer.reset();
                    if self.phase == OverlayPhase::Closed {
                        self.pad_captured = false;
                        self.pad_draining = false;
                    }
                }
                self.active_game = Some(game_window);
                self.launcher_deferred = true;
                LifecycleAction::None
            }
            LifecycleEvent::GameExited { game_window } => {
                if self.active_game != Some(game_window) {
                    return LifecycleAction::None;
                }
                self.active_game = None;
                self.debouncer.reset();
                // Game exit / focus loss clears held-button capture. While an
                // overlay is actively visible it still owns the pad until it is
                // dismissed; once teardown has begun there is no game left to
                // drain stale held inputs back to.
                if !matches!(self.phase, OverlayPhase::Opening | OverlayPhase::Visible) {
                    self.pad_captured = false;
                    self.pad_draining = false;
                }
                if self.phase == OverlayPhase::Closed && self.launcher_deferred {
                    self.launcher_deferred = false;
                    return LifecycleAction::RestoreLauncherFullscreen;
                }
                LifecycleAction::None
            }
            LifecycleEvent::ChordTriggered { trigger, now } => {
                let Ok(kind) = OverlayKind::try_from(trigger) else {
                    // Screenshot (`Guide+RB`) does not open or switch an interactive overlay.
                    let _ = self.debouncer.try_accept(trigger, now);
                    return LifecycleAction::None;
                };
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
                        // Still record the accepted timing so a bounce right after
                        // map cannot slip through against the original open press.
                        let _ = self.debouncer.try_accept(trigger, now);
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
                        // Update the per-trigger window so post-teardown bounce
                        // cannot immediately reopen the overlay.
                        let _ = self.debouncer.try_accept(trigger, now);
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
                self.pad_draining = self.pad_captured;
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
                // Ignore stale release-drain notifications from a previous
                // overlay generation while a new overlay is opening/visible.
                if matches!(self.phase, OverlayPhase::Closing | OverlayPhase::Closed) {
                    self.pad_captured = false;
                    self.pad_draining = false;
                }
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
                    // Focus fell back to the launcher with no game left:
                    // release any stale drain-held capture and debounce state.
                    self.pad_captured = false;
                    self.pad_draining = false;
                    self.debouncer.reset();
                }
                LifecycleAction::None
            }
            LifecycleEvent::SessionInvalidated => {
                self.debouncer.reset();
                match self.phase {
                    OverlayPhase::Closed => {
                        // Session boundary must not leave a pad capture/drain
                        // orphaned in the closed state.
                        self.pad_captured = false;
                        self.pad_draining = false;
                        self.egl_alive = false;
                        self.repaint_timer_active = false;
                        LifecycleAction::None
                    }
                    OverlayPhase::Opening | OverlayPhase::Visible => {
                        self.phase = OverlayPhase::Closing;
                        self.active_overlay = None;
                        self.repaint_timer_active = false;
                        self.pad_draining = self.pad_captured;
                        LifecycleAction::CloseLayer
                    }
                    OverlayPhase::Closing => {
                        // Teardown already in flight; never emit a duplicate CloseLayer.
                        self.active_overlay = None;
                        self.repaint_timer_active = false;
                        self.pad_draining = self.pad_captured;
                        LifecycleAction::None
                    }
                }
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

    #[test]
    fn debounce_boundary_is_inclusive_and_rejected_calls_do_not_extend_window() {
        let mut debouncer = ChordDebouncer::new();
        let t0 = Instant::now();

        assert!(debouncer.can_accept(ChordTrigger::Guide, t0));
        assert!(debouncer.try_accept(ChordTrigger::Guide, t0));
        // Just under the boundary is rejected.
        let just_before = t0 + CHORD_DEBOUNCE - Duration::from_nanos(1);
        assert!(!debouncer.can_accept(ChordTrigger::Guide, just_before));
        // Rejected bounces must not push the deadline forward.
        assert!(!debouncer.try_accept(ChordTrigger::Guide, t0 + Duration::from_millis(170)));
        assert!(!debouncer.try_accept(ChordTrigger::Guide, just_before));
        assert!(debouncer.can_accept(ChordTrigger::Guide, t0 + CHORD_DEBOUNCE));

        // Exactly at CHORD_DEBOUNCE is accepted and starts a fresh window.
        let accepted = t0 + CHORD_DEBOUNCE;
        assert!(debouncer.try_accept(ChordTrigger::Guide, accepted));
        assert!(!debouncer.try_accept(
            ChordTrigger::Guide,
            accepted + CHORD_DEBOUNCE - Duration::from_millis(1)
        ));
        // Out-of-order / stale timestamps are rejected and cannot regress the slot.
        assert!(!debouncer.try_accept(ChordTrigger::Guide, t0));
        assert!(debouncer.try_accept(ChordTrigger::Guide, accepted + CHORD_DEBOUNCE));
    }

    #[test]
    fn game_exit_during_pad_drain_clears_held_state_and_restores_launcher() {
        for backend in [
            CompositorBackend::SwayVulkan,
            CompositorBackend::SwayGles,
            CompositorBackend::KwinWayland,
        ] {
            let mut lc = QamOverlayLifecycle::new(backend);
            let t0 = Instant::now();

            lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 42 });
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
            assert_eq!(
                lc.on_event(LifecycleEvent::DismissRequested),
                LifecycleAction::CloseLayer
            );
            assert_eq!(
                lc.on_event(LifecycleEvent::LayerDestroyed),
                LifecycleAction::RestoreGameFocus { game_window: 42 }
            );
            // Layer is gone, but the pad is still draining held chord buttons.
            assert!(lc.overhead().pad_captured);
            assert!(lc.overhead().direct_scanout_eligible);
            assert!(!lc.has_zero_background_overhead());

            // Game exits mid-drain: no game is left to receive the held buttons.
            assert_eq!(
                lc.on_event(LifecycleEvent::GameExited { game_window: 42 }),
                LifecycleAction::RestoreLauncherFullscreen
            );
            assert_eq!(lc.focus_owner(), FocusOwner::Launcher);
            assert!(!lc.launcher_deferred());
            assert!(!lc.overhead().pad_captured);
            assert!(!lc.overhead().direct_scanout_eligible);
            assert!(lc.has_zero_background_overhead());
        }
    }

    #[test]
    fn game_exit_during_closing_clears_drain_and_never_restores_departed_game() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 9 });
        lc.on_event(LifecycleEvent::ChordTriggered {
            trigger: ChordTrigger::Guide,
            now: t0,
        });
        lc.on_event(LifecycleEvent::LayerMapped);
        assert_eq!(
            lc.on_event(LifecycleEvent::DismissRequested),
            LifecycleAction::CloseLayer
        );
        assert_eq!(lc.phase(), OverlayPhase::Closing);

        // Game exits while the layer surface is still being unmapped.
        assert_eq!(
            lc.on_event(LifecycleEvent::GameExited { game_window: 9 }),
            LifecycleAction::None
        );
        assert_eq!(lc.focus_owner(), FocusOwner::Launcher);
        assert!(!lc.overhead().pad_captured);

        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreLauncherFullscreen
        );
        assert!(!lc.launcher_deferred());
        // No PadReleased needed: held state was cleared when the game exited.
        assert!(lc.has_zero_background_overhead());
        assert_eq!(lc.focus_owner(), FocusOwner::Launcher);
    }

    #[test]
    fn session_invalidation_clears_closed_drain_and_preserves_direct_scanout() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::KwinWayland);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 11 });
        lc.on_event(LifecycleEvent::ChordTriggered {
            trigger: ChordTrigger::QuickAccess,
            now: t0,
        });
        lc.on_event(LifecycleEvent::LayerMapped);
        lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 11 }
        );
        assert!(lc.overhead().pad_captured);
        assert!(!lc.has_zero_background_overhead());

        assert_eq!(
            lc.on_event(LifecycleEvent::SessionInvalidated),
            LifecycleAction::None
        );
        assert!(lc.has_zero_background_overhead());
        assert!(!lc.overhead().pad_captured);
        assert!(lc.overhead().direct_scanout_eligible);
        assert_eq!(lc.focus_owner(), FocusOwner::Game(11));
        assert!(lc.launcher_deferred());

        // Session invalidation reset the debouncer: the next game chord is
        // accepted immediately even though it is within CHORD_DEBOUNCE of t0.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + Duration::from_millis(1),
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
    }

    #[test]
    fn session_invalidation_emits_single_close_and_teardown_still_finishes() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 5 });
        lc.on_event(LifecycleEvent::ChordTriggered {
            trigger: ChordTrigger::Guide,
            now: t0,
        });
        lc.on_event(LifecycleEvent::LayerMapped);

        assert_eq!(
            lc.on_event(LifecycleEvent::SessionInvalidated),
            LifecycleAction::CloseLayer
        );
        assert_eq!(lc.phase(), OverlayPhase::Closing);
        assert_eq!(lc.active_overlay(), None);
        assert!(!lc.overhead().repaint_timer_active);
        assert!(lc.overhead().pad_captured);

        // Repeated invalidation during teardown must not emit a second CloseLayer.
        assert_eq!(
            lc.on_event(LifecycleEvent::SessionInvalidated),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Closing);
        // Late mapped/chord notifications cannot resurrect the closing overlay.
        assert_eq!(lc.on_event(LifecycleEvent::LayerMapped), LifecycleAction::None);
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Guide,
                now: t0 + CHORD_DEBOUNCE,
            }),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Closing);

        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 5 }
        );
        assert!(!lc.has_zero_background_overhead());
        assert_eq!(lc.on_event(LifecycleEvent::PadReleased), LifecycleAction::None);
        assert!(lc.has_zero_background_overhead());
        assert!(lc.overhead().direct_scanout_eligible);
        // Duplicate destroy is a no-op and must not re-emit focus restoration.
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::None
        );
    }

    #[test]
    fn stale_pad_released_cannot_uncapture_active_or_reopened_overlay() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 42 });
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
        // A late PadReleased from a previous generation must not strip capture
        // while the new overlay is opening or visible.
        assert_eq!(lc.on_event(LifecycleEvent::PadReleased), LifecycleAction::None);
        assert!(lc.overhead().pad_captured);
        lc.on_event(LifecycleEvent::LayerMapped);
        assert_eq!(lc.on_event(LifecycleEvent::PadReleased), LifecycleAction::None);
        assert!(lc.overhead().pad_captured);
        assert!(lc.overhead().layer_surface_mapped);

        lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 42 }
        );
        assert!(lc.overhead().pad_captured);

        // Rapid reopen while the previous drain is still pending reuses capture.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + CHORD_DEBOUNCE,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
        assert!(lc.overhead().pad_captured);
        assert_eq!(lc.on_event(LifecycleEvent::PadReleased), LifecycleAction::None);
        assert!(lc.overhead().pad_captured);
        lc.on_event(LifecycleEvent::LayerMapped);
        lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 42 }
        );
        lc.on_event(LifecycleEvent::PadReleased);
        assert!(lc.has_zero_background_overhead());
    }

    #[test]
    fn chord_storm_while_opening_or_closing_is_debounced_and_suppressed() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::KwinWayland);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 8 });
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Guide,
                now: t0,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::GuideMenu,
            }
        );
        // Fast duplicate/cross chatter before map never queues close/switch.
        for (ms, trigger) in [
            (10, ChordTrigger::Guide),
            (20, ChordTrigger::QuickAccess),
            (40, ChordTrigger::Keyboard),
        ] {
            assert_eq!(
                lc.on_event(LifecycleEvent::ChordTriggered {
                    trigger,
                    now: t0 + Duration::from_millis(ms),
                }),
                LifecycleAction::None
            );
            assert_eq!(lc.phase(), OverlayPhase::Opening);
        }
        lc.on_event(LifecycleEvent::LayerMapped);

        // The chatter timestamps recorded during Opening still debounce repeats
        // immediately after the first frame maps.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + Duration::from_millis(60),
            }),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Visible);
        // Cross-trigger switch is allowed once that trigger's window expires.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + Duration::from_millis(20) + CHORD_DEBOUNCE,
            }),
            LifecycleAction::SwitchOverlay {
                kind: OverlayKind::QuickAccess,
            }
        );

        assert_eq!(
            lc.on_event(LifecycleEvent::DismissRequested),
            LifecycleAction::CloseLayer
        );
        // A press during Closing is ignored, but refreshes the debounce window
        // so a post-teardown bounce cannot reopen the overlay.
        let closing_press = t0 + Duration::from_millis(20) + CHORD_DEBOUNCE * 2;
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: closing_press,
            }),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Closing);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 8 }
        );
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: closing_press + CHORD_DEBOUNCE - Duration::from_millis(1),
            }),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Closed);
        assert!(lc.overhead().direct_scanout_eligible);
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: closing_press + CHORD_DEBOUNCE,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
    }

    #[test]
    fn game_switch_resets_debounce_and_drops_stale_drain() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::KwinWayland);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 1 });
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
        lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 1 }
        );
        assert!(lc.overhead().pad_captured);

        // A different game takes over without a clean GameExited for the old one.
        assert_eq!(
            lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 2 }),
            LifecycleAction::None
        );
        assert_eq!(lc.focus_owner(), FocusOwner::Game(2));
        assert!(lc.launcher_deferred());
        assert!(lc.has_zero_background_overhead());
        assert!(lc.overhead().direct_scanout_eligible);

        // Stale exit from the old window cannot un-defer or restore focus.
        assert_eq!(
            lc.on_event(LifecycleEvent::GameExited { game_window: 1 }),
            LifecycleAction::None
        );
        // Debounce was reset for the new game: chord within 180ms of t0 opens.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::QuickAccess,
                now: t0 + Duration::from_millis(10),
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::QuickAccess,
            }
        );
        lc.on_event(LifecycleEvent::LayerMapped);
        lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 2 }
        );
        lc.on_event(LifecycleEvent::PadReleased);
        assert!(lc.has_zero_background_overhead());
    }

    #[test]
    fn stray_focus_preserves_game_capture_but_clears_closed_launcher_drain() {
        // Active game + closed overlay draining pad: stray focus must be ignored.
        let mut game_lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();
        game_lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 3 });
        game_lc.on_event(LifecycleEvent::ChordTriggered {
            trigger: ChordTrigger::Guide,
            now: t0,
        });
        game_lc.on_event(LifecycleEvent::LayerMapped);
        game_lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            game_lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 3 }
        );
        assert_eq!(
            game_lc.on_event(LifecycleEvent::StrayLauncherFocus),
            LifecycleAction::None
        );
        assert!(game_lc.launcher_deferred());
        assert_eq!(game_lc.focus_owner(), FocusOwner::Game(3));
        assert!(game_lc.overhead().pad_captured);
        assert!(game_lc.overhead().direct_scanout_eligible);
        assert_eq!(
            game_lc.on_event(LifecycleEvent::GameExited { game_window: 3 }),
            LifecycleAction::RestoreLauncherFullscreen
        );
        assert!(game_lc.has_zero_background_overhead());

        // Game exited while overlay visible: overlay keeps pad until dismissed,
        // then launcher focus with no game clears the remaining drain.
        let mut launcher_lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        launcher_lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 4 });
        launcher_lc.on_event(LifecycleEvent::ChordTriggered {
            trigger: ChordTrigger::Guide,
            now: t0,
        });
        launcher_lc.on_event(LifecycleEvent::LayerMapped);
        assert_eq!(
            launcher_lc.on_event(LifecycleEvent::GameExited { game_window: 4 }),
            LifecycleAction::None
        );
        assert_eq!(
            launcher_lc.focus_owner(),
            FocusOwner::Overlay(OverlayKind::GuideMenu)
        );
        assert!(launcher_lc.overhead().pad_captured);
        assert!(launcher_lc.launcher_deferred());
        assert_eq!(
            launcher_lc.on_event(LifecycleEvent::StrayLauncherFocus),
            LifecycleAction::None
        );
        assert!(launcher_lc.launcher_deferred());
        launcher_lc.on_event(LifecycleEvent::DismissRequested);
        assert_eq!(
            launcher_lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreLauncherFullscreen
        );
        assert!(!launcher_lc.launcher_deferred());
        assert!(launcher_lc.overhead().pad_captured);
        assert_eq!(
            launcher_lc.on_event(LifecycleEvent::StrayLauncherFocus),
            LifecycleAction::None
        );
        assert!(launcher_lc.has_zero_background_overhead());
        assert!(!launcher_lc.overhead().pad_captured);
    }

    #[test]
    fn scanout_contract_rejects_degenerate_and_partial_scanout_samples() {
        let zero = ScanoutPhaseCounts {
            presented: 0,
            zero_copy: 0,
            hardware: 0,
        };
        assert!(!zero.is_full_direct_scanout());
        assert!(!zero.is_composited_menu());

        let partial_hw = ScanoutPhaseCounts {
            presented: 10,
            zero_copy: 10,
            hardware: 9,
        };
        assert!(!partial_hw.is_full_direct_scanout());

        let composited = ScanoutPhaseCounts {
            presented: 3,
            zero_copy: 0,
            hardware: 3,
        };
        assert!(composited.is_composited_menu());
        assert!(!composited.is_full_direct_scanout());
        assert!(!verify_direct_scanout_recovery_contract(
            partial_hw,
            composited,
            partial_hw
        ));

        assert!(should_suppress_repeat_fullscreen(
            None,
            Some(OsStr::new("kwin")),
            false
        ));
        assert!(should_suppress_repeat_fullscreen(
            Some(OsStr::new("0")),
            None,
            true
        ));
        assert!(!should_suppress_repeat_fullscreen(
            None,
            Some(OsStr::new("sway-vk")),
            true
        ));
    }

    #[test]
    fn guide_x_keyboard_chord_opens_and_switches_to_game_keyboard_not_guide_menu() {
        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        let t0 = Instant::now();

        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 88 });
        // Direct Guide+X opens GameKeyboard directly (never GuideMenu).
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Keyboard,
                now: t0,
            }),
            LifecycleAction::OpenLayer {
                kind: OverlayKind::GameKeyboard,
            }
        );
        assert_eq!(lc.active_overlay(), Some(OverlayKind::GameKeyboard));
        lc.on_event(LifecycleEvent::LayerMapped);
        // Switching from GameKeyboard to GuideMenu and back via Guide+X stays distinct.
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Guide,
                now: t0 + Duration::from_millis(50),
            }),
            LifecycleAction::SwitchOverlay {
                kind: OverlayKind::GuideMenu,
            }
        );
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Keyboard,
                now: t0 + CHORD_DEBOUNCE + Duration::from_millis(10),
            }),
            LifecycleAction::SwitchOverlay {
                kind: OverlayKind::GameKeyboard,
            }
        );
        assert_eq!(lc.active_overlay(), Some(OverlayKind::GameKeyboard));
        assert_eq!(lc.on_event(LifecycleEvent::DismissRequested), LifecycleAction::CloseLayer);
        assert_eq!(
            lc.on_event(LifecycleEvent::LayerDestroyed),
            LifecycleAction::RestoreGameFocus { game_window: 88 }
        );
    }

    #[test]
    fn screenshot_chord_debounces_independently_and_never_opens_interactive_overlay() {
        let mut debouncer = ChordDebouncer::new();
        let t0 = Instant::now();

        assert!(debouncer.try_accept(ChordTrigger::Screenshot, t0));
        assert!(!debouncer.can_accept(ChordTrigger::Screenshot, t0 + Duration::from_millis(50)));
        assert!(!debouncer.try_accept(ChordTrigger::Screenshot, t0 + Duration::from_millis(179)));
        // Other chord triggers remain unaffected by Screenshot debounce.
        assert!(debouncer.try_accept(ChordTrigger::Guide, t0 + Duration::from_millis(20)));
        assert!(debouncer.try_accept(ChordTrigger::QuickAccess, t0 + Duration::from_millis(25)));
        assert!(debouncer.try_accept(ChordTrigger::Screenshot, t0 + CHORD_DEBOUNCE));

        let mut lc = QamOverlayLifecycle::new(CompositorBackend::SwayVulkan);
        lc.on_event(LifecycleEvent::GameEnteredFullscreen { game_window: 55 });
        assert_eq!(
            lc.on_event(LifecycleEvent::ChordTriggered {
                trigger: ChordTrigger::Screenshot,
                now: t0,
            }),
            LifecycleAction::None
        );
        assert_eq!(lc.phase(), OverlayPhase::Closed);
        assert_eq!(lc.active_overlay(), None);
        assert!(lc.has_zero_background_overhead());
        assert!(lc.overhead().direct_scanout_eligible);
    }
}
