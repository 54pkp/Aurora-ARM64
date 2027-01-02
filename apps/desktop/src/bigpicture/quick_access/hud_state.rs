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

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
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
    // A short output clips this scroll row; it is not its layout budget.
    // Reserve room for all compact L4 rows at 150% (no live graph). This
    // floor is below the renderer's minimum-scale crossover, so it doesn't
    // enlarge text on a short window or change the real painter clip.
    const MIN_SCROLL_PREVIEW_HEIGHT: f32 = 400.0;
    let viewport = Rect::from_min_size(
        pos2(rows.span.min, caption.bottom() + 6.0 * s),
        vec2(width, height.max(MIN_SCROLL_PREVIEW_HEIGHT)),
    );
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
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == caption)));
        }
    }

    #[test]
    fn w53_qam_short_drawer_scrolls_all_current_hud_preview_levels() {
        use egui::{Color32, FontDefinitions, FontFamily, Rangef, Rect, Shape, pos2, vec2};
        use super::super::super::focus::{Focus, Place};
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};

        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(ui::widgets::font_semibold(16.0).family, fallback);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let marker = egui::Id::unique("w53-hud-preview-focus-marker");
        let mut focus = Focus::default();
        focus.current = Some(marker);
        let plate = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let heading = i18n::t!("Overlay preview");
        let first_y = 18.0;
        let span = Rangef::new(44.0, 346.0);
        let a = session();
        let b = ManagedHudSession { app: 43, game_instance: 12, ..a };
        let mut draw = |height, y, ppp, current, witness, level| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(388.0, height));
            let clip = Rect::from_min_max(pos2(40.0, 12.0), pos2(350.0, height - 12.0));
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut after = y;
            let mut out = ctx.run_ui(raw, |ui| {
                let mut rows = super::super::DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span, y, s: ppp,
                    active: true, place: Place::Page, open_style: true,
                };
                if let Some(level) = preview_level(current, witness, Some(level)) {
                    paint_preview(&mut rows, level, 150);
                }
                after = rows.y;
            });
            textures.finish(&mut out);
            assert_eq!(focus.current, Some(marker), "preview must not replace focus");
            let mut rect = None;
            let mut ink = Vec::new();
            for painted in out.shapes {
                match &painted.shape {
                    Shape::Rect(r) if r.fill == plate => {
                        assert!(clip.contains_rect(painted.clip_rect));
                        assert!(rect.replace(r.rect).is_none(), "one current preview plate");
                    }
                    Shape::Text(t) if t.galley.text() != heading => {
                        let snapped = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                        let bounds = t.galley.mesh_bounds.translate(snapped);
                        if bounds.is_positive() && painted.clip_rect.contains_rect(bounds) {
                            assert!(clip.contains_rect(bounds));
                            ink.push((t.galley.text().to_owned(), bounds));
                        }
                    }
                    _ => {}
                }
            }
            (after - y, rect, ink)
        };

        for ppp in [1.42, 1.5] {
            for (i, level) in [FullVertical, DetailVertical, HorizontalBar, FpsOnly, Off].into_iter().enumerate() {
                let current = CoveredHudVisit::new(a, paint(), Some(7), 20 + i as u64);
                let (roomy_height, roomy_panel, roomy_ink) = draw(400.0, first_y, ppp, current, current, level);
                let (short_height, short_panel, _) = draw(116.0, first_y, ppp, current, current, level);
                assert!((roomy_height - short_height).abs() < 0.01, "scroll extent must not lose rows: {level:?}, {roomy_height} vs {short_height} at DPR {ppp}");
                assert_eq!(roomy_panel, short_panel, "same scroll-space plate: {level:?}");
                assert_eq!(roomy_panel.is_some(), level.is_visible());
                if level == FullVertical {
                    let (lower_label, bounds) = roomy_ink.iter()
                        .filter(|(label, r)| label != "--" && r.top() > 116.0)
                        .max_by(|(_, left), (_, right)| left.top().total_cmp(&right.top()))
                        .expect("full card paints a named lower metric beyond the short clip");
                    let scrolled_y = first_y + 54.0 - bounds.center().y;
                    let (scrolled_height, _, scrolled_ink) = draw(116.0, scrolled_y, ppp, current, current, level);
                    assert!((scrolled_height - roomy_height).abs() < 0.01);
                    assert!(scrolled_ink.iter().any(|(label, r)| label == lower_label
                        && (r.center().y - 54.0).abs() <= 1.0), "the lower metric is reachable by scrolling");
                    let other_game = CoveredHudVisit::new(b, paint(), Some(7), 20 + i as u64);
                    for changed in [None, other_game] {
                        let (extent, panel, ink) = draw(116.0, scrolled_y, ppp, changed, current, level);
                        assert_eq!(extent, 0.0);
                        assert!(panel.is_none() && ink.is_empty(), "old game/cover witness paints nothing");
                    }
                }
            }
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

    #[test]
    fn m43r_qam_preview_replaces_current_level_across_cover_output_and_text_changes() {
        use super::super::super::focus::{Focus, Place};
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};
        use egui::{Color32, FontDefinitions, FontFamily, Rangef, Rect, Shape, pos2, vec2};

        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts
            .families
            .insert(ui::widgets::font_semibold(16.0).family, fallback);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        let focus_id = egui::Id::unique("m43r-qam-hud-preview-focus");
        focus.current = Some(focus_id);
        let plate_color = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        // Seed the same Context with one genuine painted live sample. The
        // covered frames below must never present that reading as their own.
        use super::super::super::perf_hud_layout::{
            HudCorner, HudLocale, PerfHudSnapshot, paint_perf_hud,
        };
        let initial_screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 134.0));
        let mut live_input = egui::RawInput {
            screen_rect: Some(initial_screen),
            ..Default::default()
        };
        live_input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(1.42);
        let mut live = ctx.run_ui(live_input, |ui| {
            let snapshot = PerfHudSnapshot {
                native_fps: Some(197.0),
                ..Default::default()
            };
            let _ = paint_perf_hud(
                ui.ctx(),
                FpsOnly,
                &snapshot,
                HudCorner::TopLeft,
                HudLocale::En,
            );
        });
        textures.finish(&mut live);
        assert!(
            live.shapes
                .iter()
                .any(|shape| matches!(&shape.shape, Shape::Text(t) if t.galley.text() == "197"))
        );

        let mut previous = None;
        let mut draw = |width, configure, visit, pct, choice, reuse_previous| {
            // Hold physical scale fixed while changing the text setting. A
            // short viewport still has the native drawer's scroll-space budget.
            let size = vec2(width, 134.0);
            let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
            let clip = screen.shrink(8.0);
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(1.42);
            let mut current = None;
            let mut after = 14.0;
            let mut out = ctx.run_ui(raw, |ui| {
                current = CoveredHudVisit::new(
                    session(),
                    NativeQamPaintScope {
                        viewport: ui.ctx().viewport_id(),
                        pass: ui.ctx().cumulative_pass_nr(),
                        visit,
                        ..paint()
                    },
                    configure,
                    ui.ctx().cumulative_frame_nr(),
                );
                let witness = if reuse_previous { previous } else { current };
                let mut rows = super::super::DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip,
                    span: Rangef::new(18.0, width - 18.0),
                    y: 14.0,
                    s: 1.42,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                if let Some(level) = preview_level(current, witness, choice) {
                    paint_preview(&mut rows, level, pct);
                }
                after = rows.y;
            });
            textures.finish(&mut out);
            if current.is_some() {
                previous = current;
            }
            assert_eq!(focus.current, Some(focus_id));
            let mut plate = None;
            let mut missing = 0;
            for painted in out.shapes {
                match &painted.shape {
                    Shape::Rect(r) if r.fill == plate_color => {
                        assert!(clip.contains_rect(painted.clip_rect));
                        assert!(r.rect.left() >= clip.left() && r.rect.right() <= clip.right());
                        assert!(
                            plate.replace(r.rect).is_none(),
                            "old and new plates cannot coexist"
                        );
                    }
                    Shape::Text(t) if t.galley.text() == "197" => {
                        panic!("retired live sample reappeared")
                    }
                    Shape::Text(t) if t.galley.text() == "--" => {
                        assert!(clip.contains_rect(painted.clip_rect));
                        missing += 1;
                    }
                    _ => {}
                }
            }
            (after, plate, missing)
        };
        let empty = (14.0, None, 0);
        let first = draw(392.0, Some(6), 3, 100, Some(FpsOnly), false);
        let bar = draw(392.0, Some(6), 3, 100, Some(HorizontalBar), false);
        let detail = draw(392.0, Some(6), 3, 100, Some(DetailVertical), false);
        let full = draw(392.0, Some(6), 3, 100, Some(FullVertical), false);
        for (level, preview) in [
            (FpsOnly, first),
            (HorizontalBar, bar),
            (DetailVertical, detail),
            (FullVertical, full),
        ] {
            assert!(
                preview.1.is_some() && preview.2 > 0,
                "first paint of {level:?} requires an explicit unknown reading"
            );
        }
        assert_ne!(first.1, bar.1);
        assert!(full.0 > detail.0 && detail.0 > first.0);
        assert_eq!(
            draw(392.0, None, 3, 100, Some(FullVertical), true),
            empty,
            "closed"
        );
        assert_eq!(
            draw(392.0, Some(7), 4, 150, Some(FullVertical), true),
            empty,
            "no current witness on reopen"
        );
        assert_eq!(
            draw(392.0, Some(7), 4, 150, None, false),
            empty,
            "no current preference"
        );
        let reopened = draw(392.0, Some(7), 4, 150, Some(FpsOnly), false);
        assert!(reopened.1.is_some() && reopened.2 > 0);
        assert!(
            reopened.0 > first.0,
            "independent large text must already affect layout on first paint"
        );

        // Resize/move the native drawer again with a different configure. The
        // previous frame's large-text pill is not evidence for this output.
        assert_eq!(
            draw(332.0, Some(8), 4, 100, Some(HorizontalBar), true),
            empty
        );
        let moved_bar = draw(332.0, Some(8), 4, 100, Some(HorizontalBar), false);
        assert!(moved_bar.1.is_some() && moved_bar.2 > 0);
        assert_ne!(moved_bar.1, bar.1);
        assert_eq!(draw(332.0, Some(8), 4, 100, Some(Off), false), empty);
        assert_eq!(draw(392.0, Some(9), 5, 100, Some(FpsOnly), false), first);
    }

    #[test]
    fn m44i_hud_reflows_live_insets_after_covered_preview_and_jitter() {
        use super::super::super::focus::{Focus, Place};
        use super::super::super::perf_hud_layout::{
            HudCorner, PerfHudSnapshot, paint_perf_hud_for_managed_game_avoiding_menu,
        };
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};
        use egui::{Color32, FontDefinitions, FontFamily, Rangef, Rect, Shape, pos2, vec2};

        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts
            .families
            .insert(ui::widgets::font_semibold(16.0).family, fallback);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        let control_id = egui::Id::unique("m44i-hud-control");
        focus.current = Some(control_id);

        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let control_fill = Color32::from_rgb(120, 50, 200);
        let heading = i18n::t!("Overlay preview");
        let ram = "1234567890/2345678901 MiB";
        let mut prior_cover = None;
        let mut prior_horizontal_plot = None;
        // A covered drawer scrolls its placeholder while a fresh live paint
        // uses the current game aperture. Resize and change samples between
        // real egui passes, never reinitializing Context or its texture cache.
        for (i, (level, ppp, width, covered, stale, fps)) in [
            (FullVertical, 1.0, 910.0, false, false, 9876.0),
            (DetailVertical, 1.5, 560.0, true, false, 0.0),
            (FullVertical, 1.42, 612.0, true, true, 0.0),
            (HorizontalBar, 1.42, 720.0, false, false, 61.0),
            (HorizontalBar, 1.42, 720.0, false, false, 59.0),
            (DetailVertical, 1.42, 612.0, false, false, 65.0),
            (FpsOnly, 1.5, 560.0, false, false, 63.0),
            (Off, 1.5, 560.0, false, false, 0.0),
            (FullVertical, 1.0, 910.0, false, false, 72.0),
        ]
        .into_iter()
        .enumerate()
        {
            let screen = Rect::from_min_size(pos2(7.25, 11.75), vec2(width, 480.0));
            let control = Rect::from_min_size(screen.min + vec2(14.0, 10.0), vec2(185.0, 44.0));
            let footer =
                Rect::from_min_max(pos2(screen.left(), screen.bottom() - 34.0), screen.max);
            let clip = Rect::from_min_max(
                control.left_bottom(),
                pos2(control.left() + 330.0, footer.top()),
            );
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(ppp);
            let mut snapshot = PerfHudSnapshot {
                native_fps: Some(fps),
                ram_used_mib: Some(1_234_567_890),
                ram_total_mib: Some(2_345_678_901),
                ..Default::default()
            };
            for ms in [8.25, 13.0 + i as f32 * 1.75, 38.0, 12.0] {
                snapshot.push_frametime(ms);
            }
            let mut live = None;
            let mut extent = None;
            let mut out = ctx.run_ui(input, |ui| {
                let control_response = ui.interact(control, control_id, egui::Sense::click());
                control_response.request_focus();
                ui.painter().rect_filled(control, 0, control_fill);
                if covered {
                    let current = CoveredHudVisit::new(
                        session(),
                        NativeQamPaintScope {
                            viewport: ui.ctx().viewport_id(),
                            pass: ui.ctx().cumulative_pass_nr(),
                            ..paint()
                        },
                        Some(100 + i as u64),
                        ui.ctx().cumulative_frame_nr(),
                    );
                    let witness = if stale { prior_cover } else { current };
                    prior_cover = current;
                    let y = clip.top() - 50.0 * ppp;
                    let mut rows = super::super::DrawerRows {
                        ui,
                        theme: &theme,
                        focus: &mut focus,
                        clip,
                        span: Rangef::new(clip.left(), clip.right()),
                        y,
                        s: ppp,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    if let Some(level) = preview_level(current, witness, Some(level)) {
                        paint_preview(&mut rows, level, 150);
                    }
                    extent = Some(rows.y - y);
                } else {
                    live = paint_perf_hud_for_managed_game_avoiding_menu(
                        ui.ctx(),
                        level,
                        &snapshot,
                        HudCorner::TopLeft,
                        (42, 7),
                        [Some(control), Some(footer)],
                    );
                }
            });
            textures.with_frame(&mut out, |_, out| {
                assert!((out.pixels_per_point - ppp).abs() < 0.001);
                assert_eq!(focus.current, Some(control_id));
                assert_eq!(ctx.memory(|m| m.focused()), Some(control_id));
                let mut plates = Vec::new();
                let mut ink = Vec::new();
                for shape in &out.shapes {
                    match &shape.shape {
                        Shape::Rect(r) if r.fill == fill => plates.push((r.rect, shape.clip_rect)),
                        Shape::Text(t) => {
                            let snapped =
                                vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                            let bounds = t.galley.mesh_bounds.translate(snapped);
                            if bounds.intersect(shape.clip_rect).is_positive() {
                                assert!(
                                    !bounds
                                        .intersect(shape.clip_rect)
                                        .intersect(control)
                                        .is_positive()
                                );
                                if t.galley.text() == ram {
                                    assert!(shape.clip_rect.expand(0.01).contains_rect(bounds));
                                }
                                ink.push(t.galley.text());
                            }
                        }
                        _ => {}
                    }
                }
                let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                let plate_meshes: Vec<_> = meshes
                    .iter()
                    .filter(|primitive| {
                        matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                        if mesh.vertices.iter().any(|v| v.color == fill))
                    })
                    .collect();
                if stale || level == Off {
                    assert!(live.is_none() && extent.unwrap_or_default() == 0.0);
                    assert!(plates.is_empty() && plate_meshes.is_empty() && ink.is_empty());
                } else if covered {
                    assert!(extent.is_some_and(|h| h > 0.0));
                    assert_eq!(plates.len(), 1);
                    assert!(clip.contains_rect(plates[0].1));
                    assert!(!plate_meshes.is_empty());
                    assert!(plate_meshes.iter().all(|p| clip.contains_rect(p.clip_rect)));
                    assert!(
                        ink.contains(&"--"),
                        "covered frames must paint unknown readings"
                    );
                    assert!(!ink.contains(&"9876") && !ink.contains(&ram));
                } else {
                    let layout = live.as_ref().expect("space for the current live HUD");
                    assert_eq!(layout.level, level);
                    assert!(screen.contains_rect(layout.panel_rect));
                    assert!(!control.intersect(layout.panel_rect).is_positive());
                    assert!(!footer.intersect(layout.panel_rect).is_positive());
                    assert_eq!(plates, [(layout.panel_rect, layout.panel_rect)]);
                    assert!(
                        plate_meshes
                            .iter()
                            .any(|p| p.clip_rect == layout.panel_rect)
                    );
                    assert!(!ink.contains(&heading));
                    // This actually draws the whole long value, not a shorter
                    // fragment that happens to fit the new clipped viewport.
                    assert_eq!(ink.contains(&ram), level == FullVertical);
                    assert!(
                        ink.contains(&format!("{fps:.0}").as_str()),
                        "current FPS {fps}: {ink:?}"
                    );
                    assert_eq!(
                        ink.contains(&"9876"),
                        i == 0,
                        "old live frame cannot reappear"
                    );
                    assert_eq!(layout.sparkline_rect.is_some(), level != FpsOnly);
                    if let Some(plot) = layout.sparkline_rect {
                        let series: Vec<_> = out
                            .shapes
                            .iter()
                            .filter_map(|shape| match &shape.shape {
                                Shape::Path(path)
                                    if shape.clip_rect == plot && path.points.len() == 4 =>
                                {
                                    Some(&path.points)
                                }
                                _ => None,
                            })
                            .collect();
                        assert_eq!(series.len(), 1, "one current four-sample trace");
                        assert!(series[0].iter().all(|&point| plot.contains(point)));
                        if level == HorizontalBar {
                            // Compare normalized geometry so jitter in frame samples,
                            // not fractional-DPR translation, drives the difference.
                            let y = (series[0][1].y - plot.top()) / plot.height();
                            if let Some(previous) = prior_horizontal_plot.replace(y) {
                                assert!(
                                    (previous - y).abs() > 0.01,
                                    "jitter must update plotted samples"
                                );
                            }
                        }
                    }
                }
            });
        }
    }


    #[test]
    fn m56t_retained_qam_pass_never_reuses_a_previous_game_hud_preview() {
        use super::super::super::publish_qam_configure_generation;
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};

        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 2.try_into().unwrap());
        let a = session();
        let b = ManagedHudSession {
            app: a.app + 1,
            playing_revision: a.playing_revision + 1,
            game_instance: a.game_instance + 1,
            ..a
        };
        let relaunched_a = ManagedHudSession {
            playing_revision: b.playing_revision + 1,
            game_instance: b.game_instance + 1,
            ..a
        };
        let pane = |ctx: &egui::Context, visit| NativeQamPaintScope {
            viewport: ctx.viewport_id(),
            pass: ctx.cumulative_pass_nr(),
            visit,
            ..paint()
        };

        publish_qam_configure_generation(&ctx, Some(6));
        let mut retired_pass = None;
        let mut a_witness = None;
        let mut passes = 0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            passes += 1;
            let now = pane(ctx, 3);
            let current = CoveredHudVisit::from_context(a, now, ctx).unwrap();
            if passes == 1 {
                retired_pass = Some((now, current));
                ctx.request_discard("M56T: re-layout the already visible preview");
                assert!(ctx.will_discard());
                assert!(
                    CoveredHudVisit::from_context(a, now, ctx).is_none(),
                    "discarded pass is not a current preview witness"
                );
            } else {
                let (old_paint, old_witness) = retired_pass.unwrap();
                assert_eq!(current.frame, old_witness.frame, "same visual frame");
                assert!(
                    CoveredHudVisit::from_context(a, old_paint, ctx).is_none(),
                    "retained pass must not reconstruct the old paint stamp"
                );
                assert_eq!(
                    preview_level(Some(current), Some(old_witness), Some(FullVertical)),
                    None
                );
                for level in [FpsOnly, HorizontalBar, DetailVertical, FullVertical] {
                    assert_eq!(
                        preview_level(Some(current), Some(current), Some(level)),
                        Some(level)
                    );
                }
                a_witness = Some(current);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(passes, 2);

        // Retire the native Configure while the game is still the same, then
        // reuse the same egui Context throughout background, switch and reopen.
        let step = |name,
                    scope: Option<ManagedHudSession>,
                    configure,
                    visit,
                    saved: Option<CoveredHudVisit>,
                    level,
                    expected| {
            publish_qam_configure_generation(&ctx, configure);
            let mut witness = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                witness = scope
                    .and_then(|scope| CoveredHudVisit::from_context(scope, pane(ctx, visit), ctx));
                let input = if saved.is_some() { saved } else { witness };
                assert_eq!(preview_level(witness, input, level), expected, "{name}");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            witness
        };
        let full = Some(FullVertical);
        assert!(step("cover closed", Some(a), None, 3, a_witness, full, None).is_none());
        assert!(
            step(
                "background / no managed game",
                None,
                Some(7),
                4,
                a_witness,
                full,
                None
            )
            .is_none()
        );
        assert!(
            step(
                "A to B, delayed A result",
                Some(b),
                Some(7),
                4,
                a_witness,
                full,
                None
            )
            .is_some()
        );
        let b_witness = step(
            "B selects level 2",
            Some(b),
            Some(7),
            4,
            None,
            Some(HorizontalBar),
            Some(HorizontalBar),
        );

        // Do not let frame/configure/visit mismatch alone make the game
        // lifetime assertion pass. In the first new frame, try each old
        // lifetime with this frame's *current* identical paint witness.
        publish_qam_configure_generation(&ctx, Some(8));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let now = pane(ctx, 5);
            let current = CoveredHudVisit::from_context(relaunched_a, now, ctx);
            assert!(current.is_some());
            for (scope, old_level) in [(a, FullVertical), (b, HorizontalBar)] {
                let old_scope = CoveredHudVisit::from_context(scope, now, ctx);
                assert!(old_scope.is_some());
                assert_eq!(
                    preview_level(current, old_scope, Some(old_level)),
                    None,
                    "relaunch rejects the earlier lifetime even with the same retained paint"
                );
            }
            assert_eq!(preview_level(current, b_witness, Some(HorizontalBar)), None);
            assert_eq!(
                preview_level(current, current, None),
                None,
                "waiting for the new profile"
            );
            assert_eq!(
                preview_level(current, current, Some(Off)),
                None,
                "explicitly Off"
            );
            assert_eq!(
                preview_level(current, current, Some(FpsOnly)),
                Some(FpsOnly),
                "fresh level 1"
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
}
