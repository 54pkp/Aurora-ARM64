//! Full desktop gear-menu integration; pure row-face tests stay in the shared painter.
use egui::{Rect, pos2, vec2};

// Exercise the real root and Manage painters through draw_gear_menu. The
// isolated storage ticket supplies a disabled Move row without touching any
// installation, and a long translated reason must not acquire a hit target.
#[test]
fn w52_gear_root_chevrons_and_manage_disabled_text_share_actual_row_geometry() {
    use super::{
        GameGearMenuModel, GameGearMenuState, GearMenuView, GearStorageHold, GearStorageView,
        build_gear_menu_rows, draw_gear_menu,
    };
    use std::sync::Arc;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    for lang in [i18n::Lang::French, i18n::Lang::Russian] {
        crate::builtin::with_language(lang, || {
            for scale in [1.42_f32, 1.42 * 1.5] {
                let drawer = Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - 42.0 * scale));
                let model = GameGearMenuModel {
                    detail_gear: true,
                    gap6_keyboard_play: None,
                    host: None,
                    storage: Some(Arc::new(GearStorageView {
                        account: (42, 2, 1),
                        app: 440,
                        visit: (17, 21),
                        access: (0, false),
                        revision: (14, 15, 16),
                        selected: None,
                        candidates: vec![],
                        volumes: vec![],
                        browse: false,
                        move_install: true,
                        choose: false,
                        move_hold: Some(GearStorageHold::Running),
                    })),
                    app_id: 440,
                    title: "Synthetic gear".into(),
                    is_soundtrack: false,
                    installed: true,
                    favorite: true,
                    hidden: false,
                    private: Some(false),
                    can_open_controller: true,
                    can_manage_controller_defaults: true,
                    can_reset_controller_defaults: true,
                    can_move_install: true,
                    has_multiple_copies: false,
                    can_manage_local_collections: true,
                    local_collections: vec![],
                    steam_account: 42,
                    steam_static_rows: vec![("fixture".into(), "Synthetic collection".into(), true)],
                    steam_read_only_collections: vec![],
                };
                let id = |view: GearMenuView, key: &'static str| {
                    egui::Id::unique(("sp-gear-row", model.app_id, view as u8, key, 0_usize))
                };
                let make_ctx = || {
                    let ctx = egui::Context::default();
                    super::super::paint::set_reduced_motion_ctx(&ctx, true);
                    ctx
                };

                let ctx = make_ctx();
                let root_rows = build_gear_menu_rows(&model, GearMenuView::Root);
                let mut state = GameGearMenuState::new(model.app_id, 0.0);
                state.observe_login(model.steam_account, 2);
                let mut result = None;
                let mut hits = Vec::new();
                let mut frame = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        result = Some(draw_gear_menu(&mut state, ui, drawer, scale, 1.0, 0.0, &model));
                        hits = root_rows.iter().map(|row|
                            ui.ctx().read_response(id(GearMenuView::Root, row.key)).map(|r| r.interact_rect)
                        ).collect::<Vec<_>>();
                    },
                );
                frame.textures_delta.clear();
                assert_eq!(result, Some((None, false)));
                assert_eq!(hits.len(), root_rows.len());
                for (row, hit) in root_rows.iter().zip(hits) {
                    let row_rect = hit.expect("visible root row has a hit rectangle");
                    assert!(drawer.expand(0.5).contains_rect(row_rect));
                    assert!((row_rect.height() - 48.0 * scale).abs() <= 1.0);
                    let mut label_count = 0;
                    let mut chevron_count = 0;
                    for item in &frame.shapes {
                        if let egui::Shape::Text(text) = &item.shape
                            && text.galley.text() == row.label.as_str()
                        {
                            label_count += 1;
                            let label_rect = text.galley.rect.translate(text.pos.to_vec2());
                            assert!(!text.galley.elided);
                            assert!(row_rect.expand(1.0).contains_rect(label_rect));
                            assert!(item.clip_rect.expand(1.0).contains_rect(label_rect));
                            if row.has_submenu {
                                // The public label's fitted ink cannot cover the separate arrow gutter.
                                assert!(label_rect.right() <= row_rect.right() - 20.0 * scale + 1.0);
                            }
                        }
                        if let egui::Shape::Path(path) = &item.shape
                            && path.points.len() == 3
                            && path.points.iter().all(|&p| row_rect.contains(p))
                            && (path.points[1].y - row_rect.center().y).abs() < 1.0
                            && path.points.iter().all(|p| p.x > row_rect.right() - 20.0 * scale)
                        {
                            chevron_count += 1;
                        }
                    }
                    assert_eq!(label_count, 1, "{:?}/{}: {}", lang, scale, row.key);
                    assert_eq!(chevron_count, usize::from(row.has_submenu), "{}", row.key);
                }

                // First layout with Back preselected reveals the bottom row
                // and the disabled long reason just above it. Both remain
                // inside the same aperture (and the disabled reason is not a hit).
                let ctx = make_ctx();
                let mut state = GameGearMenuState::new(model.app_id, 0.0);
                state.observe_login(model.steam_account, 2);
                state.view = GearMenuView::Manage;
                let back_id = id(GearMenuView::Manage, "back");
                let move_id = id(GearMenuView::Manage, "move");
                state.focus.current = Some(back_id);
                let rows = build_gear_menu_rows(&model, GearMenuView::Manage);
                let blocked = rows.iter().find(|row| row.key == "move").expect("synthetic Move");
                assert!(blocked.label.contains(" · "));
                let mut result = None;
                let mut back_hit = None;
                let mut move_hit = None;
                let mut frame = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        result = Some(draw_gear_menu(&mut state, ui, drawer, scale, 1.0, 0.0, &model));
                        back_hit = ui.ctx().read_response(back_id).map(|r| r.interact_rect);
                        move_hit = ui.ctx().read_response(move_id).map(|r| r.interact_rect);
                    },
                );
                frame.textures_delta.clear();
                assert_eq!(result, Some((None, false)));
                assert!(move_hit.is_none(), "a disabled Move reason must not expose an action");
                let back = back_hit.expect("the bottom row is revealed on first layout");
                assert!(drawer.expand(0.5).contains_rect(back));
                assert!((back.height() - 48.0 * scale).abs() <= 1.0);
                let blocked_ink = frame.shapes.iter().find_map(|item| match &item.shape {
                    egui::Shape::Text(text) if text.galley.text() == blocked.label.as_str() =>
                        Some((item.clip_rect, text)),
                    _ => None,
                }).expect("the disabled reason remains readable");
                let (clip, text) = blocked_ink;
                let ink_rect = text.galley.rect.translate(text.pos.to_vec2());
                assert!(!text.galley.elided);
                assert!(clip.expand(1.0).contains_rect(ink_rect));
                assert!(text.galley.rows.len() >= 2, "long disabled reason exercises wrapping");
                assert!(drawer.expand(1.0).contains_rect(ink_rect));
                assert!(ink_rect.bottom() <= back.top() + 1.0);
            }
        });
    }
}
