//! The explicitly evidenced native Settings option-list family. Keep the
//! stable row scope here, independent of localized title, user data and value.
use super::{ACCESSIBILITY, AUDIO, DISPLAY, DOWNLOADS, NOTIFICATIONS};
#[cfg(target_os = "linux")]
use super::COMPATIBILITY;
use egui::{Color32, FontId, Galley, Id, Painter, Rect};
use std::sync::Arc;

// Compatibility is a real Linux-only page. On the other platforms the
// same numeric rail position is SYSTEM, not a native compatibility source.
pub(super) fn compatibility_tool(section: usize, row: Id) -> bool {
    #[cfg(target_os = "linux")]
    { section == COMPATIBILITY && row == Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool")) }
    #[cfg(not(target_os = "linux"))]
    { let _ = (section, row); false }
}

pub(super) fn reader_language(section: usize, row: Id) -> bool {
    section == ACCESSIBILITY && row == Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-language"))
}

pub(super) fn applies(section: usize, row: Id) -> bool {
    compatibility_tool(section, row) || reader_language(section, row) || [
        (AUDIO, "audio-output-device"),
        (AUDIO, "audio-input-source"),
        (DOWNLOADS, "dl-region"),
        (ACCESSIBILITY, "disp-acc-colorblind"),
        (DISPLAY, "disp-max-game-resolution"),
        (NOTIFICATIONS, "notif-toast-corner"),
    ].into_iter().any(|(owner, key)| {
        owner == section && row == Id::unique(("bp-set-row", owner, key))
    })
}

pub(super) fn css_unit(view: Rect, scale: f32, pixels_per_point: f32) -> f32 {
    crate::bigpicture::steam_ui::chrome::steam_launcher_css_scale(view, scale, pixels_per_point)
}

/// Prefer full-size wrapping; compact only a label whose ink exceeds its
/// dedicated band. Never borrow the neighboring control's paint or hit area.
pub(super) fn fitted_label(
    painter: &Painter, text: &str, mut font: FontId, color: Color32, width: f32, room: f32,
) -> Arc<Galley> {
    let width = width.max(1.0);
    let room = room.max(1.0);
    let min_size = font.size.min(4.0);
    let mut galley = painter.layout(text.to_owned(), font.clone(), color, width);
    for _ in 0..8 {
        let size = galley.size();
        if (size.y <= room + 0.25 && size.x <= width + 0.25) || font.size <= min_size {
            break;
        }
        let factor = (room / size.y.max(1.0)).min(width / size.x.max(1.0));
        font.size = (font.size * factor.clamp(0.5, 0.92)).max(min_size);
        galley = painter.layout(text.to_owned(), font.clone(), color, width);
    }
    galley
}

/// Only the checklist needs a compact short-viewport presentation. Preserve
/// the selected scale on normal screens and reserve a title plus at least
/// one real 48-point row on narrow/short ones; do not change global option lists.
pub(super) fn checklist_fit_scale(view: Rect, requested: f32) -> f32 {
    requested.min(view.height() * 0.90 / 112.0)
        .min(view.width() * 0.94 / 120.0).max(0.01)
}

pub(super) fn checklist_reveal(offset: f32, top: f32, height: f32, body: f32, total: f32) -> f32 {
    let next = if top < offset { top }
        else if top + height > offset + body { top + height - body }
        else { offset };
    next.clamp(0.0, (total - body).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    // All original rows on this platform retain their exact admission contract.
    #[test]
    fn w52_settings_option_sheet_only_six_exact_section_row_ids() {
        for (section, key) in [
            #[cfg(target_os = "linux")]
            (COMPATIBILITY, "compat-tool"),
            (AUDIO, "audio-output-device"),
            (AUDIO, "audio-input-source"),
            (DOWNLOADS, "dl-region"),
            (ACCESSIBILITY, "disp-acc-colorblind"),
            (ACCESSIBILITY, "disp-reader-language"),
        ] {
            let row = Id::unique(("bp-set-row", section, key));
            assert!(applies(section, row));
            assert!(!applies(section + 100, row));
            assert!(!applies(section, Id::unique(key)));
        }
        for (section, key) in [
            #[cfg(target_os = "linux")]
            (COMPATIBILITY, "compat-show-all"),
            (AUDIO, "audio-mic-volume"),
            (DOWNLOADS, "dl-speed"), (ACCESSIBILITY, "disp-acc-text-scale"),
            (super::super::GENERAL, "gen-lang"), (super::super::DISPLAY, "disp-resolution"),
        ] {
            assert!(!applies(section, Id::unique(("bp-set-row", section, key))));
        }
    }

    #[test]
    fn w52_compatibility_option_sheet_does_not_alias_system_on_any_platform() {
        let system = super::super::SYSTEM;
        let stale = Id::unique(("bp-set-row", system, "compat-tool"));
        assert!(!compatibility_tool(system, stale));
        assert!(!applies(system, stale));
        #[cfg(target_os = "linux")]
        {
            assert_ne!(COMPATIBILITY, system);
            let real = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
            assert!(compatibility_tool(COMPATIBILITY, real));
            assert!(applies(COMPATIBILITY, real));
            assert!(!compatibility_tool(system, real));
            assert!(!compatibility_tool(COMPATIBILITY, stale));
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No synthetic compatibility section: this is the real System
            // route on Windows, at the former Linux-only rail position.
            assert_eq!(system, 9);
        }
    }

    #[test]
    fn w52_settings_option_sheet_catalogue_only_admits_exact_two_new_rows() {
        for (section, key) in [
            (DISPLAY,"disp-max-game-resolution"), (NOTIFICATIONS,"notif-toast-corner"),
        ] {
            let row=Id::unique(("bp-set-row",section,key));
            assert!(applies(section,row));
            assert!(!applies(section+100,row));
            assert!(!applies(section,Id::unique(key)));
        }
        for (section,key) in [
            (DISPLAY,"disp-resolution"), (DISPLAY,"disp-dock-mode"),
            (NOTIFICATIONS,"notif-popup-schedule"), (NOTIFICATIONS,"notif-master-sound"),
            (super::super::KEYBOARD,"osk-theme"),
            (super::super::POWER,"power-charge-limit"),
        ] {
            assert!(!applies(section,Id::unique(("bp-set-row",section,key))));
        }
    }

    #[test]
    fn w53_m48k_device_menu_empty_reorder_and_back_keep_exact_source() {
        use super::super::{
            BigPicture, ChoiceOptions, StepAct, capture_settings_dropdown,
            restore_listed_choice, route_listed_setting_row,
        };
        use crate::bigpicture::{Press, steam_skin_switch::ActiveSkin};
        use egui::{Context, Pos2, RawInput, ViewportId, vec2};

        // The opaque keys are synthetic. No system mixer, backend, preference
        // write or real device is needed to exercise the presented row owner.
        for key in ["audio-output-device", "audio-input-source"] {
            for (dpr, pct) in [(1.0, 100_u8), (1.42, 142), (1.5, 150)] {
                let ctx = Context::default();
                ::ui::install_fonts(&ctx);
                ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
                let mut bp = BigPicture::default();
                bp.open_settings_at(AUDIO, 0.0);
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                let owner = Id::unique(("bp-set-row", AUDIO, key));
                assert!(applies(AUDIO, owner));
                let other = Id::unique(("bp-set-row", AUDIO, "other-owner"));
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![other, owner];
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(760.0, 640.0));
                let pinned = "Pinned endpoint";
                let initial = [
                    ("route:default", "Default"),
                    ("fixture-pinned", pinned),
                    ("fixture-old", "Same display name"),
                ];
                let replacement = [
                    ("fixture-new", "Same display name"),
                    ("route:default", "Default"),
                    ("fixture-pinned", pinned),
                ];
                let mut now = 0.0;
                let mut drive = |bp: &mut BigPicture, entries: Option<&[(&str, &str)]>,
                    activated: bool, keys: &[Press]| {
                    now += 0.25;
                    let mut raw = RawInput { screen_rect: Some(screen), time: Some(now),
                        focused: true, ..RawInput::default() };
                    raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                    let mut presses: Vec<_> = keys.iter().copied().map(|p| (p, false)).collect();
                    let mut picked = None;
                    let mut blocked = false;
                    let mut out = ctx.run_ui(raw, |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                        let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                        blocked = input.blocks_background;
                        let menu = entries.map(|entries| ChoiceOptions {
                            entries: entries.iter().map(|(k, label)| ((*k).into(), (*label).into())).collect(),
                            denied: Some(vec![None; entries.len()]),
                            selected: entries.iter().position(|(k, _)| *k == "fixture-pinned"),
                        });
                        let step = StepAct { menu, run: Box::new(|_, _, _, _| panic!("no preference write")) };
                        route_listed_setting_row(bp, &ctx, owner, "Fixture device", pinned, true, activated, step);
                        if let Some((section, row, choice)) = bp.settings.listed_dropdown.draw(ui, screen, 1.0, &input, None) {
                            restore_listed_choice(bp, section, row);
                            picked = choice.map(|(step, index)| step.menu.unwrap().entries[index].0.clone());
                        }
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert!(picked.is_none(), "stale or cancelled input cannot select {picked:?}");
                    if blocked { assert!(presses.is_empty(), "picker must consume the whole input batch"); }
                    blocked
                };

                drive(&mut bp, Some(&initial), true, &[]);
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(drive(&mut bp, Some(&initial), false, &[]));
                assert!(drive(&mut bp, None, true, &[Press::B, Press::A]));
                assert!(!bp.settings.listed_dropdown.is_open(), "no same-frame reopen after B");
                assert_eq!(bp.settings.last_focus, Some(owner));

                drive(&mut bp, Some(&initial), true, &[]);
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(drive(&mut bp, None, false, &[Press::A]));
                assert!(!bp.settings.listed_dropdown.is_open(), "empty readback retires the presented choices");
                assert_eq!(bp.settings.last_focus, Some(owner));

                drive(&mut bp, Some(&initial), true, &[]);
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(drive(&mut bp, Some(&initial), false, &[]));
                assert!(drive(&mut bp, Some(&replacement), true, &[Press::B, Press::A]));
                assert!(!bp.settings.listed_dropdown.is_open(), "live replacement cannot reopen after B");
                assert_eq!(bp.settings.last_focus, Some(owner));

                drive(&mut bp, Some(&initial), true, &[]);
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(drive(&mut bp, Some(&initial), false, &[]));
                assert!(drive(&mut bp, Some(&replacement), false, &[Press::A]));
                assert!(!bp.settings.listed_dropdown.is_open(), "a reordered replacement is not the reviewed model");
                assert_eq!(bp.settings.last_focus, Some(owner));

                drive(&mut bp, Some(&replacement), true, &[]);
                let (origin, _) = bp.settings.listed_dropdown.opened.as_ref().expect("fresh reopen");
                assert_eq!(origin.value, pinned);
                assert_eq!(origin.options.selected, Some(2));
                assert_eq!(origin.options.entries[2].0, "fixture-pinned");
                assert!(drive(&mut bp, Some(&replacement), false, &[Press::B]));
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.settings.last_focus, Some(owner));
            }
        }
    }


    #[test]
    fn m49s_covered_option_sheet_yields_entire_batch_and_reopens_at_exact_source() {
        use super::super::{BigPicture, ChoiceOptions, StepAct, capture_settings_dropdown,
            route_listed_setting_row};
        use crate::bigpicture::{Press, quick_access::{QuickAccess, Section}, steam_skin_switch::ActiveSkin};
        use egui::{Context, Pos2, RawInput, ViewportId, vec2};

        for modal in [true, false] {
            for (dpr, pct) in [(1.0, 100_u8), (1.42, 142), (1.5, 150)] {
                let ctx = Context::default();
                ::ui::install_fonts(&ctx);
                ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
                let mut bp = BigPicture::default();
                bp.open_settings_at(AUDIO, 0.0);
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                let owner = Id::unique(("bp-set-row", AUDIO, "audio-output-device"));
                let other = Id::unique(("bp-set-row", AUDIO, "audio-input-source"));
                let cover_focus = Id::new("fixture-top-cover");
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![other, owner];
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(760.0, 640.0));
                let mut now = 0.0;
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut drive = |bp: &mut BigPicture, keys: &[Press], activated| {
                    now += 0.25;
                    let mut raw = RawInput { screen_rect: Some(screen), time: Some(now), focused: true,
                        ..Default::default() };
                    raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                    let mut presses: Vec<_> = keys.iter().copied().map(|p| (p, false)).collect();
                    let mut input = None;
                    let mut out = ctx.run_ui(raw, |_| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
                        // The drawer is caller-owned; the launch cover also has
                        // an independent guard inside Settings capture.
                        let foreground = bp.quick_access.is_none();
                        let frame = capture_settings_dropdown(bp, &ctx, &mut presses, foreground, true);
                        input = Some((frame.blocks_background, frame.confirm));
                        let step = StepAct {
                            menu: Some(ChoiceOptions {
                                entries: vec![("fixture-selected".into(), "Default".into()),
                                    ("fixture-next".into(), "Second output".into())],
                                denied: Some(vec![None, None]), selected: Some(0),
                            }),
                            run: Box::new(|_, _, _, _| panic!("fixture must not write preferences")),
                        };
                        route_listed_setting_row(bp, &ctx, owner, "Output", "Default", true, activated, step);
                    });
                    textures.finish(&mut out);
                    (input.unwrap(), presses)
                };
                assert_eq!(drive(&mut bp, &[], true).0, (false, false));
                assert_eq!(drive(&mut bp, &[], false).0, (true, false));
                let old = bp.settings.listed_dropdown.opened.as_ref().unwrap().1;

                bp.focus.current = Some(cover_focus);
                if modal { bp.launch_dialog = true; }
                else { bp.quick_access = Some(QuickAccess::new(1.0, Section::System)); }
                for keys in [[Press::B, Press::A], [Press::A, Press::B]] {
                    let (frame, presses) = drive(&mut bp, &keys, true);
                    assert_eq!(presses, keys.map(|p| (p, false)), "full batch belongs to top owner");
                    assert_eq!(frame, (false, false), "covered sheet cannot arm a choice");
                    assert_eq!(bp.focus.current, Some(cover_focus), "covered sheet must not restore focus");
                    assert!(!bp.settings.listed_dropdown.is_open(), "old sheet must be retired");
                }
                bp.launch_dialog = false;
                bp.quick_access = None;
                assert_eq!(drive(&mut bp, &[], false).0, (false, false));
                assert!(!bp.settings.listed_dropdown.is_open(), "cover removal must not reopen the old sheet");

                drive(&mut bp, &[], true);
                let (origin, new) = bp.settings.listed_dropdown.opened.as_ref().expect("fresh reopen");
                assert!(*new > old);
                assert_eq!((origin.section, origin.row), (AUDIO, owner));
                assert_eq!(origin.options.selected, Some(0));
                assert_eq!(drive(&mut bp, &[Press::A], false), ((true, true), vec![]));

                assert_eq!(drive(&mut bp, &[Press::B, Press::A], true), ((true, false), vec![]));
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.settings.last_focus, Some(owner));
            }
        }
    }



    #[test]
    fn m54l_large_single_choice_retires_removed_row_and_reopens_with_fresh_touch() {
        use crate::bigpicture::{focus::{Dir,Focus},steam_ui::{gap5_picker,primitives::SpDropdownOutcome,settings_paint}};
        use egui::{Context,Event,Key,Modifiers,PointerButton,RawInput,TouchDeviceId,TouchId,TouchPhase,ViewportId,pos2,vec2};
        use SpDropdownOutcome::{Open,Cancelled,Selected};

        for (ppp,scale,pct) in [(1.0,1.0,100_u8),(1.42,1.42,150),(2.0,1.5,150)] {
            let ctx=Context::default();
            ::ui::install_fonts(&ctx);
            ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(460.,300.));
            let row=Id::unique(("bp-set-row",AUDIO,"audio-output-device"));
            assert!(applies(AUDIO,row));
            let old=row.with(("listed-options",AUDIO,1_u64));
            let fresh=row.with(("listed-options",AUDIO,2_u64));
            let long="Synthetic extended output device\nMultiline description\nKeep exact source";
            let initial=["Default","Second","Third","Fourth","Fifth","Sixth","Seventh","Eighth",long,"Cancel"];
            let replacement=["Default","Replacement endpoint\nFresh source description","Cancel"];
            let mut time=0.;
            let mut frame=|focus:&mut Focus,id,rows:&[&str],selected,dir:Option<Dir>,confirm,events:Vec<Event>|{
                time+=0.1;
                let mut raw=RawInput{screen_rect:Some(screen),time:Some(time),focused:true,events,..Default::default()};
                raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point=Some(ppp);
                let mut outcome=Open;
                let mut out=ctx.run_ui(raw,|ui|{
                    settings_paint::publish_native_text_scale(ui.ctx(),pct);
                    focus.begin_drawer(ui,dir,confirm,|_|false,false);
                    let unit=css_unit(screen,scale,ui.ctx().pixels_per_point());
                    outcome=gap5_picker::show_settings_options(ui,focus,screen,id,rows,selected,unit,scale,Some(rows.len()-1));
                });
                textures.finish(&mut out);
                let regions=(0..rows.len()).map(|i|crate::test_textures::last_pass_widget(&ctx,id.with(i))
                    .map(|w|w.interact_rect).filter(|r|r.is_positive()&&screen.contains_rect(*r))).collect::<Vec<_>>();
                let labels=out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)=>Some((text.galley.job.text.clone(),text.galley.elided,
                        text.galley.rows.len(),shape.clip_rect)),
                    _=>None,
                }).collect::<Vec<_>>();
                for r in regions.iter().flatten(){assert!(screen.contains_rect(*r));}
                (outcome,regions,labels)
            };
            let touch=|id,down,pos|vec![
                Event::PointerMoved(pos),
                Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),phase:if down{TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE},
            ];
            // Opening A cannot confirm even if the saved option is already visible.
            assert_eq!(frame(&mut focus,old,&initial,Some(0),None,true,vec![]).0,Open);
            assert_eq!(focus.current,Some(old.with(0usize)));
            for i in 1..9 {
                assert_eq!(frame(&mut focus,old,&initial,Some(0),Some(Dir::Down),false,vec![]).0,Open);
                assert_eq!(focus.current,Some(old.with(i)));
            }
            let settled=frame(&mut focus,old,&initial,Some(0),None,false,vec![]);
            let target=settled.1[8].expect("long option brought inside actual visible hit lane");
            let painted=settled.2.iter().find(|(label,_,_,_)|label==long).expect("actual long label visible");
            assert!(!painted.1 && painted.2>=3);
            assert!(screen.contains_rect(painted.3));
            assert!(target.height()>=crate::bigpicture::paint::MIN_HIT_TARGET_PX);
            // The full-width options have no fake horizontal destinations,
            // and an A bundled with either direction is not a selection.
            for dir in [Dir::Left,Dir::Right] {
                assert_eq!(frame(&mut focus,old,&initial,Some(0),Some(dir),true,vec![]).0,Open);
                assert_eq!(focus.current,Some(old.with(8usize)));
            }
            assert_eq!(frame(&mut focus,old,&initial,Some(0),None,false,touch(1,true,target.center())).0,Open);
            // List replacement removes the previously highlighted row. Its old
            // touch-up and same-batch A must not confirm the new saved index.
            let replaced=frame(&mut focus,old,&replacement,Some(1),None,true,touch(1,false,target.center()));
            assert_eq!(replaced.0,Open);
            assert_eq!(focus.current,Some(old.with(1usize)));
            let new=frame(&mut focus,old,&replacement,Some(1),None,false,vec![]);
            let hit=new.1[1].expect("replacement visible");
            assert!(!new.2.iter().any(|(label,_,_,_)| label==long));
            // Keyboard B is the renderer's Escape; in the real Settings parent,
            // a controller Press::B is handled by capture before draw.
            let b=Event::Key{key:Key::Escape,physical_key:None,pressed:true,repeat:false,modifiers:Modifiers::NONE};
            assert_eq!(frame(&mut focus,old,&replacement,Some(1),None,true,vec![b]).0,Cancelled);
            focus=Focus::default();
            let opened=frame(&mut focus,fresh,&replacement,Some(1),None,true,vec![]);
            assert_eq!(opened.0,Open);assert_eq!(focus.current,Some(fresh.with(1usize)));
            let visible=frame(&mut focus,fresh,&replacement,Some(1),None,false,vec![]).1[1].unwrap();
            assert_eq!(hit,visible);
            assert_eq!(frame(&mut focus,fresh,&replacement,Some(1),None,false,touch(2,true,visible.center())).0,Open);
            assert_eq!(frame(&mut focus,fresh,&replacement,Some(1),None,false,touch(2,false,visible.center())).0,Selected(1));
        }
    }

    #[test]
    fn m54l_sheet_return_uses_live_root_rows_not_deleted_openers() {
        use super::super::{BigPicture,restore_listed_choice};
        use crate::bigpicture::focus::Place;
        use egui::{Context,RawInput,pos2,vec2};
        for (section,stale_key,stable_key) in [
            (AUDIO,"audio-input-source","audio-output-device"),
            (DISPLAY,"disp-max-game-resolution","disp-resolution-survivor"),
        ] {
            let ctx=Context::default();let mut textures=crate::test_textures::FrameTextures::default();
            let mut bp=BigPicture::default();bp.open_settings_at(section,0.);
            let stale=Id::unique(("bp-set-row",section,stale_key));
            let live=Id::unique(("bp-set-row",section,stable_key));
            assert!(applies(section,stale));
            bp.settings.root_rendered=true;bp.settings.root_row_ids=vec![stale,live];
            let view=Rect::from_min_size(pos2(0.,0.),vec2(400.,300.));
            for removed in [false,true,false] {
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                    bp.focus.begin(ui,None,false);
                    if !removed {
                        bp.focus.item(ui,stale,Rect::from_min_size(pos2(20.,20.),vec2(300.,48.)),view,Place::Page);
                    }
                    bp.focus.item(ui,live,Rect::from_min_size(pos2(20.,75.),vec2(300.,48.)),view,Place::Page);
                    bp.settings.pending_step=Some((stale,1));bp.settings.last_row_index=Some(0);
                    bp.settings.rows_paused=Some(stale);
                    restore_listed_choice(&mut bp,section,stale);
                    let target=if removed{live}else{stale};
                    assert_eq!(bp.focus.current,Some(target));
                    assert_eq!(bp.settings.last_focus,Some(target));
                    assert!(bp.settings.pending_step.is_none());
                    if removed {assert!(bp.settings.rows_paused.is_none()&&bp.settings.last_row_index.is_none());}
                    bp.focus.end(&[target],target);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn m54l_parent_pad_horizontal_batch_and_b_close_return_to_surviving_source() {
        use super::super::{BigPicture,ChoiceOptions,StepAct,capture_settings_dropdown,route_listed_setting_row};
        use crate::bigpicture::{Press,focus::{Dir,Place}};
        use egui::{Context,RawInput,pos2,vec2};
        let ctx=Context::default();
        ::ui::install_fonts(&ctx);
        let mut bp=BigPicture::default();bp.open_settings_at(AUDIO,0.);
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        let owner=Id::unique(("bp-set-row",AUDIO,"audio-input-source"));
        let survivor=Id::unique(("bp-set-row",AUDIO,"audio-output-device"));
        bp.settings.root_rendered=true;bp.settings.root_row_ids=vec![owner,survivor];
        let view=Rect::from_min_size(pos2(0.,0.),vec2(460.,300.));
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut frame=|bp:&mut BigPicture,keys:&[Press],open:bool,removed:bool|{
            let mut presses=keys.iter().copied().map(|press|(press,false)).collect::<Vec<_>>();
            let mut seen=None;
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                bp.focus.begin(ui,None,false);
                if !removed {bp.focus.item(ui,owner,Rect::from_min_size(pos2(10.,20.),vec2(400.,48.)),view,Place::Page);}
                bp.focus.item(ui,survivor,Rect::from_min_size(pos2(10.,80.),vec2(400.,48.)),view,Place::Page);
                let input=capture_settings_dropdown(bp,&ctx,&mut presses,true,true);
                if open {
                    let step=StepAct{menu:Some(ChoiceOptions{
                        entries:vec![("old".into(),"Synthetic input".into()),("new".into(),"Alternate input".into())],
                        denied:Some(vec![None,None]),selected:Some(0),
                    }),run:Box::new(|_,_,_,_|panic!("no preference write"))};
                    route_listed_setting_row(bp,&ctx,owner,"Input","Synthetic input",true,true,step);
                }
                seen=Some((input.blocks_background,input.confirm,input.dir));
            });
            textures.finish(&mut out);
            if seen.unwrap().0{assert!(presses.is_empty());}
            seen.unwrap()
        };
        assert_eq!(frame(&mut bp,&[],true,false),(false,false,None));
        assert!(bp.settings.listed_dropdown.is_open());
        assert_eq!(frame(&mut bp,&[Press::A,Press::Move(Dir::Left)],false,false),(true,false,None));
        assert_eq!(frame(&mut bp,&[Press::Move(Dir::Right),Press::A],false,false),(true,false,None));
        // The source row disappears while the picker still owns its input.
        // B wins over A and a stale activation, returns to the surviving row.
        assert_eq!(frame(&mut bp,&[Press::B,Press::A],true,true),(true,false,None));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.settings.last_focus,Some(survivor));
        assert_eq!(bp.focus.current,Some(survivor));
    }

    #[test]
    fn m56i_live_scale_locale_tail_contact_b_does_not_select_or_lose_saved_value() {
        use crate::bigpicture::{focus::{Dir, Focus}, steam_ui::{gap5_picker, primitives::SpDropdownOutcome, settings_paint}};
        use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase, ViewportId, pos2, vec2};
        use SpDropdownOutcome::{Open, Cancelled, Selected};
        let english = ["Option zero", "Option one", "Option two", "Option three", "Option four",
            "Option five", "Option six", "Saved option", "Option eight", "Final option", "Cancel"];
        let french = ["Choix zero", "Premier choix", "Deuxieme choix", "Troisieme choix",
            "Quatrieme choix", "Cinquieme choix", "Sixieme choix",
            "Choix enregistre\nDescription plus longue", "Huitieme choix", "Dernier choix", "Annuler"];
        for (dpr, large_scale) in [(1., 1.5), (1.42, 1.42), (2., 1.5)] {
            let ctx = Context::default();
            ::ui::install_fonts(&ctx);
            ctx.options_mut(|o| o.max_passes=1.try_into().unwrap());
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(460.,300.));
            let owner=Id::unique(("bp-set-row", DOWNLOADS, "dl-region"));
            assert!(applies(DOWNLOADS,owner));
            let old=owner.with(("listed-options",DOWNLOADS,1_u64));
            let localized=owner.with(("listed-options",DOWNLOADS,2_u64));
            let reopened=owner.with(("listed-options",DOWNLOADS,3_u64));
            let mut time=0.;
            let mut frame=|focus:&mut Focus,id,rows:&[&str],scale:f32,pct:u8,dir:Option<Dir>,confirm,events:Vec<Event>|{
                time+=0.1;
                let mut raw=RawInput {screen_rect:Some(screen),time:Some(time),focused:true,events,..Default::default()};
                raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point=Some(dpr);
                let mut outcome=Open;
                let mut out=ctx.run_ui(raw,|ui|{
                    settings_paint::publish_native_text_scale(ui.ctx(),pct);
                    focus.begin_drawer(ui,dir,confirm,|_|false,false);
                    outcome=gap5_picker::show_settings_options(ui,focus,screen,id,rows,Some(7),
                        css_unit(screen,scale,ui.ctx().pixels_per_point()),scale,Some(rows.len()-1));
                });
                textures.finish(&mut out);
                let hits=(0..rows.len()).map(|i|crate::test_textures::last_pass_widget(&ctx,id.with(i))
                    .map(|w|w.interact_rect).filter(|r|r.is_positive()&&screen.contains_rect(*r))).collect::<Vec<_>>();
                let text=out.shapes.iter().filter_map(|s|match &s.shape{
                    egui::Shape::Text(t) if !t.galley.elided=>Some(t.galley.job.text.clone()), _=>None
                }).collect::<Vec<_>>();
                (outcome,hits,text)
            };
            let touch=|serial,down,pos|vec![
                Event::PointerMoved(pos), Event::Touch{device_id:TouchDeviceId(1),id:TouchId(serial),
                    phase:if down{TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE},
            ];
            let esc=||Event::Key{key:Key::Escape,physical_key:None,pressed:true,repeat:false,modifiers:Modifiers::NONE};
            assert_eq!(frame(&mut focus,old,&english,1.,100,None,true,vec![]).0,Open);
            assert_eq!(focus.current,Some(old.with(7usize)));
            let before=frame(&mut focus,old,&english,1.,100,None,false,vec![]);
            let old_hit=before.1[7].expect("saved row visible");
            assert_eq!(frame(&mut focus,old,&english,1.,100,None,false,touch(1,true,old_hit.center())).0,Open);
            // Resize in-place while old contact is pressed; the prior release cannot commit.
            assert_eq!(frame(&mut focus,old,&english,large_scale,150,None,false,vec![]).0,Open);
            assert_eq!(focus.current,Some(old.with(7usize)));
            assert_eq!(frame(&mut focus,old,&english,large_scale,150,None,true,touch(1,false,old_hit.center())).0,Open);
            assert_eq!(focus.current,Some(old.with(7usize)));
            assert_eq!(frame(&mut focus,old,&english,large_scale,150,None,false,vec![]).0,Open);
            assert_eq!(frame(&mut focus,old,&english,large_scale,150,None,false,vec![esc()]).0,Cancelled);
            // Locale change retires the parent catalogue; reopening is a fresh sheet
            // with the same saved value, not an old pointer/label or an index-zero default.
            focus=Focus::default();
            assert_eq!(frame(&mut focus,localized,&french,large_scale,150,None,true,vec![]).0,Open);
            assert_eq!(focus.current,Some(localized.with(7usize)));
            let settled=frame(&mut focus,localized,&french,large_scale,150,None,false,vec![]);
            assert!(settled.2.iter().any(|label|label==french[7]));
            assert!(!settled.2.iter().any(|label|label==english[7]));
            for i in 8..=9 {
                assert_eq!(frame(&mut focus,localized,&french,large_scale,150,Some(Dir::Down),false,vec![]).0,Open);
                assert_eq!(focus.current,Some(localized.with(i)));
            }
            let bottom=frame(&mut focus,localized,&french,large_scale,150,None,false,vec![]);
            let tail=bottom.1[9].expect("last actual value is fully reachable");
            assert!(tail.height()>=crate::bigpicture::paint::MIN_HIT_TARGET_PX);
            assert_eq!(frame(&mut focus,localized,&french,large_scale,150,None,false,touch(2,true,tail.center())).0,Open);
            let mut back=touch(2,false,tail.center());back.push(esc());
            // B / Escape wins even when touch release and A arrive on the last visible row.
            assert_eq!(frame(&mut focus,localized,&french,large_scale,150,None,true,back).0,Cancelled);
            focus=Focus::default();
            assert_eq!(frame(&mut focus,reopened,&french,large_scale,150,None,true,vec![]).0,Open);
            assert_eq!(focus.current,Some(reopened.with(7usize)));
            let fresh=frame(&mut focus,reopened,&french,large_scale,150,None,false,vec![]).1[7].unwrap();
            assert_eq!(frame(&mut focus,reopened,&french,large_scale,150,None,false,touch(3,true,fresh.center())).0,Open);
            assert_eq!(frame(&mut focus,reopened,&french,large_scale,150,None,false,touch(3,false,fresh.center())).0,Selected(7));
        }
    }

}
