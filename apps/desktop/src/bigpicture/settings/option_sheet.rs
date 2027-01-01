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


}
