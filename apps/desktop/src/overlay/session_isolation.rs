use super::{Win, WinState};
use i18n::t;
use model::AppId;

pub(super) const DEFAULT_OPACITY: f32 = 0.85;
pub(super) const MIN_OPACITY: f32 = 0.20;
pub(super) const MAX_OPACITY: f32 = 1.0;
pub(super) const OPACITY_STEP: f32 = 0.10;

pub(super) fn sanitize_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(MIN_OPACITY, MAX_OPACITY)
    } else {
        DEFAULT_OPACITY
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum UnsupportedPath {
    DisabledForGame,
    MismatchedSession,
    DisconnectedSession,
    UnsupportedGraphicsApi,
}

impl UnsupportedPath {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::DisabledForGame => t!("The overlay is off for this game."),
            Self::MismatchedSession | Self::DisconnectedSession => t!("No matching overlay session is available."),
            Self::UnsupportedGraphicsApi => t!("No in-game overlay connection. A separate window may appear behind a fullscreen game."),
        }
    }
}

/// Return a localized fallback explanation when a running game has no in-game
/// renderer connection (e.g. unsupported graphics API or external anti-cheat).
pub(super) fn fallback_banner_notice(active_app: Option<AppId>, has_ingame_renderer: bool) -> Option<&'static str> {
    if active_app.is_some() && !has_ingame_renderer {
        Some(UnsupportedPath::UnsupportedGraphicsApi.message())
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ToggleDecision {
    Allow,
    Close,
    Ignore(UnsupportedPath),
}

/// Decide whether a manual overlay toggle may open, close, or must be ignored
/// without disturbing game input.
pub(super) fn evaluate_manual_toggle(
    is_open: bool,
    active_app: Option<AppId>,
    enabled: bool,
    session: Option<(AppId, bool)>,
) -> ToggleDecision {
    if is_open {
        return ToggleDecision::Close;
    }
    match active_app {
        None => match session {
            Some(_) => ToggleDecision::Ignore(UnsupportedPath::MismatchedSession),
            None => ToggleDecision::Allow,
        },
        Some(active_id) => {
            if !enabled {
                return ToggleDecision::Ignore(UnsupportedPath::DisabledForGame);
            }
            match session {
                None => ToggleDecision::Allow,
                Some((owner, true)) if owner == active_id => ToggleDecision::Allow,
                Some((owner, false)) if owner == active_id => ToggleDecision::Ignore(UnsupportedPath::DisconnectedSession),
                Some(_) => ToggleDecision::Ignore(UnsupportedPath::MismatchedSession),
            }
        }
    }
}

/// Decide whether an in-game renderer's `Opened(bool)` edge belongs to the
/// currently active game and may open the overlay.
pub(super) fn evaluate_renderer_toggle(
    active_app: Option<AppId>,
    session_app: AppId,
    enabled: bool,
    open: bool,
) -> ToggleDecision {
    if !open {
        return ToggleDecision::Close;
    }
    if active_app != Some(session_app) {
        return ToggleDecision::Ignore(UnsupportedPath::MismatchedSession);
    }
    if !enabled {
        return ToggleDecision::Ignore(UnsupportedPath::DisabledForGame);
    }
    ToggleDecision::Allow
}

/// A renderer restart has the same game launch; a new launch or account
/// retires even a same-AppId achievement identity.
#[derive(Clone, Copy)]
pub(super) enum PresentationBoundary {
    LaunchOrAccount,
    Renderer,
}

/// One retirement path for launch, account and renderer generations. It must not
/// focus a native window (which may now belong to a different game).
pub(super) fn retire_presentation(
    app: AppId, boundary: PresentationBoundary,
    notices: &mut super::achievement_notifications::Notifications,
    receipts: &mut super::screenshot_receipts::ReceiptLog,
    (focused, had_focus, game_window): (&mut bool, &mut bool, &mut isize),
) {
    match boundary {
        PresentationBoundary::LaunchOrAccount => notices.start(app),
        PresentationBoundary::Renderer => notices.restart_renderer(app),
    }
    receipts.clear();
    *focused = false;
    *had_focus = false;
    *game_window = 0;
}

/// Panel open/pin/opacity state strictly scoped to the active running AppID.
pub(super) struct PanelScope {
    active_app: Option<AppId>,
    epoch: u64,
    wins: [WinState; Win::ALL.len()],
    last_active_panel: Win,
}

impl PanelScope {
    pub(super) fn new() -> Self {
        Self {
            active_app: None,
            epoch: 0,
            wins: Self::default_wins(),
            last_active_panel: Win::Overview,
        }
    }

    fn default_wins() -> [WinState; Win::ALL.len()] {
        let closed = WinState {
            open: false,
            pinned: false,
            opacity: DEFAULT_OPACITY,
        };
        let mut wins = [closed; Win::ALL.len()];
        // Like Steam: the game overview and friends open by default.
        wins[Win::Overview as usize].open = true;
        wins[Win::Friends as usize].open = true;
        wins
    }

    pub(super) fn session_id(&self) -> (Option<AppId>, u64) {
        (self.active_app, self.epoch)
    }

    /// Bind panel state to `app_id`. Returns true if the active game changed
    /// and all pinned panels, opacities, and window IDs were reset.
    pub(super) fn begin_game(&mut self, app_id: AppId) -> bool {
        if app_id == 0 {
            self.end_game();
            return true;
        }
        if self.active_app == Some(app_id) {
            return false;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.active_app = Some(app_id);
        self.wins = Self::default_wins();
        self.last_active_panel = Win::Overview;
        true
    }

    /// Clear active game ownership and reset every panel so no pinned panel or
    /// custom opacity can leak onto the launcher or the next game.
    pub(super) fn end_game(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.active_app = None;
        self.wins = Self::default_wins();
        self.last_active_panel = Win::Overview;
    }

    pub(super) fn clear_for_account(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        for (state, default) in self.wins.iter_mut().zip(Self::default_wins()) {
            // Preserve visibility only for the base panels. Every other panel
            // is transient, including any newly added to the default table.
            let open = state.open && default.open;
            *state = WinState { open, ..default };
        }
        self.last_active_panel = Win::Overview;
    }

    #[cfg(test)]
    pub(super) fn active_panel(&self) -> Win {
        self.last_active_panel
    }

    pub(super) fn set_active_panel(&mut self, win: Win) {
        self.last_active_panel = win;
    }

    pub(super) fn get(&self, win: Win) -> WinState {
        self.wins[win as usize]
    }

    pub(super) fn get_mut(&mut self, win: Win) -> &mut WinState {
        &mut self.wins[win as usize]
    }

    pub(super) fn show_panel(&mut self, win: Win) {
        self.wins[win as usize].open = true;
        self.last_active_panel = win;
    }

    pub(super) fn close_panel(&mut self, win: Win) {
        let state = &mut self.wins[win as usize];
        state.open = false;
        state.pinned = false;
        state.opacity = DEFAULT_OPACITY;
        if self.last_active_panel == win {
            self.last_active_panel = Win::ALL
                .iter()
                .copied()
                .find(|&w| self.wins[w as usize].open)
                .unwrap_or(Win::Overview);
        }
    }

    pub(super) fn can_pin(&self, enabled: bool, win: Win) -> bool {
        self.active_app.is_some() && enabled && win != Win::Pages
    }

    pub(super) fn set_pinned(&mut self, enabled: bool, win: Win, pinned: bool) {
        self.wins[win as usize].pinned = pinned && self.can_pin(enabled, win);
    }

    pub(super) fn set_opacity(&mut self, win: Win, opacity: f32) {
        self.wins[win as usize].opacity = sanitize_opacity(opacity);
    }

    /// Adjust `win`'s pinned opacity by `delta`, clamping strictly to
    /// `[MIN_OPACITY, MAX_OPACITY]` and ignoring non-finite deltas (`NaN`/`Inf`).
    pub(super) fn step_opacity(&mut self, win: Win, delta: f32) -> f32 {
        let current = sanitize_opacity(self.wins[win as usize].opacity);
        let next = if delta.is_finite() {
            ((current + delta) * 1000.0).round() / 1000.0
        } else {
            current
        };
        let clamped = sanitize_opacity(next);
        self.wins[win as usize].opacity = clamped;
        clamped
    }

    pub(super) fn toggle_active_pin(&mut self, enabled: bool) -> bool {
        let win = self.last_active_panel;
        if !self.can_pin(enabled, win) {
            self.wins[win as usize].pinned = false;
            return false;
        }
        self.wins[win as usize].open = true;
        let next = !self.wins[win as usize].pinned;
        self.wins[win as usize].pinned = next;
        next
    }

    pub(super) fn step_active_opacity(&mut self, delta: f32) -> f32 {
        let win = self.last_active_panel;
        self.step_opacity(win, delta)
    }

    pub(super) fn active_pin_opacity(&self, enabled: bool) -> (bool, f32) {
        let win = self.last_active_panel;
        let state = self.wins[win as usize];
        let pinned = self.can_pin(enabled, win) && state.open && state.pinned;
        (pinned, sanitize_opacity(state.opacity))
    }

    pub(super) fn is_panel_visible(&self, enabled: bool, overlay_open: bool, has_chat: bool, win: Win) -> bool {
        let state = self.wins[win as usize];
        if !state.open {
            return false;
        }
        if overlay_open {
            return true;
        }
        self.active_app.is_some() && enabled && state.pinned && (win != Win::Chat || has_chat)
    }

    pub(super) fn any_pinned(&self, enabled: bool, has_chat: bool) -> bool {
        self.active_app.is_some()
            && enabled
            && Win::ALL.iter().any(|&w| {
                let s = self.wins[w as usize];
                s.open && s.pinned && (w != Win::Chat || has_chat)
            })
    }

    pub(super) fn effective_opacity(&self, overlay_open: bool, win: Win) -> f32 {
        if overlay_open {
            MAX_OPACITY
        } else {
            sanitize_opacity(self.wins[win as usize].opacity)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m44r_panel_boundary_retires_all_temporary_panels_without_ending_the_game() {
        let mut scope = PanelScope::new();
        assert!(scope.begin_game(7));
        let before = scope.session_id();
        for win in Win::ALL {
            scope.show_panel(win);
            scope.set_pinned(true, win, true);
            scope.set_opacity(win, 0.35);
        }
        scope.close_panel(Win::Overview);
        scope.set_active_panel(Win::Controller);
        assert_eq!(scope.active_pin_opacity(true), (true, 0.35));
        assert!(scope.is_panel_visible(true, false, false, Win::Controller));
        assert!(scope.is_panel_visible(true, true, true, Win::Pages));

        // The existing account and renderer retirement entries share this
        // panel reset. Keep the game binding; do not keep its transient UI.
        scope.clear_for_account();
        assert_eq!(scope.session_id(), (Some(7), before.1.wrapping_add(1)));
        assert_eq!(scope.active_panel(), Win::Overview);
        assert!(!scope.any_pinned(true, true));
        for win in Win::ALL {
            let state = scope.get(win);
            assert!(!state.pinned, "{win:?} carried a pin across the boundary");
            assert_eq!(state.opacity, DEFAULT_OPACITY, "{win:?} carried custom opacity");
            assert!(!scope.is_panel_visible(true, false, true, win));
            // Friends was open and Overview was closed. The established
            // account/renderer boundary keeps these two base toggles.
            assert_eq!(
                scope.is_panel_visible(true, true, true, win),
                win == Win::Friends,
                "{win:?} unexpectedly visible on the next overlay open",
            );
        }

        assert!(!scope.begin_game(7), "refreshing the game binding must not restore the old panel");
        assert!(!scope.get(Win::Controller).open);
        scope.show_panel(Win::Controller);
        assert_eq!(scope.active_pin_opacity(true), (false, DEFAULT_OPACITY));
        assert!(scope.toggle_active_pin(true), "the current user can explicitly pin it again");
        assert!(scope.is_panel_visible(true, false, false, Win::Controller));
    }

    #[test]
    fn m44r_same_app_launch_starts_clean_but_ordinary_back_keeps_explicit_pin() {
        let mut scope = PanelScope::new();
        assert!(scope.begin_game(7));

        // Both the immediate same-AppId replacement and an explicit exit
        // followed by a new start use this end-then-begin panel transition.
        for explicit_exit in [false, true] {
            let before = scope.session_id();
            scope.show_panel(Win::Notes);
            assert!(scope.toggle_active_pin(true));
            assert_eq!(scope.step_active_opacity(-OPACITY_STEP), 0.75);
            scope.show_panel(Win::Controller);
            scope.set_opacity(Win::Controller, 0.30);
            assert!(!scope.get(Win::Controller).pinned);

            // Back hides only unpinned panels in the current launch; reopening
            // within that launch keeps the layout, but paints at full opacity.
            assert!(scope.is_panel_visible(true, false, false, Win::Notes));
            assert_eq!(scope.effective_opacity(false, Win::Notes), 0.75);
            assert!(!scope.is_panel_visible(true, false, false, Win::Controller));
            assert!(!scope.begin_game(7), "a same-launch binding refresh is not a relaunch");
            assert_eq!(scope.session_id(), before);
            assert!(scope.is_panel_visible(true, true, false, Win::Controller));
            assert_eq!(scope.effective_opacity(true, Win::Notes), MAX_OPACITY);
            assert_eq!(scope.effective_opacity(false, Win::Notes), 0.75);

            scope.end_game();
            if explicit_exit {
                assert_eq!(scope.session_id().0, None);
                assert!(!scope.any_pinned(true, true));
                assert!(!scope.is_panel_visible(true, false, true, Win::Notes));
                assert!(!scope.can_pin(true, Win::Notes), "a launcher preview cannot pin");
            }
            assert!(scope.begin_game(7));
            assert_eq!(scope.session_id().0, Some(7));
            assert_ne!(scope.session_id(), before);
            assert_eq!(scope.active_panel(), Win::Overview);
            for win in Win::ALL {
                assert_eq!(
                    scope.is_panel_visible(true, true, true, win),
                    matches!(win, Win::Overview | Win::Friends),
                    "{win:?} inherited a previous launch's visibility",
                );
                assert!(!scope.is_panel_visible(true, false, true, win));
                assert!(!scope.get(win).pinned);
                assert_eq!(scope.get(win).opacity, DEFAULT_OPACITY);
            }
        }
    }

    #[test]
    fn m47f_switch_revokes_old_panel_and_renderer_edges_but_allows_a_fresh_game() {
        use super::super::{active_overlay_renderer, renderer_close_returns_focus};
        let mut panels = PanelScope::new();
        assert!(panels.begin_game(7));
        let old_epoch = panels.session_id();
        panels.show_panel(Win::Screenshots);
        assert!(panels.toggle_active_pin(true));
        assert_eq!(panels.step_active_opacity(-OPACITY_STEP), 0.75);
        assert!(!panels.begin_game(7));
        assert_eq!(panels.session_id(), old_epoch);
        assert!(panels.is_panel_visible(true, false, false, Win::Screenshots));

        // The lifecycle may deliver the actor and overlay sides of the switch
        // in either order. No renderer is current while those sides disagree.
        for (overlay, actor) in [(Some(7), Some(8)), (Some(8), Some(7)), (None, Some(7))] {
            let unsettled = active_overlay_renderer(overlay, actor);
            assert_eq!(unsettled, None);
            assert_eq!(
                evaluate_renderer_toggle(unsettled, 7, true, true),
                ToggleDecision::Ignore(UnsupportedPath::MismatchedSession),
            );
            assert!(!renderer_close_returns_focus(true, unsettled, 7));
        }

        assert!(panels.begin_game(8));
        assert_ne!(panels.session_id(), old_epoch);
        assert_eq!(panels.active_panel(), Win::Overview);
        assert!(!panels.get(Win::Screenshots).open);
        assert_eq!(panels.get(Win::Screenshots).opacity, DEFAULT_OPACITY);
        assert!(!panels.any_pinned(true, false));
        let current = active_overlay_renderer(Some(8), Some(8));
        assert_eq!(
            evaluate_manual_toggle(false, current, true, Some((7, true))),
            ToggleDecision::Ignore(UnsupportedPath::MismatchedSession),
        );
        assert!(!renderer_close_returns_focus(true, current, 7));
        assert_eq!(evaluate_renderer_toggle(current, 8, true, true), ToggleDecision::Allow);
        assert!(renderer_close_returns_focus(true, current, 8));
        assert_eq!(
            evaluate_renderer_toggle(current, 8, false, true),
            ToggleDecision::Ignore(UnsupportedPath::DisabledForGame),
        );
    }

    #[test]
    fn m47f_screenshot_binding_cannot_be_restamped_for_a_same_app_relaunch() {
        use super::super::screenshot_receipts::{CaptureKey, RendererCaptureOwner};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let later = now + Duration::from_millis(1);
        // No real account, renderer process, capture or input is created.
        let owner = RendererCaptureOwner { steam_id: 76561197960265739, launch_epoch: 1, login_generation: 1 };
        let account = model::account_id(owner.steam_id);
        let old_ctx = egui::Context::default();
        let new_ctx = egui::Context::default();
        let original = CaptureKey::for_admitted_renderer(7, account, Some((7, now)), true, true).unwrap();
        assert_eq!(original.bind_renderer(&old_ctx, owner), Some(original));
        assert_eq!(CaptureKey::bound_renderer(&old_ctx, owner), Some(original));
        assert!(original.is_current(account, Some((7, now))));
        assert!(CaptureKey::for_admitted_renderer(7, account, Some((7, now)), true, false).is_none());
        assert!(CaptureKey::for_admitted_renderer(7, account, Some((7, now)), false, true).is_none());

        for (game, launch, next_owner) in [
            (8, later, owner),
            (7, later, owner),
            (7, later, RendererCaptureOwner { launch_epoch: 2, ..owner }),
            (7, later, RendererCaptureOwner { login_generation: 2, ..owner }),
        ] {
            let current = Some((game, launch));
            let new_key = CaptureKey::for_admitted_renderer(game, account, current, true, true).unwrap();
            assert!(!original.is_current(account, current));
            assert_eq!(new_key.bind_renderer(&old_ctx, next_owner), None);
            if next_owner != owner {
                assert_eq!(CaptureKey::bound_renderer(&old_ctx, next_owner), None);
            }
        }
        let replacement = CaptureKey::for_admitted_renderer(7, account, Some((7, later)), true, true).unwrap();
        assert_eq!(CaptureKey::bound_renderer(&new_ctx, owner), None);
        assert_eq!(replacement.bind_renderer(&new_ctx, owner), Some(replacement));
        assert!(replacement.is_current(account, Some((7, later))));
        assert!(!replacement.is_current(account + 1, Some((7, later))));
        assert!(!replacement.is_current(account, None));
    }

    // The normal receipt boundary requires a completed nonempty file. Keep
    // the synthetic image alive in a private temp directory for each test.
    fn saved_shot_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.png");
        image::RgbImage::new(1, 1).save(&path).unwrap();
        (dir, path)
    }

    #[test]
    fn g13_overlay_session_isolation_clears_achievements_and_receipts_on_exit_or_switch() {
        use super::super::{achievement_notifications::Notifications, screenshot_receipts::ReceiptLog};
        let mut notices = Notifications::default();
        let mut receipts = ReceiptLog::default();
        let ctx = egui::Context::default();
        let (_dir, saved) = saved_shot_fixture();
        for (active, next) in [(7, 0), (7, 8), (7, 7)] { // Exit, switch, same-app generation.
            notices.start(active);
            notices.enqueue_stored(active, &[model::Achievement { unlocked: true, ..Default::default() }]);
            notices.update(true, &ctx);
            assert!(!receipts.record_saved(active, 11, None), "a pathless ack is not a save");
            assert!(receipts.latest_for(active, 11).is_none());
            assert!(receipts.record_saved(active, 11, Some(saved.clone())));
            assert!(receipts.latest_for(active, 12).is_none(), "the same game cannot expose another account's receipt");
            let (mut focused, mut had, mut window) = (true, true, 42);
            assert!(notices.visible() && receipts.latest_for(active, 11).is_some());
            retire_presentation(next, PresentationBoundary::LaunchOrAccount,
                &mut notices, &mut receipts, (&mut focused, &mut had, &mut window));
            assert!(!notices.visible() && receipts.latest_for(active, 11).is_none());
            assert!(receipts.latest_for(next, 12).is_none());
            assert_eq!((focused, had, window), (false, false, 0));
            notices.update(true, &ctx);
            assert!(!notices.visible());
        }
    }

    #[test]
    fn w52_achievement_queue_renderer_boundary_keeps_same_launch_delivery_only() {
        use super::super::{achievement_notifications::Notifications, screenshot_receipts::ReceiptLog};
        let mut notices = Notifications::default();
        let mut receipts = ReceiptLog::default();
        let ctx = egui::Context::default();
        let unlocked = model::Achievement { name: "Synthetic game A".into(),
            icon: "game-a-art".into(), unlocked: true, ..Default::default() };
        let (mut focused, mut had, mut window) = (true, true, 42);
        notices.start(7);
        notices.enqueue_stored(7, &[unlocked.clone()]);
        notices.update(true, &ctx);
        let (_dir, saved) = saved_shot_fixture();
        assert!(receipts.record_saved(7, 11, Some(saved)));
        assert!(notices.visible() && receipts.latest_for(7, 11).is_some());

        retire_presentation(7, PresentationBoundary::Renderer, &mut notices,
            &mut receipts, (&mut focused, &mut had, &mut window));
        assert!(!notices.visible() && receipts.latest_for(7, 11).is_none());
        assert_eq!((focused, had, window), (false, false, 0));
        notices.enqueue_stored(7, &[unlocked.clone()]);
        notices.update(true, &ctx);
        assert!(!notices.visible(), "same-launch renderer recovery may not replay a retired card");
        let independent = model::Achievement { name: "Fresh unlock".into(),
            icon: "new-art".into(), ..unlocked.clone() };
        notices.enqueue_stored(7, &[independent]);
        notices.update(true, &ctx);
        assert!(notices.visible());

        retire_presentation(7, PresentationBoundary::LaunchOrAccount, &mut notices,
            &mut receipts, (&mut focused, &mut had, &mut window));
        notices.enqueue_stored(7, &[unlocked.clone()]);
        notices.update(true, &ctx);
        assert!(notices.visible(), "real same-AppId relaunch has a new delivery identity");
        retire_presentation(0, PresentationBoundary::LaunchOrAccount, &mut notices,
            &mut receipts, (&mut focused, &mut had, &mut window));
        retire_presentation(7, PresentationBoundary::Renderer, &mut notices,
            &mut receipts, (&mut focused, &mut had, &mut window));
        notices.enqueue_stored(7, &[unlocked]);
        notices.update(true, &ctx);
        assert!(!notices.visible(), "renderer alone cannot resurrect a retired account session");
    }

    #[test]
    fn switching_or_exiting_games_resets_pinned_panels_opacity_and_window_epoch() {
        let mut scope = PanelScope::new();
        // Launcher preview cannot pin panels.
        assert!(!scope.can_pin(true, Win::Friends));
        scope.set_pinned(true, Win::Friends, true);
        assert!(!scope.get(Win::Friends).pinned);
        assert!(!scope.any_pinned(true, false));

        // Game A pins panels and lowers opacity.
        assert!(scope.begin_game(440));
        let epoch_a = scope.session_id();
        scope.show_panel(Win::Notes);
        scope.set_pinned(true, Win::Notes, true);
        scope.set_opacity(Win::Notes, 0.35);
        scope.set_pinned(true, Win::Overview, true);
        scope.set_opacity(Win::Overview, 0.40);
        assert!(scope.any_pinned(true, false));
        assert!(scope.is_panel_visible(true, false, false, Win::Notes));
        assert!(!scope.is_panel_visible(false, false, false, Win::Notes));
        assert_eq!(scope.effective_opacity(false, Win::Notes), 0.35);
        assert_eq!(scope.effective_opacity(true, Win::Notes), MAX_OPACITY);

        // Re-notifying the same game keeps its state intact.
        assert!(!scope.begin_game(440));
        assert_eq!(scope.session_id(), epoch_a);
        assert!(scope.get(Win::Notes).pinned);

        // Switching to Game B isolates panels, unpins everything, and resets opacity.
        assert!(scope.begin_game(730));
        let epoch_b = scope.session_id();
        assert_ne!(epoch_a, epoch_b);
        assert!(!scope.any_pinned(true, true));
        for win in Win::ALL {
            let state = scope.get(win);
            assert!(!state.pinned, "{win:?} leaked pin into next game");
            assert_eq!(state.opacity, DEFAULT_OPACITY, "{win:?} leaked opacity into next game");
        }
        assert!(!scope.get(Win::Notes).open);

        // Exiting Game B leaves no pinned panels on the launcher.
        scope.set_pinned(true, Win::Friends, true);
        scope.set_opacity(Win::Friends, 0.25);
        assert!(scope.any_pinned(true, false));
        scope.end_game();
        assert_ne!(scope.session_id(), epoch_b);
        assert!(!scope.any_pinned(true, true));
        assert!(!scope.is_panel_visible(true, false, false, Win::Friends));
        assert_eq!(scope.get(Win::Friends).opacity, DEFAULT_OPACITY);
    }

    #[test]
    fn opacity_is_clamped_and_sanitized_against_non_finite_values() {
        assert_eq!(sanitize_opacity(0.0), MIN_OPACITY);
        assert_eq!(sanitize_opacity(-1.5), MIN_OPACITY);
        assert_eq!(sanitize_opacity(2.5), MAX_OPACITY);
        assert_eq!(sanitize_opacity(f32::NAN), DEFAULT_OPACITY);
        assert_eq!(sanitize_opacity(f32::INFINITY), DEFAULT_OPACITY);
        assert_eq!(sanitize_opacity(0.6), 0.6);
    }

    #[test]
    fn manual_and_renderer_toggles_reject_stale_disabled_or_mismatched_sessions() {
        // Closing an already-open overlay is always permitted so input is never stuck.
        assert_eq!(evaluate_manual_toggle(true, Some(1), false, Some((2, false))), ToggleDecision::Close);
        assert_eq!(evaluate_renderer_toggle(Some(1), 2, false, false), ToggleDecision::Close);

        // Disabled game blocks opening on both paths.
        assert_eq!(
            evaluate_manual_toggle(false, Some(1), false, Some((1, true))),
            ToggleDecision::Ignore(UnsupportedPath::DisabledForGame)
        );
        assert_eq!(
            evaluate_renderer_toggle(Some(1), 1, false, true),
            ToggleDecision::Ignore(UnsupportedPath::DisabledForGame)
        );

        // Late toggle from a different or exited game never opens over another game or launcher.
        assert_eq!(
            evaluate_renderer_toggle(Some(2), 1, true, true),
            ToggleDecision::Ignore(UnsupportedPath::MismatchedSession)
        );
        assert_eq!(
            evaluate_renderer_toggle(None, 1, true, true),
            ToggleDecision::Ignore(UnsupportedPath::MismatchedSession)
        );
        assert_eq!(
            evaluate_manual_toggle(false, Some(2), true, Some((1, true))),
            ToggleDecision::Ignore(UnsupportedPath::MismatchedSession)
        );
        assert_eq!(
            evaluate_manual_toggle(false, None, true, Some((1, true))),
            ToggleDecision::Ignore(UnsupportedPath::MismatchedSession)
        );
        assert_eq!(
            evaluate_manual_toggle(false, Some(1), true, Some((1, false))),
            ToggleDecision::Ignore(UnsupportedPath::DisconnectedSession)
        );

        // Active matching game and clean preview/fallback paths work normally.
        assert_eq!(evaluate_manual_toggle(false, None, false, None), ToggleDecision::Allow);
        assert_eq!(evaluate_manual_toggle(false, Some(1), true, None), ToggleDecision::Allow);
        assert_eq!(evaluate_manual_toggle(false, Some(1), true, Some((1, true))), ToggleDecision::Allow);
        assert_eq!(evaluate_renderer_toggle(Some(1), 1, true, true), ToggleDecision::Allow);

        // Unsupported paths have non-empty user-facing messages.
        assert!(!UnsupportedPath::DisabledForGame.message().is_empty());
        assert!(!UnsupportedPath::MismatchedSession.message().is_empty());
        assert!(!UnsupportedPath::DisconnectedSession.message().is_empty());
        assert!(!UnsupportedPath::UnsupportedGraphicsApi.message().is_empty());
    }

    #[test]
    fn core_panels_expose_pinning_persist_opacity_and_fallback_notice_tracks_renderer() {
        let mut scope = PanelScope::new();
        assert!(fallback_banner_notice(None, false).is_none());
        assert!(fallback_banner_notice(Some(570), true).is_none());
        let notice = fallback_banner_notice(Some(570), false).expect("fallback notice when renderer unavailable");
        assert_eq!(notice, UnsupportedPath::UnsupportedGraphicsApi.message());
        assert!(!notice.is_empty());

        assert!(scope.begin_game(570));
        assert!(!scope.can_pin(true, Win::Pages));
        for (idx, win) in [Win::Overview, Win::Achievements, Win::Notes, Win::Friends, Win::Chat].into_iter().enumerate() {
            assert!(scope.can_pin(true, win), "{win:?} should be pinnable during an active game");
            scope.show_panel(win);
            scope.set_pinned(true, win, true);
            let opacity = 0.30 + idx as f32 * 0.10;
            scope.set_opacity(win, opacity);
            assert_eq!(scope.effective_opacity(true, win), MAX_OPACITY);
            assert!((scope.effective_opacity(false, win) - opacity).abs() < 1e-6);
            // Unpinning and re-pinning within the same session preserves the configured opacity.
            scope.set_pinned(true, win, false);
            scope.set_pinned(true, win, true);
            assert!((scope.effective_opacity(false, win) - opacity).abs() < 1e-6);
        }
        assert!(scope.any_pinned(true, true));
    }

    #[test]
    fn step_opacity_clamps_bounds_and_ignores_non_finite_deltas() {
        let mut scope = PanelScope::new();
        assert!(scope.begin_game(440));
        scope.show_panel(Win::Notes);
        assert_eq!(scope.active_panel(), Win::Notes);

        let down = scope.step_opacity(Win::Notes, -OPACITY_STEP);
        assert!((down - 0.75).abs() < 1e-6);

        // Non-finite deltas preserve current opacity cleanly.
        assert!((scope.step_opacity(Win::Notes, f32::NAN) - 0.75).abs() < 1e-6);
        assert!((scope.step_opacity(Win::Notes, f32::INFINITY) - 0.75).abs() < 1e-6);
        assert!((scope.step_opacity(Win::Notes, f32::NEG_INFINITY) - 0.75).abs() < 1e-6);

        // Stepping beyond min/max clamps strictly to [MIN_OPACITY, MAX_OPACITY].
        assert_eq!(scope.step_opacity(Win::Notes, -10.0), MIN_OPACITY);
        assert_eq!(scope.step_opacity(Win::Notes, 10.0), MAX_OPACITY);
    }

    #[test]
    fn active_panel_and_pin_toggle_reset_across_game_and_account_switches() {
        let mut scope = PanelScope::new();
        assert_eq!(scope.active_panel(), Win::Overview);
        // Without an active game, toggling pin is rejected.
        assert!(!scope.toggle_active_pin(true));
        assert_eq!(scope.active_pin_opacity(true), (false, DEFAULT_OPACITY));

        assert!(scope.begin_game(440));
        scope.show_panel(Win::Achievements);
        assert_eq!(scope.active_panel(), Win::Achievements);
        assert!(scope.toggle_active_pin(true));
        assert_eq!(scope.step_active_opacity(-OPACITY_STEP), 0.75);
        assert_eq!(scope.active_pin_opacity(true), (true, 0.75));
        // Unpin via toggle.
        assert!(!scope.toggle_active_pin(true));
        assert_eq!(scope.active_pin_opacity(true), (false, 0.75));
        // Re-pin then clear for account: active panel and pin/opacity reset.
        assert!(scope.toggle_active_pin(true));
        scope.clear_for_account();
        assert_eq!(scope.active_panel(), Win::Overview);
        assert_eq!(scope.active_pin_opacity(true), (false, DEFAULT_OPACITY));

        // Switch to another game resets active_panel to Overview.
        scope.show_panel(Win::Notes);
        assert_eq!(scope.active_panel(), Win::Notes);
        assert!(scope.begin_game(730));
        assert_eq!(scope.active_panel(), Win::Overview);
        assert_eq!(scope.active_pin_opacity(true), (false, DEFAULT_OPACITY));

        // End game resets active_panel to Overview.
        scope.show_panel(Win::Friends);
        assert_eq!(scope.active_panel(), Win::Friends);
        scope.end_game();
        assert_eq!(scope.active_panel(), Win::Overview);
    }

    #[test]
    fn timer_panel_is_pinnable_and_isolated_across_game_and_account_switches() {
        let mut scope = PanelScope::new();
        // Launcher preview cannot pin Timer.
        assert!(!scope.can_pin(true, Win::Timer));
        scope.set_pinned(true, Win::Timer, true);
        assert!(!scope.get(Win::Timer).pinned);

        // During Game A, Timer can be shown, pinned, and stepped within [0.20, 1.0].
        assert!(scope.begin_game(570));
        assert!(scope.can_pin(true, Win::Timer));
        scope.show_panel(Win::Timer);
        assert_eq!(scope.active_panel(), Win::Timer);
        scope.set_pinned(true, Win::Timer, true);
        assert_eq!(scope.step_opacity(Win::Timer, -0.45), 0.40);
        assert_eq!(scope.step_opacity(Win::Timer, f32::NAN), 0.40);
        assert!(scope.is_panel_visible(true, false, false, Win::Timer));
        assert_eq!(scope.effective_opacity(false, Win::Timer), 0.40);

        // Account switch closes, unpins, and resets Timer opacity.
        scope.clear_for_account();
        assert!(!scope.get(Win::Timer).open);
        assert!(!scope.get(Win::Timer).pinned);
        assert_eq!(scope.get(Win::Timer).opacity, DEFAULT_OPACITY);

        // Re-open and pin Timer, then switch to Game B: must not leak.
        scope.show_panel(Win::Timer);
        scope.set_pinned(true, Win::Timer, true);
        scope.set_opacity(Win::Timer, 0.25);
        assert!(scope.begin_game(730));
        assert!(!scope.get(Win::Timer).open);
        assert!(!scope.get(Win::Timer).pinned);
        assert_eq!(scope.get(Win::Timer).opacity, DEFAULT_OPACITY);

        // Re-open and pin Timer, then end_game: must not leak onto launcher.
        scope.show_panel(Win::Timer);
        scope.set_pinned(true, Win::Timer, true);
        scope.end_game();
        assert!(!scope.get(Win::Timer).open);
        assert!(!scope.get(Win::Timer).pinned);
        assert!(!scope.is_panel_visible(true, false, false, Win::Timer));
    }
}
