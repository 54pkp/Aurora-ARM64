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
    ObserveAfterCollapsing(PerfOverlayLevel),
}

fn state(
    current: Option<CoveredHudVisit>, witness: Option<CoveredHudVisit>, level: Option<PerfOverlayLevel>,
) -> Option<CoveredHudState> {
    // The actual current sheet is covered by definition. The producer revokes
    // output and presented/sample evidence on open and until the drawer closes.
    // No receipt, output-generation or sample from a former draw can enter
    // this projection. The configure stamp is the UI window, NOT a HUD output.
    witness.filter(|witness| witness.matches(current))?;
    let level = level?;
    Some(if level.is_visible() {
        CoveredHudState::ObserveAfterCollapsing(level)
    } else {
        CoveredHudState::OffPreference
    })
}

pub(super) fn preview_level(
    current: Option<CoveredHudVisit>, witness: Option<CoveredHudVisit>, level: Option<PerfOverlayLevel>,
) -> Option<PerfOverlayLevel> {
    match state(current, witness, level)? {
        CoveredHudState::OffPreference => None,
        CoveredHudState::ObserveAfterCollapsing(level) => Some(level),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn paint_preview(rows: &mut super::DrawerRows<'_>, level: PerfOverlayLevel, text_scale_pct: u8) {
    use super::super::{paint, perf_hud_layout::{HudLocale, paint_qam_layout_preview}};
    use egui::{Align2, Rect, pos2, vec2};

    // Use the row's scroll coordinates, not the remaining visible clipped
    // height, so layout and following focus rows never jump during a scroll.
    let height = rows.ui.ctx().content_rect().height();
    let width = rows.span.span();
    let s = rows.s;
    if !level.is_visible() || !s.is_finite() || s <= 0.0 || !rows.y.is_finite()
        || !rows.span.min.is_finite() || !width.is_finite() || width <= 8.0 * s
        || !height.is_finite() || height <= 1.0
    {
        return;
    }
    // Same 6/26/6 pitch and left inset as DrawerRows::caption, but keep
    // the heading and its scroll space provisional until the actual preview
    // can be laid out. An impossible narrow preview must leave no orphan
    // caption (and an Off level never reserves any body height).
    let caption = Rect::from_min_size(
        pos2(rows.span.min + 4.0 * s, rows.y + 6.0 * s),
        vec2(width - 8.0 * s, 26.0 * s),
    );
    let viewport = Rect::from_min_size(pos2(rows.span.min, caption.bottom() + 6.0 * s), vec2(width, height));
    let painter = rows.ui.painter().with_clip_rect(rows.clip);
    let Some(layout) = paint_qam_layout_preview(
        &painter, viewport, level, f32::from(text_scale_pct) / 100.0, HudLocale::current(),
    ) else { return; };
    // Explicitly honor the drawer's current body clip, not only the
    // ancestor UI clip. Both caption and preview are pure paint, no hit ID.
    if caption.intersect(painter.clip_rect()).is_positive() {
        paint::line(
            &painter.with_clip_rect(caption), caption.left_center(), Align2::LEFT_CENTER,
            i18n::t!("Overlay preview"), ui::widgets::font_semibold(15.5 * s),
            rows.theme.text_faint, caption.width(),
        );
    }
    rows.y = layout.panel_rect.bottom() + 8.0 * s;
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
                assert_eq!(preview_level(Some(old), Some(old), Some(level)), Some(level));
            }
        }
        assert_eq!(state(Some(old), Some(old), None), None);
        assert_eq!(state(None, Some(old), Some(PerfOverlayLevel::FullVertical)), None);
    }

    #[test]
    fn m26o_qam_hud_level_sequence_never_revives_a_covered_visit() {
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};

        let game_a = session();
        let game_b = ManagedHudSession { app: 43, playing_revision: 31, game_instance: 32, ..game_a };
        let resumed_b = ManagedHudSession { wake: game_b.wake + 1, ..game_b };
        let pane = paint();
        let original = CoveredHudVisit::new(game_a, pane, Some(6), 10).unwrap();

        for (i, level) in [FpsOnly, HorizontalBar, DetailVertical, FullVertical].into_iter().enumerate() {
            let frame = 11 + i as u64;
            let current = CoveredHudVisit::new(game_a, pane, Some(6), frame).unwrap();
            assert_eq!(preview_level(Some(current), Some(original), Some(level)), None);
            assert_eq!(preview_level(Some(current), Some(current), Some(level)), Some(level));
            assert_eq!(state(Some(current), Some(current), None), None);
            assert_eq!(preview_level(None, Some(current), Some(level)), None, "hidden");
        }

        let b = CoveredHudVisit::new(game_b, pane, Some(6), 15).unwrap();
        let resumed = CoveredHudVisit::new(resumed_b, pane, Some(6), 15).unwrap();
        let reopened_a = CoveredHudVisit::new(game_a, NativeQamPaintScope { visit: pane.visit + 1, ..pane }, Some(6), 16).unwrap();
        assert_eq!(preview_level(Some(b), Some(original), Some(FullVertical)), None);
        assert_eq!(preview_level(Some(resumed), Some(b), Some(FullVertical)), None, "same frame, new wake");
        assert_eq!(preview_level(Some(resumed), Some(resumed), Some(FullVertical)), Some(FullVertical));
        assert_eq!(preview_level(Some(reopened_a), Some(original), Some(FullVertical)), None, "A→B→A");
        assert_eq!(state(Some(reopened_a), Some(reopened_a), Some(Off)), Some(CoveredHudState::OffPreference));
    }

    #[test]
    fn m29e_live_preview_same_height_across_clip_and_no_off_or_orphan_heading() {
        use egui::{Rect, pos2, vec2, Id, Rangef, FontDefinitions, FontFamily};
        use super::super::super::focus::{Focus, Place};

        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(ui::widgets::font_semibold(16.0).family, fallback);
        ctx.set_fonts(fonts);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let row_id = Id::unique("synthetic-game-qam-focus");
        let mut focus = Focus::default();
        focus.current = Some(row_id);
        let caption = i18n::t!("Overlay preview");
        for pct in [100_u8, 125, 150] {
            let s = 1.42 * f32::from(pct) / 100.0;
            for level in PerfOverlayLevel::ALL {
                let mut final_y = None;
                for clip in [
                    // Native 660px QAM has a 90px rail plus body.
                    Rect::from_min_max(pos2(1350.0, 100.0), pos2(1920.0, 1030.0)),
                    Rect::from_min_max(pos2(1350.0, 180.0), pos2(1920.0, 1030.0)),
                    Rect::from_min_max(pos2(1350.0, 1000.0), pos2(1920.0, 1030.0)),
                ] {
                    let mut after = 100.0;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.ctx().memory_mut(|m| m.request_focus(row_id));
                        let mut rows = super::super::DrawerRows {
                            ui, theme: &theme, focus: &mut focus, clip,
                            span: Rangef::new(1375.0, 1895.0), y: 100.0, s, active: true,
                            place: Place::Page, open_style: true,
                        };
                        paint_preview(&mut rows, level, pct);
                        after = rows.y;
                        assert_eq!(rows.focus.current, Some(row_id));
                        assert_eq!(ui.ctx().memory(|m| m.focused()), Some(row_id));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    if level.is_visible() {
                        assert!(after > 100.0);
                        if let Some(expected) = final_y { assert_eq!(after, expected); }
                        final_y = Some(after);
                    } else { assert_eq!(after, 100.0); }
                    let mut captions = 0;
                    for shape in &out.shapes {
                        if let egui::Shape::Text(t) = &shape.shape {
                            // Both the real placeholder readings and caption
                            // are confined to the native drawer's visible body.
                            if shape.clip_rect.is_positive() {
                                assert!(clip.contains_rect(shape.clip_rect));
                            }
                            if t.galley.text() == caption {
                                captions += 1;
                                assert!(level.is_visible() && clip.contains_rect(shape.clip_rect));
                            }
                        }
                    }
                    assert_eq!(captions, usize::from(level.is_visible() && clip.top() == 100.0));
                }
            }
            // The 8px fixture cannot fit a caption or the HUD. No orphan
            // heading and no pretend scroll extent on a narrow drawer.
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut rows = super::super::DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(1375.0, 1383.0), y: 100.0, s, active: true,
                    place: Place::Page, open_style: true };
                paint_preview(&mut rows, PerfOverlayLevel::FullVertical, pct);
                assert_eq!(rows.y, 100.0);
            });
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == caption)));
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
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
            assert_eq!(preview_level(current, Some(old), level), None);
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
        assert_eq!(preview_level(Some(reopened), Some(reopened), level), level);
        assert_eq!(preview_level(Some(reopened), Some(reopened), Some(PerfOverlayLevel::Off)), None);
    }
}
