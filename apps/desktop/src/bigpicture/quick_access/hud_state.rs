//! Native game QAM only: the visible drawer is a game-HUD cover, not a
//! presentation receipt. Do not retain a previous game/output/Hook sample.
use super::{ManagedHudSession, NativeQamPaintScope, SteamRailTab};
use crate::overlay::PerfOverlayLevel;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CoveredHudVisit {
    session: ManagedHudSession,
    paint: NativeQamPaintScope,
    configure: u64,
    frame: u64,
}

fn current_scope_valid(scope: ManagedHudSession) -> bool {
    scope.owner != 0 && scope.launch_epoch != 0 && scope.login != 0
        && scope.app != 0 && scope.playing_revision != 0 && scope.game_instance != 0
}

impl CoveredHudVisit {
    pub(super) fn new(
        session: ManagedHudSession, paint: NativeQamPaintScope, configure: Option<u64>, frame: u64,
    ) -> Option<Self> {
        let configure = configure.filter(|generation| *generation != 0)?;
        (current_scope_valid(session) && paint.instance != 0 && paint.visit != 0
            && paint.tab == SteamRailTab::Performance)
            .then_some(Self { session, paint, configure, frame })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn from_context(
        session: ManagedHudSession, paint: NativeQamPaintScope, ctx: &egui::Context,
    ) -> Option<Self> {
        if paint.viewport != ctx.viewport_id() || paint.pass != ctx.cumulative_pass_nr()
            || ctx.will_discard()
        {
            return None;
        }
        Self::new(session, paint, super::super::qam_visible_configure_generation(ctx, true),
            ctx.cumulative_frame_nr())
    }

    pub(super) fn session(self) -> ManagedHudSession { self.session }

    fn matches(self, current: Option<Self>) -> bool {
        current == Some(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CoveredHudState {
    OffPreference,
    ObserveAfterCollapsing,
}

fn state(
    current: Option<CoveredHudVisit>, witness: Option<CoveredHudVisit>, level: Option<PerfOverlayLevel>,
) -> Option<CoveredHudState> {
    // The actual current sheet is covered by definition. The producer revokes
    // output and presented/sample evidence on open and until the drawer closes.
    // No receipt, output-generation or sample from a former draw can enter
    // this projection. The configure stamp is the UI window, NOT a HUD output.
    witness.filter(|witness| witness.matches(current))?;
    Some(if level?.is_visible() {
        CoveredHudState::ObserveAfterCollapsing
    } else {
        CoveredHudState::OffPreference
    })
}

pub(super) fn should_observe_after_collapsing(
    current: Option<CoveredHudVisit>, witness: Option<CoveredHudVisit>, level: Option<PerfOverlayLevel>,
) -> bool {
    state(current, witness, level) == Some(CoveredHudState::ObserveAfterCollapsing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint() -> NativeQamPaintScope {
        NativeQamPaintScope { viewport: egui::ViewportId::ROOT, pass: 1, instance: 2,
            visit: 3, page: 4, tab: SteamRailTab::Performance }
    }
    fn session() -> ManagedHudSession {
        ManagedHudSession { owner: 7, launch_epoch: 8, login: 9, app: 42,
            playing_revision: 10, game_instance: 11, wake: 12 }
    }

    #[test]
    fn w52_qam_hud_cover_is_never_a_presentation_or_fps_receipt() {
        let old = CoveredHudVisit::new(session(), paint(), Some(6), 5).unwrap();
        assert_eq!(state(Some(old), Some(old), Some(PerfOverlayLevel::Off)),
            Some(CoveredHudState::OffPreference));
        for level in PerfOverlayLevel::ALL {
            if level.is_visible() {
                assert!(should_observe_after_collapsing(Some(old), Some(old), Some(level)));
            }
        }
        assert_eq!(state(Some(old), Some(old), None), None);
        assert_eq!(state(None, Some(old), Some(PerfOverlayLevel::FullVertical)), None);
    }

    #[test]
    fn w52_qam_hud_cover_rejects_old_login_game_visit_output_clear_and_reopen() {
        let game = session();
        let screen = paint();
        let old = CoveredHudVisit::new(game, screen, Some(6), 5).unwrap();
        let level = Some(PerfOverlayLevel::FullVertical);
        for changed in [
            ManagedHudSession { owner: 17, ..game },
            ManagedHudSession { launch_epoch: 18, ..game },
            ManagedHudSession { login: 19, ..game },
            ManagedHudSession { app: 43, ..game },
            ManagedHudSession { playing_revision: 20, ..game },
            ManagedHudSession { game_instance: 21, ..game },
            ManagedHudSession { wake: 22, ..game },
        ] {
            let current = CoveredHudVisit::new(changed, screen, Some(6), 5);
            assert_eq!(state(current, Some(old), level), None);
        }
        for changed in [
            NativeQamPaintScope { instance: 9, ..screen },
            NativeQamPaintScope { visit: 9, ..screen },
            NativeQamPaintScope { page: 9, ..screen },
            NativeQamPaintScope { pass: 9, ..screen },
            NativeQamPaintScope { viewport: egui::ViewportId::from_hash_of("other"), ..screen },
            NativeQamPaintScope { tab: SteamRailTab::Help, ..screen },
        ] {
            assert_eq!(state(CoveredHudVisit::new(game, changed, Some(6), 5), Some(old), level), None);
        }
        assert_eq!(state(CoveredHudVisit::new(game, screen, None, 5), Some(old), level), None);
        assert_eq!(state(CoveredHudVisit::new(game, screen, Some(7), 5), Some(old), level), None);
        assert_eq!(state(CoveredHudVisit::new(game, screen, Some(6), 6), Some(old), level), None);
        // A genuine new visit by the same title may show the instruction again,
        // but only its own current preference and no old observed frame.
        let reopened = CoveredHudVisit::new(game, NativeQamPaintScope { visit: 9, ..screen }, Some(7), 6).unwrap();
        assert!(should_observe_after_collapsing(Some(reopened), Some(reopened), level));
        assert!(!should_observe_after_collapsing(Some(reopened), Some(reopened), Some(PerfOverlayLevel::Off)));
    }
}
