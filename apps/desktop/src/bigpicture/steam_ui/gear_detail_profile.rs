//! Captured Steam detail-gear vocabulary. Restrict it to this surface: "Developer"
//! elsewhere in Steam describes a game's publisher/development studio.
pub(super) fn caption(native_zh: bool, key: &str, fallback: &'static str) -> &'static str {
    if !native_zh { return fallback; }
    match key {
        "favorite" => "添加至收藏夹",
        "remove_favorite" => "从收藏夹中移除",
        "back" => "返回",
        "unhide" => "从隐藏中删除",
        "unprivate" => "取消私密标记",
        "collections" => "添加至",
        "remove_collections" => "移除出",
        "developer" => "开发者",
        _ => fallback,
    }
}

/// The real local backend may have an empty membership list. Opening that
/// list is not a removal. Never invent a member or permit a Steam VDF write.
pub(super) fn show_remove(detail: bool, editable_member: bool, local_backend: bool, steam_member: bool) -> bool {
    editable_member || (detail && (local_backend || steam_member))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w201_official_g12_lexicon_is_contextual() {
        for (k, label) in [("favorite", "添加至收藏夹"), ("collections", "添加至"),
            ("remove_collections", "移除出"), ("developer", "开发者")] {
            assert_eq!(caption(true, k, "fallback"), label);
            assert_eq!(caption(false, k, "fallback"), "fallback");
        }
        assert_eq!(caption(true, "cancel", "取消"), "取消");
    }

    #[test]
    fn w201_root_gate_truth_table_does_not_invent_remove_capability() {
        for detail in [false, true] { for local in [false, true] { for steam in [false, true] {
            assert_eq!(show_remove(detail, false, local, steam), detail && (local || steam));
            assert!(show_remove(detail, true, local, steam));
        } } }
    }

    #[test]
    fn m49b_detail_gear_switch_paints_only_current_title_and_favorite_status() {
        use super::super::{
            GameGearMenuModel, GameGearMenuState, GearMenuView, M36pGearLocalResponse,
            draw_gear_menu, gear_row_id, m36p_gear_local_response_key,
        };
        use egui::{RawInput, Rect, Shape, ViewportId, emath::GuiRounding, pos2, vec2};

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let a = GameGearMenuModel {
                detail_gear: true,
                gap6_keyboard_play: None,
                host: None,
                storage: None,
                app_id: 410_001,
                title: format!("Alpha {}", "long synthetic title ".repeat(16))
                    .trim_end()
                    .to_owned(),
                is_soundtrack: false,
                installed: true,
                favorite: true,
                hidden: false,
                private: Some(false),
                can_open_controller: true,
                can_manage_controller_defaults: true,
                can_reset_controller_defaults: true,
                can_move_install: false,
                has_multiple_copies: false,
                can_manage_local_collections: true,
                local_collections: vec![],
                steam_account: 1,
                steam_static_rows: vec![],
                steam_read_only_collections: vec![],
            };
            let b = GameGearMenuModel {
                app_id: 410_002,
                title: format!("Beta {}", "different synthetic title ".repeat(16))
                    .trim_end()
                    .to_owned(),
                favorite: false,
                ..a.clone()
            };
            let original_status = "从收藏夹中移除";
            let next_status = "添加至收藏夹";
            let capture = m36p_gear_local_response_key();
            let mut time = 1.0;
            let mut draw =
                |state: &mut GameGearMenuState, model: &GameGearMenuModel, width: f32| {
                    time += 0.1;
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 850.0));
                    let mut raw = RawInput {
                        screen_rect: Some(screen),
                        time: Some(time),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(1.42);
                    super::super::super::settings_paint::publish_native_text_scale(&ctx, 150);
                    ctx.data_mut(|d| d.insert_temp(capture, Vec::<M36pGearLocalResponse>::new()));
                    let mut action = (None, false);
                    let mut frame = ctx.run_ui(raw, |ui| {
                        action = draw_gear_menu(state, ui, screen, 1.0, time, 0.0, model);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut frame);
                    let rows = ctx
                        .data(|d| d.get_temp::<Vec<M36pGearLocalResponse>>(capture))
                        .unwrap();
                    (frame, action, rows)
                };

            let mut old = GameGearMenuState::new(a.app_id, 0.0);
            let aid = gear_row_id(a.app_id, GearMenuView::Root, "favorite", 0);
            let bid = gear_row_id(b.app_id, GearMenuView::Root, "favorite", 0);
            let context_action = |model: &GameGearMenuModel| {
                gear_row_id(model.app_id, GearMenuView::Root, "manage", 0)
            };
            let inspect = |frame: &egui::FullOutput,
                           rows: &[M36pGearLocalResponse],
                           active: &GameGearMenuModel,
                           previous: &GameGearMenuModel,
                           on: &str,
                           off: &str,
                           current_id,
                           stale_id| {
                let text = |needle: &str| {
                    frame.shapes.iter().find_map(|item| match &item.shape {
                        Shape::Text(t) if t.galley.text() == needle => Some((item.clip_rect, t)),
                        _ => None,
                    })
                };
                let (clip, title) =
                    text(&active.title).expect("the current game title must be painted");
                assert!(!title.galley.elided);
                assert!(text(&previous.title).is_none());
                assert!(
                    text(off).is_none(),
                    "the previous game's favorite status must not leak"
                );
                let (_, status) = text(on).expect("current game's favorite status");
                let current = rows
                    .iter()
                    .find(|r| r.id == current_id)
                    .expect("current favorite entry");
                let manage = rows
                    .iter()
                    .find(|r| r.id == context_action(active))
                    .expect("current Manage entry");
                assert!(current.interact_rect.is_positive() && manage.interact_rect.is_positive());
                assert!(
                    rows.iter()
                        .all(|r| r.id != stale_id && r.id != context_action(previous))
                );

                let ink = |t: &egui::epaint::TextShape| {
                    t.galley
                        .mesh_bounds
                        .translate(t.pos.round_to_pixels(frame.pixels_per_point).to_vec2())
                };
                let title_ink = ink(title);
                assert!(title_ink.is_positive() && clip.expand(0.001).contains_rect(title_ink));
                assert!(
                    current
                        .interact_rect
                        .expand(0.001)
                        .contains_rect(ink(status))
                );
                assert!(!current.interact_rect.intersect(title_ink).is_positive());
                assert!(!manage.interact_rect.intersect(title_ink).is_positive());
            };

            let (frame, event, rows) = draw(&mut old, &a, 780.0);
            assert_eq!(event, (None, false));
            inspect(
                &frame,
                &rows,
                &a,
                &b,
                original_status,
                next_status,
                aid,
                bid,
            );

            // Just changing the current game with the old gear visit in hand
            // must retire it before it can paint or register interactive rows.
            let (retired, event, rows) = draw(&mut old, &b, 448.0);
            assert_eq!(event, (None, true));
            assert!(
                retired
                    .shapes
                    .iter()
                    .all(|item| !matches!(&item.shape, Shape::Text(t)
                if t.galley.text() == a.title || t.galley.text() == original_status))
            );
            assert!(rows.is_empty());

            let mut fresh = GameGearMenuState::new(b.app_id, 0.0);
            let (frame, event, rows) = draw(&mut fresh, &b, 448.0);
            assert_eq!(event, (None, false));
            inspect(
                &frame,
                &rows,
                &b,
                &a,
                next_status,
                original_status,
                bid,
                aid,
            );

            let mut reopened = GameGearMenuState::new(a.app_id, 0.0);
            let (frame, event, rows) = draw(&mut reopened, &a, 448.0);
            assert_eq!(event, (None, false));
            inspect(
                &frame,
                &rows,
                &a,
                &b,
                original_status,
                next_status,
                aid,
                bid,
            );
        });
    }

    #[test]
    fn m49b_detail_gear_caption_ink_stays_out_of_narrow_action_lane_after_switch() {
        use super::super::gear_manage_paint::paint_bounded_label;
        use egui::{
            Align2, Color32, FontId, RawInput, Rect, Shape, ViewportId, emath::GuiRounding, pos2,
        };
        let ctx = egui::Context::default();
        let alpha = "Alpha narrow title with long descenders ".repeat(12);
        let beta = "Beta distinct title with narrow wrapping ".repeat(12);
        let action = Rect::from_min_max(pos2(6.0, 40.0), pos2(154.0, 84.0));
        let action_id = egui::Id::unique("m49b-protected-gear-action");
        for (title, other, width, dpr) in [
            (&alpha, &beta, 148.0, 1.0),
            (&beta, &alpha, 91.0, 1.42),
            (&alpha, &beta, 91.0, 1.42),
        ] {
            let cell = Rect::from_min_max(pos2(6.3, 4.2), pos2(6.3 + width, 38.0));
            let mut raw = RawInput::default();
            raw.viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                paint_bounded_label(
                    ui.painter(),
                    cell,
                    Align2::CENTER_CENTER,
                    title,
                    FontId::proportional(27.0),
                    Color32::WHITE,
                );
                ui.interact(action, action_id, egui::Sense::click());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let hit = crate::test_textures::last_pass_widget(&ctx, action_id)
                .expect("the action must be registered in the completed pass");
            assert_eq!(hit.interact_rect, action);
            let mut paints = out.shapes.iter().filter_map(|item| match &item.shape {
                Shape::Text(text) => Some((item.clip_rect, text)),
                _ => None,
            });
            let (clip, text) = paints
                .next()
                .expect("a readable current caption is required");
            assert_eq!(text.galley.text(), title);
            assert!(!text.galley.elided);
            assert!(paints.all(|(_, t)| t.galley.text() != other));
            let ink = text
                .galley
                .mesh_bounds
                .translate(text.pos.round_to_pixels(dpr).to_vec2());
            assert!(ink.is_positive() && cell.expand(0.001).contains_rect(ink));
            assert!(!action.intersect(ink).is_positive() && !action.intersect(clip).is_positive());
        }
    }

    #[test]
    fn m54d_gear_caps_preserve_properties_and_retire_disappearing_manage_rows() {
        use super::super::{build_gear_menu_rows, gear_row_id, gear_uninstall_selection_retired,
            GameGearMenuModel,GearMenuView,GearHostModel,GearHostReceipt,GearHostAction,GearHostState};
        let owner=7;
        let app=42;
        let host=|state, primary, can_uninstall| GearHostModel {
            state, primary:Some(primary), show_primary:true, can_uninstall,
            receipt:GearHostReceipt{key:egui::Id::unique(("synthetic",state)),
                #[cfg(all(target_os="linux",target_arch="aarch64"))] volume:None},
        };
        let installed=GameGearMenuModel {
            detail_gear:true,gap6_keyboard_play:None,
            host:Some(host(GearHostState::Installed,GearHostAction::Play,true)),storage:None,
            app_id:app,title:"Offline fixture".into(),is_soundtrack:false,installed:true,
            favorite:false,hidden:false,private:None,can_open_controller:true,
            can_manage_controller_defaults:true,can_reset_controller_defaults:false,
            can_move_install:true,has_multiple_copies:false,can_manage_local_collections:false,
            local_collections:vec![],steam_account:owner,steam_static_rows:vec![],steam_read_only_collections:vec![],
        };
        let running=GameGearMenuModel {
            host:Some(host(GearHostState::Running,GearHostAction::RunningDetails,false)),
            can_move_install:false,..installed.clone()
        };
        let absent=GameGearMenuModel {
            host:Some(host(GearHostState::Absent,GearHostAction::Install,false)),installed:false,
            can_move_install:false,..installed.clone()
        };
        let root=GearMenuView::Root;let manage=GearMenuView::Manage;
        let root_id=|m:&GameGearMenuModel,key:&'static str|{
            build_gear_menu_rows(m,root).iter().enumerate().find(|(_,r)|r.key==key)
                .map(|(i,r)|gear_row_id(m.app_id,root,r.key,i)).unwrap()
        };
        let prop=root_id(&installed,"properties");
        let manage_opener=root_id(&installed,"manage");
        let uninstall=gear_row_id(app,manage,"uninstall",0);
        for model in [&installed,&running,&absent] {
            assert_eq!(root_id(model,"properties"),prop);
            assert_eq!(root_id(model,"manage"),manage_opener);
            let rows=build_gear_menu_rows(model,manage);
            assert_eq!(rows.last().unwrap().key,"back");
            assert!(rows.iter().any(|r|r.key=="controller"),"existing handheld enhancement kept");
            assert!(!rows.iter().any(|r|r.key=="properties"),"not a duplicate child entry");
            assert_eq!(gear_uninstall_selection_retired(app,manage,Some(uninstall),&rows),
                model.host.as_ref().is_some_and(|h|!h.can_uninstall));
        }
        let next=GameGearMenuModel{app_id:43,..absent};
        assert_ne!(root_id(&next,"properties"),prop);
        assert_ne!(root_id(&next,"manage"),manage_opener);
        let soundtrack=GameGearMenuModel{is_soundtrack:true,..installed};
        assert!(!build_gear_menu_rows(&soundtrack,root).iter().any(|r|
            matches!(r.key,"properties"|"manage"|"controller"|"uninstall")));
    }

    #[test]
    fn m57g_manage_back_restores_its_exact_opener_after_installed_rows_disappear() {
        use super::super::{
            GameGearMenuModel, GameGearMenuState, GearHostAction, GearHostModel,
            GearHostReceipt, GearHostState, GearMenuView, build_gear_menu_rows,
            gear_rendered_row_id, gear_storage_selection_retired,
            gear_uninstall_selection_retired,
        };
        use crate::bigpicture::input::Press;
        use egui::Id;

        let app = 710_045;
        let owner = 70;
        let root = GearMenuView::Root;
        let child = GearMenuView::Manage;
        let make_host = |state, primary, can_uninstall| GearHostModel {
            state,
            primary: Some(primary),
            show_primary: true,
            can_uninstall,
            receipt: GearHostReceipt {
                key: Id::unique(("m57g-host-fixture", state)),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None,
            },
        };
        let installed = GameGearMenuModel {
            app_id: app,
            title: "Property fixture with a long title ".repeat(12),
            detail_gear: true,
            gap6_keyboard_play: None,
            host: Some(make_host(GearHostState::Installed, GearHostAction::Play, true)),
            storage: None,
            is_soundtrack: false,
            installed: true,
            favorite: false,
            hidden: false,
            private: None,
            can_open_controller: true,
            can_manage_controller_defaults: true,
            can_reset_controller_defaults: false,
            can_move_install: true,
            has_multiple_copies: false,
            can_manage_local_collections: true,
            local_collections: Vec::new(),
            steam_account: owner,
            steam_static_rows: Vec::new(),
            steam_read_only_collections: Vec::new(),
        };
        let absent = GameGearMenuModel {
            host: Some(make_host(GearHostState::Absent, GearHostAction::Install, false)),
            installed: false,
            can_move_install: false,
            can_open_controller: false,
            can_manage_controller_defaults: false,
            can_manage_local_collections: false,
            ..installed.clone()
        };
        let row = |model: &GameGearMenuModel, view, key| {
            build_gear_menu_rows(model, view).iter().enumerate().find(|(_, row)| row.key == key)
                .map(|(index, row)| (index, gear_rendered_row_id(model, view, row, index)))
        };
        let (old_index, manage) = row(&installed, root, "manage").expect("old Manage opener");
        let (new_index, surviving) = row(&absent, root, "manage").expect("new Manage opener");
        assert_ne!(old_index, new_index, "change the real ordinal rather than just a label");
        assert_eq!(manage, surviving);
        let root_properties = row(&absent, root, "properties").unwrap().1;
        assert_ne!(root_properties, manage);
        assert!(row(&absent, child, "properties").is_none());

        let old_child = build_gear_menu_rows(&installed, child);
        let new_child = build_gear_menu_rows(&absent, child);
        let installed_copy = row(&installed, child, "browse").unwrap().1;
        let uninstall = row(&installed, child, "uninstall").unwrap().1;
        assert!(!gear_storage_selection_retired(app, child, Some(installed_copy), &old_child));
        assert!(gear_storage_selection_retired(app, child, Some(installed_copy), &new_child));
        assert!(gear_uninstall_selection_retired(app, child, Some(uninstall), &new_child));
        assert_eq!(new_child.last().unwrap().key, "back");

        let mut state = GameGearMenuState::new(app, 0.0);
        state.observe_login(owner, 1);
        state.focus.current = Some(manage);
        state.scroll.pos = 18.0;
        state.scroll.target = 21.0;
        state.push_submenu(child, manage);
        assert_eq!(state.view, child);
        assert!(state.focus.current.is_none() && state.scroll.pos == 0.0,
            "the original root cannot donate focus or scroll to its child");
        state.focus.current = Some(installed_copy);
        assert!(!state.handle_press(Press::A, 1.0));
        assert!(state.pending_press);
        assert!(!state.handle_press(Press::B, 1.0), "first B stays inside Gear");
        assert_eq!(state.view, root);
        assert_eq!(state.focus.current, Some(surviving));
        assert_eq!((state.scroll.pos, state.scroll.target), (18.0, 21.0));
        assert!(!state.handle_press(Press::A, 1.0));
        assert!(!state.pending_press, "same Back batch must not activate a different menu");
        assert!(!state.take_accepted_confirm());
        assert!(state.handle_press(Press::B, 2.0), "second B closes only the current root");

        let replacement = GameGearMenuModel { app_id: app + 1, ..absent };
        assert_ne!(row(&replacement, root, "manage").unwrap().1, manage);
    }

}
