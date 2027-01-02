//! Foreground window & InputPlumber focus-switch arbitrator for Big Picture.
//!
//! Maintains an explicit, deterministic foreground layer stack and derives the
//! exact input routing target and InputPlumber intercept mode on every state
//! transition. Guarantees:
//! - While `InGameActive` is topmost: `RunningGame` + `Passthrough0`.
//! - Opening QAM, Steam Menu, Modal, OSK, or InGameOverlay over a game:
//!   `AuroraUi` / `OskCapture` + `InterceptUi2` (zero input leak to the game).
//! - Closing the top overlay unwinds cleanly to the underlying layer.
//! - The active game's `GameExited` / `GameCrashedSigkill` strips stale `InGame*`
//!   layers (and overlays stacked above them), forces `Passthrough0`, and emits
//!   `refocus_launcher_window = true` (W14.03 / G06.03 invariant).
//! - `ToastArrived` NEVER alters the active layer or steals focus (N05.09).
//! - `SystemWakeFromSleep` clears transient modals/OSK and releases any in-game
//!   intercept safely so `InterceptMode=2` can never be trapped across suspend.

/// Ordered foreground layer stack entry.
///
/// `LauncherBase` is always pinned at index 0 of [`FocusArbitratorState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ForegroundLayer {
    LauncherBase,
    LeftSteamMenu,
    RightQam,
    ModalDialog,
    OnScreenKeyboard,
    InGameActive { app_id: u32 },
    InGameOverlay { app_id: u32 },
}

impl ForegroundLayer {
    /// Returns `true` for layers representing an active or overlaid game session.
    pub(crate) const fn is_in_game(self) -> bool {
        matches!(self, Self::InGameActive { .. } | Self::InGameOverlay { .. })
    }

    /// Returns `true` for overlay layers that `CloseTopOverlay` may pop.
    pub(crate) const fn is_overlay(self) -> bool {
        matches!(
            self,
            Self::LeftSteamMenu
                | Self::RightQam
                | Self::ModalDialog
                | Self::OnScreenKeyboard
                | Self::InGameOverlay { .. }
        )
    }

    /// Returns the associated game `app_id` for in-game layers.
    pub(crate) const fn game_app_id(self) -> Option<u32> {
        match self {
            Self::InGameActive { app_id } | Self::InGameOverlay { app_id } => Some(app_id),
            _ => None,
        }
    }

    /// Returns `true` for transient overlays cleared unconditionally on wake.
    pub(crate) const fn is_transient(self) -> bool {
        matches!(self, Self::ModalDialog | Self::OnScreenKeyboard)
    }
}

/// Destination for controller / keyboard input events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InputRoutingTarget {
    AuroraUi,
    RunningGame,
    OskCapture,
}

/// Desired InputPlumber `InterceptMode` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InterceptDesired {
    /// `InterceptMode = 0`: normal passthrough (game or foreground launcher).
    Passthrough0,
    /// `InterceptMode = 2`: capture controller input for Aurora overlay / OSK
    /// so no events leak through to a running game underneath.
    InterceptUi2,
}

impl InterceptDesired {
    /// Numeric value matching InputPlumber's `InterceptMode` D-Bus property.
    pub(crate) const fn as_mode_u32(self) -> u32 {
        match self {
            Self::Passthrough0 => 0,
            Self::InterceptUi2 => 2,
        }
    }
}

/// Deterministic events handled by [`FocusArbitratorState::apply_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FocusEvent {
    OpenLeftMenu,
    OpenRightQam,
    OpenModal,
    OpenOsk,
    OpenInGameOverlay { app_id: u32 },
    /// Close only the named game surface, even when another UI layer covers it.
    CloseInGameOverlay { app_id: u32 },
    /// A native worker retires its own host, not an unrelated foreground modal.
    CloseNativeDrawer(ForegroundLayer),
    CloseTopOverlay,
    GameStarted { app_id: u32 },
    GameExited { app_id: u32 },
    #[cfg(test)]
    GameCrashedSigkill { app_id: u32 },
    SystemWakeFromSleep,
    /// Non-interactive notification toast. MUST NEVER alter active layer or steal focus (N05.09).
    ToastArrived,
}

/// Resulting state and side-effect flags produced by a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FocusTransitionEffect {
    pub active_layer: ForegroundLayer,
    pub routing_target: InputRoutingTarget,
    pub intercept_desired: InterceptDesired,
    pub layer_changed: bool,
    pub routing_changed: bool,
    pub intercept_changed: bool,
    /// Set `true` on `GameExited` / `GameCrashedSigkill` (W14.03 / G06.03 invariant).
    pub refocus_launcher_window: bool,
}

/// Explicit foreground layer stack and focus-switch state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FocusArbitratorState {
    stack: Vec<ForegroundLayer>,
}

impl Default for FocusArbitratorState {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusArbitratorState {
    /// Creates a new arbitrator rooted at [`ForegroundLayer::LauncherBase`].
    pub(crate) fn new() -> Self {
        Self {
            stack: vec![ForegroundLayer::LauncherBase],
        }
    }

    /// Returns the currently active (topmost) foreground layer.
    pub(crate) fn active_layer(&self) -> ForegroundLayer {
        self.stack
            .last()
            .copied()
            .unwrap_or(ForegroundLayer::LauncherBase)
    }

    /// Returns the full bottom-to-top layer stack (`stack[0]` is always `LauncherBase`).
    #[cfg(test)]
    pub(crate) fn layer_stack(&self) -> &[ForegroundLayer] {
        &self.stack
    }

    /// Returns `true` if any `InGameActive` layer is present in the stack.
    pub(crate) fn has_running_game(&self) -> bool {
        self.stack
            .iter()
            .any(|layer| matches!(layer, ForegroundLayer::InGameActive { .. }))
    }

    /// Returns the running game's `app_id`, if an `InGameActive` layer is present.
    pub(crate) fn active_game_app_id(&self) -> Option<u32> {
        self.stack.iter().rev().find_map(|layer| match *layer {
            ForegroundLayer::InGameActive { app_id } => Some(app_id),
            _ => None,
        })
    }

    /// Returns `true` if any overlay layer is currently on top of the base/game layer.
    #[cfg(test)]
    pub(crate) fn is_overlay_open(&self) -> bool {
        self.active_layer().is_overlay()
    }

    /// Returns `true` when Aurora UI or OSK currently owns controller focus and
    /// therefore must maintain a visible non-empty default focus target.
    #[cfg(test)]
    pub(crate) fn requires_default_focus(&self) -> bool {
        matches!(
            self.routing_target(),
            InputRoutingTarget::AuroraUi | InputRoutingTarget::OskCapture
        )
    }

    /// Unwinds all overlay layers down to the topmost `InGameActive` layer (or
    /// `LauncherBase` if no game is running), guaranteeing `InterceptUi2` is
    /// never left trapped after closing a multi-layer drawer/modal stack.
    pub(crate) fn close_all_overlays(&mut self) -> FocusTransitionEffect {
        let prev_layer = self.active_layer();
        let prev_routing = self.routing_target();
        let prev_intercept = self.intercept_desired();

        while self.stack.len() > 1 && self.active_layer().is_overlay() {
            self.stack.pop();
        }
        self.ensure_base();

        let active_layer = self.active_layer();
        let routing_target = self.routing_target();
        let intercept_desired = self.intercept_desired();
        if active_layer != prev_layer || routing_target != prev_routing {
            super::nav_sound::retire_foreground_focus_feedback();
        }

        FocusTransitionEffect {
            active_layer,
            routing_target,
            intercept_desired,
            layer_changed: active_layer != prev_layer,
            routing_changed: routing_target != prev_routing,
            intercept_changed: intercept_desired != prev_intercept,
            refocus_launcher_window: false,
        }
    }

    /// Rebuild just the shared dialog layer from the settled view. An OSK
    /// that actually owns a dialog stays above it; otherwise a higher modal
    /// fences its input. Existing drawer/game layers remain intact.
    pub(crate) fn reconcile_modal_owner(&mut self, visible: bool, osk_owns: bool) {
        let old = self.active_layer();
        self.stack.retain(|layer| *layer != ForegroundLayer::ModalDialog);
        if visible {
            if osk_owns && self.active_layer() == ForegroundLayer::OnScreenKeyboard {
                self.stack.insert(self.stack.len()-1, ForegroundLayer::ModalDialog);
            } else {
                self.stack.push(ForegroundLayer::ModalDialog);
            }
        }
        self.ensure_base();
        if old != self.active_layer() {
            super::nav_sound::retire_foreground_focus_feedback();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if visible && old != self.active_layer() { crate::odin_session::game_focus_transition(false); }
    }

    /// Returns the running game `app_id` if an overlay/QAM/Menu/OSK is currently
    /// stacked above it (for emitting `GameOverlayActivated_t`, k_iCallback = 331).
    pub(crate) fn overlay_active_for_game(&self) -> Option<u32> {
        let app_id = self.active_game_app_id()?;
        self.active_layer().is_overlay().then_some(app_id)
    }

    /// A native game-window restore is safe only if removing the matching
    /// overlay leaves that game itself in front, never a QAM, modal, or OSK.
    pub(crate) fn should_restore_after_game_overlay_close(&self, app_id: u32) -> bool {
        // Restore on the actual overlay -> game edge, not on a replay after
        // that overlay has already retired and the game is already in front.
        app_id != 0 && self.stack.ends_with(&[
            ForegroundLayer::InGameActive { app_id },
            ForegroundLayer::InGameOverlay { app_id },
        ])
    }

    /// Returns the running game `app_id` when the game itself is topmost again
    /// after closing an overlay/QAM/Menu/OSK (Sway `con_id` focus restore target).
    pub(crate) fn active_game_for_focus_restore(&self) -> Option<u32> {
        match self.active_layer() {
            ForegroundLayer::InGameActive { app_id } => Some(app_id),
            _ => None,
        }
    }

    /// Derives the current [`InputRoutingTarget`] from the layer stack.
    pub(crate) fn routing_target(&self) -> InputRoutingTarget {
        match self.active_layer() {
            ForegroundLayer::InGameActive { .. } => InputRoutingTarget::RunningGame,
            ForegroundLayer::OnScreenKeyboard => InputRoutingTarget::OskCapture,
            ForegroundLayer::LauncherBase
            | ForegroundLayer::LeftSteamMenu
            | ForegroundLayer::RightQam
            | ForegroundLayer::ModalDialog
            | ForegroundLayer::InGameOverlay { .. } => InputRoutingTarget::AuroraUi,
        }
    }

    /// Derives the desired InputPlumber intercept mode from the layer stack.
    ///
    /// `InterceptUi2` is engaged whenever an overlay or OSK sits above a running
    /// game (or an `InGameOverlay` is active) so controller events cannot leak
    /// into the game. When no game is running, or when `InGameActive` is topmost,
    /// `Passthrough0` is always used.
    pub(crate) fn intercept_desired(&self) -> InterceptDesired {
        match self.active_layer() {
            ForegroundLayer::LauncherBase | ForegroundLayer::InGameActive { .. } => {
                InterceptDesired::Passthrough0
            }
            ForegroundLayer::InGameOverlay { .. } => InterceptDesired::InterceptUi2,
            ForegroundLayer::LeftSteamMenu
            | ForegroundLayer::RightQam
            | ForegroundLayer::ModalDialog
            | ForegroundLayer::OnScreenKeyboard => {
                if self.has_running_game() {
                    InterceptDesired::InterceptUi2
                } else {
                    InterceptDesired::Passthrough0
                }
            }
        }
    }

    /// Applies a [`FocusEvent`] deterministically and returns the resulting effect.
    pub(crate) fn apply_event(&mut self, ev: FocusEvent) -> FocusTransitionEffect {
        let prev_layer = self.active_layer();
        let prev_routing = self.routing_target();
        let prev_intercept = self.intercept_desired();
        let mut refocus_launcher_window = false;

        // An overlay or wake can claim foreground while a previous game's
        // asynchronous Home repair is settling. Never let it steal that focus.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(ev, FocusEvent::GameStarted { .. } | FocusEvent::OpenLeftMenu
            | FocusEvent::OpenRightQam | FocusEvent::OpenModal | FocusEvent::OpenOsk
            | FocusEvent::SystemWakeFromSleep)
        {
            crate::odin_session::game_focus_transition(false);
        }

        match ev {
            FocusEvent::ToastArrived => {
                // N05.09 invariant: toasts NEVER alter the layer stack, routing, or focus.
            }
            FocusEvent::OpenLeftMenu => {
                self.open_side_drawer(ForegroundLayer::LeftSteamMenu, ForegroundLayer::RightQam);
            }
            FocusEvent::OpenRightQam => {
                self.open_side_drawer(ForegroundLayer::RightQam, ForegroundLayer::LeftSteamMenu);
            }
            FocusEvent::OpenModal => {
                // The actual renderer reconciles one shared modal owner
                // (Launch/Cloud/PIN etc.). Reclaim it above OSK without a
                // second, phantom modal surviving the next close.
                self.promote_single(ForegroundLayer::ModalDialog);
            }
            FocusEvent::OpenOsk => {
                // On a fullscreen game the left drawer is replaced by the
                // keyboard, not parked behind it. A host text request can
                // replace it directly, without a separate CloseTopOverlay.
                if matches!(self.stack.as_slice(), [.., ForegroundLayer::InGameActive { .. }, ForegroundLayer::LeftSteamMenu]) {
                    self.stack.pop();
                }
                self.promote_single(ForegroundLayer::OnScreenKeyboard);
            }
            FocusEvent::OpenInGameOverlay { app_id } => {
                // The host has one game-overlay surface, not one per opening.
                // A late open for another game must not bump this game's OSK
                // or invalidate a pending foreground repair.
                if app_id != 0 && self.active_game_app_id().is_none_or(|owner| owner == app_id) {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    crate::odin_session::game_focus_transition(false);
                    self.stack.retain(|layer| !matches!(layer, ForegroundLayer::InGameOverlay { .. }));
                    self.stack.push(ForegroundLayer::InGameOverlay { app_id });
                }
            }
            FocusEvent::CloseInGameOverlay { app_id } => {
                // Retire this one surface in place. A later OSK or drawer
                // remains foreground and retains its routing and capture.
                if app_id != 0 && self.active_game_app_id() == Some(app_id) {
                    self.stack.retain(|layer| *layer != (ForegroundLayer::InGameOverlay { app_id }));
                }
            }
            FocusEvent::CloseNativeDrawer(owned) => {
                if matches!(owned, ForegroundLayer::LeftSteamMenu | ForegroundLayer::RightQam
                    | ForegroundLayer::OnScreenKeyboard) {
                    self.stack.retain(|&layer| layer != owned);
                }
            }
            FocusEvent::CloseTopOverlay => {
                if self.active_layer().is_overlay() && self.stack.len() > 1 {
                    self.stack.pop();
                }
            }
            FocusEvent::GameStarted { app_id } => {
                // New foreground game starts cleanly on top of LauncherBase with no stale overlays.
                self.stack.clear();
                self.stack.push(ForegroundLayer::LauncherBase);
                self.stack.push(ForegroundLayer::InGameActive { app_id });
            }
            FocusEvent::GameExited { app_id } => {
                refocus_launcher_window = self.finish_game(app_id);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if refocus_launcher_window { crate::odin_session::game_focus_transition(true); }
            }
            #[cfg(test)]
            FocusEvent::GameCrashedSigkill { app_id } => {
                refocus_launcher_window = self.finish_game(app_id);
            }
            FocusEvent::SystemWakeFromSleep => {
                // Always clear transient modals and OSK.
                self.stack.retain(|l| !l.is_transient());
                // If a game is running, also drop in-game overlays above it so
                // InputPlumber intercept can never remain trapped in InterceptUi2.
                if let Some(game_idx) = self
                    .stack
                    .iter()
                    .rposition(|l| matches!(l, ForegroundLayer::InGameActive { .. }))
                {
                    self.stack.truncate(game_idx + 1);
                } else {
                    self.stack
                        .retain(|l| !matches!(l, ForegroundLayer::InGameOverlay { .. }));
                }
                self.ensure_base();
            }
        }

        self.ensure_base();

        let active_layer = self.active_layer();
        let routing_target = self.routing_target();
        let intercept_desired = self.intercept_desired();
        if active_layer != prev_layer || routing_target != prev_routing
            || matches!(ev, FocusEvent::SystemWakeFromSleep) {
            super::nav_sound::retire_foreground_focus_feedback();
        }

        FocusTransitionEffect {
            active_layer,
            routing_target,
            intercept_desired,
            layer_changed: active_layer != prev_layer,
            routing_changed: routing_target != prev_routing,
            intercept_changed: intercept_desired != prev_intercept,
            refocus_launcher_window,
        }
    }

    fn finish_game(&mut self, app_id: u32) -> bool {
        // A delayed stop from the previous game must not release the new
        // game's capture. Repeated stops must not steal focus a second time.
        let owner = self.active_game_app_id()
            .or_else(|| self.stack.iter().rev().find_map(|layer| layer.game_app_id()));
        if owner != Some(app_id) { return false; }
        self.stack.truncate(1);
        true
    }

    fn promote_single(&mut self, desired: ForegroundLayer) {
        self.stack.retain(|&l| l != desired);
        self.stack.push(desired);
    }

    fn open_side_drawer(&mut self, desired: ForegroundLayer, opposite: ForegroundLayer) {
        // The production open_menu/open_quick_access caller destroys the
        // opposite view even when a modal/OSK had covered it. Never restore
        // that nonexistent drawer when the new foreground is closed.
        self.stack.retain(|&l| l != opposite && l != desired);
        self.stack.push(desired);
    }

    fn ensure_base(&mut self) {
        if self.stack.first() != Some(&ForegroundLayer::LauncherBase) {
            self.stack.retain(|&l| l != ForegroundLayer::LauncherBase);
            self.stack.insert(0, ForegroundLayer::LauncherBase);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_is_launcher_base_with_passthrough() {
        let state = FocusArbitratorState::new();
        assert_eq!(state.active_layer(), ForegroundLayer::LauncherBase);
        assert_eq!(state.routing_target(), InputRoutingTarget::AuroraUi);
        assert_eq!(state.intercept_desired(), InterceptDesired::Passthrough0);
        assert_eq!(state.intercept_desired().as_mode_u32(), 0);
        assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase]);
        assert!(!state.has_running_game());
        assert_eq!(state.active_game_app_id(), None);
        assert!(!state.is_overlay_open());
    }

    #[test]
    fn m29l_named_drawer_retirement_preserves_modal_and_allows_reentry() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 17 });
        for (open, owned) in [
            (FocusEvent::OpenRightQam, ForegroundLayer::RightQam),
            (FocusEvent::OpenLeftMenu, ForegroundLayer::LeftSteamMenu),
            (FocusEvent::OpenOsk, ForegroundLayer::OnScreenKeyboard),
        ] {
            state.apply_event(open);
            state.apply_event(FocusEvent::OpenModal);
            for _ in 0..2 {
                let effect = state.apply_event(FocusEvent::CloseNativeDrawer(owned));
                assert_eq!(effect.active_layer, ForegroundLayer::ModalDialog);
                assert!(!effect.routing_changed && !effect.intercept_changed);
                assert!(!state.layer_stack().contains(&owned));
            }
            state.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!(state.active_game_for_focus_restore(), Some(17));
            state.apply_event(open);
            assert_eq!(state.active_layer(), owned);
            state.apply_event(FocusEvent::CloseNativeDrawer(owned));
            assert_eq!(state.routing_target(), InputRoutingTarget::RunningGame);
        }
    }

    #[test]
    fn launcher_overlays_open_and_unwind_without_trapping_intercept() {
        let mut state = FocusArbitratorState::new();

        let eff = state.apply_event(FocusEvent::OpenLeftMenu);
        assert_eq!(eff.active_layer, ForegroundLayer::LeftSteamMenu);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(!eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);

        // Switching from LeftSteamMenu to RightQam replaces the side drawer cleanly.
        let eff = state.apply_event(FocusEvent::OpenRightQam);
        assert_eq!(eff.active_layer, ForegroundLayer::RightQam);
        assert_eq!(
            state.layer_stack(),
            &[ForegroundLayer::LauncherBase, ForegroundLayer::RightQam]
        );
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);

        // Open modal then OSK on top of launcher QAM.
        let eff = state.apply_event(FocusEvent::OpenModal);
        assert_eq!(eff.active_layer, ForegroundLayer::ModalDialog);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);

        let eff = state.apply_event(FocusEvent::OpenOsk);
        assert_eq!(eff.active_layer, ForegroundLayer::OnScreenKeyboard);
        assert_eq!(eff.routing_target, InputRoutingTarget::OskCapture);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.routing_changed);

        // Unwind step by step back to LauncherBase.
        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::ModalDialog);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);

        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::RightQam);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);

        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);

        // Extra CloseTopOverlay at LauncherBase is a safe no-op.
        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert!(!eff.layer_changed);
        assert!(!eff.routing_changed);
        assert!(!eff.intercept_changed);
    }

    #[test]
    fn g10_arbitrator_returns_ingame_active_after_menu_to_keyboard_handoff() {
        // Host replacement does not explicitly pop; the controller handoff
        // does. Either way the retiring left menu must not survive the OSK.
        for explicit_close in [false, true] {
            let mut state = FocusArbitratorState::new();
            let app_id = 70300;
            state.apply_event(FocusEvent::GameStarted { app_id });
            let menu = state.apply_event(FocusEvent::OpenLeftMenu);
            assert_eq!(menu.routing_target, InputRoutingTarget::AuroraUi);
            assert_eq!(menu.intercept_desired, InterceptDesired::InterceptUi2);
            if explicit_close { state.apply_event(FocusEvent::CloseTopOverlay); }
            let keyboard = state.apply_event(FocusEvent::OpenOsk);
            assert_eq!(keyboard.routing_target, InputRoutingTarget::OskCapture);
            assert_eq!(keyboard.intercept_desired, InterceptDesired::InterceptUi2);
            assert_eq!(state.overlay_active_for_game(), Some(app_id));
            assert_eq!(state.active_game_for_focus_restore(), None);
            assert!(!state.apply_event(FocusEvent::OpenOsk).layer_changed);
            let closed = state.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!(closed.active_layer, ForegroundLayer::InGameActive { app_id });
            assert_eq!(closed.routing_target, InputRoutingTarget::RunningGame);
            assert_eq!(closed.intercept_desired, InterceptDesired::Passthrough0);
            assert_eq!(state.active_game_for_focus_restore(), Some(app_id));
            assert!(!closed.refocus_launcher_window);
        }
    }

    #[test]
    fn in_game_active_routes_to_game_with_passthrough_and_cannot_be_popped_by_close_overlay() {
        let mut state = FocusArbitratorState::new();

        let eff = state.apply_event(FocusEvent::GameStarted { app_id: 570 });
        assert_eq!(eff.active_layer, ForegroundLayer::InGameActive { app_id: 570 });
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);
        assert!(state.has_running_game());
        assert_eq!(state.active_game_app_id(), Some(570));

        // CloseTopOverlay must never pop InGameActive.
        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::InGameActive { app_id: 570 });
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(!eff.layer_changed);
    }

    #[test]
    fn stacked_osk_over_qam_over_game_unwinds_cleanly() {
        let mut state = FocusArbitratorState::new();

        state.apply_event(FocusEvent::GameStarted { app_id: 730 });
        assert_eq!(state.routing_target(), InputRoutingTarget::RunningGame);
        assert_eq!(state.intercept_desired(), InterceptDesired::Passthrough0);

        // Open Right QAM in-game -> AuroraUi + InterceptUi2 (zero input leak to game).
        let eff = state.apply_event(FocusEvent::OpenRightQam);
        assert_eq!(eff.active_layer, ForegroundLayer::RightQam);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::InterceptUi2);
        assert_eq!(eff.intercept_desired.as_mode_u32(), 2);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(eff.intercept_changed);

        // Open OSK over QAM over Game -> OskCapture + InterceptUi2.
        let eff = state.apply_event(FocusEvent::OpenOsk);
        assert_eq!(eff.active_layer, ForegroundLayer::OnScreenKeyboard);
        assert_eq!(eff.routing_target, InputRoutingTarget::OskCapture);
        assert_eq!(eff.intercept_desired, InterceptDesired::InterceptUi2);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert_eq!(
            state.layer_stack(),
            &[
                ForegroundLayer::LauncherBase,
                ForegroundLayer::InGameActive { app_id: 730 },
                ForegroundLayer::RightQam,
                ForegroundLayer::OnScreenKeyboard,
            ]
        );

        // Close OSK -> restores QAM with AuroraUi + InterceptUi2 still active.
        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::RightQam);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::InterceptUi2);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(!eff.intercept_changed);

        // Close QAM -> restores InGameActive with RunningGame + Passthrough0.
        let eff = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(eff.active_layer, ForegroundLayer::InGameActive { app_id: 730 });
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);
    }

    #[test]
    fn sigkill_crash_rescue_while_overlays_open_strips_game_and_releases_intercept() {
        let mut state = FocusArbitratorState::new();

        state.apply_event(FocusEvent::GameStarted { app_id: 1091500 });
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 1091500 });
        state.apply_event(FocusEvent::OpenLeftMenu);
        state.apply_event(FocusEvent::OpenModal);
        state.apply_event(FocusEvent::OpenOsk);
        assert_eq!(state.routing_target(), InputRoutingTarget::OskCapture);
        assert_eq!(state.intercept_desired(), InterceptDesired::InterceptUi2);

        // Game dies abruptly with SIGKILL while deeply stacked overlays are open.
        let eff = state.apply_event(FocusEvent::GameCrashedSigkill { app_id: 1091500 });
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(eff.intercept_changed);
        assert!(eff.refocus_launcher_window);
        assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase]);
        assert!(!state.has_running_game());
    }

    #[test]
    fn normal_game_exit_strips_in_game_layers_forces_passthrough_and_refocuses_launcher() {
        let mut state = FocusArbitratorState::new();

        state.apply_event(FocusEvent::GameStarted { app_id: 440 });
        state.apply_event(FocusEvent::OpenRightQam);
        assert_eq!(state.intercept_desired(), InterceptDesired::InterceptUi2);

        let eff = state.apply_event(FocusEvent::GameExited { app_id: 440 });
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.refocus_launcher_window);
        assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase]);
        assert!(!state.has_running_game());
    }

    #[test]
    fn toast_arrived_never_alters_active_layer_or_steals_focus() {
        let mut state = FocusArbitratorState::new();

        // 1. Toast on LauncherBase
        let eff = state.apply_event(FocusEvent::ToastArrived);
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(!eff.layer_changed);
        assert!(!eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);

        // 2. Toast while InGameActive (must NOT interrupt game or enable intercept)
        state.apply_event(FocusEvent::GameStarted { app_id: 620 });
        let stack_before = state.layer_stack().to_vec();
        let eff = state.apply_event(FocusEvent::ToastArrived);
        assert_eq!(eff.active_layer, ForegroundLayer::InGameActive { app_id: 620 });
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(!eff.layer_changed);
        assert!(!eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);
        assert_eq!(state.layer_stack(), stack_before.as_slice());

        // 3. Toast while OSK is open over QAM in-game (must NOT steal OSK capture)
        state.apply_event(FocusEvent::OpenRightQam);
        state.apply_event(FocusEvent::OpenOsk);
        let stack_before = state.layer_stack().to_vec();
        let eff = state.apply_event(FocusEvent::ToastArrived);
        assert_eq!(eff.active_layer, ForegroundLayer::OnScreenKeyboard);
        assert_eq!(eff.routing_target, InputRoutingTarget::OskCapture);
        assert_eq!(eff.intercept_desired, InterceptDesired::InterceptUi2);
        assert!(!eff.layer_changed);
        assert!(!eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);
        assert_eq!(state.layer_stack(), stack_before.as_slice());
    }

    #[test]
    fn wake_from_sleep_clears_transient_overlays_and_never_traps_intercept() {
        // Case 1: In-game with QAM + Modal + OSK open before suspend.
        let mut in_game = FocusArbitratorState::new();
        in_game.apply_event(FocusEvent::GameStarted { app_id: 1245620 });
        in_game.apply_event(FocusEvent::OpenRightQam);
        in_game.apply_event(FocusEvent::OpenModal);
        in_game.apply_event(FocusEvent::OpenOsk);
        assert_eq!(in_game.intercept_desired(), InterceptDesired::InterceptUi2);

        let eff = in_game.apply_event(FocusEvent::SystemWakeFromSleep);
        assert_eq!(
            eff.active_layer,
            ForegroundLayer::InGameActive { app_id: 1245620 }
        );
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(eff.intercept_changed);
        assert!(!eff.refocus_launcher_window);
        assert_eq!(
            in_game.layer_stack(),
            &[
                ForegroundLayer::LauncherBase,
                ForegroundLayer::InGameActive { app_id: 1245620 },
            ]
        );

        // Case 2: Launcher with Modal + OSK open before suspend.
        let mut launcher = FocusArbitratorState::new();
        launcher.apply_event(FocusEvent::OpenModal);
        launcher.apply_event(FocusEvent::OpenOsk);
        assert_eq!(launcher.routing_target(), InputRoutingTarget::OskCapture);

        let eff = launcher.apply_event(FocusEvent::SystemWakeFromSleep);
        assert_eq!(eff.active_layer, ForegroundLayer::LauncherBase);
        assert_eq!(eff.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(!eff.intercept_changed);
        assert_eq!(launcher.layer_stack(), &[ForegroundLayer::LauncherBase]);
    }

    #[test]
    fn web_component_failure_keeps_the_local_library_focusable_without_input_capture() {
        use crate::app::WebFallbackBanner;
        use crate::bigpicture::focus::{Focus, Place};
        let web = egui::Id::unique("web-helper-tile");
        let local = egui::Id::unique("first-local-library-tile");
        for error in ["ERROR SPAWN", "ERROR WEBKIT", "ERROR RENDERER", "ERROR PIPE"] {
            let banner = WebFallbackBanner::from_error(error).expect("recognized helper failure");
            let page = WebFallbackBanner::fallback_page("store").unwrap();
            assert_eq!(page, "library");
            assert!(!banner.blocks_local_library());
            let state = FocusArbitratorState::new();
            assert!(state.requires_default_focus());
            assert_eq!(state.routing_target(), InputRoutingTarget::AuroraUi);
            assert_eq!(state.intercept_desired(), InterceptDesired::Passthrough0);

            // The old web tile disappeared. Drive the actual focus engine for
            // two library frames: default selection, then controller confirm.
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            focus.current = Some(web);
            let mut activated = false;
            for confirm in [false, true] {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let rect = egui::Rect::from_min_size(egui::pos2(8.0, 8.0), egui::vec2(80.0, 40.0));
                    focus.begin(ui, None, confirm);
                    activated |= focus.item(ui, local, rect, rect, Place::Page).activated;
                    focus.end(&[local], local);
                });
                textures.finish(&mut out);
                assert_eq!(focus.current, Some(local));
                assert_eq!(activated, confirm);
            }
            assert_eq!(WebFallbackBanner::fallback_page(page), None);
        }
    }

    #[test]
    fn stale_game_exit_and_duplicate_stop_never_displace_the_foreground() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 1 });
        state.apply_event(FocusEvent::GameStarted { app_id: 2 });
        state.apply_event(FocusEvent::OpenOsk);
        let stale = state.apply_event(FocusEvent::GameExited { app_id: 1 });
        assert_eq!(stale.routing_target, InputRoutingTarget::OskCapture);
        assert!(!stale.intercept_changed && !stale.refocus_launcher_window);
        assert!(state.apply_event(FocusEvent::GameExited { app_id: 2 }).refocus_launcher_window);
        let replay = state.apply_event(FocusEvent::GameExited { app_id: 2 });
        assert!(!replay.layer_changed && !replay.refocus_launcher_window);
    }

    #[test]
    fn duplicate_open_events_are_idempotent() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 500 });

        let eff1 = state.apply_event(FocusEvent::OpenLeftMenu);
        assert!(eff1.layer_changed);
        let eff2 = state.apply_event(FocusEvent::OpenLeftMenu);
        assert!(!eff2.layer_changed);
        assert!(!eff2.routing_changed);
        assert!(!eff2.intercept_changed);
        assert_eq!(state.layer_stack().len(), 3);

        let eff3 = state.apply_event(FocusEvent::OpenOsk);
        assert!(eff3.layer_changed);
        let eff4 = state.apply_event(FocusEvent::OpenOsk);
        assert!(!eff4.layer_changed);
        assert_eq!(state.active_layer(), ForegroundLayer::OnScreenKeyboard);
        assert_eq!(state.layer_stack().len(), 3);
    }

    #[test]
    fn w52_m24g_nested_private_cover_restores_unique_parent_then_base() {
        let mut state=FocusArbitratorState::new();
        state.apply_event(FocusEvent::OpenLeftMenu);
        state.apply_event(FocusEvent::OpenModal);
        state.apply_event(FocusEvent::OpenOsk);
        state.reconcile_modal_owner(true,true);
        state.reconcile_modal_owner(true,true);
        assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase,
            ForegroundLayer::LeftSteamMenu,ForegroundLayer::ModalDialog,ForegroundLayer::OnScreenKeyboard]);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::ModalDialog);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::LeftSteamMenu);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::LauncherBase);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::LauncherBase);
    }

    #[test]
    fn w41_reclaimed_shared_modal_osk_and_side_drawer_do_not_restore_retired_duplicates() {
        for (first, second, first_layer, second_layer) in [
            (FocusEvent::OpenModal, FocusEvent::OpenOsk,
                ForegroundLayer::ModalDialog, ForegroundLayer::OnScreenKeyboard),
            (FocusEvent::OpenOsk, FocusEvent::OpenModal,
                ForegroundLayer::OnScreenKeyboard, ForegroundLayer::ModalDialog),
        ] {
            let mut state = FocusArbitratorState::new();
            state.apply_event(first);
            state.apply_event(second);
            state.apply_event(first);
            assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase, second_layer, first_layer]);
            assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer, second_layer);
            assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer, ForegroundLayer::LauncherBase);
        }
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::OpenRightQam);
        state.apply_event(FocusEvent::OpenModal);
        // The actual open_menu switch destroys quick_access even if covered.
        state.apply_event(FocusEvent::OpenLeftMenu);
        assert_eq!(state.layer_stack(), &[ForegroundLayer::LauncherBase,
            ForegroundLayer::ModalDialog, ForegroundLayer::LeftSteamMenu]);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer, ForegroundLayer::ModalDialog);
        assert_eq!(state.apply_event(FocusEvent::CloseTopOverlay).active_layer, ForegroundLayer::LauncherBase);
    }

    #[test]
    fn w45_game_overlay_reopen_unwinds_once_and_stale_owner_cannot_steal_osk() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 11 });
        state.apply_event(FocusEvent::GameStarted { app_id: 22 });
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 22 });
        state.apply_event(FocusEvent::OpenOsk);

        let stale = state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 11 });
        assert_eq!(stale.routing_target, InputRoutingTarget::OskCapture);
        assert!(!stale.layer_changed && !stale.routing_changed && !stale.intercept_changed);
        let reopened = state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 22 });
        assert_eq!(reopened.active_layer, ForegroundLayer::InGameOverlay { app_id: 22 });
        assert_eq!(reopened.intercept_desired, InterceptDesired::InterceptUi2);

        let keyboard = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(keyboard.routing_target, InputRoutingTarget::OskCapture);
        assert_eq!(keyboard.intercept_desired, InterceptDesired::InterceptUi2);
        let game = state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(game.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(game.intercept_desired, InterceptDesired::Passthrough0);
        assert_eq!(state.active_game_for_focus_restore(), Some(22));
    }

    #[test]
    fn targeted_game_overlay_close_is_owner_bound_and_never_unwinds_other_layers() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 22 });
        state.apply_event(FocusEvent::OpenRightQam);
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 22 });
        // Closing the top game overlay reveals QAM, not the game.
        assert!(!state.should_restore_after_game_overlay_close(22));
        let before = state.clone();
        for app_id in [11, 0] {
            let stale = state.apply_event(FocusEvent::CloseInGameOverlay { app_id });
            assert!(!stale.layer_changed && !stale.routing_changed && !stale.intercept_changed);
            assert_eq!(state, before);
            assert!(!state.should_restore_after_game_overlay_close(app_id));
        }
        let close = state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 22 });
        assert_eq!(close.active_layer, ForegroundLayer::RightQam);
        assert_eq!(close.intercept_desired, InterceptDesired::InterceptUi2);
        let after = state.clone();
        state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 22 });
        assert_eq!(state, after);
        state.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(state.active_game_for_focus_restore(), Some(22));
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 22 });
        assert!(state.should_restore_after_game_overlay_close(22));
        let close = state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 22 });
        assert_eq!(close.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(close.intercept_desired, InterceptDesired::Passthrough0);
    }

    #[test]
    fn close_all_overlays_unwinds_stacked_drawers_and_tracks_default_focus_requirement() {
        let mut state = FocusArbitratorState::new();
        assert!(state.requires_default_focus());

        state.apply_event(FocusEvent::GameStarted { app_id: 400 });
        assert!(!state.requires_default_focus());

        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 400 });
        state.apply_event(FocusEvent::OpenModal);
        assert!(state.requires_default_focus());
        assert_eq!(state.intercept_desired(), InterceptDesired::InterceptUi2);

        let eff = state.close_all_overlays();
        assert_eq!(eff.active_layer, ForegroundLayer::InGameActive { app_id: 400 });
        assert_eq!(eff.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(eff.intercept_desired, InterceptDesired::Passthrough0);
        assert!(eff.layer_changed);
        assert!(eff.routing_changed);
        assert!(eff.intercept_changed);
        assert!(!state.requires_default_focus());
    }

    #[test]
    fn overlay_active_and_game_focus_restore_track_in_game_transitions() {
        let mut st = FocusArbitratorState::new();
        assert_eq!(st.overlay_active_for_game(), None);
        assert_eq!(st.active_game_for_focus_restore(), None);

        st.apply_event(FocusEvent::GameStarted { app_id: 553420 });
        assert_eq!(st.overlay_active_for_game(), None);
        assert_eq!(st.active_game_for_focus_restore(), Some(553420));

        st.apply_event(FocusEvent::OpenRightQam);
        assert_eq!(st.overlay_active_for_game(), Some(553420));
        assert_eq!(st.active_game_for_focus_restore(), None);
        assert_eq!(st.intercept_desired(), InterceptDesired::InterceptUi2);

        st.apply_event(FocusEvent::OpenOsk);
        assert_eq!(st.overlay_active_for_game(), Some(553420));
        assert_eq!(st.routing_target(), InputRoutingTarget::OskCapture);

        st.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(st.overlay_active_for_game(), Some(553420));
        assert_eq!(st.active_layer(), ForegroundLayer::RightQam);

        st.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(st.overlay_active_for_game(), None);
        assert_eq!(st.active_game_for_focus_restore(), Some(553420));
        assert_eq!(st.intercept_desired(), InterceptDesired::Passthrough0);
    }

    #[test]
    fn w52_m28j_modal_cancel_over_osk_or_ingame_menu_restores_exact_parent_without_leaking() {
        // 1. Launch-failure / risk-confirm modal covering an active OSK in launcher:
        //    modal owns AuroraUi; dismissing restores OskCapture cleanly.
        let mut launcher = FocusArbitratorState::new();
        launcher.apply_event(FocusEvent::OpenOsk);
        launcher.reconcile_modal_owner(true, false);
        assert_eq!(launcher.active_layer(), ForegroundLayer::ModalDialog);
        assert_eq!(launcher.routing_target(), InputRoutingTarget::AuroraUi);
        assert_eq!(launcher.intercept_desired(), InterceptDesired::Passthrough0);

        launcher.reconcile_modal_owner(false, true);
        assert_eq!(launcher.active_layer(), ForegroundLayer::OnScreenKeyboard);
        assert_eq!(launcher.routing_target(), InputRoutingTarget::OskCapture);

        // 2. Risk-confirm modal over LeftSteamMenu in-game:
        //    B/cancel pops only ModalDialog (game remains fenced under LeftSteamMenu),
        //    then closing LeftSteamMenu restores RunningGame + Passthrough0.
        let mut in_game = FocusArbitratorState::new();
        in_game.apply_event(FocusEvent::GameStarted { app_id: 730 });
        in_game.apply_event(FocusEvent::OpenLeftMenu);
        in_game.reconcile_modal_owner(true, false);
        assert_eq!(in_game.active_layer(), ForegroundLayer::ModalDialog);
        assert_eq!(in_game.routing_target(), InputRoutingTarget::AuroraUi);
        assert_eq!(in_game.intercept_desired(), InterceptDesired::InterceptUi2);

        let after_cancel = in_game.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(after_cancel.active_layer, ForegroundLayer::LeftSteamMenu);
        assert_eq!(after_cancel.routing_target, InputRoutingTarget::AuroraUi);
        assert_eq!(after_cancel.intercept_desired, InterceptDesired::InterceptUi2);
        assert_eq!(in_game.overlay_active_for_game(), Some(730));

        let after_menu = in_game.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(after_menu.active_layer, ForegroundLayer::InGameActive { app_id: 730 });
        assert_eq!(after_menu.routing_target, InputRoutingTarget::RunningGame);
        assert_eq!(after_menu.intercept_desired, InterceptDesired::Passthrough0);
        assert_eq!(in_game.active_game_for_focus_restore(), Some(730));
    }

    #[test]
    fn w53_m45e_stale_left_close_and_modal_reconciliation_keep_the_live_parent() {
        use ForegroundLayer::{InGameActive, LeftSteamMenu, OnScreenKeyboard, RightQam};
        for keyboard in [false, true] {
            let mut state = FocusArbitratorState::new();
            state.apply_event(FocusEvent::GameStarted { app_id: 17 });
            state.apply_event(FocusEvent::OpenLeftMenu);
            if keyboard {
                state.apply_event(FocusEvent::OpenOsk);
                state.reconcile_modal_owner(true, true);
                assert_eq!(state.routing_target(), InputRoutingTarget::OskCapture);
            } else {
                state.reconcile_modal_owner(true, false);
                assert_eq!(state.active_layer(), ForegroundLayer::ModalDialog);
            }
            state.apply_event(FocusEvent::OpenRightQam);
            state.apply_event(FocusEvent::OpenRightQam);
            for _ in 0..2 {
                let close = state.apply_event(FocusEvent::CloseNativeDrawer(LeftSteamMenu));
                assert_eq!(close.active_layer, RightQam);
                assert!(!close.layer_changed && !close.routing_changed && !close.intercept_changed);
                // The retired dialog is no longer visible in the settled view.
                state.reconcile_modal_owner(false, false);
                assert_eq!(state.active_layer(), RightQam);
                assert_eq!(state.routing_target(), InputRoutingTarget::AuroraUi);
                assert_eq!(state.intercept_desired(), InterceptDesired::InterceptUi2);
                assert_eq!(state.active_game_for_focus_restore(), None);
            }
            let mut last = state.apply_event(FocusEvent::CloseTopOverlay);
            if keyboard {
                assert_eq!(last.active_layer, OnScreenKeyboard);
                assert_eq!(last.routing_target, InputRoutingTarget::OskCapture);
                assert_eq!(last.intercept_desired, InterceptDesired::InterceptUi2);
                assert_eq!(state.active_game_for_focus_restore(), None);
                last = state.apply_event(FocusEvent::CloseNativeDrawer(OnScreenKeyboard));
            }
            assert_eq!(last.active_layer, InGameActive { app_id: 17 });
            assert_eq!(last.routing_target, InputRoutingTarget::RunningGame);
            assert_eq!(last.intercept_desired, InterceptDesired::Passthrough0);
            assert!(last.routing_changed && last.intercept_changed);
            let late = state.apply_event(FocusEvent::CloseNativeDrawer(RightQam));
            assert!(!late.layer_changed && !late.routing_changed && !late.intercept_changed);
        }
    }

    #[test]
    fn w53_m45e_native_game_restore_requires_the_matching_live_overlay_edge() {
        let mut state = FocusArbitratorState::new();
        state.apply_event(FocusEvent::GameStarted { app_id: 11 });
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 11 });
        state.apply_event(FocusEvent::GameStarted { app_id: 22 });
        state.apply_event(FocusEvent::OpenInGameOverlay { app_id: 22 });
        state.apply_event(FocusEvent::OpenRightQam);
        state.reconcile_modal_owner(true, false);
        assert!(!state.should_restore_after_game_overlay_close(11));
        assert!(!state.should_restore_after_game_overlay_close(22));
        let stale = state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 11 });
        assert!(!stale.layer_changed && !stale.routing_changed && !stale.intercept_changed);
        state.reconcile_modal_owner(false, false);
        assert_eq!(state.active_layer(), ForegroundLayer::RightQam);
        assert_eq!(state.routing_target(), InputRoutingTarget::AuroraUi);
        assert_eq!(state.intercept_desired(), InterceptDesired::InterceptUi2);
        state.apply_event(FocusEvent::CloseTopOverlay);
        // Only a real close of the matching foreground surface can issue native restore.
        assert!(state.should_restore_after_game_overlay_close(22));
        let close = state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 22 });
        assert_eq!(close.routing_target, InputRoutingTarget::RunningGame);
        assert!(close.routing_changed && close.intercept_changed);
        assert!(!state.should_restore_after_game_overlay_close(22));
        let replay = state.apply_event(FocusEvent::CloseInGameOverlay { app_id: 22 });
        assert!(!replay.layer_changed && !replay.routing_changed && !replay.intercept_changed);
        assert_eq!(state.active_game_for_focus_restore(), Some(22));
    }


    #[test]
    fn w53_m48v_wake_modal_return_retires_mixed_edges_then_admits_the_first_fresh_press() {
        use super::super::{GestureEdges, TopLevelInputFence, isolate_root_return_batch};
        use crate::bigpicture::input::Press;
        use ForegroundLayer::{InGameActive, LeftSteamMenu, ModalDialog, OnScreenKeyboard, RightQam};
        use InputRoutingTarget::{AuroraUi, OskCapture, RunningGame};
        use InterceptDesired::{InterceptUi2, Passthrough0};

        let app_id = 730;
        let game = InGameActive { app_id };
        let mut focus = FocusArbitratorState::new();
        focus.apply_event(FocusEvent::GameStarted { app_id: 17 });
        focus.apply_event(FocusEvent::OpenLeftMenu);
        focus.apply_event(FocusEvent::GameStarted { app_id });
        focus.apply_event(FocusEvent::OpenRightQam);
        focus.apply_event(FocusEvent::OpenOsk);
        focus.reconcile_modal_owner(true, false);
        assert_eq!(focus.active_layer(), ModalDialog);
        assert_eq!(focus.intercept_desired(), InterceptUi2);

        let wake = focus.apply_event(FocusEvent::SystemWakeFromSleep);
        assert_eq!(focus.layer_stack(), &[ForegroundLayer::LauncherBase, game]);
        assert_eq!((wake.routing_target, wake.intercept_desired), (RunningGame, Passthrough0));
        assert_eq!(focus.active_game_for_focus_restore(), Some(app_id));
        assert!(!wake.refocus_launcher_window);

        // Synthesize the host scheduling here, not physical input. The pure
        // owners below are the production stack and root input-fence helpers.
        let mut fence = TopLevelInputFence::default();
        let idle = GestureEdges::default();
        let down = GestureEdges { down: true, pressed: true, released: false };
        let held = GestureEdges { down: true, ..idle };
        let up = GestureEdges { released: true, ..idle };
        let wake_block = fence.observe(100, wake.layer_changed, down, idle);
        assert!(wake_block.blocks_press(Press::A, false, true));

        focus.apply_event(FocusEvent::OpenRightQam);
        focus.apply_event(FocusEvent::OpenOsk);
        focus.reconcile_modal_owner(true, false);
        let late_drawer = focus.apply_event(FocusEvent::CloseNativeDrawer(LeftSteamMenu));
        let late_exit = focus.apply_event(FocusEvent::GameExited { app_id: 17 });
        assert_eq!(late_drawer.active_layer, ModalDialog);
        assert!(!late_drawer.layer_changed && !late_exit.refocus_launcher_window);
        assert_eq!(late_exit.active_layer, ModalDialog);

        let same_frame = fence.observe(100, false, held, idle);
        assert!(same_frame.blocks_press(Press::A, false, true));

        focus.reconcile_modal_owner(false, false);
        assert_eq!(focus.active_layer(), OnScreenKeyboard);
        assert_eq!((focus.routing_target(), focus.intercept_desired()), (OskCapture, InterceptUi2));
        assert_eq!(focus.active_game_for_focus_restore(), None);

        // A second activation starts while the old touch is releasing.
        // Retire that activation's later release even after touch settles.
        let release = fence.observe(101, false, up, down);
        assert!(release.blocks_activation());
        assert!(release.blocks_press(Press::A, false, true));
        assert!(release.blocks_press(Press::A, true, true));
        let repeat = fence.observe(101, false, idle, held);
        assert!(repeat.blocks_press(Press::A, false, true));
        assert!(repeat.blocks_press(Press::A, true, true));
        let late_key = fence.observe(102, false, idle, up);
        assert!(late_key.blocks_press(Press::A, true, true), "key release outlived the retired touch");
        assert!(!late_key.blocks_press(Press::A, false, true));

        let osk_close = focus.apply_event(FocusEvent::CloseNativeDrawer(OnScreenKeyboard));
        assert_eq!(osk_close.active_layer, RightQam);
        assert_eq!((osk_close.routing_target, osk_close.intercept_desired), (AuroraUi, InterceptUi2));
        assert_eq!(focus.active_game_for_focus_restore(), None);

        let fresh = fence.observe(103, false, down, idle);
        assert!(!fresh.blocks_activation());
        let mut presses = vec![(Press::B, false), (Press::A, false)];
        assert!(isolate_root_return_batch(&mut presses, true, false, true, false, false));
        assert_eq!(presses, vec![(Press::B, false)], "closing drawer cannot give its A to the game");
        assert!(!isolate_root_return_batch(&mut presses, true, true, false, false, false));
        assert!(presses.is_empty());

        let restore = focus.apply_event(FocusEvent::CloseNativeDrawer(RightQam));
        assert_eq!(restore.active_layer, game);
        assert_eq!((restore.routing_target, restore.intercept_desired), (RunningGame, Passthrough0));
        assert!(restore.layer_changed && restore.routing_changed && restore.intercept_changed);
        assert_eq!(focus.active_game_for_focus_restore(), Some(app_id));
        let replay = focus.apply_event(FocusEvent::CloseNativeDrawer(RightQam));
        assert_eq!(replay.active_layer, game);
        assert!(!replay.layer_changed && !replay.routing_changed && !replay.intercept_changed);
    }

    #[test]
    fn m49x_nested_back_batch_keeps_live_parent_and_fresh_confirm() {
        use super::super::{GestureEdges, TopLevelInputFence, isolate_root_return_batch};
        use crate::bigpicture::input::Press;
        use ForegroundLayer::{InGameActive, LauncherBase, ModalDialog, OnScreenKeyboard, RightQam};
        use InputRoutingTarget::{AuroraUi, OskCapture};
        use InterceptDesired::InterceptUi2;

        let game = InGameActive { app_id: 730 };
        let idle = GestureEdges::default();
        let down = GestureEdges { down: true, pressed: true, released: false };
        let held = GestureEdges { down: true, ..idle };
        let up = GestureEdges { released: true, ..idle };
        for confirm_first in [false, true] {
            let mut focus = FocusArbitratorState::new();
            let mut fence = TopLevelInputFence::default();
            focus.apply_event(FocusEvent::GameStarted { app_id: 730 });
            focus.apply_event(FocusEvent::OpenRightQam);
            focus.apply_event(FocusEvent::OpenOsk);
            focus.reconcile_modal_owner(true, true);
            focus.apply_event(FocusEvent::OpenModal);
            focus.apply_event(FocusEvent::OpenModal);
            assert_eq!(focus.layer_stack(), &[LauncherBase, game, RightQam, OnScreenKeyboard, ModalDialog]);

            // A noisy drain has pad B and keyboard Escape plus A/Enter. The
            // overlay receives one B; the root may not replay it on the OSK.
            let mut edges = vec![(Press::B, false), (Press::B, true), (Press::A, false), (Press::A, true)];
            if confirm_first { edges.rotate_left(2); }
            assert!(isolate_root_return_batch(&mut edges, true, false, false, true, false));
            assert_eq!(edges, vec![(Press::B, false)]);
            let cancel = focus.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!(focus.layer_stack(), &[LauncherBase, game, RightQam, OnScreenKeyboard]);
            assert_eq!((cancel.active_layer, cancel.routing_target, cancel.intercept_desired),
                (OnScreenKeyboard, OskCapture, InterceptUi2));
            let settling = fence.observe(30, cancel.layer_changed, idle, down);
            assert!(settling.blocks_press(Press::A, true, true));
            assert!(!isolate_root_return_batch(&mut edges, true, true, false, true, false));
            assert!(edges.is_empty());
            let repaint = fence.observe(30, false, idle, held);
            assert!(repaint.blocks_press(Press::A, true, true));

            // A physically independent Back can close the OSK only. The old
            // held Enter cannot confirm the returned QAM behind it.
            let mut next_back = vec![(Press::B, false), (Press::A, true)];
            assert!(isolate_root_return_batch(&mut next_back, true, false, false, true, false));
            assert_eq!(next_back, vec![(Press::B, false)]);
            let parent = focus.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!(focus.layer_stack(), &[LauncherBase, game, RightQam]);
            assert_eq!((parent.active_layer, parent.routing_target, parent.intercept_desired),
                (RightQam, AuroraUi, InterceptUi2));
            let key_release = fence.observe(31, parent.layer_changed, idle, up);
            assert!(key_release.blocks_press(Press::A, true, true));
            assert_eq!(focus.active_game_for_focus_restore(), None);

            let fresh = fence.observe(32, false, idle, idle);
            let mut confirm = vec![(Press::A, false)];
            assert!(!isolate_root_return_batch(&mut confirm, true, false, true, true, false));
            assert_eq!(confirm, vec![(Press::A, false)]);
            assert!(!fresh.blocks_press(Press::A, false, true));
            assert_eq!(focus.active_layer(), RightQam);
        }
    }

    #[test]
    fn m54o_drag_modal_cancel_restores_parent_before_fresh_navigation() {
        use super::super::{focus::{Dir, Focus, Place}, isolate_root_return_batch};
        use crate::bigpicture::input::Press;
        use egui::{Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase, vec2};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let a = Id::unique("m54o-parent-a");
        let b = Id::unique("m54o-parent-b");
        let c = Id::unique("m54o-parent-c");
        let cancel = Id::unique("m54o-modal-cancel");
        let ra = Rect::from_min_size(egui::pos2(50.0, 50.0), vec2(200.0, 48.0));
        let rb = ra.translate(vec2(0.0, 80.0));
        let rc = rb.translate(vec2(0.0, 80.0));
        let rows = [(a, ra), (b, rb), (c, rc)];
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let touch = |pos, phase| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(9), phase, pos, force: None };
        for cancel_native in [false, true] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut stack = FocusArbitratorState::new();
            stack.apply_event(FocusEvent::GameStarted { app_id: 42 });
            stack.apply_event(FocusEvent::OpenRightQam);
            let mut parent = Focus::default();
            parent.current = Some(a);
            let mut modal = Focus::default();
            modal.current = Some(cancel);
            let mut tick = 1.0;
            // The host scheduling is synthetic. The exact production stack,
            // Focus begin/pause/item/end, and egui native touch projection run.
            let mut frame = |parent: &mut Focus, modal: &mut Focus, covered: bool, events, dir, press,
                             expected, activated: Option<Id>, replay: bool| {
                tick += 0.21;
                let mut passes = 0;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(tick),
                    focused: true, events, ..Default::default() }, |ui| {
                    passes += 1;
                    if covered {
                        parent.pause_frame();
                        assert_eq!(parent.reader_visible_focus(ui.ctx()), None, "covered parent cannot publish focus");
                        modal.begin(ui, None, false);
                        assert!(!modal.item(ui, cancel, ra, screen, Place::Page).activated);
                        modal.end(&[cancel], cancel);
                        assert_eq!(modal.reader_visible_focus(ui.ctx()), Some(cancel));
                    } else {
                        parent.begin(ui, dir, press);
                        for (id, rect) in rows {
                            let hit = parent.item(ui, id, rect, screen, Place::Page);
                            if replay && activated.is_none() { assert!(hit.response.is_none(), "retired touch cannot expose a Response"); }
                            assert_eq!(hit.activated, passes == 1 && activated == Some(id),
                                "row action at {tick}, pass {passes}, {id:?}");
                        }
                        parent.end(&[a], c);
                        assert_eq!(parent.reader_visible_focus(ui.ctx()), Some(expected));
                    }
                    assert_eq!(parent.current, Some(expected), "parent target at {tick}, pass {passes}");
                    if replay && passes == 1 { ui.ctx().request_discard("m54o same-frame restore"); }
                });
                textures.finish(&mut out);
                if replay { assert_eq!(passes, 2, "must actually run a second egui pass"); }
            };
            frame(&mut parent, &mut modal, false, vec![], None, false, a, None, false);
            frame(&mut parent, &mut modal, false,
                vec![touch(ra.center(), TouchPhase::Start), Event::PointerMoved(ra.center()), button(ra.center(), true)],
                None, false, a, None, false);
            // A dragging contact is still in flight when physical Down claims
            // the current list. Its pointer movement cannot take focus back.
            frame(&mut parent, &mut modal, false,
                vec![touch(rc.center(), TouchPhase::Move), Event::PointerMoved(rc.center())],
                Some(Dir::Down), true, b, None, false);
            stack.reconcile_modal_owner(true, false);
            assert_eq!(stack.active_layer(), ForegroundLayer::ModalDialog);
            assert_eq!(stack.routing_target(), InputRoutingTarget::AuroraUi);
            assert_eq!(stack.intercept_desired(), InterceptDesired::InterceptUi2);
            frame(&mut parent, &mut modal, true,
                vec![touch(ra.center(), TouchPhase::Move), Event::PointerMoved(ra.center())],
                None, false, b, None, false);
            // B cancels exactly the modal, retiring a competing A from that
            // drain. The game is still captured under the restored QAM.
            let mut batch = vec![(Press::A, false), (Press::B, false)];
            assert!(isolate_root_return_batch(&mut batch, true, false, true, false, false));
            assert_eq!(batch, vec![(Press::B, false)]);
            let close = stack.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!((close.active_layer, close.routing_target, close.intercept_desired),
                (ForegroundLayer::RightQam, InputRoutingTarget::AuroraUi, InterceptDesired::InterceptUi2));
            assert_eq!(stack.active_game_for_focus_restore(), None);
            let phase = if cancel_native { TouchPhase::Cancel } else { TouchPhase::End };
            frame(&mut parent, &mut modal, false,
                vec![touch(ra.center(), phase), button(ra.center(), false), Event::PointerMoved(ra.center())],
                Some(Dir::Up), true, b, None, true);
            // Continued mapped Up is not a new pad action. A real neutral
            // frame then the first *independent* Up+A is accepted once.
            frame(&mut parent, &mut modal, false, vec![], Some(Dir::Up), false, b, None, false);
            frame(&mut parent, &mut modal, false, vec![], None, false, b, None, false);
            frame(&mut parent, &mut modal, false, vec![Event::PointerMoved(rc.center())],
                Some(Dir::Up), true, a, Some(a), true);
            assert_eq!(stack.active_layer(), ForegroundLayer::RightQam);
        }
    }


    #[test]
    fn m56t_covered_osk_retirement_returns_to_live_drawer_not_replaced_side() {
        use ForegroundLayer::*;
        use InputRoutingTarget::{AuroraUi, OskCapture, RunningGame};
        use InterceptDesired::{InterceptUi2, Passthrough0};

        // The root can restore focus to either surviving drawer. The ordinary
        // game->left->OSK handoff replaces left; with a settled modal between
        // them it is the modal's text request, not the left drawer handoff.
        for (first, open, live, osk_owns) in [
            (FocusEvent::OpenLeftMenu, FocusEvent::OpenRightQam, RightQam, false),
            (FocusEvent::OpenLeftMenu, FocusEvent::OpenRightQam, RightQam, true),
            (FocusEvent::OpenRightQam, FocusEvent::OpenLeftMenu, LeftSteamMenu, false),
            (FocusEvent::OpenRightQam, FocusEvent::OpenLeftMenu, LeftSteamMenu, true),
        ] {
            let mut state = FocusArbitratorState::new();
            let game = InGameActive { app_id: 730 };
            state.apply_event(FocusEvent::GameStarted { app_id: 730 });
            state.apply_event(first);
            state.apply_event(open);
            state.reconcile_modal_owner(true, false);
            state.apply_event(FocusEvent::OpenOsk);
            state.reconcile_modal_owner(true, osk_owns);
            assert_eq!(
                (state.active_layer(), state.routing_target(), state.intercept_desired()),
                if osk_owns { (OnScreenKeyboard, OskCapture, InterceptUi2) }
                else { (ModalDialog, AuroraUi, InterceptUi2) },
            );

            let retired = state.apply_event(FocusEvent::CloseNativeDrawer(OnScreenKeyboard));
            assert_eq!(state.layer_stack(), &[LauncherBase, game, live, ModalDialog]);
            assert_eq!((retired.active_layer, retired.routing_target, retired.intercept_desired),
                (ModalDialog, AuroraUi, InterceptUi2));
            assert_eq!(retired.layer_changed, osk_owns);
            assert_eq!(retired.routing_changed, osk_owns);
            assert!(!retired.intercept_changed && !retired.refocus_launcher_window);
            let replay = state.apply_event(FocusEvent::CloseNativeDrawer(OnScreenKeyboard));
            assert!(!replay.layer_changed && !replay.routing_changed && !replay.intercept_changed);

            // One accepted modal Back reveals the live drawer. Only a separate
            // accepted drawer Back may release capture to the still-live game.
            let back = state.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!(state.layer_stack(), &[LauncherBase, game, live]);
            assert_eq!((back.active_layer, back.routing_target, back.intercept_desired),
                (live, AuroraUi, InterceptUi2));
            assert_eq!(state.active_game_for_focus_restore(), None);
            let next_back = state.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!((next_back.active_layer, next_back.routing_target, next_back.intercept_desired),
                (game, RunningGame, Passthrough0));
            assert_eq!(state.active_game_for_focus_restore(), Some(730));
        }
    }

    #[test]
    fn m56t_game_exit_before_back_leaves_no_retired_parent_and_fresh_root_back_works() {
        use super::super::isolate_root_return_batch;
        use crate::bigpicture::input::Press;
        use ForegroundLayer::*;
        use InputRoutingTarget::AuroraUi;
        use InterceptDesired::{InterceptUi2, Passthrough0};

        // Race the current game's end against the covered OSK's retirement;
        // an older game's end may not affect either ordering.
        for osk_first in [false, true] {
            let mut state = FocusArbitratorState::new();
            let game = InGameActive { app_id: 730 };
            state.apply_event(FocusEvent::GameStarted { app_id: 17 });
            state.apply_event(FocusEvent::GameStarted { app_id: 730 });
            state.apply_event(FocusEvent::OpenLeftMenu);
            state.apply_event(FocusEvent::OpenRightQam);
            state.apply_event(FocusEvent::OpenOsk);
            state.reconcile_modal_owner(true, false);
            let stale = state.apply_event(FocusEvent::GameExited { app_id: 17 });
            assert!(!stale.refocus_launcher_window && !stale.layer_changed);
            assert_eq!(state.layer_stack(), &[LauncherBase, game, RightQam, OnScreenKeyboard, ModalDialog]);
            assert_eq!(stale.intercept_desired, InterceptUi2);
            if osk_first {
                state.apply_event(FocusEvent::CloseNativeDrawer(OnScreenKeyboard));
            }
            let exit = state.apply_event(FocusEvent::GameExited { app_id: 730 });
            assert_eq!((exit.active_layer, exit.routing_target, exit.intercept_desired),
                (LauncherBase, AuroraUi, Passthrough0));
            assert!(exit.refocus_launcher_window && exit.intercept_changed);
            for retired in [
                FocusEvent::CloseNativeDrawer(OnScreenKeyboard),
                FocusEvent::CloseNativeDrawer(RightQam),
                FocusEvent::CloseTopOverlay,
                FocusEvent::GameExited { app_id: 730 },
            ] {
                let late = state.apply_event(retired);
                assert!(!late.layer_changed && !late.routing_changed && !late.intercept_changed
                    && !late.refocus_launcher_window, "{retired:?}");
                assert_eq!(state.layer_stack(), &[LauncherBase]);
                assert_eq!(state.active_game_for_focus_restore(), None);
            }

            // This separate drain belongs to the new launcher visit, not
            // the retired native drawer. The root helper admits one Back,
            // drops Esc/A and does not reroute them on another logical pass.
            state.apply_event(FocusEvent::OpenLeftMenu);
            let mut presses = vec![(Press::A, false), (Press::B, true), (Press::B, false)];
            assert!(isolate_root_return_batch(&mut presses, true, false, true, false, false));
            assert_eq!(presses, vec![(Press::B, true)]);
            let back = state.apply_event(FocusEvent::CloseTopOverlay);
            assert_eq!((back.active_layer, back.routing_target, back.intercept_desired),
                (LauncherBase, AuroraUi, Passthrough0));
            assert!(!isolate_root_return_batch(&mut presses, true, true, false, true, false));
            assert!(presses.is_empty());
        }
    }
}
