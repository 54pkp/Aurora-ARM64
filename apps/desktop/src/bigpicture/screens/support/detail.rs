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
    let gap = (12.0 * f.s).max(8.0);
    let (hit, row) = if f.is_steam_skin() {
        let hit = super::support_row(bp, ui, f, id, y, icon, label, "");
        let row = Rect::from_min_max(pos2(left, top), pos2(left + width, *y - gap));
        (hit, row)
    } else {
        // The compact fallback's usual 62*s row can exceed a short page's
        // whole aperture. Fit/wrap against the aperture, not the current
        // clipped slice, so the row can actually be revealed and confirmed.
        let layout = super::layout_support_row(ui.painter(), width, f.s, ui.clip_rect().height(), label, "");
        let row = Rect::from_min_size(pos2(left, top), vec2(width, layout.height));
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
        (hit, row)
    };
    (
        hit.activated && row_reachable(row, ui.clip_rect(), ui.is_visible(), ui.is_sizing_pass(),
            ui.ctx().will_discard()),
        row,
    )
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
