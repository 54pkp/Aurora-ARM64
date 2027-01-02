//! Read-only local support projection. Never put a worker's diagnostic body,
//! path, link, account identifier or arguments on this page.
use super::*;
use client::{LaunchOutcome, LaunchPhase, LaunchScope};
use crate::offline_ui::OfflinePlayRecovery;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InstallIssue {
    Incomplete,
    Update,
    FolderUnavailable,
    FolderUnconfirmed,
    Unconfirmed,
}

impl InstallIssue {
    pub(super) fn project(install: Option<InstallState>, found: Option<bool>) -> Option<Self> {
        match install {
            Some(InstallState::Downloading) => Some(Self::Incomplete),
            Some(InstallState::UpdateRequired) if found != Some(false) => Some(Self::Update),
            Some(InstallState::Installed | InstallState::UpdateRequired) => match found {
                Some(true) => None,
                Some(false) => Some(Self::FolderUnavailable),
                None => Some(Self::FolderUnconfirmed),
            },
            None | Some(InstallState::Unknown) => Some(Self::Unconfirmed),
        }
    }

    pub(super) fn advice(self) -> &'static str {
        match self {
            Self::Incomplete => super::advice(Some(InstallState::Downloading), None),
            Self::Update => super::advice(Some(InstallState::UpdateRequired), None),
            Self::FolderUnavailable => super::advice(Some(InstallState::Installed), Some(false)),
            Self::FolderUnconfirmed | Self::Unconfirmed => super::advice(None, None),
        }
    }
}

/// The state reducer accepts only the current worker-issued turn. The Support
/// page additionally gates that readback to its own exact owner, epoch and app.
pub(super) fn launch_failure<'a>(
    state: &'a client::State,
    owner: SteamId,
    app: AppId,
) -> Option<(LaunchScope, &'a str)> {
    let scope = state.launch_scope?;
    if state.phase != client::state::Phase::LoggedIn
        || owner == 0
        || owner != state.steam_id
        || scope.owner != owner
        || state.launch_epoch == 0
        || scope.login_epoch != state.launch_epoch
        || app == 0
        || scope.app_id != app
        || scope.turn == 0
        || scope.phase == LaunchPhase::Cloud
    {
        return None;
    }
    let LaunchOutcome::Failed(message) = state.launch_outcome.as_ref()? else {
        return None;
    };
    let recovery = OfflinePlayRecovery::from_reason(message);
    if !state.online() && !recovery.is_some_and(|kind| kind.matches_phase(scope.phase)) {
        // Do not expose arbitrary offline failures, or turn an untouched
        // offline/cached game into a missing-license diagnostic.
        return None;
    }
    // A recognizable string at the wrong stage remains a generic failure.
    let raw = if recovery.is_some_and(|kind| !kind.matches_phase(scope.phase)) {
        ""
    } else {
        message.as_str()
    };
    Some((scope, raw))
}

/// Recognize only fixed producer prefixes. Do not scan arbitrary arguments,
/// paths or later lines for diagnostic keywords, and never forward raw text.
pub(super) fn launch_advice(raw: &str) -> Option<&'static str> {
    if let Some(kind) = OfflinePlayRecovery::from_reason(raw) {
        return Some(kind.advice());
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| raw.starts_with(*prefix));
    let copy = if raw.starts_with("The selected Proton version requires a missing Steam Linux Runtime.") {
        t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.")
    } else if raw.starts_with("The Steam Linux Runtime entry point is not executable.") {
        t!("The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.")
    } else if starts(&[
        "The selected Proton version '",
        "The selected Proton version is unavailable.",
        "The Proton version '",
        "Selected compatibility tool '",
        "Saved compatibility tool ",
        "No compatible Proton installation was found.",
    ]) {
        t!("The selected Proton version is unavailable. Check Compatibility or choose Automatic.")
    } else if starts(&[
        "The game folder is unavailable.",
        "The selected removable library is unavailable.",
        "Storage changed. Select the library again.",
    ]) {
        InstallIssue::FolderUnavailable.advice()
    } else if starts(&[
        "The game executable is missing.",
        "No installed game executable matches the available launch options.",
    ]) {
        t!("The game executable is missing. Verify the game files.")
    } else if starts(&[
        "The Proton prefix is unavailable.",
        "Cannot inspect the Proton prefix.",
        "The Proton prefix contains an invalid registry file",
    ]) {
        t!("The Proton prefix is unavailable. Check free space and write access to the game library.")
    } else {
        return None;
    };
    Some(copy)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GameBinding {
    owner: SteamId,
    app: AppId,
    login: u64,
    game: u64,
}

impl GameBinding {
    fn current(state: &client::State, owner: SteamId, app: Option<AppId>) -> Option<Self> {
        let app = app.filter(|&id| id != 0)?;
        (super::super::super::identity::viewer(state) == Some(owner)
            && state.playing == Some(app)
            && state.launch_epoch != 0
            && state.playing_revision != 0)
            .then_some(Self { owner, app, login: state.launch_epoch, game: state.playing_revision })
    }
}

/// Presentation state for one page visit only. Once its binding is lost,
/// only leaving and explicitly opening support again can acquire a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GameVisit {
    visit: u64,
    binding: Option<GameBinding>,
    pub(super) details: bool,
}

impl GameVisit {
    pub(super) fn observe(
        previous: Option<Self>, visit: u64, state: &client::State, owner: SteamId, app: Option<AppId>,
    ) -> Self {
        let binding = GameBinding::current(state, owner, app);
        match previous.filter(|old| old.visit == visit) {
            Some(old) if old.binding == binding => old,
            Some(_) => Self { visit, binding: None, details: false },
            None => Self { visit, binding, details: false },
        }
    }

    pub(super) fn app(self) -> Option<AppId> {
        self.binding.map(|b| b.app)
    }

    pub(super) fn belongs_to(self, visit: u64) -> bool {
        self.visit == visit
    }
}

/// Identity for an inline panel, not a credential or capability. A different
/// visit/account/app/readback must never inherit an open panel or its buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Panel {
    pub(super) scope: (SteamId, Option<AppId>),
    pub(super) epoch: u64,
    pub(super) visit: u64,
    pub(super) install: Option<InstallIssue>,
    pub(super) failure: Option<LaunchScope>,
}

impl Panel {
    pub(super) fn has_content(self) -> bool {
        self.install.is_some() || self.failure.is_some()
    }
}

pub(super) fn expanded(saved: Option<Panel>, live: Panel, active: bool) -> bool {
    active && saved == Some(live)
}

/// Presentation-only snapshot for the same continuously painted visit.
/// Navigation is bound to the visit, not to the continued presence of a
/// diagnostic result. Once retired, that result cannot be presented again
/// by this snapshot, even if a matching late receipt returns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OpenPanel {
    panel: Panel,
    pub(super) opener_fraction: Option<f32>,
    last_seen: u64,
    pub(super) returned: bool,
    retired: bool,
}

impl OpenPanel {
    pub(super) fn open_nonempty(panel: Panel, opener_fraction: Option<f32>, frame: u64) -> Option<Self> {
        panel.has_content().then(|| Self::open(panel, opener_fraction, frame))
    }

    pub(super) fn open(panel: Panel, opener_fraction: Option<f32>, frame: u64) -> Self {
        Self { panel, opener_fraction, last_seen: frame, returned: false, retired: false }
    }

    fn visit_current(self, live: Panel, active: bool, frame: u64) -> bool {
        active
            && self.panel.scope == live.scope
            && self.panel.epoch == live.epoch
            && self.panel.visit == live.visit
            && frame.checked_sub(self.last_seen).is_some_and(|age| age <= 1)
    }

    pub(super) fn current(self, live: Panel, active: bool, frame: u64) -> bool {
        !self.retired && self.visit_current(live, active, frame) && expanded(Some(self.panel), live, active)
    }

    /// Separate a presentation receipt from the page/visit that owns Back.
    /// The parent row stays registered after Back even if its old issue is gone.
    pub(super) fn observe(
        mut self, live: Panel, active: bool, frame: u64, back_latch: Option<bool>,
    ) -> Option<(Self, bool)> {
        if !self.visit_current(live, active, frame) || (!self.returned && back_latch.is_none()) {
            return None;
        }
        self.retired |= !self.current(live, active, frame);
        self.last_seen = frame;
        let returning = !self.returned && back_latch == Some(true);
        self.returned |= returning;
        Some((self, returning))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryPaint {
    Action,
    Scanning,
    Unavailable,
}

impl RetryPaint {
    pub(super) fn project(install: Option<InstallState>, found: Option<bool>, admissible: bool) -> Self {
        if !admissible {
            Self::Unavailable
        } else if can_recheck(install, found, false) {
            Self::Action
        } else if found.is_none() && install.is_some_and(super::complete_manifest) {
            Self::Scanning
        } else {
            Self::Unavailable
        }
    }
}

/// The retry row can retain focus while the fresh result cell is pending or
/// after it succeeds. This carries only navigation, never missing-folder proof.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetryAnchor {
    scope: (SteamId, Option<AppId>),
    epoch: u64,
    visit: u64,
    last_seen: u64,
    pub(super) fraction: Option<f32>,
    paint: RetryPaint,
    found: Option<bool>,
}

impl RetryAnchor {
    pub(super) fn new(panel: Panel, frame: u64, fraction: Option<f32>, paint: RetryPaint) -> Self {
        Self { scope: panel.scope, epoch: panel.epoch, visit: panel.visit, last_seen: frame, fraction,
            paint, found: Some(false) }
    }

    pub(super) fn relayout(&mut self, paint: RetryPaint, found: Option<bool>) -> bool {
        let changed = (self.paint, self.found) != (paint, found);
        (self.paint, self.found) = (paint, found);
        changed
    }

    pub(super) fn observe(mut self, panel: Panel, active: bool, frame: u64) -> Option<Self> {
        if !active || self.scope != panel.scope || self.epoch != panel.epoch || self.visit != panel.visit
            || !frame.checked_sub(self.last_seen).is_some_and(|age| age <= 1)
        {
            return None;
        }
        self.last_seen = frame;
        Some(self)
    }
}


/// Witness for an actually painted, actionable row. A page visit can retain
/// navigation during a scan, but that is not consent to retry a new result.
#[derive(Clone)]
pub(super) struct RetryOffer {
    panel: Panel,
    viewport: egui::ViewportId,
    frame: u64,
    row: Rect,
    result: std::sync::Weak<std::sync::OnceLock<InstalledRows>>,
    contact: Option<Rect>,
}

impl RetryOffer {
    pub(super) fn new(
        panel: Panel,
        ui: &Ui,
        row: Rect,
        result: &std::sync::Arc<std::sync::OnceLock<InstalledRows>>,
        contact: Option<Rect>,
    ) -> Option<Self> {
        row_reachable(row, ui.clip_rect(), ui.is_visible(), ui.is_sizing_pass(), ui.ctx().will_discard())
            .then(|| Self {
                panel,
                viewport: ui.ctx().viewport_id(),
                frame: ui.ctx().cumulative_frame_nr(),
                row,
                result: std::sync::Arc::downgrade(result),
                contact: contact.filter(|&origin| origin == row),
            })
    }

    pub(super) fn same_offer(
        &self,
        panel: Panel,
        ui: &Ui,
        result: &std::sync::Arc<std::sync::OnceLock<InstalledRows>>,
    ) -> bool {
        self.panel == panel
            && self.viewport == ui.ctx().viewport_id()
            && ui.ctx().cumulative_frame_nr().checked_sub(self.frame).is_some_and(|age| age <= 1)
            && self.result.ptr_eq(&std::sync::Arc::downgrade(result))
    }

    pub(super) fn was_painted(&self, ui: &Ui) -> bool {
        ui.ctx().cumulative_frame_nr().checked_sub(self.frame) == Some(1)
    }

    pub(super) fn dispatch(previous: Option<&Self>, ui: &Ui, pressed: bool, can_act: bool) -> bool {
        pressed && can_act && previous.is_some_and(|offered| offered.was_painted(ui))
    }

    // The logical focus key survives, but a release must have begun on this
    // exact result/visible row. Focus compares this witness to real hit geometry.
    pub(super) fn pointer_contact(&self, ui: &Ui) -> Option<Rect> {
        if ui.ctx().current_pass_index() != 0 {
            return self.contact;
        }
        let was_painted = self.was_painted(ui);
        ui.input(|input| {
            use egui::{Event, PointerButton, TouchPhase};
            let mut edges = input.raw.events.iter().filter_map(|event| match event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                    Some((*pos, *pressed))
                }
                _ => None,
            });
            if input.raw.events.iter().any(|event| matches!(event,
                Event::WindowFocused(false) | Event::Touch { phase: TouchPhase::Cancel, .. }))
            {
                return None;
            }
            match edges.next() {
                Some((pos, true)) if was_painted && self.row.contains(pos) => {
                    match edges.next() {
                        None => Some(self.row),
                        Some((up, false)) if self.row.contains(up) && edges.next().is_none() => Some(self.row),
                        _ => None,
                    }
                }
                Some((pos, false)) if self.row.contains(pos) && edges.next().is_none() => self.contact,
                None if input.pointer.primary_down() => self.contact,
                _ => None,
            }
        })
    }
}

pub(super) fn can_recheck(install: Option<InstallState>, found: Option<bool>, in_game: bool) -> bool {
    !in_game && install.is_some_and(super::complete_manifest) && found == Some(false)
}

pub(super) fn control(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    y: &mut f32,
    icon: &str,
    label: &str,
) -> (bool, Rect) {
    let top = *y;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    // Use the painted row's dimensions for return placement and hit gating.
    // Reversing the Steam row's bottom + gap loses precision at some text
    // scales: a fully visible bottom-aligned control can appear clipped.
    let layout = super::layout_support_row(ui.painter(), width, f.s, ui.clip_rect().height(), label, "");
    let row = control_rect(left, top, width, layout.height);
    let hit = if f.is_steam_skin() {
        super::support_row(bp, ui, f, id, y, icon, label, "")
    } else {
        // Fit/wrap against the entire aperture, not the current clipped slice.
        let gap = (12.0 * f.s).max(8.0);
        *y = row.bottom() + gap;
        let hit = super::support_hit(&mut bp.focus, ui, id, row);
        let visible = row.intersect(ui.clip_rect());
        if visible.is_positive() {
            let p = ui.painter().with_clip_rect(visible);
            let radius = paint::radius(10.0 * f.s);
            p.rect_filled(row, radius, w::mix(f.t.surface, f.t.surface_hover, hit.glow));
            let icon_scale = layout.icon_scale;
            p.text(pos2(left + 18.0 * icon_scale, row.center().y), Align2::CENTER_CENTER,
                icon, w::font((19.0 * icon_scale).min(row.height() * 0.75)), f.t.accent);
            let text = pos2(left + layout.label_x, row.center().y - layout.label.size().y * 0.5);
            p.galley(text - layout.label.rect.min.to_vec2(), layout.label.clone(), f.t.text);
            if hit.focused {
                bp.focus.ring_around(row, 10.0 * f.s);
            }
        }
        hit
    };
    (
        hit.activated && row_reachable(row, ui.clip_rect(), ui.is_visible(), ui.is_sizing_pass(),
            ui.ctx().will_discard()),
        row,
    )
}

fn control_rect(left: f32, top: f32, width: f32, height: f32) -> Rect {
    Rect::from_min_size(pos2(left, top), vec2(width, height))
}

fn row_reachable(row: Rect, clip: Rect, visible: bool, sizing: bool, discard: bool) -> bool {
    row.is_finite() && row.is_positive() && clip.contains_rect(row) && visible && !sizing && !discard
}

pub(super) fn restore_local_focus(bp: &mut BigPicture, target: Id) {
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.redirect_direction(target);
}

#[cfg(test)]
mod tests {
    use super::*;


    fn running_support_state() -> client::State {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 9;
        state.playing = Some(42);
        state.playing_revision = 3;
        state.link = client::Link::Online;
        state
    }

    #[test]
    fn ingame_support_visit_survives_offline_but_never_rebinds_after_game_change() {
        let mut state = running_support_state();
        let mut opened = GameVisit::observe(None, 13, &state, 7, Some(42));
        assert_eq!(opened.app(), Some(42));
        opened.details = true;

        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(GameVisit::observe(Some(opened), 13, &state, 7, Some(42)), opened);

        state.playing = Some(43);
        state.playing_revision += 1;
        let expired = GameVisit::observe(Some(opened), 13, &state, 7, Some(42));
        assert!(!expired.details);
        assert_eq!(expired.app(), None);
        assert_eq!(GameVisit::observe(Some(expired), 13, &state, 7, Some(43)), expired);

        state.playing = Some(42);
        state.playing_revision += 1;
        assert_eq!(GameVisit::observe(Some(expired), 13, &state, 7, Some(42)), expired);
        let reopened = GameVisit::observe(Some(expired), 14, &state, 7, Some(42));
        assert_eq!(reopened.app(), Some(42));
        assert!(!reopened.details);
        assert_ne!(reopened.binding, opened.binding);
    }

    #[test]
    fn ingame_support_requires_exact_login_and_play_generation() {
        let state = running_support_state();
        assert_eq!(GameVisit::observe(None, 13, &state, 7, None).app(), None);
        assert_eq!(GameVisit::observe(None, 13, &state, 7, Some(0)).app(), None);
        assert_eq!(GameVisit::observe(None, 13, &state, 8, Some(42)).app(), None);
        let mut opened = GameVisit::observe(None, 13, &state, 7, Some(42));
        opened.details = true;
        for (login, play) in [(9, 0), (0, 3), (10, 3), (9, 4)] {
            let mut changed = running_support_state();
            changed.launch_epoch = login;
            changed.playing_revision = play;
            let closed = GameVisit::observe(Some(opened), 13, &changed, 7, Some(42));
            assert_eq!(closed.app(), None);
            assert!(!closed.details);
        }
    }

    #[test]
    fn local_support_scopes_readback_and_never_projects_raw_diagnostic() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 9;
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 42, turn: 3, phase: LaunchPhase::Prepare };
        let raw = concat!("Selected compatibility tool 'unavailable'\n",
            "account=LOCAL_SENTINEL\nhttps://example.invalid/secret\n",
            "D:\\fake\\synthetic\\very-long-sentinel-data --secret-value\n多行合成故障");
        state.launch_scope = Some(scope);
        state.launch_outcome = Some(LaunchOutcome::Failed(raw.into()));
        assert_eq!(launch_failure(&state, 7, 42).map(|(s, _)| s), Some(scope));
        let safe = launch_advice(raw).expect("known producer prefix");
        assert_eq!(launch_advice("generic failure: D:\\Proton\\selected\nSelected compatibility tool 'fake'"), None);
        assert!(launch_advice("The selected Proton version requires a missing Steam Linux Runtime.").is_some());
        for secret in ["LOCAL_SENTINEL", "example.invalid", "synthetic\\very", "--secret-value", "合成故障"] {
            assert!(!safe.contains(secret));
        }
        assert!(launch_failure(&state, 8, 42).is_none());
        assert!(launch_failure(&state, 7, 43).is_none());
        state.launch_epoch = 10;
        assert!(launch_failure(&state, 7, 42).is_none());
        state.launch_epoch = 9;
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
        assert!(launch_failure(&state, 7, 42).is_none());
        state.link = client::Link::Online;
        state.launch_scope = Some(LaunchScope { phase: LaunchPhase::Cloud, ..scope });
        assert!(launch_failure(&state, 7, 42).is_none());
        state.launch_scope = Some(scope);
        state.launch_outcome = Some(LaunchOutcome::Started);
        assert!(launch_failure(&state, 7, 42).is_none());
        assert_eq!(InstallIssue::project(Some(InstallState::Downloading), None), Some(InstallIssue::Incomplete));
        assert_eq!(InstallIssue::project(Some(InstallState::Installed), None), Some(InstallIssue::FolderUnconfirmed));
        assert_eq!(InstallIssue::project(Some(InstallState::Installed), Some(true)), None);
    }

    #[test]
    fn offline_support_only_explains_exact_current_launch_failures() {
        use client::{Event, Link};
        use OfflinePlayRecovery::{ConnectionUnavailable, RememberedSteamSignInRequired};

        const REQUIRED: &str = "This game runs through the official Steam client. Steam can only start offline for an account it remembers: sign in to Steam once with \"Remember me\" while online.";
        let mut state = client::State::default();
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        let mut scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 42, turn: 0, phase: LaunchPhase::Prepare };

        for (phase, reason, expected) in [
            (LaunchPhase::Prepare, "Offline", Some(ConnectionUnavailable)),
            (LaunchPhase::Spawn, REQUIRED, Some(RememberedSteamSignInRequired)),
            (LaunchPhase::Prepare, REQUIRED, None),
            (LaunchPhase::Spawn, "Offline", None),
            (LaunchPhase::Prepare, "Offline\nfixture-private-path", None),
            (LaunchPhase::Spawn, "Steam didn't start the game. Check the Steam window for a message.", None),
            (LaunchPhase::Spawn, "Game is unavailable", None),
        ] {
            scope.turn += 1;
            scope.phase = phase;
            state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
            assert!(launch_failure(&state, 7, 42).is_none());
            state.apply(&Event::LaunchScoped { scope: LaunchScope { app_id: 43, ..scope },
                outcome: LaunchOutcome::Failed(reason.into()) });
            assert!(launch_failure(&state, 7, 42).is_none());
            state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Failed(reason.into()) });
            assert_eq!(launch_failure(&state, 7, 42).and_then(|(_, raw)| launch_advice(raw)),
                expected.map(OfflinePlayRecovery::advice));
            assert!(launch_failure(&state, 7, 43).is_none());
            assert!(launch_failure(&state, 8, 42).is_none());
        }
        assert_ne!(ConnectionUnavailable.advice(), RememberedSteamSignInRequired.advice());
        assert!(OfflinePlayRecovery::from_reason(&format!("{REQUIRED}\nfixture-private-path")).is_none());
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Failed(REQUIRED.into()) });
        assert!(launch_failure(&state, 7, 42).is_none());
    }

    #[test]
    fn local_support_reflow_keeps_tail_and_return_target_reachable() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for scale in [1.0_f32, 1.22, 1.5] {
            let aperture = Rect::from_min_size(pos2(0.0, 20.0), vec2(196.0, 55.0));
            let mut geometry = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let (x, y, width) = (16.0, 30.0, 160.0);
                let text = "未完整安装，先检查所选兼容工具。\nCheck Dependencies and Installed Files before launching again.";
                let content = super::super::local_text(ui.painter(), pos2(x, y), width, scale, Color32::WHITE, text);
                let layout = super::super::layout_support_row(ui.painter(), width, scale, aperture.height(), "Fermer", "");
                let target = Rect::from_min_size(pos2(x, content.bottom() + 14.0 * scale), vec2(width, layout.height));
                geometry = Some((content, target));
            });
            textures.finish(&mut out);
            let (content, target) = geometry.expect("real text and detail row painted");
            assert!(content.bottom() > content.top() + 21.0 * scale);
            assert!(target.top() > content.bottom());
            assert!((paint::MIN_HIT_TARGET_PX..=aperture.height()).contains(&target.height()));
            assert!(!row_reachable(target, aperture, true, false, false));
            let reveal = (target.bottom() - aperture.bottom()).max(0.0);
            let shown = target.translate(vec2(0.0, -reveal));
            assert!(row_reachable(shown, aperture, true, false, false));
            assert!(!row_reachable(shown, aperture, true, false, true));
            assert!(!row_reachable(shown.translate(vec2(0.0, 1.0)), aperture, true, false, false));
        }
    }

    #[test]
    fn m48j_current_retry_and_close_use_painted_bounds_at_fractional_scale() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 420.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut rounded_outside = 0;
            for scale in [1.0_f32, 1.06, 1.22, 1.42, 1.5] {
                for label in ["Close", "Recheck install folders", "Installed files", "Unavailable"] {
                    let width = 220.0;
                    let layout = super::super::layout_support_row(ui.painter(), width, scale, 66.0, label, "");
                    assert_eq!(layout.label.text(), label);
                    assert!((paint::MIN_HIT_TARGET_PX..=66.0).contains(&layout.height));
                    for edge in 320..1200 {
                        let top = edge as f32 / 4.0;
                        let painted = Rect::from_min_size(pos2(32.0, top), vec2(width, layout.height));
                        let clip = Rect::from_min_max(pos2(32.0, painted.bottom() - 66.0), painted.max);
                        let target = control_rect(32.0, top, width, layout.height);
                        let gap = (12.0 * scale).max(8.0);
                        let rounded = Rect::from_min_max(painted.min, pos2(painted.right(), (painted.bottom() + gap) - gap));
                        if rounded.bottom() > painted.bottom() {
                            rounded_outside += 1;
                            assert!(!row_reachable(rounded, clip, true, false, false));
                            assert!(row_reachable(target, clip, true, false, false), "a fully painted row must remain actionable: scale={scale} label={label} top={top}");
                        }
                        assert!(row_reachable(target, clip, true, false, false));
                        assert!(super::super::support_opener_fraction(target, clip).is_some());
                        assert!(!row_reachable(target.translate(vec2(0.0, 0.25)), clip, true, false, false));
                        assert!(!row_reachable(target, clip, true, false, true));
                        assert!(!row_reachable(target, clip, true, true, false));
                    }
                }
            }
            assert!(rounded_outside > 0, "exercise genuine rounded-out false clipping");
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn installed_folder_retry_is_local_result_scoped() {
        for install in [
            None, Some(InstallState::Unknown), Some(InstallState::Downloading),
            Some(InstallState::Installed), Some(InstallState::UpdateRequired),
        ] {
            for found in [None, Some(false), Some(true)] {
                for in_game in [false, true] {
                    let retry = matches!(install, Some(InstallState::Installed | InstallState::UpdateRequired))
                        && found == Some(false) && !in_game;
                    assert_eq!(can_recheck(install, found, in_game), retry);
                }
            }
        }
    }

    #[test]
    fn local_support_back_stays_on_parent_and_never_reuses_invalid_receipt() {
        let scope = (7, Some(42));
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 1.0);
        bp.open(Page::Support(scope.0, scope.1), 2.0);
        let visit = bp.page_focus_epoch;
        let panel = Panel { scope, epoch: 9, visit, install: Some(InstallIssue::Incomplete), failure: None };
        let saved = OpenPanel::open(panel, Some(0.5), 100);
        for frame in [99, 100, 101, 102] {
            assert_eq!(saved.current(panel, true, frame), matches!(frame, 100 | 101));
        }
        for changed in [
            Panel { scope: (8, scope.1), ..panel },
            Panel { scope: (scope.0, Some(43)), ..panel },
            Panel { epoch: 10, ..panel },
            Panel { visit: visit.wrapping_add(1), ..panel },
            Panel { install: None, ..panel },
        ] {
            assert!(!saved.current(changed, true, 101));
        }
        assert!(!saved.current(panel, false, 101));
        bp.support_local_detail_back = Some((scope, visit, false));
        for _ in 0..2 {
            bp.back(3.0);
            assert_eq!(bp.page(), Page::Support(scope.0, scope.1));
            assert_eq!(bp.support_local_detail_back, Some((scope, visit, true)));
            assert!(bp.support_pending.is_none());
        }
        // Simulate the actual parent paint consuming the one-shot close;
        // only a subsequent fresh B goes to the prior page.
        bp.support_local_detail_back = None;
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Game(42));
        bp.open(Page::Support(scope.0, scope.1), 5.0);
        assert_ne!(bp.page_focus_epoch, visit);
        bp.support_local_detail_back = Some((scope, visit, false));
        bp.back(6.0);
        assert_eq!(bp.page(), Page::Game(42));
        assert!(bp.support_local_detail_back.is_none());
    }

    #[test]
    fn m43c_local_diagnostic_back_keeps_exact_opener_without_reusing_expired_evidence() {
        let panel = Panel { scope: (7, Some(42)), epoch: 9, visit: 12, install: Some(InstallIssue::Incomplete), failure: None };
        let details = OpenPanel::open(panel, Some(0.25), 100);
        let changed = Panel { install: None, ..panel };
        let (still_open, returning) = details.observe(changed, true, 101, Some(false)).expect("same visit still has Back");
        assert!(!returning && !still_open.returned);
        assert!(!still_open.current(changed, true, 101));
        assert!(!still_open.current(panel, true, 101), "a late original result cannot reauthorize");
        let (parent, returning) = still_open.observe(panel, true, 102, Some(true)).expect("Back restores the exact opener");
        assert!(returning && parent.returned);
        assert_eq!(parent.opener_fraction, Some(0.25));
        let (retained, returning) = parent.observe(changed, true, 103, None).expect("next frame still registers that row");
        assert!(!returning && retained.returned);
        assert!(!retained.current(changed, true, 103));
        for other in [
            Panel { scope: (8, Some(42)), ..panel },
            Panel { scope: (7, Some(43)), ..panel },
            Panel { epoch: 10, ..panel },
            Panel { visit: 13, ..panel },
        ] {
            assert_eq!(still_open.observe(other, true, 102, Some(true)), None);
        }
        assert_eq!(still_open.observe(panel, true, 103, Some(true)), None);
        assert_eq!(still_open.observe(panel, false, 102, Some(true)), None);
        assert_eq!(still_open.observe(panel, true, 102, None), None);

        let fresh = OpenPanel::open(changed, None, 105);
        let (same, returning) = fresh.observe(changed, true, 106, Some(false)).unwrap();
        assert!(!returning && same.current(changed, true, 106));
    }

    #[test]
    fn w53_m43m_details_anchor_does_not_open_or_show_empty_diagnostics() {
        let panel = Panel { scope: (7, Some(42)), epoch: 9, visit: 12,
            install: Some(InstallIssue::FolderUnavailable), failure: None };
        let empty = Panel { install: None, ..panel };
        let open = OpenPanel::open_nonempty(panel, Some(0.25), 100).unwrap();
        let (retired, _) = open.observe(empty, true, 101, Some(false)).unwrap();
        assert!(!retired.current(panel, true, 101));
        let (anchor, returning) = retired.observe(empty, true, 102, Some(true)).unwrap();
        assert!(returning && anchor.returned && anchor.opener_fraction == Some(0.25));
        assert!(OpenPanel::open_nonempty(empty, anchor.opener_fraction, 103).is_none());
        assert!(OpenPanel::open_nonempty(panel, anchor.opener_fraction, 104).is_some());
    }

    #[test]
    fn w53_m43m_retry_anchor_survives_scan_without_arming_a_second_probe() {
        let missing = Panel { scope: (7, Some(42)), epoch: 9, visit: 12,
            install: Some(InstallIssue::FolderUnavailable), failure: None };
        let scanning = Panel { install: Some(InstallIssue::FolderUnconfirmed), ..missing };
        let verified = Panel { install: None, ..missing };
        let install = Some(InstallState::Installed);
        let action = RetryPaint::project(install, Some(false), true);
        assert_eq!(action, RetryPaint::Action);
        let anchor = RetryAnchor::new(missing, 100, Some(0.55), action);
        let mut pending = anchor.observe(scanning, true, 101).unwrap();
        let paint = RetryPaint::project(install, None, true);
        assert_eq!(paint, RetryPaint::Scanning);
        assert!(pending.relayout(paint, None));
        assert!(!pending.relayout(paint, None));
        let mut settled = pending.observe(verified, true, 102).unwrap();
        assert_eq!(settled.fraction, Some(0.55));
        let paint = RetryPaint::project(install, Some(true), true);
        assert_eq!(paint, RetryPaint::Unavailable);
        assert!(settled.relayout(paint, Some(true)));
        assert_eq!(RetryPaint::project(install, Some(false), false), RetryPaint::Unavailable);
        assert_eq!(RetryPaint::project(Some(InstallState::Downloading), Some(false), true), RetryPaint::Unavailable);
        assert!(pending.observe(Panel { visit: 13, ..verified }, true, 102).is_none());
        assert!(pending.observe(Panel { epoch: 10, ..verified }, true, 102).is_none());
        assert!(pending.observe(Panel { scope: (7, Some(43)), ..verified }, true, 102).is_none());
        assert!(pending.observe(Panel { scope: (8, Some(42)), ..verified }, true, 102).is_none());
        assert!(pending.observe(verified, false, 102).is_none());
        assert!(pending.observe(verified, true, 103).is_none());
    }

    #[test]
    fn m51d_retry_receipt_fences_pending_releases_and_another_game() {
        use std::sync::{Arc, OnceLock};
        use egui::{Context, Event, Modifiers, PointerButton, RawInput, Sense};

        let ctx = Context::default();
        let row = Rect::from_min_size(pos2(20.0, 30.0), vec2(180.0, 40.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 260.0));
        let center = row.center();
        let id = Id::unique("stable-local-recheck-focus-id");
        let a = Panel { scope: (7, Some(42)), epoch: 9, visit: 17,
            install: Some(InstallIssue::FolderUnavailable), failure: None };
        let b = Panel { scope: (7, Some(43)), visit: 19, ..a };
        let failed = || Arc::new(OnceLock::from(InstalledRows::new()));
        let first = failed();
        let second = Arc::new(OnceLock::<InstalledRows>::new());
        let third = failed();
        let edge = |pressed| Event::PointerButton {
            pos: center, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut offered = None::<RetryOffer>;
        let mut paint = |panel: Panel, cell: &Arc<OnceLock<InstalledRows>>, confirm, events| {
            let mut result = None;
            let mut frame = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let action = RetryPaint::project(
                    Some(InstallState::Installed), cell.get().map(|rows| rows.contains_key(&panel.scope.1.unwrap())),
                    true,
                ) == RetryPaint::Action;
                let prior = offered.take().filter(|prior| action && prior.same_offer(panel, ui, cell));
                let contact = prior.as_ref().and_then(|prior| prior.pointer_contact(ui));
                let response = ui.interact(row, id, Sense::click());
                let valid_click = response.clicked() && contact == Some(response.rect)
                    && response.interact_rect == response.rect && response.enabled();
                let dispatch = RetryOffer::dispatch(prior.as_ref(), ui, valid_click || confirm, action);
                let held = ui.input(|input| input.pointer.primary_down());
                offered = if action && !dispatch {
                    RetryOffer::new(panel, ui, row, cell, contact.filter(|_| held))
                } else {
                    None
                };
                result = Some((response.clicked(), dispatch));
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            result.unwrap()
        };

        assert_eq!(paint(a, &first, false, vec![]), (false, false));
        assert_eq!(paint(a, &first, true, vec![]), (false, true));
        assert_eq!(paint(a, &second, false, vec![]), (false, false));
        assert_eq!(paint(a, &second, false, vec![Event::PointerMoved(center), edge(true)]), (false, false));
        second.set(InstalledRows::new()).unwrap();
        assert!(first.get().unwrap().is_empty());
        assert_eq!(paint(a, &second, false, vec![]), (false, false));
        // Egui still sees a click on the stable ID; it cannot confer retry.
        assert_eq!(paint(a, &second, false, vec![edge(false)]), (true, false));
        assert_eq!(paint(a, &second, false, vec![edge(true)]), (false, false));
        assert_eq!(paint(a, &second, false, vec![edge(false)]), (true, true));

        // A subsequent result that completed before its first paint, and
        // another game with the same row geometry, each need their own offer.
        assert_eq!(paint(a, &third, true, vec![]), (false, false));
        assert_eq!(paint(b, &third, true, vec![]), (false, false));
        assert_eq!(paint(b, &third, true, vec![]), (false, true));

        // A down on a valid offer may not transfer to an equally
        // actionable replacement cell before its up.
        assert_eq!(paint(b, &third, false, vec![]), (false, false));
        assert_eq!(paint(b, &third, false, vec![edge(true)]), (false, false));
        let fourth = failed();
        assert_eq!(paint(b, &fourth, false, vec![]), (false, false));
        assert_eq!(paint(b, &fourth, false, vec![edge(false)]), (true, false));
        assert_eq!(paint(b, &fourth, false, vec![edge(true)]), (false, false));
        assert_eq!(paint(b, &fourth, false, vec![edge(false)]), (true, true));
    }
    #[test]
    fn m51d_cancel_keeps_the_details_opener_not_the_retry_anchor() {
        let installed = Some(InstallState::Installed);
        let missing = Panel { scope: (7, Some(42)), epoch: 9, visit: 17,
            install: InstallIssue::project(installed, Some(false)), failure: None };
        let aperture = Rect::from_min_size(pos2(0.0, 5.0), vec2(248.0, 130.0));
        let opener = Rect::from_min_size(pos2(10.0, 41.0), vec2(220.0, 40.0));
        let def = super::super::support_opener_fraction(opener, aperture).unwrap();
        let opened = OpenPanel::open_nonempty(missing, Some(def), 10).unwrap();
        let retry = RetryAnchor::new(missing, 10, Some(0.8), RetryPaint::Action);
        let pending = Panel { install: InstallIssue::project(installed, None), ..missing };
        let (retired, _) = opened.observe(pending, true, 11, Some(false)).unwrap();
        assert!(!retired.current(missing, true, 12));
        let (back, returning) = retired.observe(missing, true, 12, Some(true)).unwrap();
        assert!(returning && back.returned);
        let shifted = Rect::from_min_size(pos2(10.0, -20.0), vec2(220.0, 50.0));
        let offset = super::super::support_return_target(shifted, aperture, 200.0, back.opener_fraction.unwrap()).unwrap();
        let retry_target = super::super::support_return_target(shifted, aperture, 200.0, retry.fraction.unwrap()).unwrap();
        assert!((offset - retry_target).abs() > 20.0);
        let restored = shifted.translate(vec2(0.0, 200.0 - offset));
        let actual = super::super::support_opener_fraction(restored, aperture).unwrap();
        assert!((actual - def).abs() < 1e-4);
        let new_game = Panel { scope: (7, Some(43)), visit: 19, ..missing };
        assert!(back.observe(new_game, true, 13, Some(true)).is_none());
        assert!(retry.observe(new_game, true, 11).is_none());
    }

    #[test]
    fn m49v_retry_new_turn_retires_details_but_keeps_only_same_visit_cancel_target() {
        let open_at = 200;
        let mut state = running_support_state();
        state.playing = None;
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 42, turn: 20, phase: LaunchPhase::Prepare };
        let fail = |state: &mut client::State, scope| {
            state.apply(&client::Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
            state.apply(&client::Event::LaunchScoped { scope,
                outcome: LaunchOutcome::Failed("The game folder is unavailable.".into()) });
        };
        let installed = Some(InstallState::Installed);
        let folder_missing = InstallIssue::project(installed, Some(false));
        let folder_checking = InstallIssue::project(installed, None);
        fail(&mut state, scope);
        let missing = Panel { scope: (7, Some(42)), epoch: 9, visit: 17,
            install: folder_missing, failure: launch_failure(&state, 7, 42).map(|(id, _)| id) };
        assert_eq!(missing.failure, Some(scope));
        let next_scope = LaunchScope { turn: 21, ..scope };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 260.0));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut last_row = None;
        let clip = Rect::from_min_size(pos2(0.0, 22.0), vec2(240.0, 105.0));
        let mut paint_opener = |scale: f32, top: f32| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let detail = t!("Details");
                let layout = super::super::layout_support_row(ui.painter(), 208.0, scale, clip.height(), detail, "");
                let row = control_rect(16.0, top, 208.0, layout.height);
                ui.painter().galley(row.left_top() + vec2(layout.label_x, 4.0),
                    layout.label, Color32::WHITE);
                last_row = Some(row);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            last_row.unwrap()
        };
        let original_row = paint_opener(1.0, 36.0);
        let fraction = super::super::support_opener_fraction(original_row, clip)
            .expect("the actual Details row is reachable before opening");
        let shown = OpenPanel::open_nonempty(missing, Some(fraction), open_at).unwrap();
        let retry = RetryAnchor::new(missing, open_at, Some(0.75), RetryPaint::Action);

        state.apply(&client::Event::LaunchScoped { scope: next_scope, outcome: LaunchOutcome::Begun });
        let checking = Panel { install: folder_checking,
            failure: launch_failure(&state, 7, 42).map(|(id, _)| id), ..missing };
        assert_eq!(checking.failure, None);
        let mut checking_anchor = retry.observe(checking, true, open_at + 1).unwrap();
        assert!(checking_anchor.relayout(RetryPaint::project(installed, None, true), None));
        assert!(!can_recheck(installed, None, false));

        // The next worker can fail with *identical* visible advice and geometry.
        // The failure turn, rather than the displayed copy, owns presentation.
        state.apply(&client::Event::LaunchScoped { scope: next_scope,
            outcome: LaunchOutcome::Failed("The game folder is unavailable.".into()) });
        state.apply(&client::Event::LaunchScoped { scope,
            outcome: LaunchOutcome::Failed("Late first failure".into()) });
        let (current_scope, message) = launch_failure(&state, 7, 42).unwrap();
        assert_eq!(current_scope, next_scope);
        assert_eq!(message, "The game folder is unavailable.");
        let failed_again = Panel { failure: Some(current_scope), ..missing };
        let (retired, closing) = shown.observe(failed_again, true, open_at + 1, Some(false)).unwrap();
        assert!(!closing && !retired.current(failed_again, true, open_at + 1));
        assert!(!retired.current(missing, true, open_at + 1));
        let mut retry_again = checking_anchor.observe(failed_again, true, open_at + 2).unwrap();
        let action = RetryPaint::project(installed, Some(false), true);
        assert_eq!(action, RetryPaint::Action);
        assert!(retry_again.relayout(action, Some(false)));

        // The same visit can consume Close and reveal the original Details
        // position using the newly painted row, not the retry row's position.
        let (back, closing) = retired.observe(failed_again, true, open_at + 2, Some(true)).unwrap();
        assert!(closing && back.returned);
        assert_eq!(back.opener_fraction, Some(fraction));
        assert_eq!(retry_again.fraction, Some(0.75));
        let reflowed = paint_opener(1.5, 61.0);
        let scroll = super::super::support_return_target(reflowed, clip, 80.0, fraction)
            .expect("same valid visit can reveal resized opener");
        let visible = reflowed.translate(vec2(0.0, 80.0 - scroll));
        assert!(row_reachable(visible, clip, true, false, false));
        let restored = super::super::support_opener_fraction(visible, clip).unwrap();
        assert!((restored - fraction).abs() < 1e-4);
        let current = OpenPanel::open_nonempty(failed_again, Some(restored), open_at + 3).unwrap();
        assert!(current.current(failed_again, true, open_at + 3));

        // Adjacent frames with matching geometry and a missing folder do
        // not give the other game, login session, or page a Cancel receipt.
        for other in [
            Panel { scope: (7, Some(43)), ..failed_again },
            Panel { scope: (8, Some(42)), ..failed_again },
            Panel { epoch: 10, ..failed_again },
            Panel { visit: 18, ..failed_again },
        ] {
            assert!(retired.observe(other, true, open_at + 2, Some(true)).is_none());
            assert!(retry_again.observe(other, true, open_at + 3).is_none());
            assert!(!current.current(other, true, open_at + 4));
        }
    }

    #[test]
    fn local_support_return_does_not_inherit_old_input_or_scope() {
        let panel = Panel { scope: (7, Some(42)), epoch: 9, visit: 12, install: Some(InstallIssue::Incomplete), failure: None };
        assert!(expanded(Some(panel), panel, true));
        assert!(!expanded(Some(panel), panel, false));
        assert!(!expanded(Some(panel), Panel { visit: 13, ..panel }, true));
        assert!(!expanded(Some(panel), Panel { epoch: 10, ..panel }, true));
        assert!(!expanded(Some(panel), Panel { install: None, ..panel }, true));
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 1.0);
        bp.open(Page::Support(7, Some(42)), 2.0);
        let opener = super::super::support_key(panel.scope, "local-details");
        let tail = super::super::support_key(panel.scope, "local-details-back");
        bp.focus.current = Some(tail);
        restore_local_focus(&mut bp, opener);
        assert_eq!(bp.focus.current, Some(opener));
        assert!(bp.support_pending.is_none());
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(42));
    }
}
