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
                let mut textures = crate::test_textures::FrameTextures::default();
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
                textures.finish(&mut frame);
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
                let mut textures = crate::test_textures::FrameTextures::default();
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
                textures.finish(&mut frame);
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

#[test]
fn m28e_properties_language_card_transitions_and_picker_scroll_focus_isolation() {
    use super::{
        GamePropertiesTab, PropertiesDropdownInput, PropertyLanguageAccess,
        begin_complete_property_row, paint_property_language_entry,
        property_language_compact_caption, property_language_entry_height,
        property_language_readout, property_language_row_ready,
        property_language_single_choice, property_language_well_width,
        reconcile_property_focus, show_properties_adaptive_picker,
    };
    use crate::bigpicture::{
        focus::{Dir, Focus},
        game_language::{self, LanguageHold},
        steam_skin::SpPalette,
        steam_ui::{gap5_geometry::Menu, primitives::SpDropdownOutcome},
    };
    use egui::{Color32, Id};
    use i18n::t;

    let one = [String::from("schinese")];
    let two = [String::from("schinese"), String::from("japanese")];
    assert!(property_language_single_choice("", Some(&one)));
    assert!(!property_language_single_choice("", Some(&two)));

    // 1. Multi-frame & multi-scale card transitions:
    //    single-choice (ReadOnly) -> newly added unsynced language (Pending)
    //    -> installed vs pending-download (Deferred) -> foreign AppID switch.
    for scale in [1.0_f32, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let width = 1007.0 * scale.min(1.42);
        let expected_well = property_language_well_width(width, scale);
        let row_42 = Id::unique(("bp-manage-language", 42_u32));
        let row_43 = Id::unique(("bp-manage-language", 43_u32));
        let mut focus = Focus::default();

        // Single-choice read-only: stale focus on language_row must rebase to General.
        focus.current = Some(row_42);
        let mut active_tab = GamePropertiesTab::General;
        let tabs = [GamePropertiesTab::General, GamePropertiesTab::Updates];
        assert!(reconcile_property_focus(
            &mut focus,
            &mut active_tab,
            &tabs,
            row_42,
            PropertyLanguageAccess::ReadOnly,
        ));
        assert_eq!(focus.current, Some(GamePropertiesTab::General.id()));

        let single_caption = property_language_readout(
            PropertyLanguageAccess::ReadOnly,
            "",
            Some("schinese"),
            None,
            Some(&one),
            None,
        );
        assert_eq!(single_caption, game_language::label("schinese").as_ref());

        let unsynced_caption = property_language_readout(
            PropertyLanguageAccess::Select,
            "japanese",
            Some("schinese"),
            None,
            Some(&two),
            Some(true),
        );
        assert!(unsynced_caption.contains(game_language::label("japanese").as_ref()));
        assert!(unsynced_caption.contains(t!("Pending")));
        assert!(!unsynced_caption.contains(t!("Installed")));

        let installed_caption = property_language_compact_caption(
            PropertyLanguageAccess::Select,
            "",
            Some("japanese"),
            None,
            Some(&two),
            Some(true),
        );
        assert_eq!(installed_caption, game_language::label("japanese").as_ref());

        let states = [
            (
                row_42,
                None,
                single_caption.as_str(),
                Some("Read only / Language options: 1"),
                PropertyLanguageAccess::ReadOnly,
                false,
            ),
            (
                row_42,
                Some(Id::new(("m28e-app42-unsynced", scale.to_bits()))),
                unsynced_caption.as_str(),
                None,
                PropertyLanguageAccess::Select,
                false,
            ),
            (
                row_42,
                Some(Id::new(("m28e-app42-unsynced", scale.to_bits()))),
                unsynced_caption.as_str(),
                None,
                PropertyLanguageAccess::Select,
                true,
            ),
            (
                row_42,
                Some(Id::new(("m28e-app42-installed", scale.to_bits()))),
                installed_caption.as_str(),
                None,
                PropertyLanguageAccess::Select,
                false,
            ),
            (
                row_42,
                None,
                unsynced_caption.as_str(),
                Some(LanguageHold::Downloading.notice()),
                PropertyLanguageAccess::Deferred(LanguageHold::Downloading),
                false,
            ),
            // Switching to a different AppID (43) must not inherit App 42's readiness.
            (
                row_43,
                Some(Id::new(("m28e-app43-installed", scale.to_bits()))),
                installed_caption.as_str(),
                None,
                PropertyLanguageAccess::Select,
                false,
            ),
        ];

        for (row_id, scope, caption, detail, access, expect_activate) in states {
            let mut activated = false;
            let mut painted = false;
            focus.current = Some(row_id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, true);
                    let h = property_language_entry_height(ui.painter(), width, scale, caption, detail);
                    let rect = Rect::from_min_size(pos2(308.0, 173.0), vec2(width, h));
                    let ready = property_language_row_ready(ui.ctx(), scope, rect, screen, &mut painted);
                    let gesture = begin_complete_property_row(ui, &mut focus, row_id, rect, screen, scope);
                    let hit = paint_property_language_entry(
                        ui, &mut focus, row_id, rect, screen, caption, detail, scale, access, ready,
                    );
                    activated = gesture.accept(ui, row_id, hit);
                    assert_eq!(focus.exists(row_id), access == PropertyLanguageAccess::Select);
                },
            );
            textures.finish(&mut out);
            assert_eq!(activated, expect_activate, "scale={scale} access={access:?} caption={caption}");
            assert_eq!(painted, scope.is_some());
            assert!(
                out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(well)
                    if (well.fill == Color32::from_rgb(0x44, 0x46, 0x4d) || well.fill == SpPalette::FOCUS_BG)
                        && (well.rect.width() - expected_well).abs() < 0.05)),
                "language well width must stay stable across card transitions at scale {scale}"
            );
        }
    }

    // 2. Adaptive language picker: long-list D-pad scroll & option replacement
    //    (e.g., newly added language arriving mid-session) must never fire a stale press.
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let mut focus = Focus::default();
    let mut input = PropertiesDropdownInput::default();
    let base_options = [
        "Keep game language",
        "Simplified Chinese / Installed",
        "English / Update required",
        "Japanese / Pending",
        "French / Pending",
        "German / Pending",
        "Spanish (Spain) / Pending",
        "Russian / Pending",
        "Korean / Pending",
        "Language options",
    ];
    let sig_v1 = Id::new("m28e-lang-picker-v1");
    let sig_v2 = Id::new("m28e-lang-picker-v2");

    // Frame 1: initial open blocks activation and focuses selected item (1).
    let mut step = |focus: &mut Focus, sig: Id, opts: &[&str], dir: Option<Dir>, press: bool| {
        let mut outcome = SpDropdownOutcome::Open;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() },
            |ui| {
                focus.begin(ui, dir, press);
                outcome = show_properties_adaptive_picker(
                    ui, focus, view, sig, Menu::Language, opts, Some(1), 1.42, "Language", &mut input,
                );
            },
        );
        textures.finish(&mut out);
        outcome
    };
    assert_eq!(step(&mut focus, sig_v1, &base_options, None, true), SpDropdownOutcome::Open);
    assert_eq!(focus.current, Some(sig_v1.with(1_usize)));
    // Scroll down several items to exercise scrolling & focus tracking.
    for expected in 2..=6_usize {
        assert_eq!(step(&mut focus, sig_v1, &base_options, Some(Dir::Down), false), SpDropdownOutcome::Open);
        assert_eq!(focus.current, Some(sig_v1.with(expected)));
    }
    // Option list changes (newly added language arrives): held press must NOT select.
    let mut updated_options = base_options.to_vec();
    updated_options.insert(3, "Italian / Pending");
    assert_eq!(step(&mut focus, sig_v2, &updated_options, None, true), SpDropdownOutcome::Open);
    assert_eq!(focus.current, Some(sig_v2.with(1_usize)));
}

// Use the actual General guarded card call pattern: raw compatibility cards
// have a different pointer tolerance contract. Do not broaden their scope.
#[test]
fn m55q_properties_long_labels_keep_complete_right_control_and_hit() {
    use super::{paint_properties_card_dropdown, paint_properties_card_toggle,guarded_complete_property_row};
    use crate::bigpicture::{focus::Focus, paint,steam_skin::{SpPalette,SpMetrics}};
    use egui::{Color32,Id,Event,PointerButton,Modifiers};
    let label="Language and input selection";
    let sub="Long translated explanation for the current game configuration";
    let value="Português (Brasil) — Ctrl + Shift + Alt + F12";
    for (width,scale) in [(350.0,1.42),(460.0,1.42),(350.0,2.13),(460.0,2.13)] {
        let ctx=egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx,true);
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.,0.),vec2(640.,480.));
        let row=Rect::from_min_size(pos2(30.,30.),vec2(width,64.*scale));
        let toggle=row.translate(vec2(0.,row.height()+8.));
        let id=Id::unique("m55q-prop-dropdown");
        let tid=Id::unique("m55q-prop-toggle");
        let mut focus=Focus::default();
        focus.current=Some(id);
        let mut paint_frame=|focus:&mut Focus,events:Vec<Event>| {
            let mut acts=(false,false);
            let mut hits=(None,None);
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,events,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                acts.0=guarded_complete_property_row(ui,focus,id,row,screen,Some(id.with("scope")),|ui,focus|paint_properties_card_dropdown(ui,focus,id,row,screen,label,Some(sub),value,scale));
                acts.1=guarded_complete_property_row(ui,focus,tid,toggle,screen,Some(tid.with("scope")),|ui,focus|paint_properties_card_toggle(ui,focus,tid,toggle,screen,label,Some(sub),true,scale));
                hits=(ui.ctx().read_response(id).map(|r|r.interact_rect),ui.ctx().read_response(tid).map(|r|r.interact_rect));
            });
            textures.finish(&mut out);
            (out,hits,acts)
        };
        let (out,hits,acts)=paint_frame(&mut focus,vec![]);
        assert_eq!(acts,(false,false));
        assert_eq!(hits,(Some(row),Some(toggle)));
        assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Rect(r) if r.rect==row && r.fill==SpPalette::SETTINGS_FOCUS_END)));
        let well=out.shapes.iter().find_map(|shape|match &shape.shape{
            egui::Shape::Rect(r) if r.fill==SpPalette::FOCUS_BG && row.contains_rect(r.rect)=>Some(r.rect),
            _=>None,
        }).expect("focused dropdown well");
        assert!(well.right()<=row.right() && well.left()>=row.center().x-1.);
        let path=out.shapes.iter().find_map(|shape|match &shape.shape {
            egui::Shape::Path(path) if path.points.len()==3 && path.points.iter().all(|p|row.contains(*p)) => Some(path),
            _=>None,
        }).expect("actual right-end dropdown glyph");
        assert!(path.points.iter().all(|p|well.contains(*p)),"dropdown glyph must stay completely in the well: {width} {scale}");
        let arrow_left=path.points.iter().map(|p|p.x).fold(f32::INFINITY,f32::min);
        let mut value_paints=0;
        for shape in &out.shapes {
            if let egui::Shape::Text(t)=&shape.shape{
                let bounds=t.galley.rect.translate(t.pos.to_vec2());
                if row.contains(bounds.center()) {
                    assert!(row.expand(1.).contains_rect(bounds),"row text clipped by row");
                    if bounds.center().x>well.left(){
                        value_paints+=1;
                        assert!(bounds.right()<=arrow_left+1.,"selected value ink must not cover arrow");
                    }else{
                        assert!(bounds.right()<=well.left()+1.,"caption ink must not cover well");
                    }
                }
            }
        }
        assert_eq!(value_paints,1);
        let track=out.shapes.iter().find_map(|shape|match &shape.shape{
            egui::Shape::Rect(r) if r.fill==SpPalette::BLUE_8 && toggle.contains_rect(r.rect)=>Some(r.rect),
            _=>None,
        }).expect("actual toggle rail");
        assert!(toggle.contains_rect(track));
        assert!((track.width()-SpMetrics::TOGGLE_WIDTH*scale).abs()<0.1);
        assert!((track.height()-SpMetrics::TOGGLE_HEIGHT*scale).abs()<0.1);
        let tap=|p,pressed|Event::PointerButton{pos:p,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        for (p,expected) in [(well.center(),(true,false)),(track.center(),(false,true)),(pos2(row.right()+5.,row.center().y),(false,false))] {
            let (_,_,down)=paint_frame(&mut focus,vec![Event::PointerMoved(p),tap(p,true)]);
            assert_eq!(down,(false,false));
            let (_,_,up)=paint_frame(&mut focus,vec![tap(p,false)]);
            assert_eq!(up,expected,"complete operation region owns a fresh tap only");
        }
    }
}
