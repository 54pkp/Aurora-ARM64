//! Regression coverage for the settings shell and its domain modules.

use super::*;
use crate::test_textures::FrameTextures;
use super::system::{gap2_clock_at, gap2_system_clock_slot, gap2_timezone_row, system_update_summary_rows};

fn w24_mode_snapshot(generation:u64, current:dock_profile::OutputMode, automatic:bool) -> dock_profile::ModeSnapshot {
    use dock_profile::{ModePhase,OutputMode};
    dock_profile::ModeSnapshot{generation, connector:"DP-1".into(),current:Some(current),
        modes:vec![OutputMode{width:1280,height:720,mhz:60000},OutputMode{mhz:59940,..current},current,current],
        automatic,ticket:None,phase:ModePhase::Idle,remaining_ms:0,detail:String::new()}
}

#[test]
fn w181_display_resolution_rows_gate_manual_choice_but_keep_game_cap() {
    use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
    let prefs = DisplayResolutionPrefs {
        automatic: false, manual: ResolutionPreset::Uhd, ..Default::default()
    };
    let current = dock_profile::OutputMode { width: 1920, height: 1080, mhz: 60000 };
    let automatic = w24_mode_snapshot(7, current, true);
    let manual = w24_mode_snapshot(7, current, false);
    let unavailable = display::unavailable_display_modes();

    for (snap, editable, observed) in [
        (&automatic, true, Some(true)), (&manual, true, Some(false)),
        (&automatic, false, Some(true)), (&manual, false, Some(false)),
        (&unavailable, false, None), (&unavailable, true, None),
    ] {
        for game_max in [ResolutionPreset::Default, ResolutionPreset::Hd] {
            let rows = display_resolution_rows(DisplayResolutionPrefs { game_max, ..prefs }, snap, editable);
            let [auto, physical, cap] = &rows;
            if let Some(expected) = observed {
                assert!(matches!(auto, Row::Toggle { key, on, enabled, .. }
                    if key == "disp-auto-resolution" && *on == expected && *enabled == editable));
            } else {
                // No current mode is different from a confirmed Manual mode.
                assert!(matches!(auto, Row::Choice { key, value, at_start: true, at_end: true, step, .. }
                    if key == "disp-auto-resolution" && value == t!("Unknown") && step.menu.is_none()));
            }
            let Row::Choice { key, value, at_start, at_end, step, .. } = physical else {
                panic!("missing physical mode selector");
            };
            assert_eq!(key, "disp-resolution");
            if observed.is_some() {
                assert!(value.contains("60.000 Hz"));
            } else {
                assert_eq!(value, t!("Unavailable"));
            }
            if editable && observed.is_some() {
                let menu = step.menu.as_ref().expect("editable output modes");
                assert_eq!(menu.entries.len(), 4);
                assert_eq!(menu.selected, Some(if observed == Some(true) { 0 } else { 3 }));
            } else {
                assert!(*at_start && *at_end && step.menu.is_none());
            }

            // The game resolution cap remains independently selectable even without an output.
            let Row::Choice { key, step, .. } = cap else { panic!("missing game cap") };
            assert_eq!(key, "disp-max-game-resolution");
            let menu = step.menu.as_ref().expect("game cap selector");
            assert!(menu.denied.is_none());
            assert_eq!(menu.entries[0].0, "game-cap:default");
            let hd = menu.entries.iter().position(|e| e.0 == "game-cap:1280x720").expect("HD cap");
            assert_ne!(hd, 0);
            assert_eq!(menu.selected, Some(if game_max == ResolutionPreset::Default { 0 } else { hd }));
        }
    }
}

#[test]
fn w24_modes_are_exact_native_choices_and_old_generation_cannot_select() {
    let high=dock_profile::OutputMode{width:1920,height:1080,mhz:60000};
    let low=dock_profile::OutputMode{mhz:59940,..high};
    let snap=w24_mode_snapshot(7,high,false);
    let modes=display::exact_mode_choices(&snap);
    assert_eq!(modes,[None,Some(dock_profile::OutputMode{width:1280,height:720,mhz:60000}),Some(low),Some(high)]);
    assert_ne!(display::exact_mode_option_key(&snap,Some(low)),display::exact_mode_option_key(&snap,Some(high)));
    assert!(display::exact_output_mode_label(low).contains("59.940 Hz"));
    assert!(display::exact_output_mode_label(high).contains("60.000 Hz"));
    assert_ne!(display::exact_mode_option_key(&snap,None),display::exact_mode_option_key(&w24_mode_snapshot(8,high,false),None));
    assert!(!same_mode_selector_source(&snap,&w24_mode_snapshot(8,high,false)));
    let mut invalid=snap.clone(); invalid.modes.retain(|m|*m!=high);
    assert!(display::exact_mode_choices(&invalid).is_empty());
    let mut preview=snap.clone(); preview.phase=dock_profile::ModePhase::Preview; preview.ticket=Some(5); preview.remaining_ms=2000;
    assert!(display::exact_mode_choices(&preview).is_empty());
}

#[test]
fn w24_preview_fake_clock_same_ticket_readback_and_finalized_only() {
    use dock_profile::ModePhase::*;
    let now=std::time::Instant::now();
    let high=dock_profile::OutputMode{width:1920,height:1080,mhz:60000};
    let low=dock_profile::OutputMode{mhz:59940,..high};
    let idle=w24_mode_snapshot(7,high,false);
    let mut preview=ModePreviewUi::new(&idle,Some(low),77,now,10).unwrap();
    let mut observed=idle.clone(); observed.ticket=Some(77); observed.phase=Applying; observed.remaining_ms=13000;
    assert!(!preview.can_keep(&observed,now));
    observed.phase=Preview; assert!(!preview.can_keep(&observed,now));
    observed.current=Some(low); assert!(preview.can_keep(&observed,now));
    let mut wrong=observed.clone(); wrong.ticket=Some(78); assert!(!preview.can_keep(&wrong,now));
    wrong=observed.clone();wrong.generation=8; assert_eq!(preview.terminal(&wrong,now),Some(ModePreviewTerminal::Replaced));
    assert!(!preview.can_keep(&observed,now+std::time::Duration::from_secs(15)));
    for (scope,focused,foreground,back) in [(false,true,true,false),(true,false,true,false),(true,true,false,false),(true,true,true,true)] {
        assert!(preview.should_cancel(scope,focused,foreground,back,now));
    }
    assert!(!preview.should_cancel(true,true,true,false,now));
    observed.phase=Confirmed; observed.remaining_ms=1000; preview.confirm_requested=true;
    assert_eq!(preview.terminal(&observed,now),None);
    observed.remaining_ms=0; assert_eq!(preview.terminal(&observed,now),Some(ModePreviewTerminal::Kept));
    observed.phase=Reverted; observed.current=Some(high);
    assert_eq!(preview.terminal(&observed,now),Some(ModePreviewTerminal::Restored));
    observed.current=Some(low); assert_eq!(preview.terminal(&observed,now),Some(ModePreviewTerminal::Unverified));
    observed.phase=Failed; assert_eq!(preview.terminal(&observed,now),Some(ModePreviewTerminal::Failed));
    assert_eq!(preview.terminal(&display::unavailable_display_modes(),now+std::time::Duration::from_secs(17)),Some(ModePreviewTerminal::Unverified));
    let auto=ModePreviewUi::new(&idle,None,9,now,10).unwrap();
    observed.ticket=Some(9);observed.phase=Preview;observed.remaining_ms=5000;observed.automatic=true;observed.current=Some(low);
    let saved=auto.saved_snapshot(&observed);
    assert_eq!(saved.current,Some(high));assert!(!saved.automatic);assert_eq!(saved.phase,Applying);
    let mut replacement=observed.clone();replacement.generation=99;
    assert_eq!(auto.saved_snapshot(&replacement),replacement);
    assert!(auto.can_keep(&observed,now)); observed.automatic=false;assert!(!auto.can_keep(&observed,now));
}

#[test]
fn w24_preview_modal_geometry_remeasures_for_rotated_and_high_dpi_output() {
    for (width,height,scale) in [(1920.0,1080.0,1.0),(1080.0,1920.0,2.0),(640.0,360.0,1.5)] {
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(width,height));
        let g=mode_preview_geometry(screen,scale).unwrap();
        assert!(screen.contains_rect(g.panel));
        for rect in [g.title,g.body,g.restore,g.keep] {assert!(g.panel.contains_rect(rect) && rect.is_positive());}
        assert!(!g.restore.intersects(g.keep)); assert!(g.restore.height()>=44.0*g.scale && g.keep.height()>=44.0*g.scale);
    }
    assert!(mode_preview_geometry(Rect::NOTHING,1.0).is_none());
}

#[test]
fn w181_display_resolution_survives_prefs_round_trip_and_old_saves() {
    use crate::app::{DisplayResolutionPrefs, Prefs, ResolutionPreset};
    let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
    assert_eq!(prefs.display_resolution, DisplayResolutionPrefs::default());
    prefs.display_resolution = DisplayResolutionPrefs {
        automatic: true, manual: ResolutionPreset::FullHd, game_max: ResolutionPreset::Wxga,
    };
    let saved = serde_json::to_value(&prefs).unwrap();
    assert_eq!(saved["display_resolution"]["manual"], "1920x1080");
    assert_eq!(saved["display_resolution"]["game_max"], "1280x800");
    let loaded: Prefs = serde_json::from_value(saved).unwrap();
    assert_eq!(loaded.display_resolution, prefs.display_resolution);
}

#[test]
// Historical CI selector refers to the old fixed split. Keep running it;
// the measured contract is 20vw (256 at 1280), not a frozen 280px.
fn steam_settings_title_is_rail_local_and_actual_split_is_280() {
    let view = Rect::from_min_size(pos2(30.0, 40.0), vec2(1280.0, 640.0));
    let layout = steam_settings_layout(view, 1.0);
    assert_eq!(layout.rail.width(), 256.0);
    assert_eq!(layout.rail.right(), layout.pane.left());
    assert_eq!(layout.list, layout.rail);
    assert_eq!(layout.header_top, view.top() + 22.0);
    assert!(layout.content_x > layout.rail.right());
    let narrow = steam_settings_layout(Rect::from_min_size(view.min, vec2(600.0, 500.0)), 1.5);
    assert!(narrow.rail.width() <= 600.0 * 0.34 && narrow.content_w > 0.0);

    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut out = ctx.run_ui(
        egui::RawInput { screen_rect: Some(view), ..Default::default() },
        |ui| {
            paint_steam_settings_columns(ui.painter(), layout);
            let row = Rect::from_min_size(layout.list.min, vec2(layout.rail.width(), 52.0));
            paint_unavailable_settings_category(ui.painter(), row, t!("Cloud"), 1.0, view.width());
        },
    );
    textures.finish(&mut out);
    assert!(!out.shapes.iter().any(|shape| matches!(
        &shape.shape, egui::Shape::Text(text) if text.galley.job.text.as_str() == t!("Settings")
    )), "Steam rail has no separate Settings caption");
    let marker = t!("Not available in Aurora");
    assert!(out.shapes.iter().any(|shape| matches!(
        &shape.shape, egui::Shape::Text(text) if text.galley.job.text == marker && layout.list.contains(text.pos)
    )));
}

#[test]
fn w11_initial_steam_section_respects_deep_links_and_aurora_keeps_its_display_route() {
    let mut fresh = SettingsState::default();
    assert!(!fresh.initialize_section(true, true));
    assert_eq!(fresh.section, SYSTEM);

    let mut skipped = SettingsState::default();
    skipped.open_at(KEYBOARD);
    assert!(!skipped.initialize_section(true, true));
    assert_eq!(skipped.section, KEYBOARD);

    let mut legacy = SettingsState::default();
    assert!(!legacy.initialize_section(false, true));
    assert_eq!(legacy.section, GENERAL);
    legacy.open_at(ACCESSIBILITY);
    assert!(legacy.initialize_section(false, true));
    assert_eq!(legacy.section, DISPLAY);
}

#[test]
fn w11_accessibility_moves_only_existing_real_effects() {
    let mut bp = BigPicture::default();
    bp.settings.accessibility_loaded = true; // isolated; never read home-state in this test.
    let ctx = egui::Context::default();
    let rows = accessibility_rows(&mut bp, false, true, Some(&ctx));
    assert!(matches!(rows.as_slice(), [
        Row::Choice { key: a, wide_slider: Some(WideSlider { kind: WideSliderKind::TextScale, .. }), .. }, Row::Toggle { key: b, act: Act::Effect(_), .. },
        Row::Toggle { key: c, act: Act::Effect(_), .. }, Row::Choice { key: d, .. },
    ] if a == "disp-acc-text-scale" && b == "disp-acc-high-contrast"
        && c == "disp-acc-reduced-motion" && d == "disp-acc-colorblind"));
}

#[test]
fn w14_settings_light_intent_never_guesses_or_clears_brightness() {
    assert_eq!(settings_light_request(None, ChoiceChange::Step(1)), None);
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Step(1)), Some((55, false)));
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Step(-1)), Some((45, false)));
    assert_eq!(settings_light_request(Some(5), ChoiceChange::Step(-1)), None);
    assert_eq!(settings_light_request(Some(98), ChoiceChange::Step(1)), Some((100, false)));
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(0)), Some((5, true)));
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(95)), Some((100, true)));
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(96)), None);
    assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(45)), None);
}

#[test]
fn w14_wide_slider_maps_input_to_the_rendered_track_without_replaying_current_step() {
    let rect = Rect::from_min_size(pos2(100.0, 200.0), vec2(1200.0, 176.0));
    let (slider, icon) = settings_wide_slider_track(rect, WideSliderKind::TextScale, 1.9);
    assert!(!icon && slider.width() > 1100.0 && rect.contains(slider.max));
    let track = primitives::compute_sp_slider_geometry(slider, 0.4, 1.9).track;
    assert_eq!(settings_wide_slider_index(track.left(), 0.4, track, 6), Some(0));
    assert_eq!(settings_wide_slider_index(track.right(), 0.4, track, 6), Some(5));
    assert_eq!(settings_wide_slider_index(track.left() + track.width() * 0.4, 0.4, track, 6), None);
    assert_eq!(settings_wide_slider_index(f32::NAN, 0.4, track, 6), None);
    assert_eq!(settings_wide_slider_index(track.center().x, 0.4, track, 0), None);
    let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(65.0, 120.0));
    let (small, icon) = settings_wide_slider_track(tiny, WideSliderKind::Brightness, 1.5);
    assert!(!icon && small.is_positive() && tiny.contains(small.max));
    assert!(settings_wide_slider_height(WideSliderKind::TextScale, 1.9) > 170.0);
}


#[test]
fn w50_reader_compact_geometry_and_same_travel_survive_zoom_and_clips() {
    use super::dropdowns::W21BodyInput;
    let slider = WideSlider { kind: WideSliderKind::Reader, steps: 101, enabled: true };
    for scale in [1.0_f32, 1.42, 1.9, 2.0] {
        let h = settings_wide_slider_row_height(slider.kind, scale, true);
        assert!((h - 48.0 * scale).abs() < 0.01);
        assert_eq!(settings_wide_slider_row_height(slider.kind, scale, false), h);
        let row = Rect::from_min_size(pos2(308.5 * scale, 473.5 * scale), vec2(1007.0 * scale, h));
        let (field, icon) = settings_wide_slider_track(row, slider.kind, scale);
        assert!(!icon && row.contains_rect(field));
        assert!((field.width() - 250.0 * scale).abs() < 0.02);
        assert!((field.height() - 24.0 * scale).abs() < 0.02);
        assert!((row.right() - field.right() - 12.0 * scale).abs() < 0.02);
        assert!((field.center().y - row.center().y).abs() < 0.02);
        let geometry = primitives::compute_sp_slider_geometry(field, 0.5, scale);
        assert!((geometry.track.height() - 6.0 * scale).abs() < 0.02);
        assert!((geometry.handle_radius - 12.0 * scale).abs() < 0.02);
        assert!((geometry.track.left() - field.left() - geometry.handle_radius).abs() < 0.02);
        assert!((field.right() - geometry.track.right() - geometry.handle_radius).abs() < 0.02);
        // The real hit lane extends to 44 CSS pixels, yet the pointer
        // reads the same inset thumb travel used for the full visual rail.
        let touch = field.expand2(vec2(0.0, 10.0 * scale)).intersect(row);
        assert!((touch.height() - 44.0 * scale).abs() < 0.02);
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, field.left()), Some(0));
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, field.right()), Some(100));
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, geometry.handle_center.x), None);
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale,
            geometry.track.left() + geometry.track.width() * 0.8), Some(80));
        let body = |clip| W21BodyInput { native: true, active: true, scrolling: false,
            direction: None, clip, reveal: std::cell::Cell::new(None) };
        assert!(body(row).visible(row, Some(field)));
        assert!(body(field).visible(row, Some(field))); // compact viewport, reveal actual control
        let clipped = Rect::from_min_max(field.min, field.max - vec2(1.0 * scale, 0.0));
        assert!(!body(clipped).visible(row, Some(field)));
        // Disabled/unknown/overlay cannot even enter the shared edit boundary.
        let disabled = WideSlider { enabled: false, ..slider };
        assert!(!settings_wide_slider_can_edit(disabled, false, Some(0.5)));
        assert!(!settings_wide_slider_can_edit(slider, true, Some(0.5)));
        assert!(!settings_wide_slider_can_edit(slider, false, None));
        assert!(!settings_wide_slider_can_edit(slider, false, Some(f32::NAN)));
        assert_eq!(settings_wide_slider_pick(disabled, Some(0.5), field, scale, field.right()), None);
        assert_eq!(settings_wide_slider_pick(slider, None, field, scale, field.right()), None);
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, f32::NAN), None);
        // Narrow cards reserve label space rather than covering it with the rail.
        let narrow = Rect::from_min_size(row.min, vec2(190.0 * scale, h));
        let (narrow_field, _) = settings_wide_slider_track(narrow, slider.kind, scale);
        let inset = steam_skin_settings::settings_field_inset(narrow.width(), scale);
        assert!(narrow.contains_rect(narrow_field) && narrow_field.width() < field.width());
        assert!(narrow_field.left() - (narrow.left() + inset) > 12.0 * scale);
        assert!(primitives::compute_sp_slider_geometry(narrow_field, 0.5, scale).track.is_positive());
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), narrow_field, scale, narrow_field.right()), Some(100));
        // Keep all five existing ranges' travel and the four legacy edit gates.
        // NightWarmth, like Reader, now requires a finite painted readback.
        for kind in [WideSliderKind::Brightness, WideSliderKind::TextScale,
            WideSliderKind::ColorVibrance, WideSliderKind::ColorTemperature, WideSliderKind::NightWarmth]
        {
            let legacy = WideSlider { kind, steps: 101, enabled: true };
            if kind == WideSliderKind::NightWarmth {
                for fraction in [0.0, 0.5, 1.0] {
                    assert!(settings_wide_slider_can_edit(legacy, false, Some(fraction)));
                    assert!(!settings_wide_slider_can_edit(legacy, true, Some(fraction)));
                    assert!(!settings_wide_slider_can_edit(WideSlider { enabled: false, ..legacy }, false, Some(fraction)));
                }
                for missing in [None, Some(f32::NAN), Some(f32::INFINITY), Some(f32::NEG_INFINITY)] {
                    assert!(!settings_wide_slider_can_edit(legacy, false, missing));
                }
            } else {
                assert!(settings_wide_slider_can_edit(legacy, false, None));
            }
            let (old_field, _) = settings_wide_slider_track(row, kind, scale);
            if kind == WideSliderKind::NightWarmth {
                for missing in [None, Some(f32::NAN), Some(f32::INFINITY), Some(f32::NEG_INFINITY)] {
                    assert_eq!(settings_wide_slider_pick(legacy, missing, old_field, scale, old_field.right()), None);
                }
            }
            let line = primitives::compute_sp_slider_geometry(old_field, 0.5, scale).track;
            assert_eq!(settings_wide_slider_pick(legacy, Some(0.5), old_field, scale, line.right()),
                settings_wide_slider_index(line.right(), 0.5, line, legacy.steps));
        }
    }
}

#[test]
fn w50_reader_paints_one_label_full_rail_and_real_disabled_readback_without_value_caption() {
    use crate::bigpicture::steam_skin::SpPalette;
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let scale = 1.42;
    let card = Rect::from_min_size(pos2(100.0, 80.0), vec2(1007.0 * scale, 48.0 * scale));
    let slider = WideSlider { kind: WideSliderKind::Reader, steps: 101, enabled: true };
    let label = "Fixture reader control";
    for enabled in [true, false] {
        let mut field = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))),
            ..Default::default()
        }, |ui| {
            field = paint_settings_wide_slider(ui.painter(), card, WideSlider { enabled, ..slider },
                0.5, label, "50% fixture value", "fixture status", false, scale, true);
        });
        textures.finish(&mut out);
        let geometry = primitives::compute_sp_slider_geometry(field, 0.5, scale);
        let rail = Rect::from_min_max(pos2(field.left(),geometry.track.top()), pos2(field.right(),geometry.track.bottom()));
        let fill = Rect::from_min_max(rail.min, pos2(geometry.handle_center.x, rail.bottom()));
        let fill_color = if enabled { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_10 };
        let handle_color = if enabled { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_11 };
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.rect == rail && r.fill == SpPalette::SLIDER_TRACK_UNFILLED)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.rect == fill && r.fill == fill_color)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Circle(c) if c.center == geometry.handle_center
                && (c.radius - geometry.handle_radius).abs() < 0.01 && c.fill == handle_color)));
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text == label)).count(), 1);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text.contains("50%") || t.galley.job.text.contains("fixture status"))));
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::LineSegment { .. })));
    }
}

#[test]
fn w14_display_projection_keeps_real_color_preview_and_legacy_choices() {
    let rows = vec![
        Row::ColorPreview { params: super::super::color_pass::DisplayColorParams::default(), hdr_bypass: true },
        choice("disp-refresh-rate", "Refresh", "", "120 Hz".into(), false, true, step_act(|_, _, _, _| {})),
        choice("disp-vibrancy", "Color", "", "1×".into(), false, false, step_act(|_, _, _, _| {})),
        toggle("disp-night-mode", "Night", "", false, act(|_, _, _| {})),
    ];
    let projected = steam_display_rows(rows, Row::Info { label: "Brightness".into(), value: "47%".into() });
    assert!(matches!(projected.as_slice(), [
        Row::Info { label, .. }, Row::Choice { key: refresh, .. }, Row::Choice { key: color, .. },
        Row::ColorPreview { hdr_bypass: true, .. }, Row::Toggle { key: night, .. },
    ] if label == "Brightness" && refresh == "disp-refresh-rate" && color == "disp-vibrancy" && night == "disp-night-mode"));
    assert!(matches!(interface_language_row(true), Row::Choice { key, step, .. }
        if key == "gen-lang" && step.menu.is_some()));
}

#[test]
fn w16_settings_slider_geometry_uses_one_thumb_inset_and_does_not_move_the_endpoints() {
    let bright = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 140.0));
    let access = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 176.0));
    for (r, kind, x, y) in [
        (bright, WideSliderKind::Brightness, 593.6, 289.0),
        (access, WideSliderKind::TextScale, 532.8, 296.6),
    ] {
        let (field, has_icon) = settings_wide_slider_track(r, kind, 1.9);
        assert_eq!(has_icon, kind == WideSliderKind::Brightness);
        let geometry = primitives::compute_sp_slider_geometry(field, 0.4, 1.9);
        assert!((geometry.track.left() - x).abs() < 0.01);
        assert!((geometry.track.right() - 1844.2).abs() < 0.01);
        assert!((geometry.track.center().y - y).abs() < 0.01);
        assert_eq!(settings_wide_slider_index(geometry.track.left(), 0.4, geometry.track, 6), Some(0));
        assert_eq!(settings_wide_slider_index(geometry.track.right(), 0.4, geometry.track, 6), Some(5));
    }
}

#[test]
fn w16_brightness_paints_a_sun_without_borrowing_a_font_glyph() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let rect = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 140.0));
    let center = pos2(550.85, 289.0);
    let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
        let slider = WideSlider { kind: WideSliderKind::Brightness, steps: 96, enabled: true };
        paint_settings_wide_slider(ui.painter(), rect, slider, 0.47, "Brightness", "47%", "", false, 1.9, true);
    });
    textures.finish(&mut result);
    let rays = result.shapes.iter().filter(|s| matches!(&s.shape,
        egui::Shape::LineSegment { points, .. } if (points[0] - center).length() < 13.0));
    assert_eq!(rays.count(), 8);
    assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
        if (c.center - center).length() < 0.1 && (c.radius - 7.6).abs() < 0.01)));
}

#[test]
fn w16_controller_actions_are_compact_and_paint_once_without_covering_device_names() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let row = Rect::from_min_size(pos2(510.0, 262.0), vec2(1357.0, 122.0));
    let f = settings_action_field(row, 1.9).unwrap();
    assert!((f.button.left() - 1540.2).abs() < 0.01);
    assert!((f.button.top() - 285.0).abs() < 0.01);
    assert!((f.button.width() - 304.0).abs() < 0.01);
    assert!(f.title.right() < f.button.left());
    assert!(settings_action_field(Rect::from_min_size(row.min, vec2(220.0, 60.0)), 1.0).is_none());
    let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
        let p = ui.painter();
        let title = p.layout_no_wrap("Test controller".into(), w::font(16.0 * 1.9), Color32::WHITE);
        SettingsPageLayout::paint_settings_action_field(p, f, "G", &title, Color32::WHITE, "Test input", false, 1.9);
    });
    textures.finish(&mut result);
    assert_eq!(result.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == f.button && r.fill == super::super::steam_skin::SpPalette::SURFACE_TRANSLUCENT_15)).count(), 1);
    assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
        if t.galley.job.text == "Test controller" && s.clip_rect.right() < f.button.left())));
    assert!((steam_step_value_font(true, 1.9).size - 30.4).abs() < 0.01);
    assert!((steam_step_value_font(false, 1.9).size - 41.8).abs() < 0.01);
}

#[test]
fn w16_inventory_precedes_calibration_with_exact_existing_row_identity_and_no_synthetic_pad() {
    let refresh = || Row::Button {
        key: "ctrl-refresh".into(), icon: "", label: "Refresh".into(),
        danger: false, checked: false, act: Act::OpenControllerCalibration,
    };
    let calibration = || Row::Button {
        key: CONTROLLER_CALIBRATION_ENTRY.into(), icon: "", label: "Calibrate".into(),
        danger: false, checked: false, act: Act::OpenControllerCalibration,
    };
    let test = Row::Button {
        key: "ctrl-test-fixture".into(), icon: "", label: "Existing read-only input".into(),
        danger: false, checked: false, act: Act::OpenControllerCalibration,
    };
    let choice = || choice("ctrl-hints", "Hints", "", "Auto".into(), false, false, step_act(|_,_,_,_|{}));
    let h = |n:&str| Row::Info { label: "Connected".into(), value: n.into() };
    let a = steam_controller_inventory_first(vec![h("1"), refresh(), test, choice()], calibration());
    assert!(matches!(a.as_slice(), [Row::Info { value, .. }, Row::Button { key: device, .. },
        Row::Button { key: refresh, .. }, Row::Button { key: calibration, act: Act::OpenControllerCalibration, .. },
        Row::Choice { key: hints, .. }] if value == "1" && device == "ctrl-test-fixture"
        && refresh == "ctrl-refresh" && calibration == CONTROLLER_CALIBRATION_ENTRY && hints == "ctrl-hints"));
    let a = steam_controller_inventory_first(vec![h("0"), refresh(), choice()], calibration());
    assert_eq!(a.len(), 4);
    assert!(matches!(a.first(), Some(Row::Info { value, .. }) if value == "0"));
    assert!(matches!(a.get(2), Some(Row::Button { key, .. }) if key == CONTROLLER_CALIBRATION_ENTRY));
}

#[test]
fn w17_display_collapsed_root_shows_real_brightness_refresh_night_and_dock() {
    let rows = w17_sample_display_rows();
    let view = steam_display_with_color_disclosure(rows, false);
    assert_eq!(w17_read_display_order(&view), [
        "Brightness", "disp-refresh-rate", DISPLAY_COLOR_DISCLOSURE, "disp-night-mode", "disp-dock-scaling", "HDR",
    ]);
    w17_assert_color_editor_entry(&view);
    assert!(!view.iter().any(display_color_group_member));
}

#[test]
fn w17_expanded_display_has_every_real_original_color_control_no_placeholders() {
    let view = steam_display_with_color_disclosure(w17_sample_display_rows(), true);
    assert_eq!(w17_read_display_order(&view), [
        "Brightness", "disp-refresh-rate", DISPLAY_COLOR_DISCLOSURE, "disp-color-preset", "disp-vibrancy",
        "disp-color-temp", "preview", "disp-color-reset", "disp-night-mode", "disp-dock-scaling", "HDR",
    ]);
    // The independent color editor now owns the original Adjust action in
    // both projections. Expansion must not turn it into a stale Hide button
    // or a placeholder. The exact sequence above still forbids reordering,
    // missing rows and duplicate controls.
    w17_assert_color_editor_entry(&view);
    for wanted in ["disp-color-preset", "disp-vibrancy", "disp-color-temp"] {
        let mut found = view.iter().filter(|r| matches!(r, Row::Choice { key, .. } if key == wanted));
        assert!(matches!(found.next(), Some(Row::Choice {
            label, note, value, at_start: false, at_end: false, step, ..
        }) if label == wanted && note == "fixture-note" && value == &format!("fixture-value:{wanted}")
            && step.menu.is_none()), "original color choice {wanted} must retain its input payload");
        assert!(found.next().is_none(), "duplicate color choice {wanted}");
    }
    let mut previews = view.iter().filter(|row| matches!(row, Row::ColorPreview { .. }));
    assert!(matches!(previews.next(), Some(Row::ColorPreview { params, hdr_bypass: true })
        if *params == w17_color_fixture()));
    assert!(previews.next().is_none());
    assert!(matches!(view.iter().find(|r| matches!(r, Row::Button { key, .. } if key == "disp-color-reset")),
        Some(Row::Button { label, act: Act::Effect(_), danger: false, checked: false, .. }) if label == "Reset"));
    assert_eq!(view.iter().filter(|r| display_color_group_member(r)).count(), 5);
    for expanded in [false, true] {
        let empty = steam_display_with_color_disclosure(vec![Row::Info {
            label:"Unavailable".into(), value:"".into()
        }], expanded);
        assert_eq!(w17_read_display_order(&empty), ["Unavailable"]);
    }
}

fn w17_assert_color_editor_entry(view: &[Row]) {
    let mut entries = view.iter().filter(|r| matches!(r, Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE));
    assert!(matches!(entries.next(), Some(Row::Button {
        label, act: Act::Effect(_), danger: false, checked: false, ..
    }) if label == t!("Adjust Display Colors")));
    assert!(entries.next().is_none(), "a second editor entry would register a duplicate action");
}

fn w17_color_fixture() -> super::super::color_pass::DisplayColorParams {
    super::super::color_pass::DisplayColorParams {
        vibrancy: 1.2, temperature_k: 5100, ..Default::default()
    }
}

fn w17_sample_display_rows() -> Vec<Row> {
    // Distinct synthetic payloads are witnesses of the original Row::Choice
    // values surviving projection, not inferred placeholder controls.
    let var = |key: &str| choice(key, key, "fixture-note", format!("fixture-value:{key}"), false, false, step_act(|_,_,_,_|{}));
    steam_display_rows(vec![
        Row::ColorPreview { params: w17_color_fixture(), hdr_bypass: true },
        var("disp-refresh-rate"), var("disp-color-preset"), var("disp-vibrancy"), var("disp-color-temp"),
        toggle("disp-night-mode", "Night", "", false, act(|_,_,_|{})),
        var("disp-dock-scaling"),
        Row::Info { label:"HDR".into(), value:"active".into() },
        Row::Button { key:"disp-color-reset".into(), icon:"", label:"Reset".into(),
            checked:false, danger:false, act:act(|_,_,_|{}) },
    ], Row::Info { label:"Brightness".into(), value:"47%".into() })
}

fn w17_read_display_order(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| match row {
        Row::Button {key,..} | Row::Choice {key,..} | Row::Toggle {key,..} => key.as_str(),
        Row::Info{label,..} => label.as_str(),
        Row::ColorPreview{..} => "preview",
        _ => "other",
    }).collect()
}

#[test]
fn w52_chat_font_preferences_are_stable_numeric_and_only_one_real_radio_selected() {
    use crate::app::{Prefs,ChatFontSize as Size};
    for (wire,expected) in [(1,Size::Small),(2,Size::Default),(3,Size::Large),(0,Size::Default),(99,Size::Default)] {
        let prefs:Prefs=serde_json::from_value(serde_json::json!({"chat_font_size":wire})).unwrap();
        assert_eq!(prefs.chat_font_size,expected);
        assert_eq!(serde_json::to_value(&prefs).unwrap()["chat_font_size"],serde_json::json!(u8::from(expected)));
        let rows=account::friends_chat_rows(&prefs,AppFlags::default());
        let radio=rows.iter().find_map(|row|match row {
            Row::Radio {key,options,..} if *key=="friends-chat-font-size"=>Some(options),
            _=>None,
        }).expect("one real adjacent font group");
        assert_eq!(radio.iter().filter(|option|option.selected).count(),1);
        assert_eq!(radio.iter().find(|option|option.selected).unwrap().key,expected.key());
        assert_eq!(radio.each_ref().map(|option|option.key),Size::ALL.map(Size::key));
    }
    for value in [serde_json::Value::Null,serde_json::json!("bogus"),serde_json::json!(-5),serde_json::json!([1])] {
        let prefs:Prefs=serde_json::from_value(serde_json::json!({"chat_font_size":value})).unwrap();
        assert_eq!(prefs.chat_font_size,Size::Default);
    }
    let mut legacy:Prefs=serde_json::from_value(serde_json::json!({"friends_compact":true})).unwrap();
    assert!(legacy.friends_compact);
    assert_eq!(legacy.chat_font_size,Size::Default);
    // The same local preference CAS used by the displayed radio: no stale
    // selected row can undo the newer choice, and compact is independent.
    assert!(account::apply_chat_font_choice(&mut legacy,Size::Default,Size::Large));
    assert!(!account::apply_chat_font_choice(&mut legacy,Size::Default,Size::Small));
    assert!(!account::apply_chat_font_choice(&mut legacy,Size::Large,Size::Large));
    assert_eq!(legacy.chat_font_size,Size::Large);
    assert!(legacy.friends_compact);
    assert!(account::apply_chat_font_choice(&mut legacy,Size::Large,Size::Small));
    assert_eq!(serde_json::to_value(&legacy).unwrap()["chat_font_size"],serde_json::json!(1));
}

#[test]
fn w17_display_adjustment_has_only_the_compact_real_action_ink() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let row = Rect::from_min_size(pos2(510.0, 445.0), vec2(1357.0, 121.0));
    let f = settings_action_field(row, 1.9).unwrap();
    let caption = "Adjust Display Colors";
    assert_eq!(display_color_action_field(DISPLAY_COLOR_DISCLOSURE, caption), Some(caption));
    assert_eq!(display_color_action_field("disp-color-reset", "Reset"), None);
    let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
        let p = ui.painter();
        let empty = p.layout_no_wrap(String::new(), w::font(16.0 * 1.9), Color32::WHITE);
        SettingsPageLayout::paint_settings_action_field(p, f, "G", &empty, Color32::WHITE, caption, false, 1.9);
    });
    textures.finish(&mut result);
    let texts:Vec<_> = result.shapes.iter().filter_map(|s| match &s.shape {
        egui::Shape::Text(t) if !t.galley.job.text.is_empty() => Some(t.galley.job.text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(texts, [caption]);
    assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(shape)
        if shape.rect == f.button && shape.fill == super::super::steam_skin::SpPalette::SURFACE_TRANSLUCENT_15)));
}

#[test]
fn w06_steam_field_density_preserves_wrapped_notes_and_aurora_default_size() {
    assert_eq!(steam_field_height(20.0, 0.0, false, 1.0), 48.0);
    assert!((steam_field_height(40.0, 48.0, true, 1.0) - 119.44).abs() < 0.01);
    assert!((steam_field_height(30.0, 36.0, true, 1.5) - 113.16).abs() < 0.01);
    assert!(steam_field_height(12.0, 0.0, false, 0.65) >= 44.0);
    assert_eq!(compute_row_height(20.0, 0.0, false, 1.0), 76.0);
    assert_eq!(compute_row_height(20.0, 12.0, true, 1.0), 98.0);
}

#[test]
fn w06_settings_split_gutter_and_selector_follow_logical_viewport_not_double_scale() {
    for (logical, scale, expected_rail, gutter) in [
        (1000.0, 1.0, 254.4, 28.0), (1280.0, 1.0, 256.0, 35.84),
        (1280.0, 1.5, 256.0, 35.84), (1600.0, 1.0, 320.0, 64.0),
    ] {
        let view = Rect::from_min_size(pos2(13.0, 40.0), vec2(logical * scale, 720.0 * scale));
        let layout = steam_settings_layout(view, scale);
        assert!((layout.rail.width() / scale - expected_rail).abs() < 0.001);
        assert_eq!(layout.rail.right(), layout.pane.left());
        assert!(((layout.content_x - layout.pane.left()) / scale - gutter).abs() < 0.001);
        assert!(layout.content_w <= 1100.0 * scale);
        let row = Rect::from_min_size(pos2(layout.content_x, layout.list.top()),
            vec2(layout.content_w, 52.0 * scale));
        let cols = settings_dropdown_columns(row.width(), scale, 250.0);
        let selector = settings_dropdown_box(row, scale, cols);
        assert!((selector.width() / scale - 250.0).abs() < 0.001);
        assert!((selector.height() / scale - 40.0).abs() < 0.001);
        assert!(row.contains(selector.min) && row.contains(selector.max));
    }
    assert_eq!(steam_rail_width(f32::NAN, 1.0), 0.0);
    assert_eq!(steam_rail_width(1280.0, f32::NAN), 256.0);
}

#[test]
fn w18_steam_settings_two_surfaces_anchor_to_the_reference_capture_without_resizing_controls() {
    let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
    let s = 430.0 / 240.0; // inferred from the old minimum, not global zoom
    let layout = steam_settings_layout(view, s);
    assert!((layout.rail.width() - 456.0).abs() < 1.0);
    assert!((layout.content_x - 510.0).abs() < 1.0);
    assert!((layout.content_x + layout.content_w - 1866.24).abs() < 0.01);
    assert!((layout.rows_top - 194.0).abs() < 1.0);
    assert_eq!(layout.list.top(), view.top());
    let row = Rect::from_min_size(pos2(layout.content_x, layout.rows_top), vec2(layout.content_w, 64.0 * s));
    let selector = settings_dropdown_box(row, s, settings_dropdown_columns(row.width(), s, 250.0));
    assert!((selector.height() - 40.0 * s).abs() < 0.01, "column calibration must not zoom control ink");
}

#[test]
fn w18_steam_rail_uses_one_reference_scale_for_pixels_and_navigation_slots() {
    let s = 430.0 / 240.0;
    let rail_scale = steam_settings_reference_scale(s);
    let nav_h = steam_skin_settings::scaled_rail_row_height(rail_scale);
    let divider = 16.0 * rail_scale;
    let (slots, full_height) = steam_theme_nav::layout_rail_rows(
        steam_theme_nav::rail_entries(), nav_h, 0.0, divider,
    );
    assert!((nav_h - 80.0).abs() < 0.6);
    assert!((slots[5].top - 350.4).abs() < 2.0);
    assert_eq!(slots[4].entry.section(), None);
    assert_eq!(slots[5].entry.section(), Some(DISPLAY));
    let last = slots.last().unwrap();
    assert!((full_height - last.top - last.height).abs() < 0.001);
    for (w, h, zoom) in [(220.0, 140.0, 2.0), (640.0, 360.0, 1.5), (1280.0, 720.0, 1.0)] {
        let small = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
        let layout = steam_settings_layout(small, zoom);
        assert!(layout.rail.width() <= w * 0.34 + 0.01);
        assert!(layout.content_w > 0.0);
        assert_eq!(layout.pane.left(), layout.rail.right());
        assert!(steam_skin_settings::scaled_rail_row_height(layout.rail_scale) >= 44.0);
    }
}

#[test]
fn w18_steam_settings_rail_and_pane_meet_without_a_painted_vertical_seam() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let layout = steam_settings_layout(view, 430.0 / 240.0);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        paint_steam_settings_columns(ui.painter(), layout);
    });
    textures.finish(&mut out);
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == layout.rail && r.fill == steam_skin_settings::COLOR_RAIL_BG)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == layout.pane && r.fill == steam_skin_settings::COLOR_CONTENT_BG)));
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::LineSegment{points,..} if points[0].x == points[1].x
            && (points[0].x - layout.pane.left()).abs() < 0.01)));
}

#[test]
fn w08_dropdown_label_never_crosses_selector_at_narrow_width_or_zoom() {
    for scale in [0.65, 1.0, 1.5, 2.0] {
        for logical_width in [0.0, 16.0, 120.0, 200.0, 240.0, 320.0, 720.0] {
            let width = logical_width * scale;
            let c = settings_dropdown_columns(width, scale, 250.0);
            assert!(0.0 <= c.label_left && c.label_left <= c.label_right);
            assert!(c.label_right <= c.selector_left && c.selector_left <= c.selector_right);
            assert!(c.selector_right <= width);
            if logical_width >= 120.0 {
                assert!(c.selector_left - c.label_right >= 12.0 * scale - 0.001);
            }
            let target = (250.0 * scale).min(width * 0.55);
            assert!((c.selector_right - c.selector_left - target).abs() < 0.001);
        }
    }
    // At 240px the 55% cap leaves an explicit label column and gap.
    let c = settings_dropdown_columns(240.0, 1.0, 250.0);
    assert_eq!((c.label_left, c.label_right, c.selector_left), (12.0, 84.0, 96.0));
    assert_eq!(settings_dropdown_columns(f32::NAN, 1.0, 250.0).selector_right, 0.0);
}

#[test]
fn w12_closed_selector_matches_the_measured_steam_control_and_clips_text() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let row = Rect::from_min_size(pos2(40.0, 75.0), vec2(600.0, 64.0));
    let box_rect = settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0));
    assert_eq!(box_rect.size(), vec2(250.0, 40.0));
    assert_eq!(row.right() - box_rect.right(), 12.0);
    let other = box_rect.translate(vec2(0.0, 74.0));
    let text = "A long dropdown label definitely won't paint under the caret";
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_settings_dropdown_box(ui.painter(), box_rect, text, false, 1.0);
        paint_settings_dropdown_box(ui.painter(), other, "Focused", true, 1.0);
    });
    textures.finish(&mut out);
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == box_rect && r.fill == Color32::from_rgb(68, 70, 77))));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == other && r.fill == Color32::WHITE)));
    let caret = out.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Path(path) if s.clip_rect == box_rect => Some(path),
        _ => None,
    }).expect("closed box draws a filled triangle");
    assert_eq!(caret.points.len(), 3);
    assert!(caret.closed);
    let text = out.shapes.iter().find(|s| matches!(&s.shape, egui::Shape::Text(t)
        if t.galley.job.text == text)).expect("value present");
    assert!(text.clip_rect.right() < caret.points[0].x);
}

#[test]
fn w15_aurora_extensions_use_a_compact_column_not_a_full_system_selector() {
    for key in [
        "disp-refresh-rate", "disp-color-preset",
        "ctrl-global-virtual-target", "ctrl-global-face-layout",
    ] {
        for s in [0.65, 1.0, 1.8, 1.9, 2.0] {
            assert_eq!(settings_dropdown_preferred_width(key, 90.0 * s, s), 160.0);
            assert!((settings_dropdown_preferred_width(key, 131.0 * s, s) - 183.0).abs() < 0.001);
            assert_eq!(settings_dropdown_preferred_width(key, 240.0 * s, s), 205.0);
        }
    }
    // The retired interface-skin row is no longer registered as a compact extension.
    for key in ["gen-lang", "disp-acc-colorblind", "osk-position", "osk-theme", INTERFACE_SKIN, "future-dropdown"] {
        assert_eq!(settings_dropdown_preferred_width(key, 50.0, 1.0), 250.0);
    }
    let r = Rect::from_min_size(pos2(510.0, 648.0), vec2(1357.0, 121.0));
    let std = settings_dropdown_columns(r.width(), 1.9, 250.0);
    let compact = settings_dropdown_columns(r.width(), 1.9, 160.0);
    let wide_box = settings_dropdown_box(r, 1.9, std);
    let small_box = settings_dropdown_box(r, 1.9, compact);
    assert!((wide_box.left() - 1369.2).abs() < 0.01);
    assert!((small_box.left() - 1540.2).abs() < 0.01);
    assert!((small_box.height() - 76.0).abs() < 0.01);
    assert_eq!(small_box.right(), wide_box.right());
    assert!(compact.label_right > std.label_right);
}

#[test]
fn w15_compact_selector_uses_the_same_clip_and_anchor_on_narrow_and_large_viewports() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0));
    let value = "An exceptionally long localized virtual controller target label";
    for (logical_w, scale, focused) in [(120.0, 1.0, false), (720.0, 1.8, true)] {
        let row = Rect::from_min_size(pos2(40.0, 75.0), vec2(logical_w * scale, 64.0 * scale));
        let desired = settings_dropdown_preferred_width("ctrl-global-virtual-target", 500.0, scale);
        assert_eq!(desired, 205.0);
        let cols = settings_dropdown_columns(row.width(), scale, desired);
        let box_rect = settings_dropdown_box(row, scale, cols);
        assert!(row.contains(box_rect.min) && row.contains(box_rect.max));
        assert!(row.left() + cols.label_right < box_rect.left() && box_rect.width() <= row.width() * 0.55 + 0.001);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_dropdown_box(ui.painter(), box_rect, value, focused, scale);
        });
        textures.finish(&mut out);
        let fill = if focused { Color32::WHITE } else { Color32::from_rgb(68, 70, 77) };
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == box_rect && r.fill == fill)));
        let caret = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Path(p) if s.clip_rect == box_rect && p.closed && p.points.len() == 3 => Some(p),
            _ => None,
        }).expect("compact picker retains its actual disclosure glyph");
        for shape in &out.shapes {
            if matches!(&shape.shape, egui::Shape::Text(_)) {
                assert!(shape.clip_rect.right() < caret.points[0].x);
            }
        }
    }
}

#[test]
fn w15_explanation_card_meets_reference_height_and_retains_wrapped_copy_and_touch_floor() {
    assert!((steam_field_height(19.0, 14.0, true, 1.0) - 67.84).abs() < 0.01);
    assert!((steam_field_height(19.0, 56.0, true, 1.0) - 106.44).abs() < 0.01);
    assert_eq!(steam_field_height(19.0, 0.0, false, 1.0), 48.0);
    assert_eq!(steam_field_height(14.0, 0.0, false, 0.65), 44.0);
}

#[test]
fn w19_standard_selector_calibrates_to_observed_size_without_growing_compact_extensions() {
    let s = 430.0 / 240.0;
    let row = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 121.0));
    let wide = settings_dropdown_layout(row.width(), s, settings_dropdown_preferred_width("gen-lang", 0.0, s));
    let wide_rect = settings_dropdown_box(row, wide.paint_scale, wide.columns);
    assert!((wide_rect.left() - 1369.0).abs() < 1.0);
    assert!((wide_rect.right() - 1844.0).abs() < 1.0);
    assert!((wide_rect.width() - 475.0).abs() < 1.0);
    assert!((wide_rect.height() - 76.0).abs() < 0.5);
    let compact = settings_dropdown_layout(row.width(), s, settings_dropdown_preferred_width("disp-refresh-rate", 0.0, s));
    let rect = settings_dropdown_box(row, compact.paint_scale, compact.columns);
    assert_eq!(compact.paint_scale, s);
    assert!((rect.width() - 160.0 * s).abs() < 0.01);
    assert!((rect.height() - 40.0 * s).abs() < 0.01);
}

#[test]
fn w19_described_row_pitch_aligns_to_the_keyboard_reference_without_squeezing_copy() {
    let s = 430.0 / 240.0;
    let label = 36.0;
    let note = 29.25;
    let row = steam_field_height(label, note, true, s);
    assert!((row - 121.5).abs() < 0.6);
    assert!((row + SettingsPageLayout::steam_settings_card_gap(s) - 133.0).abs() < 0.7);
    assert!(steam_field_height(label, note * 2.0, true, s) > row + 28.0);
    assert_eq!(steam_field_height(14.0, 0.0, false, 0.65), 44.0);
}

#[test]
fn w19_wide_selector_calibrates_but_keeps_narrow_value_and_caret_separate() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
    let row = Rect::from_min_size(pos2(10.0, 30.0), vec2(240.0, 96.0));
    let layout = settings_dropdown_layout(row.width(), 1.5, 250.0);
    let cols = layout.columns;
    assert!((layout.paint_scale - 1.59).abs() < 0.01);
    let r = settings_dropdown_box(row, layout.paint_scale, cols);
    assert!((r.width() - 132.0).abs() < 0.01);
    assert!(row.contains(r.min) && row.contains(r.max));
    assert!(row.left() + cols.label_right < r.left());
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_settings_dropdown_box(ui.painter(), r, "A long localized label", false, layout.paint_scale);
    });
    textures.finish(&mut out);
    let (_, caret) = out.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Path(caret) if s.clip_rect == r && caret.closed && caret.points.len() == 3 => Some((s,caret)),
        _ => None,
    }).expect("arrow visible");
    let text = out.shapes.iter().find(|shape| matches!(&shape.shape, egui::Shape::Text(_))).expect("value visible");
    assert!(text.clip_rect.right() < caret.points[0].x);
}

/// The production host clears page geometry on navigation and pauses it under
/// a foreground picker. Its first restored frame only reveals the logical
/// opener. A fresh A/Enter on a later visible frame is the action, not the
/// edge that entered the page or closed a previous overlay.
fn prime_visible_settings_rows(
    ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture, screen: Rect, clip: Rect,
    selected: Id, rows: &[(Id, Rect)],
) {
    textures.finish(&mut visible_settings_rows_frame(ctx, bp, screen, clip, selected, rows));
}

fn visible_settings_rows_frame(
    ctx: &egui::Context, bp: &mut BigPicture, screen: Rect, clip: Rect,
    selected: Id, rows: &[(Id, Rect)],
) -> egui::FullOutput {
    bp.focus.current = Some(selected);
    ctx.run_ui(egui::RawInput {
        focused: true, screen_rect: Some(screen), ..Default::default()
    }, |ui| {
        assert!(ui.is_enabled() && ui.is_visible());
        bp.focus.begin(ui, None, false);
        for &(id, rect) in rows {
            assert!(rect.is_positive() && clip.contains_rect(rect) && ui.clip_rect().contains_rect(rect));
            let hit = bp.focus.item(ui, id, rect, clip, Place::Bar);
            assert!(!hit.activated, "neutral restore frame cannot activate any settings row");
            assert_eq!(hit.focused, id == selected);
            assert!(hit.response.as_ref().is_some_and(|r| r.enabled() && r.interact_rect == rect));
        }
        bp.focus.end(&[selected], selected);
        assert_eq!(bp.focus.current, Some(selected));
    })
}

#[test]
fn steam_listed_settings_real_picker_selects_exact_option_and_discards_stale_sources() {
    use super::super::Press;

    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let row = Rect::from_min_size(pos2(370.0, 125.0), vec2(610.0, 56.0));
    let source = Id::unique(("bp-set-row", GENERAL, "test-listed-option"));
    let title = "Test Options";
    let labels = ["First", "Second", "Third", "Fourth"];
    let mut bp = BigPicture::default();
    bp.sync_skin_with_ctx(&ctx);
    bp.open_settings_at(GENERAL, 0.5);
    let mut clock = 1.0;
    let mut frame = |bp: &mut BigPicture, key: Option<egui::Key>, revision: u8| {
        clock += 0.1;
        let events = key.into_iter().flat_map(|key| [true, false].map(|pressed| egui::Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
        })).collect();
        let mut picked = None;
        let mut consumed = false;
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(clock), events, ..Default::default() },
            |ui| {
                let mut presses = bp.drain_pad_and_keys(&ctx, false);
                let had_input = !presses.is_empty();
                let route = capture_settings_dropdown(bp, &ctx, &mut presses, true, super::super::handoff::focused(&ctx));
                consumed = had_input && route.blocks_background && presses.is_empty();
                let mut activated = false;
                if !route.blocks_background {
                    bp.focus.current = Some(source);
                    bp.focus.begin(ui, None, presses.iter().any(|&(press, _)| press == Press::A));
                    activated = bp.focus.item(ui, source, row, screen, Place::Bar).activated;
                    bp.focus.end(&[source], source);
                } else {
                    bp.focus.pause_frame();
                }
                paint_settings_dropdown_box(ui.painter(), settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0)), labels[0], true, 1.0);
                let action = keyed_menu_step(
                    labels.into_iter().enumerate().map(|(i, label)| (format!("{revision}:{i}"), label.to_owned())),
                    Some(0), |_, _, _, _| panic!("no real preference sink in the offscreen fixture"),
                );
                route_listed_setting_row(bp, &ctx, source, title, labels[0], true, activated, action);
                if let Some((section, id, result)) = bp.settings.listed_dropdown.draw(ui, screen, 1.0, &route, None) {
                    restore_listed_choice(bp, section, id);
                    picked = result.map(|(_, index)| index);
                }
            },
        );
        textures.finish(&mut out);
        let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        (picked, consumed, painted)
    };

    assert_eq!(settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0)).width(), 250.0);
    let (pick, _, _) = frame(&mut bp, None, 0); // present the actual root before a new Enter
    assert!(pick.is_none() && !settings_dropdown_visible(&bp));
    let (pick, _, painted) = frame(&mut bp, Some(egui::Key::Enter), 0);
    assert!(pick.is_none() && settings_dropdown_visible(&bp));
    assert!(painted.iter().any(|text| text == labels[0]));
    assert!(!painted.iter().any(|text| text == title), "opening Enter cannot activate an option");
    let (_, _, painted) = frame(&mut bp, None, 0);
    for label in labels {
        assert!(painted.iter().any(|text| text == label), "missing visible option {label}");
    }
    assert!(frame(&mut bp, Some(egui::Key::ArrowDown), 0).1);
    assert!(frame(&mut bp, Some(egui::Key::ArrowDown), 0).1);
    let (picked, consumed, _) = frame(&mut bp, Some(egui::Key::Enter), 0);
    assert_eq!(picked, Some(2)); // typed choice, not a single forward step
    assert!(consumed && !settings_dropdown_open(&bp));
    assert_eq!(bp.focus.current, Some(source));

    let (pick, _, _) = frame(&mut bp, None, 0);
    assert!(pick.is_none() && !settings_dropdown_visible(&bp));
    frame(&mut bp, Some(egui::Key::Enter), 0);
    assert!(settings_dropdown_visible(&bp));
    let (pick, consumed, _) = frame(&mut bp, Some(egui::Key::Escape), 0);
    assert!(pick.is_none() && consumed && !settings_dropdown_open(&bp));
    assert_eq!(bp.focus.current, Some(source));

    let (pick, _, _) = frame(&mut bp, None, 0);
    assert!(pick.is_none() && !settings_dropdown_visible(&bp));
    frame(&mut bp, Some(egui::Key::Enter), 0);
    assert!(settings_dropdown_visible(&bp));
    let (pick, consumed, _) = frame(&mut bp, Some(egui::Key::Enter), 1);
    assert!(pick.is_none() && consumed && !settings_dropdown_open(&bp), "same names but updated identities cannot commit");
    assert_eq!(bp.focus.current, Some(source));
}

const THEME_NAV_ENTRY: &str = "appearance-open-themes";
const THEME_NAV_CRUMB: &str = "subpage-breadcrumb";
const THEME_DEFAULT: &str = "theme-default";
const THEME_REFRESH: &str = "theme-reload";
const INTERFACE_SKIN: &str = "appearance-interface-skin";

fn virtual_storage_entry(path: &str, unique: u32, bytes: u64, shader: u64) -> StorageEntry {
    let path = PathBuf::from(path);
    let copies = vec![
        storage_details::CachedCopy { app_id: 42, name: "Same game title".into(), base_bytes: bytes,
            install_dir: path.join("steamapps/common/shared") },
        storage_details::CachedCopy { app_id: unique, name: format!("Only {unique}"), base_bytes: 7,
            install_dir: path.join("steamapps/common").join(unique.to_string()) },
    ];
    StorageEntry {
        path: path.clone(), free_bytes: Some(80), summary: local::ContentSummary {
            games: 2, game_bytes: bytes + 7, ..Default::default()
        },
        // A cached copy is not a measured volume. Supply the same bounded
        // synthetic observed-library receipt as the real worker projection.
        breakdown: local::storage_breakdown::LibraryStorageBreakdown {
            library: path.clone(), free_space_bytes: Some(80), ..Default::default()
        },
        per_game: std::collections::BTreeMap::from([(
            42, local::storage_breakdown::PerGameStorageBreakdown {
                app_id: 42, shader_cache_bytes: shader, ..Default::default()
            },
        )]),
        cached_copies: copies, orphaned: Default::default(),
        mount_summary: hardware_info::StorageMountSummary {
            label: "Steam Library".into(), mount_point: path.display().to_string(),
            ..Default::default()
        },
        verified_removable_mount: None,
    }
}

fn virtual_storage_root(ctx: &egui::Context, receipt: Instant) -> (BigPicture, Vec<PathBuf>) {
    let mut bp = BigPicture::default();
    bp.open_settings_at(STORAGE, 0.0);
    apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(ctx);
    let entries = vec![
        virtual_storage_entry("/synthetic/internal/Steam", 100, 10, 2),
        virtual_storage_entry("/synthetic/sd/Steam", 200, 30, 5),
    ];
    assert!(entries.iter().all(storage_details::entry_is_observed));
    let mut unavailable = entries[0].clone();
    unavailable.breakdown.free_space_bytes = None;
    assert!(storage_top_apps::project(&[unavailable]).is_empty(), "a cached copy without a measured volume remains unavailable");
    let roots = entries.iter().map(|e| e.path.clone()).collect();
    bp.settings.storage_cache = Some((receipt, entries, 0));
    let scroll = bp.scroller("rows");
    scroll.pos = 32.0;
    scroll.target = 50.0;
    (bp, roots)
}

#[test]
fn m5_storage_top_apps_host_both_skins_keep_one_app_global_manage_and_return() {
    for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let now = Instant::now();
        let (mut bp, mut roots) = virtual_storage_root(&ctx, now);
        bp.skin.set_skin(skin);
        bp.sync_skin_with_ctx(&ctx);
        // Settings-row scroll is separate from the app-global Manage page's own scroll.
        bp.scroller("rows").pos = 27.0;
        bp.scroller("rows").target = 66.0;
        let cached = &mut bp.settings.storage_cache.as_mut().unwrap().1;
        let duplicate = cached[0].cached_copies[0].clone();
        cached[0].cached_copies.push(duplicate);
        roots.reverse(); // presentation order is not a library or game selector
        let (_, entries) = usable_storage_cache(&bp.settings, &roots, now).unwrap();
        let models = storage_top_apps::project(entries);
        let app = models.iter().find(|app| app.app_id == 42).unwrap();
        assert_eq!(app.copy_count, 2);
        assert_eq!(app.base_bytes, 40);
        assert_eq!(app.shader_cache_bytes, 7);
        assert_eq!(app.measured_bytes(), 47); // old 17+37 gives 54, before exact duplicate
        let rows = settings_rows_for_skin(&bp, storage_top_app_rows(entries), skin.is_steam_game_mode());
        let mut matches = rows.into_iter().filter(|row| matches!(row,
            Row::Button { key, .. } if key == "storage-game-42"));
        let Some(Row::Button { key, label, act: Act::ManageStorageApp(target), .. }) = matches.next() else {
            panic!("missing actual, app-global Manage row");
        };
        assert!(matches.next().is_none(), "duplicate AppID must not share a Focus/Manage ID");
        assert_eq!(target, 42);
        assert!(label.contains(&ui::bytes(47)) && label.contains(t!("Manage")));
        assert!(!label.contains("/synthetic"), "rankings never pass a guessed disk to Manage");
        let id = Id::unique(("bp-set-row", STORAGE, key.as_str()));
        // Only the old Slot state is substituted in this Windows fixture.
        // The production row, event, Page stack and post-open boundary are shared.
        let previous_slot = std::cell::Cell::new(Some("previous SD copy"));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 640.0));
        let row = Rect::from_min_size(pos2(220.0, 100.0), vec2(430.0, 64.0));
        prime_visible_settings_rows(&ctx, &mut textures, &mut bp, screen, screen, id, &[(id, row)]);
        let mut output = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.item(ui, id, row, screen, Place::Bar).activated);
            assert!(open_storage_top_app_with(&mut bp, target, 1.0, |opened| {
                assert_eq!(opened.page(), Page::GameManage(42));
                assert_eq!(previous_slot.take(), Some("previous SD copy"));
            }));
        });
        textures.finish(&mut output);
        assert!(previous_slot.get().is_none());
        assert_eq!(bp.page(), Page::GameManage(42));
        assert!(bp.settings.storage_detail_parent.is_none());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(!bp.slot.active(42), "don't enter with a preselected installation");
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(id));
        assert_eq!(bp.scroller("rows").pos, 27.0);
        assert_eq!(bp.scroller("rows").target, 66.0);

        if skin.is_steam_game_mode() {
            // The unrelated explicit per-library path is still its own
            // typed route. A lost/mismatched receipt must not redirect it.
            roots.reverse(); // Restore the example's visible drive order for this independent route.
            virtual_storage_pick_second(&ctx, &mut textures, &mut bp, &roots, now);
            assert!(storage_details_open(&bp));
            let picked = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
            assert!(storage_details_view(&bp.settings, &roots, now, &picked).is_some());
            assert!(storage_details_view(&bp.settings, &roots, now + Duration::from_secs(16), &picked).is_none());
            assert!(!open_storage_top_app(&mut bp, 42, 2.5), "a stale background row cannot replace library details");
            // No hidden app-global fallback on a stale library-details B.
            bp.back(3.0);
            assert_eq!(bp.page(), Page::Settings);
        }
    }
}

fn virtual_storage_rows(bp: &BigPicture, roots: &[PathBuf], now: Instant) -> Vec<Row> {
    usable_storage_cache(&bp.settings, roots, now).map(|(receipt, entries)| entries.iter()
        .map(|entry| storage_details_entry_row(receipt, entry, "Steam Library")).collect()).unwrap_or_default()
}

fn virtual_storage_pick_second(ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture, roots: &[PathBuf], now: Instant) {
    let mut rows = virtual_storage_rows(bp, roots, now);
    assert_eq!(rows.len(), 2);
    let second = rows.pop().unwrap();
    let Row::Button { key, act: Act::EnterStorageDetails(token), .. } = second else {
        panic!("no actual per-library typed row");
    };
    assert_eq!(token.root(), roots[1].as_path());
    let root_id = Id::unique(("bp-set-row", STORAGE, key.as_str()));
    assert_eq!(root_id, storage_details::entry_id(&roots[1]));
    assert_ne!(root_id, storage_details::entry_id(&roots[0]));
    let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
    let mut token = Some(token);
    let first = Rect::from_min_size(pos2(180.0, 100.0), egui::vec2(400.0, 50.0));
    let second = first.translate(egui::vec2(0.0, 85.0));
    prime_visible_settings_rows(ctx, textures, bp, view, view, root_id,
        &[(storage_details::entry_id(&roots[0]), first), (root_id, second)]);
    let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(view), ..Default::default() }, |ui| {
        bp.focus.begin(ui, None, true);
        assert!(!bp.focus.item(ui, storage_details::entry_id(&roots[0]), first, view, Place::Bar).activated);
        assert!(bp.focus.item(ui, root_id, second, view, Place::Bar).activated);
        bp.settings.last_row_index = Some(5);
        assert!(enter_storage_details(bp, roots, now, token.take().unwrap()));
    });
    textures.finish(&mut out);
}

#[test]
fn m5_storage_details_host_selects_actual_second_row_and_restores_b_focus_scroll() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let now = Instant::now();
    let (mut bp, roots) = virtual_storage_root(&ctx, now);
    virtual_storage_pick_second(&ctx, &mut textures, &mut bp, &roots, now);
    let picked = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
    for reorder in [false, true] {
        let presented = if reorder { vec![roots[1].clone(), roots[0].clone()] } else { roots.clone() };
        if reorder { bp.settings.storage_cache.as_mut().unwrap().1.reverse(); }
        let (_, view) = storage_details_view(&bp.settings, &presented, now, &picked).unwrap();
        assert_eq!(view.library, roots[1].display().to_string());
        assert_eq!(view.games.iter().map(|g| (g.app_id, g.bytes)).collect::<Vec<_>>(), [(42, 35), (200, 7)]);
    }
    apply_storage_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(storage_details::back_id()));
    assert!(consume_active_settings_back(&mut bp));
    apply_storage_transition_focus(&mut bp);
    let real_rows = virtual_storage_rows(&bp, &roots, now);
    check_storage_return_row(&mut bp, &real_rows);
    assert_eq!(bp.focus.current, Some(storage_details::entry_id(&roots[1])));
    assert_eq!(bp.settings.last_row_index, Some(5));
    assert_eq!(bp.scroller("rows").pos, 32.0);
    assert_eq!(bp.scroller("rows").target, 50.0);
    assert_eq!(bp.page(), Page::Settings);
    bp.back(1.0);
    assert_ne!(bp.page(), Page::Settings);
}

#[test]
fn m5_storage_details_host_replacement_removal_ambiguity_and_pending_do_not_retarget() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let now = Instant::now();
    let (mut bp, roots) = virtual_storage_root(&ctx, now);
    virtual_storage_pick_second(&ctx, &mut textures, &mut bp, &roots, now);
    let selected = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
    assert!(storage_details_view(&bp.settings, &roots[..1], now, &selected).is_none());
    let duplicate = vec![roots[1].clone(), roots[1].clone()];
    assert!(storage_details_view(&bp.settings, &duplicate, now, &selected).is_none());
    assert!(storage_details_view(&bp.settings, &roots, now + Duration::from_secs(16), &selected).is_none());

    let (_tx, rx) = std::sync::mpsc::channel();
    bp.settings.storage_rx = Some(rx);
    assert!(storage_details_view(&bp.settings, &roots, now, &selected).is_none());
    bp.settings.storage_rx = None;
    let changed = now + Duration::from_secs(1);
    bp.settings.storage_cache.as_mut().unwrap().0 = changed;
    assert!(storage_details_view(&bp.settings, &roots, changed, &selected).is_none());

    // Paint the actual unavailable body with synthetic paths, not the
    // old/first game's data, and retain its real Back button.
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
    apply_storage_transition_focus(&mut bp);
    let mut output = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            bp.focus.begin(ui, None, false);
            draw_cached_storage_details(&mut bp, ui, screen, 20.0, 1.0, &roots, changed);
        },
    );
    textures.finish(&mut output);
    fn contains(shape: &egui::Shape, value: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.job.text.contains(value),
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, value)),
            _ => false,
        }
    }
    assert!(output.shapes.iter().any(|shape| contains(&shape.shape, t!("Storage changed"))),
        "an obsolete receipt exposes the specific stale-storage reason");
    assert!(!output.shapes.iter().any(|shape| contains(&shape.shape, "Same game title")));
    bp.back(2.0);
    apply_storage_transition_focus(&mut bp);
    check_storage_return_row(&mut bp, &[]);
    assert_eq!(bp.focus.current, Some(nav_id(STORAGE)));
    assert_eq!(bp.page(), Page::Settings);
}

#[test]
fn m5_storage_details_host_real_breadcrumb_pointer_does_not_write_or_leave_storage() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let now = Instant::now();
    let (mut bp, roots) = virtual_storage_root(&ctx, now);
    virtual_storage_pick_second(&ctx, &mut textures, &mut bp, &roots, now);
    apply_storage_transition_focus(&mut bp);
    let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
    let mut draw = |events| {
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), events, ..Default::default() },
            |ui| {
                bp.focus.begin(ui, None, false);
                draw_cached_storage_details(&mut bp, ui, view, 20.0, 1.0, &roots, now);
            },
        );
        textures.finish(&mut out);
    };
    draw(vec![]);
    let pos = ctx.read_response(storage_details::back_id()).expect("actual breadcrumb rect").rect.center();
    let event = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
        pressed, modifiers: egui::Modifiers::NONE };
    draw(vec![egui::Event::PointerMoved(pos), event(true)]);
    draw(vec![event(false)]);
    assert!(!storage_details_open(&bp));
    assert_eq!(bp.page(), Page::Settings);
    assert!(bp.settings.storage_rx.is_none() && bp.settings.eject_confirm.is_none());
    assert!(!bp.settings.storage_prefs_loaded);
    assert!(bp.settings.storage_prefs.default_library_path.is_none());
    apply_storage_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(storage_details::entry_id(&roots[1])));
}

fn virtual_bluetooth_overview_root(ctx: &egui::Context) -> BigPicture {
    let mut bp = BigPicture::default();
    bp.open_settings_at(BLUETOOTH, 0.0);
    apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(ctx);
    bp.settings.last_row_index = Some(0);
    let rows = bp.scroller("rows");
    rows.pos = 25.0;
    rows.target = 57.0;
    bp
}

fn virtual_bluetooth_overview_enter(ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture) {
    let rows = settings_rows_for_skin(bp, vec![Row::Button {
        key: "bt-scan".into(), icon: icons::SEARCH, label: "Synthetic legacy scan".into(),
        danger: false, checked: false, act: act(|_, _, _| panic!("root Bluetooth action invoked")),
    }], true);
    let [Row::Button { key, act: Act::EnterBluetoothOverview, .. },
         Row::Button { key: old, act: Act::Effect(_), .. }] = rows.as_slice() else {
        panic!("missing real overview row or original root action");
    };
    assert_eq!(old, "bt-scan");
    let entry = Id::unique(("bp-set-row", BLUETOOTH, key.as_str()));
    assert_eq!(entry, bluetooth_overview::entry_id());
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 680.0));
    let row = Rect::from_min_size(pos2(220.0, 90.0), vec2(420.0, 64.0));
    prime_visible_settings_rows(ctx, textures, bp, screen, screen, entry, &[(entry, row)]);
    let mut output = ctx.run_ui(
        egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
        |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.item(ui, entry, row, screen, Place::Bar).activated);
            assert!(enter_bluetooth_overview(bp));
        },
    );
    textures.finish(&mut output);
    assert!(bp.settings.bluetooth_overview_parent.is_some());
    assert_eq!(bp.page(), Page::Settings);
}

#[test]
fn m5_bluetooth_overview_host_a_enters_and_one_b_restores_exact_root_state() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_bluetooth_overview_root(&ctx);
    virtual_bluetooth_overview_enter(&ctx, &mut textures, &mut bp);
    assert!(!enter_bluetooth_overview(&mut bp));
    apply_bluetooth_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(bluetooth_overview::back_id()));
    assert!(consume_active_settings_back(&mut bp));
    assert_eq!(bp.page(), Page::Settings);
    apply_bluetooth_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));
    assert_eq!(bp.settings.last_row_index, Some(0));
    assert_eq!(bp.settings.rows_paused, Some(bluetooth_overview::entry_id()));
    assert_eq!(bp.scroller("rows").pos, 25.0);
    assert_eq!(bp.scroller("rows").target, 57.0);
    assert!(!consume_active_settings_back(&mut bp));
    bp.back(1.0);
    assert_ne!(bp.page(), Page::Settings);

    let mut bp = virtual_bluetooth_overview_root(&ctx);
    virtual_bluetooth_overview_enter(&ctx, &mut textures, &mut bp);
    bp.back(2.0); // direct/footer Back routes through the same layer
    assert_eq!(bp.page(), Page::Settings);
    assert!(bp.settings.bluetooth_overview_parent.is_none());
    apply_bluetooth_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));

    bp.skin.set_skin(ActiveSkin::AuroraDefault);
    bp.sync_skin_with_ctx(&ctx);
    assert!(settings_rows_for_skin(&bp, Vec::new(), false).is_empty());
    assert!(!enter_bluetooth_overview(&mut bp));
}

#[test]
fn m5_bluetooth_overview_host_painter_drains_inherited_probe_without_inventing_observations() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_bluetooth_overview_root(&ctx);
    virtual_bluetooth_overview_enter(&ctx, &mut textures, &mut bp);
    apply_bluetooth_transition_focus(&mut bp);

    let now = Instant::now();
    let mut sample = BluetoothProbeSnapshot {
        adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
        available: true,
        devices: vec![bluez_manager::BluetoothDeviceInfo {
            mac: "02:00:00:00:00:11".into(), name: "Synthetic hidden Bluetooth identity".into(),
            kind: bluez_manager::BluetoothDeviceKind::Generic,
            paired: true, connected: true, rssi: Some(-47), battery_pct: Some(99),
        }],
        ..Default::default()
    };
    // A cache publication by itself is not evidence that BlueZ actually
    // sampled the devices. Exercise the W48 fail-closed lease first.
    bp.settings.bt_cache = Some((now, sample.clone()));
    let unpublished_sample = bluetooth_overview::project(bluetooth_overview_cache(&bp.settings, now), now);
    assert_eq!((unpublished_sample.paired, unpublished_sample.nearby, unpublished_sample.unknown),
        (None, None, None));

    // Supply the original synthetic worker sample time, not the time the UI
    // publishes or paints it. This remains a pure in-memory host fixture.
    sample.sampled_at = Some(now);
    let (tx, rx) = std::sync::mpsc::channel();
    let captured_at = now + Duration::from_secs(1);
    tx.send(BluetoothProbeSnapshot { sampled_at: Some(captured_at), ..sample.clone() }).unwrap();
    bp.settings.bt_cache = Some((now, sample));
    assert_eq!(bluetooth_overview::project(bluetooth_overview_cache(&bp.settings, now), now).paired, Some(1));
    let aged = now + Duration::from_secs(7);
    assert_eq!(bluetooth_overview::project(bluetooth_overview_cache(&bp.settings, aged), aged).paired, None);
    // This session has no worker; only the inert scan-window flag is set.
    bp.settings.bt_scan = Some(bluez_manager::BluetoothScanSession::new_default());
    assert!(bluetooth_overview_cache(&bp.settings, now).is_none());
    bp.settings.bt_scan = None;
    bp.settings.bt_rx = Some(rx);
    assert!(bluetooth_overview_cache(&bp.settings, now).is_none());

    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 680.0));
    let mut output = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            bp.focus.begin(ui, None, false);
            // A previously started non-scanning read completes late. Its
            // original stamp, rather than this delivery time, decides expiry.
            assert!(show_bluetooth_overview(&mut bp, ui, screen, 20.0, 1.0, now + Duration::from_secs(8)));
        },
    );
    textures.finish(&mut output);
    fn has_text(shape: &egui::Shape, value: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.job.text.contains(value),
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_text(shape, value)),
            _ => false,
        }
    }
    assert!(output.shapes.iter().any(|shape| has_text(&shape.shape, t!("Bluetooth devices"))));
    assert!(output.shapes.iter().any(|shape| has_text(&shape.shape, t!("Unknown"))));
    assert!(!output.shapes.iter().any(|shape| has_text(&shape.shape, "02:00:00:00:00:11")
        || has_text(&shape.shape, "Synthetic hidden Bluetooth identity")));
    let (at, drained) = bp.settings.bt_cache.as_ref().unwrap();
    assert_eq!(*at, captured_at);
    assert_eq!(drained.sampled_at, Some(captured_at));
    let stale = bluetooth_overview::project(
        bluetooth_overview_cache(&bp.settings, now + Duration::from_secs(8)), now + Duration::from_secs(8));
    assert_eq!((stale.paired, stale.nearby, stale.unknown), (None, None, None));
    assert!(bp.settings.bt_scan.is_none());
    assert!(bp.settings.bt_rx.is_none());

    let back_pos = ctx.read_response(bluetooth_overview::back_id()).expect("real Back rect").rect.center();
    for pressed in [true, false] {
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::PointerMoved(back_pos), egui::Event::PointerButton {
                pos: back_pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        }, |ui| {
            bp.focus.begin(ui, None, false);
            assert!(show_bluetooth_overview(&mut bp, ui, screen, 20.0, 1.0, now + Duration::from_secs(8)));
        });
        textures.finish(&mut output);
    }
    assert!(bp.settings.bluetooth_overview_parent.is_none());
    apply_bluetooth_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));
    assert_eq!(bp.page(), Page::Settings);
}

fn legacy_default_details_value_for_test(detail: &net_diag::WifiConnectionDetail) -> String {

                let mut parts = Vec::new();
                if !detail.ssid.is_empty() {
                    parts.push(detail.ssid.clone());
                }
                if !detail.ip4_address.is_empty() {
                    parts.push(format!("IP {}", detail.ip4_address));
                }
                if !detail.gateway.is_empty() {
                    parts.push(format!("GW {}", detail.gateway));
                }
                if !detail.dns.is_empty() {
                    parts.push(format!("DNS {}", detail.dns.join(", ")));
                }

    parts.join(" · ")
}

fn virtual_default_legacy_wifi() -> net_diag::WifiConnectionDetail {
    net_diag::parse_nmcli_device_detail(concat!(
        "GENERAL.DEVICE:wlan-fixture\n", "GENERAL.TYPE:wifi\n",
        "GENERAL.STATE:100 (connected)\n", "GENERAL.CONNECTION:Old Saved Profile\n",
        "IP4.ADDRESS[1]:192.0.2.17/24\n", "IP4.GATEWAY:192.0.2.1\n",
        "IP4.DNS[1]:192.0.2.53\n",
    )).expect("real legacy NetworkManager device-show parser")
}

fn network_info_pair(rows: [Row; 2]) -> (String, String) {
    let [Row::Info { label: wifi, value: status }, Row::Info { label: details, value }] = rows else {
        panic!("the real Default root emits two distinctly scoped information rows");
    };
    assert_eq!(wifi, t!("Wi-Fi"));
    assert_eq!(details, t!("Network details"));
    (status, value)
}

#[test]
fn aurora_default_network_host_legacy_false_profile_and_routes_do_not_enter_default_root() {
    use default_network_details::{CachedRoutes, Wifi};
    let report = virtual_default_legacy_wifi();
    let erroneous = legacy_default_details_value_for_test(&report);
    assert!(erroneous.contains("Old Saved Profile") && erroneous.contains("192.0.2.17/24"));
    assert!(erroneous.contains("GW 192.0.2.1") && erroneous.contains("DNS 192.0.2.53"));

    // Actual healthy published AP evidence has a different broadcast name.
    let (status, details) = network_info_pair(aurora_default_wifi_rows(
        Wifi::Connected, Some("Broadcast Fixture"), Some(81), false, None,
        Some(CachedRoutes { association: None, detail: &report }),
    ));
    let unknown = t!("Unknown");
    assert_eq!(status, format!("{} · Broadcast Fixture (81%)", t!("Connected")));
    assert_eq!(details, format!("Broadcast Fixture · IP {unknown} · GW {unknown} · DNS {unknown}"));
    assert!(!details.contains("Old Saved Profile") && !details.contains("192.0.2."));
    // These are the exact None/None operands used in today's root, without any raw worker details.
    assert_eq!((status, details), network_info_pair(aurora_default_wifi_rows(
        Wifi::Connected, Some("Broadcast Fixture"), Some(81), false, None, None,
    )));

    let (status, details) = network_info_pair(aurora_default_wifi_rows(
        Wifi::Connected, None, Some(81), false, None,
        Some(CachedRoutes { association: None, detail: &report }),
    ));
    assert_eq!(status, t!("Connected"));
    assert!(details.starts_with(&format!("SSID {unknown} · ")));
}

#[test]
fn aurora_default_network_host_four_receipt_cases_fail_closed_at_the_actual_information_rows() {
    use default_network_details::{Association, CachedRoutes, Wifi};
    let report = virtual_default_legacy_wifi();
    let active = Association { device: "wlan-fixture", generation: 12 };
    let expected_unknown = t!("Unknown");
    let observed = Some("Same Broadcast");
    for provenance in [
        None,
        Some(Association { generation: 11, ..active }),
        Some(Association { device: "different-adapter", ..active }),
    ] {
        let (status, detail) = network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, observed, Some(91), false, Some(active),
            Some(CachedRoutes { association: provenance, detail: &report }),
        ));
        assert!(status.contains("Same Broadcast"));
        assert!(!detail.contains("192.0.2."));
        assert_eq!(detail, format!("Same Broadcast · IP {expected_unknown} · GW {expected_unknown} · DNS {expected_unknown}"));
    }
    let from_other_device = Association { device: "different-adapter", ..active };
    let (_, detail) = network_info_pair(aurora_default_wifi_rows(
        Wifi::Connected, observed, Some(91), false, Some(from_other_device),
        Some(CachedRoutes { association: Some(from_other_device), detail: &report }),
    ));
    assert!(!detail.contains("192.0.2."), "same receipt typed to wrong worker device still rejects");

    let (_, detail) = network_info_pair(aurora_default_wifi_rows(
        Wifi::Connected, observed, Some(91), false, Some(active),
        Some(CachedRoutes { association: Some(active), detail: &report }),
    ));
    assert_eq!(detail, "Same Broadcast · IP 192.0.2.17/24 · GW 192.0.2.1 · DNS 192.0.2.53");

    for (link, unsettled, expected_status) in [
        (Wifi::Disconnected, false, t!("Disconnected")),
        (Wifi::Connected, true, t!("Unknown")),
        (Wifi::Connecting, false, t!("Connecting…")),
        (Wifi::Unavailable, false, t!("Adapter unavailable")),
        (Wifi::Blocked, false, t!("Off")),
        (Wifi::Unknown, false, t!("Unknown")),
    ] {
        let (status, details) = network_info_pair(aurora_default_wifi_rows(
            link, observed, Some(91), unsettled, Some(active),
            Some(CachedRoutes { association: Some(active), detail: &report }),
        ));
        assert_eq!(status, expected_status);
        assert_eq!(details, expected_unknown);
        assert!(!status.contains("Same Broadcast") && !status.contains("91%"));
    }
}

#[test]
fn aurora_default_network_host_steam_status_and_incidents_are_independent() {
    use default_network_details::Wifi;
    for link in [Wifi::Disconnected, Wifi::Unavailable, Wifi::Unknown] {
        let (_, details) = network_info_pair(aurora_default_wifi_rows(link, None, None, false, None, None));
        assert_eq!(details, t!("Unknown"));
        let Row::Info { label, value } = internet_account_row(true) else { panic!("missing live Steam status row") };
        assert_eq!(label, t!("Internet"));
        assert_ne!(value, t!("Offline mode"), "wireless absence is not Steam offline");
    }
    let Row::Info { label, value } = internet_account_row(false) else { panic!("missing offline row") };
    assert_eq!(label, t!("Internet"));
    assert_eq!(value, t!("Offline mode"));

    let Some(Row::Info { label, value }) = internet_wifi_notice(true, Some("Fixture error containing colon: 42")) else {
        panic!("existing SSH guard has priority");
    };
    assert_eq!(label, t!("SSH safety guard"));
    assert_eq!(value, t!("Wi-Fi changes blocked while SSH is active"));
    let Some(Row::Info { label, value }) = internet_wifi_notice(false, Some("Fixture error containing colon: 42")) else {
        panic!("the worker diagnostic must not be changed by display trust");
    };
    assert_eq!(label, t!("Wi-Fi status"));
    assert_eq!(value, "Fixture error containing colon: 42");
    assert!(internet_wifi_notice(false, None).is_none());
}

fn virtual_network_root(ctx: &egui::Context) -> BigPicture {
    let mut bp = BigPicture::default();
    bp.open_settings_at(INTERNET, 0.0);
    apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(ctx);
    let rows = bp.scroller("rows");
    rows.pos = 31.0;
    rows.target = 48.0;
    bp.settings.last_row_index = Some(0);
    bp
}

fn virtual_network_enter(ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture) {
    let projected = settings_rows_for_skin(bp, Vec::new(), true);
    let Some(Row::Button { key, act: Act::EnterNetworkDetails, .. }) = projected.first() else {
        panic!("missing actual Internet root action");
    };
    assert_eq!(key, network_details::ENTRY_KEY);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
    let row = Rect::from_min_size(pos2(220.0, 100.0), egui::vec2(380.0, 64.0));
    let entry = network_details::entry_id();
    prime_visible_settings_rows(ctx, textures, bp, screen, screen, entry, &[(entry, row)]);
    let mut output = ctx.run_ui(
        egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
        |ui| {
            bp.focus.begin(ui, None, true);
            let action = bp.focus.item(ui, network_details::entry_id(), row, screen, Place::Bar);
            assert!(action.activated);
            assert!(enter_network_details(bp));
        },
    );
    textures.finish(&mut output);
    assert!(network_details_open(bp));
    assert_eq!(bp.page(), Page::Settings);
}

#[test]
fn m5_network_details_host_back_consumes_one_active_layer_and_restores_original_targets() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_network_root(&ctx);
    virtual_network_enter(&ctx, &mut textures, &mut bp);
    apply_network_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(network_details::back_id()));
    assert!(consume_active_settings_back(&mut bp));
    apply_network_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(network_details::entry_id()));
    assert_eq!(bp.settings.last_row_index, Some(0));
    assert_eq!(bp.scroller("rows").pos, 31.0);
    assert_eq!(bp.scroller("rows").target, 48.0);
    assert_eq!(bp.page(), Page::Settings);
    assert!(!network_details_open(&bp));
    bp.back(1.0);
    assert_ne!(bp.page(), Page::Settings);

    // Independent direct footer/programmatic Back goes to the same owner.
    let mut bp = virtual_network_root(&ctx);
    virtual_network_enter(&ctx, &mut textures, &mut bp);
    bp.back(2.0);
    assert_eq!(bp.page(), Page::Settings);
    assert!(!network_details_open(&bp));
}

#[test]
fn m5_network_details_host_draws_breadcrumb_routes_only_back_and_never_builds_old_rows() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_network_root(&ctx);
    virtual_network_enter(&ctx, &mut textures, &mut bp);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
    let fake_dns = vec!["192.0.2.53".to_string()];
    let snapshot = network_details::CachedNetwork {
        link: network_details::Link::Disconnected,
        status_label: None,
        observed_ssid: Some("Synthetic stale Wi-Fi"),
        cache_active_ssid: Some("Synthetic stale Wi-Fi"),
        cache_unsettled: false,
        address_receipt_current: false,
        addresses: Some(network_details::CachedAddresses {
            ipv4: "192.0.2.8", gateway: "192.0.2.1", dns: &fake_dns,
        }),
        clock_status: None,
    };
    apply_network_transition_focus(&mut bp);
    let mut output = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            bp.focus.begin(ui, None, true);
            draw_cached_network_details(&mut bp, ui, screen, 20.0, 1.0, &snapshot);
        },
    );
    textures.finish(&mut output);
    fn contains(shape: &egui::Shape, value: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.job.text.contains(value),
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, value)),
            _ => false,
        }
    }
    assert!(!output.shapes.iter().any(|shape| contains(&shape.shape, "192.0.2.")));
    assert!(!network_details_open(&bp));
    assert_eq!(bp.page(), Page::Settings);
    apply_network_transition_focus(&mut bp);
    assert_eq!(bp.focus.current, Some(network_details::entry_id()));
    assert_eq!(bp.scroller("rows").target, 48.0);
    assert!(bp.settings.clock_rx.is_none() && bp.settings.clock_probe.is_none());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    assert!(!bp.settings.wifi_scanned_once);

    // Default keeps every original root row, without the Steam-only entry.
    assert!(settings_rows_for_skin(&bp, Vec::new(), false).is_empty());
    bp.skin.set_skin(ActiveSkin::AuroraDefault);
    bp.sync_skin_with_ctx(&ctx);
    assert!(!enter_network_details(&mut bp));
}

fn virtual_position_host(ctx: &egui::Context, mode: OskPositionMode) -> BigPicture {
    let mut bp = BigPicture::default();
    bp.open_settings_at(KEYBOARD, 0.0);
    apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(ctx);
    bp.settings.osk_prefs_loaded = true; // Never read the user's actual preference file.
    set_osk_position(&mut bp.settings, ctx, mode, |_| {});
    let scroll = bp.scroller("rows");
    scroll.pos = 27.0;
    scroll.target = 53.0;
    bp
}

fn virtual_position_open(ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture) {
    let Row::Choice { key, .. } = osk_position_row(&bp.settings.osk_prefs, i18n::language()) else {
        panic!("real Keyboard position row missing");
    };
    let rect = Rect::from_min_size(pos2(260.0, 130.0), vec2(450.0, 56.0));
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
    let id = Id::unique(("bp-set-row", KEYBOARD, key.as_str()));
    assert_eq!(id, osk_position_dropdown::root_focus_id());
    prime_visible_settings_rows(ctx, textures, bp, screen, screen, id, &[(id, rect)]);
    let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
        bp.focus.begin(ui, None, true);
        let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
        assert!(try_open_osk_position_row(bp, ctx, &key, rect.intersect(screen).is_positive(), hit.activated));
    });
    textures.finish(&mut out);
    assert!(bp.settings.osk_position_dropdown.is_open());
}

fn virtual_position_frame(
    ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture, mut presses: Vec<(super::super::Press, bool)>,
    events: Vec<egui::Event>, writes: &mut Vec<OskPositionMode>,
) {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
    let mut out = ctx.run_ui(egui::RawInput { events, screen_rect: Some(screen), ..Default::default() }, |ui| {
        let frame = capture_settings_dropdown(bp, ctx, &mut presses, true, true);
        assert!(frame.blocks_background && presses.is_empty());
        bp.focus.pause_frame();
        resolve_osk_position_dropdown(bp, ui, screen, 1.0, &frame, |prefs| writes.push(prefs.position));
    });
    textures.finish(&mut out);
}

fn virtual_position_select(
    ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture, target: OskPositionMode,
    writes: &mut Vec<OskPositionMode>,
) {
    use super::super::Press;
    virtual_position_open(ctx, textures, bp);
    virtual_position_frame(ctx, textures, bp, vec![], vec![], writes);
    let index = OskPositionMode::ALL.iter().position(|&mode| mode == target).unwrap();
    let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", t!("Keyboard position"), index)))
        .expect("real option response").rect.center();
    let pointer = |pressed| vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE },
    ];
    let before = writes.len();
    virtual_position_frame(ctx, textures, bp, vec![(Press::A, false)], pointer(true), writes);
    assert_eq!(writes.len(), before, "pointer press is not confirmation");
    virtual_position_frame(ctx, textures, bp, vec![(Press::A, false), (Press::A, false)], pointer(false), writes);
    assert_eq!(writes.len(), before + 1, "one pointer release plus A writes only once");
    assert_eq!(writes.last(), Some(&target));
    assert_eq!(bp.settings.osk_prefs.position, target);
    assert!(!bp.settings.osk_position_dropdown.is_open());
    assert_eq!(bp.focus.current, Some(osk_position_dropdown::root_focus_id()));
    assert_eq!(bp.scroller("rows").pos, 27.0);
    assert_eq!(bp.scroller("rows").target, 53.0);
}

fn virtual_next_osk_caps(ctx: &egui::Context, textures: &mut FrameTextures, field_y: Option<f32>, override_y: Option<f32>) -> (Rect, Rect) {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
    let field = |y| Rect::from_min_size(pos2(160.0, y), vec2(320.0, 32.0));
    let mut osk = super::super::osk::OskState::default();
    osk.instant_menus = true;
    osk.hover_haptics = false;
    osk.nav_sounds = false;
    osk.field_rect = field_y.map(field);
    osk.avoid_rect = override_y.map(field);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let actions = super::super::osk::draw_overlay(
            &mut osk, ui, &ui::Theme::default(), 0.85, screen, 2.0,
            "Search", super::super::osk::OskInput::default(),
        );
        assert!(actions.is_empty(), "no input is delivered to the virtual field");
    });
    textures.finish(&mut out);
    let caps = osk.rendered_key_bounds().expect("real OSK registered keycaps");
    assert!(caps.is_positive() && screen.contains_rect(caps));
    (caps, screen)
}

#[test]
fn w46_settings_restore_frame_rejects_old_confirm_then_accepts_fresh_visible_row() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let id = osk_position_dropdown::root_focus_id();
    let rect = Rect::from_min_size(pos2(260.0, 130.0), vec2(450.0, 56.0));
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
    bp.focus.current = Some(id);
    // Simulate the incoming page's old confirm and then an independent fresh
    // confirm. The real focus and picker gates, not a mocked Hit, decide.
    for fresh in [false, true] {
        let mut out = ctx.run_ui(egui::RawInput {
            focused: true, screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            bp.focus.begin(ui, None, true);
            let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
            assert!(hit.focused);
            assert_eq!(hit.activated, fresh);
            assert_eq!(try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY,
                rect.intersect(screen).is_positive(), hit.activated), fresh);
            assert_eq!(settings_dropdown_visible(&bp), fresh);
            bp.focus.end(&[id], id);
        });
        textures.finish(&mut out);
    }
    assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);
    assert_eq!(bp.focus.current, Some(id));
}

#[test]
fn m5_osk_position_host_direct_choice_sets_next_real_osk_top_bottom_and_auto_avoid() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::AutoAvoidFocus);
    let mut writes = Vec::new();
    virtual_position_select(&ctx, &mut textures, &mut bp, OskPositionMode::DockTop, &mut writes);
    // Auto to Top is two indices, unlike the one-step legacy Choice.
    let (top, screen) = virtual_next_osk_caps(&ctx, &mut textures, Some(88.0), None);
    assert!(top.bottom() < screen.center().y, "actual top keycaps: {top:?}");
    // Explicit floating keyboard avoidance still overrides a dock preference.
    let (forced_bottom, _) = virtual_next_osk_caps(&ctx, &mut textures, Some(650.0), Some(88.0));
    assert!(forced_bottom.top() > screen.center().y);

    virtual_position_select(&ctx, &mut textures, &mut bp, OskPositionMode::DockBottom, &mut writes);
    let (bottom, _) = virtual_next_osk_caps(&ctx, &mut textures, Some(650.0), None);
    assert!(bottom.top() > screen.center().y, "actual bottom keycaps: {bottom:?}");

    virtual_position_select(&ctx, &mut textures, &mut bp, OskPositionMode::AutoAvoidFocus, &mut writes);
    let (away_from_bottom, _) = virtual_next_osk_caps(&ctx, &mut textures, Some(650.0), None);
    let (away_from_top, _) = virtual_next_osk_caps(&ctx, &mut textures, Some(88.0), None);
    assert!(away_from_bottom.bottom() < screen.center().y);
    assert!(away_from_top.top() > screen.center().y);
    assert_eq!(writes, [OskPositionMode::DockTop, OskPositionMode::DockBottom, OskPositionMode::AutoAvoidFocus]);
}

#[test]
fn m5_osk_position_host_back_escape_stale_and_default_never_commit_from_dropdown() {
    use super::super::Press;
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let mut writes = Vec::new();

    virtual_position_open(&ctx, &mut textures, &mut bp);
    virtual_position_frame(&ctx, &mut textures, &mut bp, vec![(Press::A, false), (Press::B, false), (Press::B, false)], vec![], &mut writes);
    assert_eq!(bp.page(), Page::Settings);
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.focus.current, Some(osk_position_dropdown::root_focus_id()));

    virtual_position_open(&ctx, &mut textures, &mut bp);
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
        bp.back(1.0);
        assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
        let mut old_input = vec![(Press::A, false), (Press::B, false)];
        assert!(capture_settings_dropdown(&mut bp, &ctx, &mut old_input, true, true).blocks_background);
        assert!(old_input.is_empty());
    });
    textures.finish(&mut out);
    assert_eq!(bp.page(), Page::Settings);
    assert!(!settings_dropdown_open(&bp));

    virtual_position_open(&ctx, &mut textures, &mut bp);
    let escape = egui::Event::Key {
        key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    virtual_position_frame(&ctx, &mut textures, &mut bp, vec![(Press::A, false)], vec![escape], &mut writes);
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);

    virtual_position_open(&ctx, &mut textures, &mut bp);
    set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockTop, |_| {});
    virtual_position_frame(&ctx, &mut textures, &mut bp, vec![(Press::A, false)], vec![], &mut writes);
    assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockTop);
    assert!(!settings_dropdown_open(&bp));
    assert!(writes.is_empty(), "cancel and stale previews never reach persistence");
    assert_eq!(bp.scroller("rows").target, 53.0);

    bp.skin.set_skin(ActiveSkin::AuroraDefault);
    bp.sync_skin_with_ctx(&ctx);
    assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
    assert!(matches!(osk_position_row(&bp.settings.osk_prefs, i18n::language()), Row::Choice { at_end: true, .. }));
    assert_eq!(step_osk_position(OskPositionMode::AutoAvoidFocus, 2), OskPositionMode::DockBottom);
    assert_eq!(step_osk_position(OskPositionMode::DockTop, -1), OskPositionMode::DockBottom);
}

fn virtual_osk_theme_open(ctx: &egui::Context, bp: &mut BigPicture) {
    virtual_osk_theme_open_with(ctx, bp, |out| crate::test_textures::finish_frame(ctx, out));
}

fn virtual_osk_theme_open_with(
    ctx: &egui::Context, bp: &mut BigPicture, mut finish: impl FnMut(&mut egui::FullOutput),
) {
    let Row::Choice { key, .. } = osk_theme_row(&bp.settings.osk_prefs, i18n::language(), osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx)) else {
        panic!("real Keyboard theme row missing");
    };
    let rect = Rect::from_min_size(pos2(260.0, 130.0), vec2(450.0, 56.0));
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
    let id = osk_position_dropdown::theme_root_focus_id();
    finish(&mut visible_settings_rows_frame(ctx, bp, screen, screen, id, &[(id, rect)]));
    let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
        bp.focus.begin(ui, None, true);
        let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
        assert!(try_open_osk_theme_row(bp, ctx, &key, rect.intersect(screen).is_positive(), hit.activated));
        assert!(!try_open_osk_position_row(bp, ctx, osk_position_dropdown::ROW_KEY, true, true));
    });
    finish(&mut out);
    assert!(bp.settings.osk_theme_dropdown.is_open());
}

fn virtual_osk_theme_frame(
    ctx: &egui::Context, bp: &mut BigPicture, presses: Vec<(super::super::Press, bool)>,
    events: Vec<egui::Event>, focused: bool, writes: &mut Vec<OskThemePreset>,
) {
    virtual_osk_theme_frame_with(ctx, bp, presses, events, focused,
        |_, prefs| { writes.push(prefs.theme); Ok(()) }).unwrap();
}

fn virtual_osk_theme_frame_with(
    ctx: &egui::Context, bp: &mut BigPicture, mut presses: Vec<(super::super::Press, bool)>,
    events: Vec<egui::Event>, focused: bool,
    mut save: impl FnMut(&OskPreferences, &OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut result = Ok(());
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
    let mut out = ctx.run_ui(egui::RawInput { events, focused, screen_rect: Some(screen), ..Default::default() }, |ui| {
        let frame = capture_settings_dropdown(bp, ctx, &mut presses, true, focused);
        assert!(frame.blocks_background && presses.is_empty());
        bp.focus.pause_frame();
        if let Err(err) = resolve_osk_theme_dropdown(bp, ui, screen, 1.0, &frame, &mut save) {
            result = Err(err);
        }
    });
    crate::test_textures::finish_frame(ctx, &mut out);
    result
}

// Exercise the production host and picker with an in-memory preference saver.
// Every conflict begins on a real option other than the saved/live row.
#[derive(Clone, Copy, Debug)]
enum W17OskPicker { Position, Theme }

impl W17OskPicker {
    fn len(self) -> usize {
        match self {
            Self::Position => OskPositionMode::ALL.len(),
            Self::Theme => OskThemePreset::ALL.len(),
        }
    }

    fn live_index(self, bp: &BigPicture) -> usize {
        match self {
            Self::Position => OskPositionMode::ALL.iter()
                .position(|v| *v == bp.settings.osk_prefs.position).unwrap(),
            Self::Theme => OskThemePreset::ALL.iter()
                .position(|v| *v == bp.settings.osk_prefs.theme).unwrap(),
        }
    }

    fn root(self) -> Id {
        match self {
            Self::Position => osk_position_dropdown::root_focus_id(),
            Self::Theme => osk_position_dropdown::theme_root_focus_id(),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Position => t!("Keyboard position"),
            Self::Theme => t!("Keyboard theme"),
        }
    }

    fn open(self, ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture) {
        match self {
            Self::Position => virtual_position_open(ctx, textures, bp),
            Self::Theme => virtual_osk_theme_open_with(ctx, bp, |out| textures.finish(out)),
        }
    }

    fn frame(
        self, ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture,
        mut presses: Vec<(super::super::Press, bool)>,
        events: Vec<egui::Event>, focused: bool, writes: &mut Vec<usize>,
    ) {
        use super::super::Press;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
        let mut out = ctx.run_ui(egui::RawInput {
            events, focused, screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            let should_block_confirm = presses.iter().any(|&(p, _)| matches!(p, Press::Move(_)));
            let frame = capture_settings_dropdown(bp, ctx, &mut presses, true, focused);
            assert!(frame.blocks_background && presses.is_empty(), "{self:?}: no parent input leak");
            bp.focus.pause_frame();
            if should_block_confirm && settings_dropdown_open(bp) {
                assert!(frame.raw_move && !frame.confirm, "{self:?}: original batch owns Move");
            }
            match self {
                Self::Position => resolve_osk_position_dropdown(bp, ui, screen, 1.0, &frame,
                    |p| writes.push(OskPositionMode::ALL.iter().position(|v| *v == p.position).unwrap())),
                Self::Theme => resolve_osk_theme_dropdown(bp, ui, screen, 1.0, &frame,
                    |_, p| { writes.push(OskThemePreset::ALL.iter().position(|v| *v == p.theme).unwrap()); Ok(()) }).unwrap(),
            }
        });
        textures.finish(&mut out);
    }

    fn fixture(self) -> (egui::Context, FrameTextures, BigPicture, Vec<usize>) {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::ALL[0]);
        assert_eq!(bp.settings.osk_prefs.theme, OskThemePreset::ALL[0]);
        super::super::paint::set_reduced_motion_ctx(&ctx, true);
        let mut writes = Vec::new();
        self.prepare(&ctx, &mut textures, &mut bp, &mut writes);
        (ctx, textures, bp, writes)
    }

    fn prepare(self, ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture, writes: &mut Vec<usize>) {
        use super::super::Press;
        assert_eq!(self.live_index(bp), 0);
        self.open(ctx, textures, bp);
        self.frame(ctx, textures, bp, vec![], vec![], true, writes);
        // Navigate to the last, non-live row. Subsequent Down will bump that
        // boundary; Up stays non-live even for the three-option position list.
        for _ in 1..self.len() {
            self.frame(ctx, textures, bp, vec![(Press::Move(Dir::Down), false)], vec![], true, writes);
            assert!(writes.is_empty());
            assert!(settings_dropdown_open(bp));
        }
        assert_eq!(self.live_index(bp), 0);
        let response = ctx.read_response(Id::unique(("sp-dropdown-opt", self.title(), self.len() - 1)))
            .expect("actual final option response");
        assert!(response.rect.is_positive());
    }

    fn assert_return(self, bp: &mut BigPicture) {
        assert!(!settings_dropdown_open(bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(self.root()));
        assert_eq!(bp.scroller("rows").pos, 27.0);
        assert_eq!(bp.scroller("rows").target, 53.0);
    }
}

#[test]
fn w17_osk_dropdown_original_move_a_batch_and_boundary_need_fresh_a() {
    use super::super::Press;
    for picker in [W17OskPicker::Position, W17OskPicker::Theme] {
        for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            for a_first in [false, true] {
                let (ctx, mut textures, mut bp, mut writes) = picker.fixture();
                let mut presses = vec![(Press::Move(dir), false), (Press::A, true)];
                if a_first { presses.reverse(); }
                picker.frame(&ctx, &mut textures, &mut bp, presses, vec![], true, &mut writes);
                assert!(writes.is_empty(), "{picker:?} {dir:?} order={a_first}");
                assert!(settings_dropdown_open(&bp));
                assert_eq!(picker.live_index(&bp), 0);
                // Only Up moved one row; Left/Right were filtered, Down bumped.
                let expected = if dir == Dir::Up { picker.len() - 2 } else { picker.len() - 1 };
                picker.frame(&ctx, &mut textures, &mut bp, vec![(Press::A, false)], vec![], true, &mut writes);
                assert_eq!(writes, [expected], "{picker:?} {dir:?} order={a_first}: one fresh A");
                assert_eq!(picker.live_index(&bp), expected);
                picker.assert_return(&mut bp);
            }
        }
    }
}

#[test]
fn w17_osk_dropdown_touch_release_with_original_move_cannot_save() {
    use super::super::Press;
    for picker in [W17OskPicker::Position, W17OskPicker::Theme] {
        for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            let (ctx, mut textures, mut bp, mut writes) = picker.fixture();
            let target = picker.len() - 1;
            let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", picker.title(), target)))
                .expect("actual fully visible pointer row").rect.center();
            // egui integrations deliver paired Touch + primary pointer events.
            // No physical device or system touch input is used.
            let touch = |pressed| vec![
                egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                    pos, force: None },
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
            ];
            picker.frame(&ctx, &mut textures, &mut bp, vec![], touch(true), true, &mut writes);
            assert!(writes.is_empty());
            // The primitive sees a real owned release, but Move in the same
            // frame forbids any write, even if horizontal and filtered away.
            picker.frame(&ctx, &mut textures, &mut bp, vec![(Press::A, false), (Press::Move(dir), false)],
                touch(false), true, &mut writes);
            assert!(writes.is_empty());
            assert!(settings_dropdown_open(&bp));
            assert_eq!(picker.live_index(&bp), 0);
            picker.frame(&ctx, &mut textures, &mut bp, vec![(Press::A, true)], vec![], true, &mut writes);
            assert_eq!(writes, [target]);
            picker.assert_return(&mut bp);
        }
    }
}

#[test]
fn w17_osk_dropdown_nonlive_back_escape_blur_beat_a_and_restore_parent() {
    use super::super::Press;
    for picker in [W17OskPicker::Position, W17OskPicker::Theme] {
        for cause in 0..4 {
            let (ctx, mut textures, mut bp, mut writes) = picker.fixture();
            let a = (Press::A, false);
            let b = (Press::B, false);
            let (presses, events, focused) = match cause {
                0 => (vec![a, b], vec![], true),
                1 => (vec![b, a], vec![], true),
                2 => (vec![a], vec![egui::Event::Key {key: egui::Key::Escape,
                    physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE}], true),
                _ => (vec![a], vec![egui::Event::WindowFocused(false)], false),
            };
            picker.frame(&ctx, &mut textures, &mut bp, presses, events, focused, &mut writes);
            assert!(writes.is_empty());
            assert_eq!(picker.live_index(&bp), 0);
            picker.assert_return(&mut bp);
        }
    }
}

#[test]
fn w52_osk_theme_only_publishes_confirmed_choice_and_keeps_cache_on_error() {
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let before = bp.settings.osk_prefs.clone();
    let reviewed = before.theme;
    let target = step_osk_theme(reviewed, 1);
    let cached = || ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY)));
    assert_eq!(cached().as_ref(), Some(&before));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.json");
    std::fs::write(&path, before.to_json().unwrap()).unwrap();
    let mut writes = 0;
    let failure = set_osk_theme(&mut bp.settings, &ctx, reviewed, target, |old, next| {
        writes += 1;
        assert_eq!(old, &before);
        assert_eq!(next.theme, target);
        Err(std::io::ErrorKind::PermissionDenied.into())
    }).unwrap_err();
    assert!(matches!(osk_theme_save_warning(failure), Action::Toast(s)
        if s == t!("Keyboard setting save could not be confirmed.")));
    assert_eq!(bp.settings.osk_prefs, before);
    assert_eq!(cached().as_ref(), Some(&before));
    assert_eq!(OskPreferences::load_from_path(&path), before);

    for (from, to) in [(reviewed, reviewed), (target, OskThemePreset::OdinDark)] {
        set_osk_theme(&mut bp.settings, &ctx, from, to, |_, _| panic!("stale/no-op wrote")).unwrap();
    }
    set_osk_theme(&mut bp.settings, &ctx, reviewed, target, |old, next| {
        writes += 1;
        OskPreferences::save_theme_confirmed_at(&path, old, next)
    }).unwrap();
    assert_eq!(writes, 2);
    assert_eq!(bp.settings.osk_prefs.theme, target);
    let reopened = OskPreferences::load_from_path(&path);
    assert_eq!(reopened, bp.settings.osk_prefs);
    assert_eq!(cached().as_ref(), Some(&reopened));
}

#[test]
fn w52_osk_theme_failed_picker_receipt_reopens_on_old_theme_without_rewriting_it() {
    use super::super::Press;
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let before = bp.settings.osk_prefs.clone();
    let mut writes = vec![];
    virtual_osk_theme_open(&ctx, &mut bp);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![], vec![], true, &mut writes);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::Move(Dir::Down), false)], vec![], true, &mut writes);
    let mut attempts = 0;
    let err = virtual_osk_theme_frame_with(&ctx, &mut bp, vec![(Press::A, false)], vec![], true, |old, next| {
        attempts += 1;
        assert_eq!(old, &before);
        assert_eq!(next.theme, OskThemePreset::NightShift);
        Err(std::io::ErrorKind::WouldBlock.into())
    }).unwrap_err();
    assert!(matches!(osk_theme_save_warning(err), Action::Toast(s)
        if s == t!("Keyboard setting save could not be confirmed.")));
    assert_eq!(attempts, 1);
    assert_eq!(bp.settings.osk_prefs, before);
    assert_eq!(bp.focus.current, Some(osk_position_dropdown::theme_root_focus_id()));
    virtual_osk_theme_open(&ctx, &mut bp);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![], vec![], true, &mut writes);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], true, &mut writes);
    assert!(!settings_dropdown_open(&bp));
    assert!(writes.is_empty(), "reopening then confirming the saved theme must do nothing");
    assert_eq!(bp.settings.osk_prefs, before);
}

#[test]
fn w52_osk_theme_picker_rejects_prior_visit_even_if_theme_matches() {
    use super::super::Press;
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let before = bp.settings.osk_prefs.clone();
    let mut writes = vec![];
    virtual_osk_theme_open(&ctx, &mut bp);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::Move(Dir::Down), false)], vec![], true, &mut writes);
    bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], true, &mut writes);
    assert!(writes.is_empty());
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.settings.osk_prefs, before);
}

#[test]
fn m5_osk_theme_host_selects_once_and_paints_next_real_keycap() {
    use super::super::{Press, steam_skin_osk::OskSkinColors};
    use osk_position_dropdown::tests::{next_painted_q, warm_keyboard_area_once};
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockTop);
    let from = OskThemePreset::SteamDeckDefault;
    let theme = OskThemePreset::HighContrast;
    assert_eq!(bp.settings.osk_prefs.theme, from);
    assert_ne!(step_osk_theme(from, 2), theme, "old arrow is still one step");
    warm_keyboard_area_once(&ctx, from);
    assert_eq!(next_painted_q(&ctx, from), OskSkinColors::for_preset(from).key_idle);
    virtual_osk_theme_open(&ctx, &mut bp);
    let mut writes = Vec::new();
    virtual_osk_theme_frame(&ctx, &mut bp, vec![], vec![], true, &mut writes);
    let index = OskThemePreset::ALL.iter().position(|&p| p == theme).unwrap();
    let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", t!("Keyboard theme"), index)))
        .expect("real theme option response").rect.center();
    let pointer = |pressed| vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE },
    ];
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], pointer(true), true, &mut writes);
    assert!(writes.is_empty(), "opening pointer press never writes");
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::A, false)], pointer(false), true, &mut writes);
    assert_eq!(writes, [theme]);
    assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockTop);
    assert_eq!(bp.focus.current, Some(osk_position_dropdown::theme_root_focus_id()));
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.scroller("rows").pos, 27.0);
    assert_eq!(bp.scroller("rows").target, 53.0);
    // The setter's own published context, not a test-supplied theme, drives OSK.
    assert_eq!(next_painted_q(&ctx, theme), OskSkinColors::for_preset(theme).key_idle);
}

#[test]
fn m5_osk_theme_aurora_default_search_caps_follow_preset_and_restore_original() {
    use super::super::steam_skin_osk::OskSkinColors;
    use osk_position_dropdown::tests::{next_painted_q, warm_keyboard_area_once};
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    bp.skin.set_skin(ActiveSkin::AuroraDefault);
    bp.sync_skin_with_ctx(&ctx);
    assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::AuroraDefault);

    let from = OskThemePreset::SteamDeckDefault;
    let mut writes = Vec::new();
    assert_eq!(bp.settings.osk_prefs.theme, from);
    warm_keyboard_area_once(&ctx, from);
    let original_fill = next_painted_q(&ctx, from);
    let original_theme = ui::Theme::default();
    assert_eq!(
        original_fill,
        ui::widgets::mix(original_theme.raised, egui::Color32::from_rgb(36, 44, 58), 0.55),
        "the factory preset keeps the pre-existing AuroraDefault cap"
    );
    let q = Id::unique(("bp-osk-k", 1usize, 1usize));
    let original_rect = ctx.read_response(q).expect("visible search Q cap").rect;
    assert!(original_rect.center().y > 400.0, "bottom dock");
    for (delta, expected) in [
        (1, OskThemePreset::NightShift),
        (1, OskThemePreset::HighContrast),
        (-1, OskThemePreset::NightShift),
        (-1, from),
    ] {
        let target = step_osk_theme(bp.settings.osk_prefs.theme, delta);
        assert_eq!(target, expected);
        let reviewed = bp.settings.osk_prefs.theme;
        set_osk_theme(&mut bp.settings, &ctx, reviewed, target, |_, prefs| { writes.push(prefs.theme); Ok(()) }).unwrap();
        let fill = next_painted_q(&ctx, target);
        if target == from {
            assert_eq!(fill, original_fill, "restore the exact original Aurora cap");
        } else {
            assert_eq!(fill, OskSkinColors::for_preset(target).key_idle);
            assert_ne!(fill, original_fill);
        }
        assert_eq!(ctx.read_response(q).expect("visible search Q cap").rect, original_rect);
        assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::AuroraDefault);
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);
    }
    assert_eq!(writes, [OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::NightShift, from]);
}

#[test]
fn m5_osk_theme_host_cancel_focus_stale_and_default_keep_original_route() {
    use super::super::Press;
    let ctx = egui::Context::default();
    let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
    let original = bp.settings.osk_prefs.theme;
    let mut writes = Vec::new();
    virtual_osk_theme_open(&ctx, &mut bp);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::B, false)], vec![], true, &mut writes);
    assert!(matches!(bp.page(), Page::Settings));
    assert_eq!(bp.focus.current, Some(osk_position_dropdown::theme_root_focus_id()));
    assert!(!settings_dropdown_open(&bp));

    virtual_osk_theme_open(&ctx, &mut bp);
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
        bp.back(1.0);
        assert!(!try_open_osk_theme_row(&mut bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, true));
        assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
        let mut same_frame = vec![(Press::A, false)];
        assert!(capture_settings_dropdown(&mut bp, &ctx, &mut same_frame, true, true).blocks_background);
        assert!(same_frame.is_empty());
    });
    crate::test_textures::finish_frame(&ctx, &mut out);

    virtual_osk_theme_open(&ctx, &mut bp);
    let escape = egui::Event::Key {
        key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![escape], true, &mut writes);
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.settings.osk_prefs.theme, original);

    virtual_osk_theme_open(&ctx, &mut bp);
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![egui::Event::WindowFocused(false)], false, &mut writes);
    assert!(!settings_dropdown_open(&bp));
    assert_eq!(bp.settings.osk_prefs.theme, original);

    virtual_osk_theme_open(&ctx, &mut bp);
    set_osk_theme(&mut bp.settings, &ctx, original, OskThemePreset::OdinDark, |_, _| Ok(())).unwrap();
    virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], true, &mut writes);
    assert_eq!(bp.settings.osk_prefs.theme, OskThemePreset::OdinDark);
    assert!(!settings_dropdown_open(&bp));
    assert!(writes.is_empty());
    assert_eq!(bp.scroller("rows").target, 53.0);

    bp.skin.set_skin(ActiveSkin::AuroraDefault);
    bp.sync_skin_with_ctx(&ctx);
    assert!(!try_open_osk_theme_row(&mut bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, true));
    assert!(matches!(osk_theme_row(&bp.settings.osk_prefs, i18n::language(), osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx)), Row::Choice { at_end: true, .. }));
    assert_eq!(step_osk_theme(OskThemePreset::OdinDark, 2), original);
}

#[test]
fn m5_settings_picker_host_paints_both_keyboard_lists_and_routes_real_keyboard_frames() {
    use super::super::{Press, steam_skin::SpPalette};

    #[derive(Clone, Copy, Debug)]
    enum Case { Position, Theme }

    fn visible_label(shape: &egui::Shape, clip: Rect, row: Rect, label: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.job.text == label
                && !t.galley.elided && clip.intersect(row).contains(t.pos),
            egui::Shape::Vec(parts) => parts.iter().any(|part| visible_label(part, clip, row, label)),
            _ => false,
        }
    }

    let viewport = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let modal_screen = Rect::from_min_max(viewport.min, pos2(viewport.right(), 680.0));
    let lang = i18n::language();
    let token = SpPalette::MODAL_SCRIM_40;
    let scrim = egui::Color32::from_rgba_unmultiplied(token.r(), token.g(), token.b(), token.a());
    for case in [Case::Position, Case::Theme] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
        super::super::paint::set_reduced_motion_ctx(&ctx, false);
        set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockBottom, |_| {});
        let (root, title, choices, from, to, direction) = match case {
            Case::Position => (
                osk_position_dropdown::root_focus_id(), t!("Keyboard position"),
                OskPositionMode::ALL.map(|item| item.display_name(lang)).to_vec(), 1, 2, egui::Key::ArrowDown,
            ),
            Case::Theme => (
                osk_position_dropdown::theme_root_focus_id(), t!("Keyboard theme"),
                OskThemePreset::ALL.map(|item| item.display_name(lang)).to_vec(), 0, 1, egui::Key::ArrowDown,
            ),
        };

        let osk_writes = std::cell::RefCell::new(Vec::new());
        let mut now = 0.0;
        let mut frame = |textures: &mut FrameTextures, bp: &mut BigPicture, key: Option<egui::Key>, open: bool, visible: bool| {
            // Run real UI frames with a deterministic clock. Exact full-strength
            // shape assertions below describe the settled picker pose, not
            // the entrance/moving focus animation's inset and opacity.
            now += 0.2;
            let mut footer = false;
            let capture_rows = visible && !open && key != Some(egui::Key::Enter);
            let mut current_rows = Vec::new();
            let events = key.into_iter().flat_map(|key| [true, false].map(|pressed| egui::Event::Key {
                key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
            })).collect();
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(viewport), time: Some(now), events, ..Default::default() },
                |ui| {
                    let mut presses = bp.drain_pad_and_keys(&ctx, false);
                    let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, super::super::handoff::focused(&ctx));
                    if open {
                        assert!(!input.blocks_background);
                        assert!(presses.iter().any(|&(p, keyboard)| p == Press::A && keyboard));
                        let rect = Rect::from_min_size(pos2(420.0, 125.0), vec2(450.0, 56.0));
                        bp.focus.current = Some(root);
                        bp.focus.begin(ui, None, true);
                        let hit = bp.focus.item(ui, root, rect, modal_screen, Place::Bar);
                        let opened = match case {
                            Case::Position => try_open_osk_position_row(bp, &ctx, osk_position_dropdown::ROW_KEY, true, hit.activated),
                            Case::Theme => try_open_osk_theme_row(bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, hit.activated),
                        };
                        assert!(opened && settings_dropdown_visible(bp), "{case:?}: picker owns opening frame");
                    } else {
                        assert!(input.blocks_background && presses.is_empty(), "{case:?}: no keys leak");
                        bp.focus.pause_frame();
                    }
                    assert_eq!(
                        draw_settings_dropdown_host(
                            bp, ui, modal_screen, 0.85, &input,
                            |_| footer = true,
                            |prefs| osk_writes.borrow_mut().push(prefs.clone()),
                            |_, prefs| { osk_writes.borrow_mut().push(prefs.clone()); Ok(()) },
                        ).unwrap(),
                        visible, "{case:?}: foreground host ownership"
                    );
                    if capture_rows {
                        // Egui swaps its widget maps at end_pass. Capture the
                        // current actual responses before returning this render
                        // closure, not the previous pass's interaction rect.
                        current_rows = (0..choices.len()).map(|i| {
                            let id = Id::unique(("sp-dropdown-opt", title, i));
                            ctx.read_response(id).expect("actual current picker option Response").interact_rect
                        }).collect();
                    }
                },
            );
            textures.finish(&mut out);
            assert_eq!(footer, visible);
            (out, current_rows)
        };

        let selected_rect = |frame: &(egui::FullOutput, Vec<Rect>), focused, pose: f32, focus_t: f32| {
            let (out, rows) = frame;
            let mut focus_rect = None;
            assert_eq!(rows.len(), choices.len());
            for (i, (label, r)) in choices.iter().zip(rows.iter().copied()).enumerate() {
                assert!(r.is_positive() && modal_screen.contains_rect(r), "{case:?}: visible option {label}");
                assert!(out.shapes.iter().any(|s| visible_label(&s.shape, s.clip_rect, r, label)),
                    "{case:?}: clipped label {label} must really be painted");
                if i == focused {
                    focus_rect = Some(r);
                }
            }
            let r = focus_rect.unwrap();
            // The live option response is already translated along with the
            // painted row. Focus settlement only insets this current rect;
            // applying the entry offset again would test a different location.
            let pill = r.shrink2(vec2((4.0 * 0.85 * (1.0 - focus_t)).min(r.width() * 0.25), 0.0));
            let fill = SpPalette::FOCUS_BG.gamma_multiply(pose);
            assert!(out.shapes.iter().any(|s| s.clip_rect.contains_rect(pill)
                && matches!(&s.shape, egui::Shape::Rect(rs)
                    if rs.rect == pill && rs.fill == fill)),
                "{case:?}: focused option must have a visible highlight");
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(rs)
                if rs.rect == modal_screen && rs.fill == scrim.gamma_multiply(pose))),
                "{case:?}: the modal paints a scrim and real text, not only a dim background");
            rows.to_vec()
        };
        let check_entry_motion = |entry: &[Rect], settled: &[Rect]| {
            assert_eq!(entry.len(), choices.len());
            assert_eq!(entry.len(), settled.len());
            let offset = (1.0_f32 - 0.35) * 8.0 * 0.85;
            for (first, last) in entry.iter().zip(settled) {
                assert_eq!((first.left(), first.right()), (last.left(), last.right()));
                // The independently observed response travels with its painted
                // row. Keep the original strict shape/fill checks above and
                // allow only subpixel arithmetic rounding in this delta.
                assert!((last.top() - first.top() - offset).abs() < 0.01
                    && (last.bottom() - first.bottom() - offset).abs() < 0.01,
                    "{case:?}: each hit rect must follow exactly one entry transform");
            }
        };

        let root_rect = Rect::from_min_size(pos2(420.0, 125.0), vec2(450.0, 56.0));
        prime_visible_settings_rows(&ctx, &mut textures, &mut bp, viewport, modal_screen, root, &[(root, root_rect)]);
        frame(&mut textures, &mut bp, Some(egui::Key::Enter), true, true);
        let entry = selected_rect(&frame(&mut textures, &mut bp, None, false, true), from, 0.35, 0.0); // actual entrance
        let settled = selected_rect(&frame(&mut textures, &mut bp, None, false, true), from, 1.0, 1.0);
        check_entry_motion(&entry, &settled);
        let moving = selected_rect(&frame(&mut textures, &mut bp, Some(direction), false, true), to, 1.0, 0.0); // new focus settles inward
        let steady = selected_rect(&frame(&mut textures, &mut bp, None, false, true), to, 1.0, 1.0);
        assert_eq!(moving, steady, "{case:?}: focus settle must not move hit rects");
        let dismissed = frame(&mut textures, &mut bp, Some(egui::Key::Escape), false, false);
        assert!(dismissed.0.shapes.iter().all(|s| !matches!(&s.shape, egui::Shape::Rect(rs)
            if rs.rect == modal_screen && rs.fill == scrim)));
        assert!(!settings_dropdown_visible(&bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(root));
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);
        assert_eq!(bp.settings.osk_prefs.theme, OskThemePreset::SteamDeckDefault);
        assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::SteamGameMode);

        let root_rect = Rect::from_min_size(pos2(420.0, 125.0), vec2(450.0, 56.0));
        prime_visible_settings_rows(&ctx, &mut textures, &mut bp, viewport, modal_screen, root, &[(root, root_rect)]);
        frame(&mut textures, &mut bp, Some(egui::Key::Enter), true, true);
        let entry = selected_rect(&frame(&mut textures, &mut bp, None, false, true), from, 0.35, 0.0);
        let settled = selected_rect(&frame(&mut textures, &mut bp, None, false, true), from, 1.0, 1.0);
        check_entry_motion(&entry, &settled);
        let moving = selected_rect(&frame(&mut textures, &mut bp, Some(direction), false, true), to, 1.0, 0.0);
        assert_eq!(moving, settled, "{case:?}: focus movement leaves settled hit geometry unchanged");
        frame(&mut textures, &mut bp, Some(egui::Key::Enter), false, true);
        assert!(!settings_dropdown_visible(&bp));
        assert_eq!(bp.focus.current, Some(root));
        let osk_writes = osk_writes.into_inner();
        match case {
            Case::Position => {
                assert_eq!(osk_writes.len(), 1);
                assert_eq!(osk_writes[0].position, OskPositionMode::DockTop);
            }
            Case::Theme => {
                assert_eq!(osk_writes.len(), 1);
                assert_eq!(osk_writes[0].theme, OskThemePreset::NightShift);
            }
        }
    }
}

#[test]
fn w183_settings_use_real_product_review_and_readonly_cloud_status() {
    assert!(matches!(library_product_row(), Row::Button { key, danger: false, .. } if key == "library-activate"));
    let mut bridge_rows = vec![library_product_row()];
    ensure_library_product_row(&mut bridge_rows);
    assert_eq!(bridge_rows.len(), 1);
    let mut base_rows = Vec::new();
    ensure_library_product_row(&mut base_rows);
    ensure_library_product_row(&mut base_rows);
    assert_eq!(base_rows.len(), 1);
    assert!(matches!(controller_cloud_row(), Row::Info { .. }));
    for pane in [HubPane::Overview, HubPane::Quick, HubPane::Help, HubPane::Layout] {
        let rows = hub_rows(HubProfile::SteamOs, pane, Default::default(), &Default::default());
        let count = rows.iter().filter(|row| matches!(row, Row::Info {label, value}
            if label == t!("Controller layout cloud sync")
                && value == t!("Local layouts only; upload and restore are not supported."))).count();
        assert_eq!(count, usize::from(pane == HubPane::Layout));
    }
    assert!(matches!(hidden_manager_row(7, true), Row::Button { key, .. } if key == "manage-hidden-games"));
    assert!(matches!(hidden_manager_row(0, true), Row::Info { .. }));
    assert!(matches!(hidden_manager_row(7, false), Row::Info { .. }));
}

fn theme_id(key: &str) -> Id { Id::unique(("bp-set-row", APPEARANCE, key)) }

/// No SteamApp, manager, account, settings store, or effect is created.
/// Use the real host builders, Row act, egui focus and typed navigation.
fn themed_rows(bp: &BigPicture, steam_skin: bool) -> Vec<Row> {
    let themes = vec![(None, t!("Default").to_owned())];
    let mut source = appearance_identity_and_theme_rows(
        if steam_skin { ActiveSkin::SteamGameMode } else { ActiveSkin::AuroraDefault },
        &themes,
        None,
    );
    source.push(appearance_reload_theme_row());
    settings_rows_for_skin(bp, source, steam_skin)
}

fn input_theme_frame(
    ctx: &egui::Context, textures: &mut FrameTextures,
    bp: &mut BigPicture,
    dir: Option<Dir>,
    confirm: bool,
    pointer_events: Vec<egui::Event>,
) -> Vec<String> {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 180.0));
    let area = Rect::from_min_max(pos2(320.0, 25.0), pos2(697.0, 139.0));
    let mut ids = Vec::new();
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events: pointer_events, ..Default::default() }, |ui| {
        bp.focus.begin(ui, dir, confirm);
        steam_theme_nav::apply_transition_focus(bp);
        let scroll = bp.scroller("rows").pos;
        let mut picked = None;
        for (index, row) in themed_rows(bp, true).into_iter().enumerate() {
            let (key, label, act) = match row {
                Row::Button { key, label, act, .. } => (key, label, Some(act)),
                Row::Choice { key, label, .. } => (key, label, None),
                _ => panic!("unexpected row in the real no-installed-theme list"),
            };
            let rect = Rect::from_min_size(pos2(area.left(), area.top() + index as f32 * 74.0 - scroll), vec2(area.width(), 64.0));
            let id = theme_id(&key);
            let painter = ui.painter().with_clip_rect(area);
            let hit = steam_settings_row_item(&mut bp.focus, ui, &painter, id, rect, area, 1.0, false);
            ui.painter().with_clip_rect(area).text(rect.center(), Align2::CENTER_CENTER, &label, w::font(15.0), Color32::WHITE);
            if hit.focused {
                bp.settings.last_row_index = Some(index);
                bp.settings.last_focus = Some(id);
            }
            if hit.activated {
                match act {
                    Some(Act::Themes(intent)) => picked = Some(intent),
                    _ => panic!("a settings-writing row was activated in a navigation-only fixture"),
                }
            }
            ids.push(key);
        }
        if let Some(intent) = picked {
            intent.apply(bp);
            ui.ctx().request_repaint();
        }
        bp.focus.end(&[], theme_id(THEME_NAV_ENTRY));
    });
    textures.finish(&mut out);
    ids
}

#[test]
fn flat_settings_row_a_and_pointer_dispatch_the_original_action_once() {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 280.0));
    let row = Rect::from_min_size(pos2(320.0, 64.0), vec2(368.0, 64.0));
    let id = theme_id(THEME_NAV_ENTRY);
    for (a, click, disabled) in [(true, false, false), (false, true, false), (true, true, false), (true, true, true)] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Settings, 1.0);
        bp.settings.section = APPEARANCE;
        bp.focus.current = Some(id);
        let mut frame = |bp: &mut BigPicture, confirm, events| {
            let mut applied = 0;
            let mut toasts = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, confirm);
                    if let Some(act) = themed_rows(bp, true).into_iter().find_map(|r| match r {
                        Row::Button { key, act, .. } if key == THEME_NAV_ENTRY => Some(act),
                        _ => None,
                    }) {
                        let painter = ui.painter().with_clip_rect(screen);
                        let hit = steam_settings_row_item(&mut bp.focus, ui, &painter, id, row, screen, 1.0, false);
                        let mut picked = None;
                        route_settings_action(
                            &mut picked, &mut toasts, hit.activated,
                            disabled.then_some("Unavailable in this state"), act,
                        );
                        if let Some(act) = picked {
                            let Act::Themes(intent) = act else {
                                panic!("the pre-existing Themes action must be preserved");
                            };
                            assert_eq!(intent, steam_theme_nav::ThemeIntent::Enter);
                            applied += 1;
                            intent.apply(bp);
                        }
                    }
                    bp.focus.end(&[], id);
                },
            );
            textures.finish(&mut out);
            (applied, toasts)
        };

        let pointer = |pressed| vec![
            egui::Event::PointerMoved(row.center()),
            egui::Event::PointerButton {
                pos: row.center(),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        assert_eq!(frame(&mut bp, false, vec![]).0, 0);
        if click {
            assert_eq!(frame(&mut bp, false, pointer(true)).0, 0);
        }
        let (count, toasts) = frame(&mut bp, a, if click { pointer(false) } else { vec![] });
        assert_eq!(count, if disabled { 0 } else { 1 }, "A={a} click={click} disabled={disabled}");
        assert_eq!(bp.settings.steam_theme_nav.is_open(), !disabled);
        if disabled {
            assert!(matches!(toasts.as_slice(), [Action::Toast(text)] if text == "Unavailable in this state"));
        } else {
            assert!(toasts.is_empty());
        }
        let (count, toasts) = frame(&mut bp, false, vec![]);
        assert_eq!(count, 0, "a passive frame must not replay the action");
        assert!(toasts.is_empty());
    }
}

#[test]
fn m5_themes_real_rows_keyboard_pad_return_restore_semantic_focus_and_scroll() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = BigPicture::default();
    assert_eq!(bp.skin.active_skin(), ActiveSkin::SteamGameMode);
    bp.settings.open_at(APPEARANCE);
    // The surrounding launcher is not required to exercise this existing
    // Settings page. Start there without going through real PIN/account setup.
    bp.stack.push(Page::Settings);
    bp.focus.current = Some(theme_id(THEME_NAV_ENTRY));
    let root_rows = input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![]);
    assert_eq!(root_rows, [THEME_NAV_ENTRY]);
    assert!(
        !root_rows.iter().any(|key| key == INTERFACE_SKIN),
        "Settings -> Customization must not render appearance-interface-skin"
    );
    bp.scroller("rows").target = 22.0;
    bp.scroller("rows").pos = 22.0;
    assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
    input_theme_frame(&ctx, &mut textures, &mut bp, None, true, vec![]);
    assert!(bp.settings.steam_theme_nav.is_open());
    assert_eq!(bp.scroller("rows").pos, 0.0);
    let child = input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![]);
    assert_eq!(child, [THEME_NAV_CRUMB, THEME_DEFAULT, THEME_REFRESH]);
    assert_eq!(bp.focus.current, Some(theme_id(THEME_DEFAULT)));

    bp.back(1.0);
    assert!(matches!(bp.page(), Page::Settings));
    assert!(!bp.settings.steam_theme_nav.is_open());
    assert_eq!(input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![]), [THEME_NAV_ENTRY]);
    assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
    assert_eq!(bp.settings.last_row_index, Some(0));
    assert_eq!(bp.scroller("rows").pos, 22.0);
    assert_eq!(bp.scroller("rows").target, 22.0);
    assert_eq!(bp.settings.rows_paused, Some(theme_id(THEME_NAV_ENTRY)));
    bp.back(2.0);
    assert!(!matches!(bp.page(), Page::Settings));
}

#[test]
fn m5_themes_real_breadcrumb_click_does_not_activate_a_setting() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = BigPicture::default();
    bp.skin.set_skin(ActiveSkin::SteamGameMode);
    bp.settings.open_at(APPEARANCE);
    bp.stack.push(Page::Settings);
    bp.focus.current = Some(theme_id(THEME_NAV_ENTRY));
    input_theme_frame(&ctx, &mut textures, &mut bp, None, true, vec![]);
    input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![]);
    let point = pos2(417.0, 49.0);
    for down in [true, false] {
        input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![
            egui::Event::PointerMoved(point),
            egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary,
                pressed: down, modifiers: egui::Modifiers::NONE,
            },
        ]);
        assert_eq!(bp.settings.steam_theme_nav.is_open(), down);
    }
    assert_eq!(input_theme_frame(&ctx, &mut textures, &mut bp, None, false, vec![]), [THEME_NAV_ENTRY]);
    assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
}

#[test]
fn m5_themes_legacy_order_and_original_row_actions_remain() {
    let mut bp = BigPicture::default();
    bp.settings.open_at(APPEARANCE);
    let rows = themed_rows(&bp, false);
    assert!(rows.iter().all(|row| !matches!(row, Row::Choice { key, .. } if key == INTERFACE_SKIN)));
    assert!(matches!(&rows[0], Row::Button { key, act: Act::Effect(_), .. } if key == THEME_DEFAULT));
    assert!(matches!(&rows[1], Row::Button { key, act: Act::Effect(_), .. } if key == THEME_REFRESH));
    assert!(steam_theme_nav::rail_entries().any(|entry| entry.section() == Some(APPEARANCE)));
    assert_eq!(sections()[GENERAL].1, t!("General")); // unchanged non-Steam section table
    assert!(!consume_themes_back(&mut bp));
}

#[test]
fn m5_controller_shared_inspection_uses_only_the_previous_visit_cadence() {
    let mut settings = SettingsState::default();
    let ctx = egui::Context::default();
    let start = Instant::now();
    let (snapshot, settled) = settings.observe_controllers_with(0, &ctx, start, client::DetectionSnapshot::default);
    assert!(snapshot.backend.is_empty() && !settled);
    let (_, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_millis(159),
        || panic!("overview must not create a second reader or poll before the 160 ms follow-up"));
    assert!(!settled);
    let (snapshot, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_millis(160),
        || client::DetectionSnapshot { backend: "SDL3", ..Default::default() });
    assert!(settled);
    assert_eq!(snapshot.backend, "SDL3");
    assert!(snapshot.controllers.is_empty());
    let (_, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_secs(1),
        || panic!("cached visit should not reread an already attested snapshot"));
    assert!(settled);
    let (_, settled) = settings.observe_controllers_with(2, &ctx, start + Duration::from_secs(1),
        || client::DetectionSnapshot { backend: "SDL3", ..Default::default() });
    assert!(!settled, "connection-count changes invalidate confidence, not invent two devices");
    let (snapshot, settled) = settings.observe_controllers_with(2, &ctx, start + Duration::from_secs(4),
        || client::DetectionSnapshot { backend: "Linux evdev/js", ..Default::default() });
    assert_eq!(snapshot.backend, "Linux evdev/js");
    assert!(settled && snapshot.controllers.is_empty());
}

#[test]
fn focused_setting_tracks_reflow_without_undoing_manual_scroll() {
    let mut paused = None;
    let row = |id, top| Some((nav_id(id), top, top + 64.0));
    assert_eq!(follow_row(&mut paused, row(5, 350.0), false, false), Some((350.0, 414.0)));
    assert_eq!(follow_row(&mut paused, row(5, 430.0), false, false), Some((430.0, 494.0)));
    assert_eq!(follow_row(&mut paused, row(5, 430.0), true, false), None);
    assert_eq!(follow_row(&mut paused, row(5, 430.0), false, false), None);
    assert!(follow_row(&mut paused, row(5, 430.0), false, true).is_some());
    assert_eq!(follow_row(&mut paused, row(5, 430.0), true, false), None);
    assert!(follow_row(&mut paused, row(6, 500.0), false, false).is_some());
}

#[test]
fn choice_stepping_clamps_left_and_wraps_on_confirm() {
    assert_eq!(step_index(4, 0, -1, false), 0);
    assert_eq!(step_index(4, 2, -1, false), 1);
    assert_eq!(step_index(4, 2, 1, false), 3);
    assert_eq!(step_index(4, 3, 1, false), 3);
    assert_eq!(step_index(4, 3, 2, true), 0);
    assert_eq!(step_index(0, 0, 1, true), 0);
}

#[test]
fn w198_gap7_launcher_home_focus_order_and_toggle_values_survive_fallback_geometry() {
    let mut rows = vec![
        toggle("home-store-recs", "Store", "Original note", true, act(|_, _, _| {})),
        local_home_news_row(false, act(|_, _, _| {}), true),
        Row::Info { label: "Hidden".into(), value: "Unavailable".into() },
    ];
    w198_home_controls(&mut rows, false, true);
    assert_eq!(rows.len(), 5);
    assert!(matches!(&rows[0], Row::Toggle { key, on:false, .. } if key == "gap7-home-art"));
    assert!(matches!(&rows[1], Row::Toggle { key, on:true, .. } if key == "home-store-recs"));
    assert!(matches!(&rows[2], Row::Toggle { key, on:true, .. } if key == "gap7-news-updates"));
    assert!(matches!(&rows[3], Row::Info { .. }));
    assert!(matches!(&rows[4], Row::Toggle { key, on:false, .. } if key == "lib-whats-new"));
}

#[test]
fn w49_startup_movie_preferences_are_local_and_backward_compatible() {
    use crate::app::Prefs;
    let mut local: Prefs = serde_json::from_str("{}").unwrap();
    let movie = |p: &Prefs| (
        p.bp_startup_movie_owner, p.bp_startup_movie_id,
        p.bp_startup_movie_shuffle, p.bp_startup_movie_resume,
    );
    assert_eq!(movie(&local), (0, 0, false, false));
    local.bp_startup_movie_owner = u64::MAX - 3;
    local.bp_startup_movie_id = u64::MAX - 4;
    local.bp_startup_movie_shuffle = true;
    local.bp_startup_movie_resume = false;
    let restored: Prefs = serde_json::from_str(&serde_json::to_string(&local).unwrap()).unwrap();
    assert_eq!(movie(&restored), (u64::MAX - 3, u64::MAX - 4, true, false));
    assert_eq!(restored.friends_sort_status, local.friends_sort_status);
    assert_eq!(restored.qam_friends_compact, local.qam_friends_compact);
}

#[test]
fn w49_friends_preferences_keep_legacy_defaults_and_roundtrip_independently() {
    use crate::app::Prefs;
    let legacy: Prefs = serde_json::from_str("{}").unwrap();
    let values = |p: &Prefs| [
        p.friends_compact, p.friends_sort_status, p.friends_group_by_game,
        p.friends_nickname_parens, p.qam_friends_compact,
    ];
    assert_eq!(values(&legacy), [false, true, false, false, false]);
    assert!(!legacy.friends_ignore_away_sort);
    let mut changed = legacy;
    changed.friends_compact = true;
    changed.friends_sort_status = false;
    changed.friends_ignore_away_sort = true;
    changed.friends_group_by_game = true;
    changed.friends_nickname_parens = true;
    let restored: Prefs = serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
    assert_eq!(values(&restored), [true, false, true, true, false]);
    assert!(restored.friends_ignore_away_sort);
    let independent: Prefs = serde_json::from_str(r#"{"friends_ignore_away_sort":true}"#).unwrap();
    assert!(independent.friends_sort_status && independent.friends_ignore_away_sort);
    assert!(!independent.friends_group_by_game);
}

#[test]
fn w49_friends_settings_rows_project_distinct_controls_and_a_synthetic_name() {
    use crate::app::Prefs;
    let initial = Prefs::default();
    let mut changed = Prefs::default();
    changed.friends_nickname_parens = true;
    changed.friends_ignore_away_sort = true;
    changed.qam_friends_compact = true;
    let first = account::friends_preference_rows(&initial);
    let second = account::friends_preference_rows(&changed);
    let shape = |rows: &[Row]| rows.iter().map(|row| match row {
        Row::Toggle { key, on, enabled: true, .. } => (key.clone(), *on),
        _ => panic!("the six preferences must remain independently interactive"),
    }).collect::<Vec<_>>();
    assert_eq!(shape(&first), [
        ("friends-nickname-parens".to_owned(), false), ("friends-group-by-game".to_owned(), false),
        ("friends-sort-status".to_owned(), true), ("friends-ignore-away-sort".to_owned(), false),
        ("friends-compact".to_owned(), false), ("friends-qam-compact".to_owned(), false),
    ]);
    assert_eq!(shape(&second)[2..], [
        ("friends-sort-status".to_owned(), true), ("friends-ignore-away-sort".to_owned(), true),
        ("friends-compact".to_owned(), false), ("friends-qam-compact".to_owned(), true),
    ]);
    assert!(matches!((&first[0], &second[0]),
        (Row::Toggle { note: a, .. }, Row::Toggle { note: b, .. }) if !a.is_empty() && a != b));
}

#[test]
fn w52_favorite_compact_pref_is_owner_bound_and_other_compact_modes_unchanged() {
    use crate::app::Prefs;
    let mut prefs:Prefs=serde_json::from_str(r#"{"friends_compact":true,"qam_friends_compact":true}"#).unwrap();
    prefs.favorite_friends_by_account.insert(7,vec![100,101]);
    prefs.favorite_friends_by_account.insert(8,vec![102]);
    prefs.favorite_friends=vec![103];
    let buckets=prefs.favorite_friends_by_account.clone();
    let legacy=prefs.favorite_friends.clone();
    assert!(!prefs.favorite_friends_compact(Some(7)));
    assert!(!prefs.favorite_friends_compact(Some(8)));
    assert!(!prefs.favorite_friends_compact(None));
    assert!(!prefs.set_favorite_friends_compact(0,false,true));
    assert!(prefs.set_favorite_friends_compact(7,false,true));
    assert!(!prefs.set_favorite_friends_compact(7,false,true),"stale CAS");
    assert!(!prefs.favorite_friends_compact(Some(8)));
    assert!(prefs.friends_compact&&prefs.qam_friends_compact);
    // The actual native settings row carries an opaque current-scope ID.
    let row=|owner,launch,login,visit|account::favorite_compact_preference_row(&prefs,Some((owner,launch,login,visit)));
    let key=|r:Row|match r{Row::Toggle{key,on,enabled,..}=>(key,on,enabled),_=>panic!("actual favorite toggle")};
    let a=key(row(7,1,2,3));
    assert!(a.0.starts_with("friends-favorites-compact-")&&a.1&&a.2);
    let b=key(row(8,1,2,3));
    assert_ne!(a.0,b.0);
    assert!(!b.1&&b.2);
    for (launch,login,visit) in [(2,2,3),(1,3,3),(1,2,4)] {
        assert_ne!(a.0,key(row(7,launch,login,visit)).0);
    }
    let unknown=key(account::favorite_compact_preference_row(&prefs,None));
    assert!(!unknown.1&&!unknown.2);
    let unbound=key(row(7,1,0,3));
    assert!(!unbound.1&&!unbound.2);
    let mut restored:Prefs=serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
    assert!(restored.favorite_friends_compact(Some(7)));
    assert!(!restored.favorite_friends_compact(Some(8)));
    assert!(restored.friends_compact&&restored.qam_friends_compact);
    assert_eq!(restored.favorite_friends_by_account,buckets);
    assert_eq!(restored.favorite_friends,legacy);
    assert!(restored.set_favorite_friends_compact(7,true,false));
    assert!(!restored.favorite_friends_compact(Some(7)));
    assert_eq!(restored.favorite_friends_by_account,buckets);
    assert_eq!(restored.favorite_friends,legacy);
}

#[test]
fn w52_friend_category_two_independent_choices_keep_owner_scope() {
    let mut prefs=crate::app::Prefs::default();
    let off=crate::app::FriendCategoryPrefs::default();
    assert_eq!(prefs.friend_category_prefs(None),off);
    assert_eq!(prefs.friend_category_prefs(Some(7)),off);
    assert!(!prefs.set_friend_category_pref(0,true,false,true));
    assert!(prefs.set_friend_category_pref(7,true,false,true));
    assert!(prefs.set_friend_category_pref(7,false,false,true));
    assert!(!prefs.set_friend_category_pref(7,true,false,true));
    assert_eq!(prefs.friend_category_prefs(Some(8)),off);
    assert_eq!(prefs.friend_category_prefs(Some(7)),crate::app::FriendCategoryPrefs {
        hide_offline_in_categories:true,hide_categorized_in_main:true
    });
    assert!(prefs.set_friend_category_pref(7,true,true,false));
    let saved=serde_json::to_string(&prefs).unwrap();
    let restored:crate::app::Prefs=serde_json::from_str(&saved).unwrap();
    assert_eq!(restored.friend_category_prefs(Some(7)),crate::app::FriendCategoryPrefs {
        hide_offline_in_categories:false,hide_categorized_in_main:true
    });
    let first=account::friend_category_preference_rows(&restored,Some((7,11,2)));
    let other=account::friend_category_preference_rows(&restored,Some((8,11,2)));
    let missing=account::friend_category_preference_rows(&restored,None);
    let shape=|rows:&[Row]| rows.iter().map(|row|match row {
        Row::Toggle{key,on,enabled,..}=>(key.clone(),*on,*enabled),
        _=>panic!("category choices must be actual toggle rows"),
    }).collect::<Vec<_>>();
    let a=shape(&first);let b=shape(&other);let c=shape(&missing);
    assert_eq!(a.iter().map(|r|(r.1,r.2)).collect::<Vec<_>>(),[(false,true),(true,true)]);
    assert_eq!(b.iter().map(|r|(r.1,r.2)).collect::<Vec<_>>(),[(false,true),(false,true)]);
    assert_eq!(c.iter().map(|r|(r.1,r.2)).collect::<Vec<_>>(),[(false,false),(false,false)]);
    assert_ne!(a[0].0,b[0].0);
    assert_ne!(a[0].0,a[1].0);
}

#[test]
fn w52_friends_chat_master_readback_preserves_independent_categories_mute_and_preview() {
    use crate::app::{Prefs, PopupPolicy};
    use crate::bigpicture::system::notif_rules::{CategoryNotifRule, NotificationCategory as Category, NotificationPolicy};
    use crate::builtin::settings::AppFlags;

    let prefs = Prefs::default();
    let mut rules = NotificationPolicy::default();
    let direct = CategoryNotifRule { show_toast: false, play_sound: true, show_in_game: true };
    let room = CategoryNotifRule { show_toast: true, play_sound: false, show_in_game: true };
    rules.rules.insert(Category::ChatMessage, direct);
    rules.rules.insert(Category::ChatRoomMessage, room);

    for master in [false, true] {
        for hide in [false, true] {
            for quiet in [false, true] {
                let flags = AppFlags { toast_messages: master, toast_notifications: true,
                    hide_chat_previews: hide, do_not_disturb: quiet, ..Default::default() };
                let rows = account::friends_chat_rows(&prefs, flags);
                let controls: Vec<_> = rows.iter().filter_map(|r| match r {
                    Row::Toggle { key, label, note, on, enabled, .. } if key == "notif-chat" || key == "notif-hide-chat" =>
                        Some((key.as_str(), label.as_str(), note.as_str(), *on, *enabled)),
                    _ => None,
                }).collect();
                assert_eq!(controls.len(), 2);
                assert_eq!(controls[0], ("notif-chat", t!("New chat messages"),
                    t!("Allow friend and group chat pop-ups and sounds. Category and mute settings still apply; preview privacy is separate."),
                    master, true));
                assert_eq!(controls[1].0, "notif-hide-chat");
                assert_eq!((controls[1].3, controls[1].4), (hide, true));
                let presentation = PopupPolicy::from_flags_and_rules(quiet, master, true, hide, false, &rules);
                assert_eq!(presentation.room_notification_channels(), (master && !quiet, false));
                assert_eq!(presentation.hide_chat_previews, hide);
                assert_eq!(rules.rule_for(Category::ChatMessage), direct);
                assert_eq!(rules.rule_for(Category::ChatRoomMessage), room);
            }
        }
    }

    // The independent category still admits sound when its pop-up is off;
    // global mute/unknown policy does not falsify the local master readback.
    rules.rules.insert(Category::ChatRoomMessage,
        CategoryNotifRule { show_toast: false, play_sound: true, show_in_game: true });
    assert_eq!(PopupPolicy::from_flags_and_rules(false, true, true, false, false, &rules)
        .room_notification_channels(), (false, true));
    rules.play_popup_sounds = false;
    assert_eq!(PopupPolicy::from_flags_and_rules(false, true, true, false, false, &rules)
        .room_notification_channels(), (false, false));
    let unknown = NotificationPolicy::protected_default();
    let actual = PopupPolicy::from_flags_and_rules(false, true, true, false, false, &unknown);
    assert_eq!(actual.room_notification_channels(), (false, false));
    assert!(actual.hide_chat_previews);
    let shown = account::friends_chat_rows(&prefs, AppFlags { toast_messages: true, ..Default::default() });
    assert!(shown.iter().any(|r| matches!(r, Row::Toggle { key, on: true, enabled: true, .. } if key == "notif-chat")));
}

#[test]
fn w52_chat_filter_manage_inserts_before_font_without_changing_existing_chat_rows() {
    let prefs=crate::app::Prefs::default();
    let flags=AppFlags{toast_messages:true,hide_chat_previews:true,..Default::default()};
    let keys=|rows:&[Row]|rows.iter().filter_map(|row|match row{
        Row::Toggle{key,..}|Row::Button{key,..}=>Some(key.clone()),
        Row::Radio{key,..}=>Some((*key).to_owned()),
        _=>None,
    }).collect::<Vec<_>>();
    let mut rows=account::friends_chat_rows(&prefs,flags);
    let original=keys(&rows);
    account::insert_chat_filter_before_font(&mut rows,action_row(
        account::chat_filter::MANAGE,icons::GEAR,&account::chat_filter::title(),
        act(|_,_,_|{})));
    let actual=keys(&rows);
    let at=actual.iter().position(|key|key==account::chat_filter::MANAGE).unwrap();
    assert_eq!(actual[at+1],"friends-chat-font-size");
    assert_eq!(actual.into_iter().filter(|key|key!=account::chat_filter::MANAGE).collect::<Vec<_>>(),original);
    assert!(rows.iter().any(|r|matches!(r,Row::Toggle{key,on:true,..}if key=="notif-chat")));
}

#[test]
fn w52_friends_chat_master_long_note_uses_native_wrapping_and_separate_switch_at_scale() {
    use crate::app::Prefs;
    use crate::bigpicture::{steam_skin_settings, steam_ui::settings_paint};
    let rows = account::friends_chat_rows(&Prefs::default(), crate::builtin::settings::AppFlags::default());
    let (label, note) = rows.iter().find_map(|r| match r {
        Row::Toggle { key, label, note, .. } if key == "notif-chat" => Some((label.as_str(), note.as_str())),
        _ => None,
    }).unwrap();
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for scale in [1.25, 1.5] {
            for pct in [125, 150] {
                let width = 310.0 * scale;
                let text = settings_paint::text_scale_factor(pct);
                let base = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 44.0));
                let room = steam_skin_settings::settings_toggle_geometry(base, scale, true).label.width();
                for long in [note.to_owned(), format!("{note} {note}")] {
                    let label_g = layout_wrapped(ui.painter(), label,
                        settings_paint::with_text_scale(w::font(16.0 * scale), text),
                        Color32::WHITE, room, usize::MAX);
                    let note_g = layout_wrapped(ui.painter(), &long,
                        settings_paint::with_text_scale(w::font(12.0 * scale), text),
                        Color32::GRAY, room, usize::MAX);
                    assert!(!label_g.elided && !note_g.elided);
                    assert_eq!(note_g.job.text, long);
                    assert!(note_g.rows.len() > 1);
                    // The production calibrated field reserves 64 units and
                    // expands for each measured line, leaving the same track.
                    let h = (64.0 * scale).max(label_g.size().y + note_g.size().y + 21.0 * scale);
                    let row = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, h));
                    let geometry = steam_skin_settings::settings_toggle_geometry(row, scale, true);
                    assert!(geometry.label.right() < geometry.track.left());
                    assert!(row.contains_rect(geometry.track));
                    assert!(geometry.label.height() >= label_g.size().y + note_g.size().y);
                    steam_skin_settings::paint_settings_toggle_text(ui.painter(), geometry.label,
                        label_g, Some(note_g), (Color32::WHITE, Color32::GRAY), scale);
                }
            }
        }
    });
    textures.finish(&mut out);
}

#[test]
fn w20_local_home_and_chat_rows_reuse_real_keys_without_access_settings() {
    let no_op = || act(|_, _, _| {});
    let [popup, preview] = local_chat_notification_rows(false, true, no_op(), no_op());
    assert!(matches!(popup, Row::Toggle{key,on:false,enabled:true,..} if key=="notif-chat"));
    assert!(matches!(preview, Row::Toggle{key,on:true,enabled:true,..} if key=="notif-hide-chat"));
    let home = local_home_news_row(false, no_op(), true);
    let library = local_home_news_row(true, no_op(), false);
    assert!(matches!(home, Row::Toggle{key,on:false,enabled:true,..} if key=="lib-whats-new"));
    assert!(matches!(library, Row::Toggle{key,on:true,enabled:true,..} if key=="lib-whats-new"));
    for section in [FRIENDS_CHAT, SETTINGS_HOME, INTERFACE, CLOUD_READOUT, FAMILY_READOUT] {
        assert!(is_new_local_steam_category(section));
        assert!(section > ACCESSIBILITY);
    }
    for section in [GENERAL, LIBRARY, NOTIFICATIONS, ACCOUNT, SECURITY] {
        assert!(!is_new_local_steam_category(section));
    }
}

#[test]
fn w21_settings_launcher_action_field_matches_the_reference_card_and_button() {
    let s = 430.0 / 240.0;
    let layout = steam_settings_layout(Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0)), s);
    let control = steam_settings_control_scale(s, true);
    // Measure the matching official control, not the unrelated second controller.
    let h = settings_action_card_height(32.0, control);
    let card = Rect::from_min_size(pos2(layout.content_x, 262.0), vec2(layout.content_w, h));
    let field = settings_action_field(card, control).unwrap();
    assert!((h - 122.0).abs() < 0.6);
    assert!((field.button.width() - 304.0).abs() < 0.5);
    assert!((field.button.height() - 76.0).abs() < 0.3);
    assert!((field.button.left() - 1540.0).abs() < 1.0);
    assert!((field.button.top() - 285.0).abs() < 0.5);
    assert!(field.title.right() < field.button.left());
    assert!(settings_action_card_height(103.0, control) > h);
}

#[test]
fn w21_settings_launcher_wide_slider_tracks_keep_visible_and_click_endpoints_in_sync() {
    let s = 430.0 / 240.0;
    let layout = steam_settings_layout(Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0)), s);
    let control = steam_settings_control_scale(s, true);
    for (kind, steps, h, left, cy) in [
        (WideSliderKind::Brightness, 96, 140.0, 593.0, 289.0),
        (WideSliderKind::TextScale, 6, 176.0, 533.0, 296.5),
    ] {
        let height = settings_wide_slider_height(kind, control);
        assert!((height - h).abs() < 1.4);
        let card = Rect::from_min_size(pos2(layout.content_x, layout.rows_top), vec2(layout.content_w, height));
        let (bounds, _) = settings_wide_slider_track(card, kind, control);
        let line = primitives::compute_sp_slider_geometry(bounds, 0.40, control).track;
        assert!((line.left() - left).abs() < 0.9);
        assert!((line.right() - 1844.0).abs() < 0.9);
        assert!((line.center().y - cy).abs() < 0.4);
        assert_eq!(settings_wide_slider_index(line.left(), 0.40, line, steps), Some(0));
        assert_eq!(settings_wide_slider_index(line.right(), 0.40, line, steps), Some(steps - 1));
        assert_eq!(settings_wide_slider_index(line.left() + line.width() * 0.40, 0.40, line, steps), None);
    }
}

#[test]
fn w21_settings_launcher_switch_top_alignment_matches_o82_and_wrap_never_hits_it() {
    let s = 430.0 / 240.0;
    let control = steam_settings_control_scale(s, true);
    let card = Rect::from_min_size(pos2(510.0, 382.0), vec2(1357.0, 121.0));
    let short = steam_skin_settings::settings_toggle_geometry(card, control, true);
    let tall = steam_skin_settings::settings_toggle_geometry(card.expand2(vec2(0.0, 24.0)).translate(vec2(0.0, 24.0)), control, true);
    let no_note = steam_skin_settings::settings_toggle_geometry(card, control, false);
    assert!((short.track.size() - vec2(72.0, 42.0)).length() < 0.4);
    assert!((short.track.left() - 1765.0).abs() < 0.6);
    assert!((short.track.top() - 405.0).abs() < 0.3);
    assert_eq!(short.track, tall.track);
    assert_eq!(no_note.track.center().y, card.center().y);
    assert!(short.label.right() < short.track.left());
}

#[test]
fn w21_settings_overlay_scale_and_narrow_action_fallback_remain_safe() {
    let s = 430.0 / 240.0;
    assert_eq!(steam_settings_control_scale(s, false), s);
    assert!(steam_settings_control_scale(f32::NAN, true).is_finite());
    assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
    assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
    assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
    let control = steam_settings_control_scale(s, true);
    let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(230.0 * control, 63.0 * control));
    assert!(settings_action_field(narrow, control).is_none());
    let (track, has_icon) = settings_wide_slider_track(narrow, WideSliderKind::Brightness, control);
    assert!(narrow.contains_rect(track));
    assert!(has_icon);
}

#[test]
fn w23_system_update_projection_preserves_existing_values_and_keeps_legacy_order() {
    let row = |label: &str, value: &str| Row::Info { label: label.into(), value: value.into() };
    let make = |steam| system_update_summary_rows(
        vec![row("Battery","live"), row("Wi-Fi","live"), row("Version","build"),
             row("Source","workflow"), row("Mode","manual")],
        4, row("Updates","Manual updates only"),
        [row("GitHub Actions","repo"), row("Linux ARM64","branch"), row("Archive","archive"),
         row("Pending","none staged"), row("System and driver updates","OS-managed")],
        steam, false,
    );
    let new = make(true);
    let old = make(false);
    let labels = |rows: &[Row]| rows.iter().map(|row| match row {
        Row::Info { label, .. } => label.clone(),
        Row::SystemGroupHeading { group } => format!("# {}", group.title()),
        _ => panic!("no new actionable update route"),
    }).collect::<Vec<_>>();
    let restored = labels(&old);
    assert_eq!(restored,
        ["Battery","Wi-Fi","Version","Source","Updates","Mode","GitHub Actions",
         "Linux ARM64","Archive","Pending","System and driver updates"]);
    let grouped = labels(&new);
    assert!(grouped[0].starts_with("# "));
    assert_eq!(&grouped[1..3], &["Updates", "System and driver updates"]);
    assert!(grouped[3].starts_with("# "));
    let facts = |rows: Vec<Row>| {
        let mut facts = rows.into_iter().filter_map(|row| match row {
            Row::Info { label, value } => Some((label,value)),
            Row::SystemGroupHeading { .. } => None,
            _ => panic!("projection must stay read-only"),
        }).collect::<Vec<_>>();
        facts.sort_unstable();
        facts
    };
    assert_eq!(facts(new), facts(old));
}

#[test]
fn w23_system_update_heading_anchors_to_reference_without_changing_the_parent_card() {
    let layout = steam_system_group_rect(pos2(510.0, 326.8), 1357.0, 1.9);
    assert_eq!(layout.left(), 510.0);
    assert!((layout.center().y - 395.0).abs() < 0.4);
    // CSS group line box is 36px, not a 24px line plus trailing row gap.
    // The historic next-field anchor is unchanged at the same reference scale.
    assert!((layout.height() - 36.0 * 1.9).abs() < 0.1);
    assert!((layout.bottom() - 429.0).abs() < 0.6);
}

#[test]
fn w23_system_status_is_readable_in_two_fields_or_stacked_when_narrow() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let scale = 1.9;
    for (width, label, value, is_stack) in [
        (1357.0, "Updates", "Manual updates only", false),
        (320.0, "System and driver updates",
            "Managed separately by the OS; Aurora never installs or reboots", true),
    ] {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let layout = layout_steam_system_status(ui.painter(), label, value, width, scale);
            assert_eq!(layout.stacked, is_stack);
            let value_size = layout.value.as_ref().unwrap().size();
            let h = layout.height;
            if is_stack {
                assert!(layout.label.size().y + 4.0 * scale + value_size.y < h);
                assert!(value_size.y > w::font(16.0 * scale).size * 1.5);
            } else {
                assert!((h - 89.3).abs() < 1.0);
            }
            SettingsPageLayout::paint_steam_system_status(ui.painter(),
                Rect::from_min_size(pos2(510.0, 429.0), vec2(width, h)), layout);
        });
        textures.finish(&mut out);
        let mut text = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((s.clip_rect, t)),
            _ => None,
        });
        let (label_clip, label_shape) = text.next().unwrap();
        let (value_clip, value_shape) = text.next().unwrap();
        assert!(text.next().is_none());
        assert_eq!(label_shape.galley.job.text, label);
        assert_eq!(value_shape.galley.job.text, value);
        if is_stack {
            assert_eq!(label_clip, value_clip);
            assert!(value_shape.pos.y > label_shape.pos.y + label_shape.galley.size().y);
        } else {
            assert!(label_clip.right() < value_clip.left());
            assert!((value_clip.right() - 1844.2).abs() < 0.1);
            assert!((value_shape.pos.x + value_shape.galley.size().x - value_clip.right()).abs() < 0.01);
        }
    }
}

#[test]
fn calibrated_launcher_rail_pointer_and_pad_use_the_painted_row() {
    use crate::bigpicture::steam_ui::settings_paint as shared;
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let view = Rect::from_min_max(pos2(0.0, 70.7), pos2(1920.0, 1009.3));
    let m = shared::launcher_shell_metrics(screen, view, 1.7665554, 1.0, 1.3, steam_settings_reference_scale(1.0)).unwrap();
    let layout = steam_settings_paint_layout(view, m.page_scale, true, Some(m.rail_scale));
    let h = layout.rail_row_height(1.0);
    let rows = [0, 1].map(|i| shared::rail_row(layout.rail, layout.list.top() + i as f32 * h, h));
    let ids = [nav_id(SYSTEM), nav_id(INTERNET)];
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut focus = Focus::default();
    let mut frame = |events: Vec<egui::Event>, dir: Option<Dir>, confirm: bool| {
        let mut activated = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            shared::paint_columns(ui.painter(), layout.rail, layout.pane);
            focus.begin(ui, dir, confirm);
            for (id, r) in ids.into_iter().zip(rows) {
                let hit = focus.item(ui, id, r, layout.list, Place::Bar);
                if hit.activated { activated.push(id); }
            }
            focus.end(&[], ids[0]);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.rail)));
        (focus.current, activated)
    };
    let click = |p, pressed| vec![egui::Event::PointerMoved(p), egui::Event::PointerButton {
        pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
    }];
    frame(vec![], None, false);
    // x=415 belongs to the old 449px rail, not the calibrated 384px rail.
    let outside = pos2(415.0, rows[1].center().y);
    frame(click(outside, true), None, false);
    assert!(frame(click(outside, false), None, false).1.is_empty());
    let inside = pos2(382.0, rows[1].center().y);
    frame(click(inside, true), None, false);
    assert_eq!(frame(click(inside, false), None, false), (Some(ids[1]), vec![ids[1]]));
    assert_eq!(frame(vec![], Some(Dir::Up), false).0, Some(ids[0]));
    assert_eq!(frame(vec![], None, true).1, vec![ids[0]]);
}


#[test]
fn m29yr_accessibility_rails_reject_held_release_after_equal_rect_readback() {
    with_slim_settings_host(|ctx, app| {
        ui::install_fonts(ctx);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(950.0, 500.0));
        let area = Rect::from_min_max(pos2(38.0, 30.0), pos2(845.0, 470.0));
        let scale = 1.25;
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.active = true;
        bp.open_settings_at(ACCESSIBILITY, 1.0);
        bp.settings.accessibility_loaded = true;
        let mut now = 1.0;
        for (language, text_scale) in [(i18n::Lang::SimplifiedChinese, 100), (i18n::Lang::French, 150)] {
            i18n::set_language(language);
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ctx, text_scale);
            for (kind, key, steps, old, new) in [
                (WideSliderKind::TextScale, "disp-acc-text-scale", TEXT_SCALE_STEPS.len(), 124u8, 130u8),
                (WideSliderKind::Reader, "disp-reader-volume", 101, 40, 62),
                (WideSliderKind::Reader, "disp-reader-rate", 101, 40, 62),
                (WideSliderKind::Reader, "disp-reader-pitch", 101, 40, 62),
            ] {
                let id = Id::unique(("bp-set-row", ACCESSIBILITY, key));
                let slider = WideSlider { kind, steps, enabled: true };
                let geometry = std::cell::Cell::<Option<(Rect, Rect)>>::new(None);
                let point_on_rail = |track: Rect| {
                    pos2(egui::lerp(track.left()..=track.right(), 0.83), track.center().y)
                };
                let font = w::font(16.0 * scale);
                let mut frame = |events: Vec<egui::Event>, shown: u8, receipt: u64, clipped: bool, confirm: bool, step: bool| {
                    now += 0.05;
                    let label = match key {
                        "disp-reader-volume" => i18n::steam_loc_or("#Settings_ScreenReader_Volume", "Reader Volume"),
                        "disp-reader-rate" => i18n::steam_loc_or("#Settings_ScreenReader_Rate", "Reader Rate"),
                        "disp-reader-pitch" => i18n::steam_loc_or("#Settings_ScreenReader_Pitch", "Reader Pitch"),
                        _ => t!("UI Text Scale").to_owned(),
                    };
                    let clip = if clipped {
                        let (_, track) = geometry.get().expect("painted rail before clipping");
                        Rect::from_min_max(area.min, pos2(area.right(), point_on_rail(track).y - 2.0))
                    } else {
                        area
                    };
                    let mut changes = Vec::new();
                    let mut revealed = None;
                    let mut actions = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events, time: Some(now), focused: true, ..Default::default()
                    }, |ui| {
                        let mut cfg = bp.settings.accessibility_cfg.clone();
                        if kind == WideSliderKind::TextScale {
                            cfg.ui_text_scale_pct = shown;
                            bp.settings.accessibility_cfg = cfg;
                            display::seed_test_text_rail_readback(&bp, ui.ctx(), receipt);
                        } else {
                            let mut prefs = cfg.reader_settings();
                            prefs.enabled = true;
                            match key {
                                "disp-reader-volume" => prefs.volume = shown,
                                "disp-reader-rate" => prefs.rate = shown,
                                _ => prefs.pitch = shown,
                            }
                            cfg.set_reader_settings(prefs);
                            bp.settings.accessibility_cfg = cfg;
                            display::seed_test_rail_readback(&bp, ui.ctx(), receipt);
                        }
                        let fraction = if kind == WideSliderKind::TextScale {
                            f32::from(shown - TEXT_SCALE_STEPS[0]) / f32::from(TEXT_SCALE_STEPS[steps-1] - TEXT_SCALE_STEPS[0])
                        } else {
                            f32::from(shown) / 100.0
                        };
                        let dir = step.then_some(Dir::Right);
                        bp.settings.pending_step = step.then_some((id, 1));
                        let body = W21BodyInput {
                            active: true, native: true, scrolling: false, direction: dir, clip,
                            reveal: std::cell::Cell::new(None),
                        };
                        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s: scale, view: screen, pad: 24.0, now, x: false, y: false, lt: false,
                            rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                        let times = if step { 2 } else { 1 };
                        for _ in 0..times {
                            let witness = seen.clone();
                            let appearance = ChoicePresentation {
                                reference: None, gap_style: None, gap2_system: false, skin_overlay: false,
                                steam_skin: true, steam_launcher: true, section: ACCESSIBILITY, x: area.left(),
                                width: area.width(), control_scale: scale, row_gap: 2.0, row_clip: clip, s: scale,
                                dir, field_label_font: &font, field_note_font: &font,
                            };
                            let entry = ChoiceEntry {
                                key: key.to_owned(), label: label.clone(), note: String::new(), value: format!("{shown}%"),
                                at_start: false, at_end: false, slider_fraction: Some(fraction), wide_slider: Some(slider),
                                step: StepAct { menu: None, run: Box::new(move |_, _, _, change| witness.borrow_mut().push(change)) },
                            };
                            let (_, picked) = draw_choice_with_track(&mut bp, &f, ui, area.top(), appearance, entry,
                                |_, _, _| 0.0, &body, |_, name, actual, measured_track| {
                                    assert_eq!(name, key);
                                    let track = if kind == WideSliderKind::TextScale {
                                        measured_track.expect("native text rail registers its measured track")
                                    } else {
                                        settings_wide_slider_track(actual, kind, scale).0
                                    };
                                    if let Some(expected) = geometry.get() {
                                        assert_eq!((actual, track), expected, "{key}: fixture must keep equal geometry");
                                    } else {
                                        assert!(actual.is_positive() && actual.is_finite());
                                        assert!(track.is_positive() && track.is_finite());
                                        geometry.set(Some((actual, track)));
                                    }
                                    (id, Hit { focused: true, activated: confirm, glow: 1.0, response: None }, actual)
                                });
                            if let Some((action, change)) = picked {
                                (action.run)(&mut bp, &mut f, ui.ctx(), change);
                            }
                        }
                        changes = seen.take();
                        revealed = body.reveal.get();
                    });
                    textures.finish(&mut out);
                    assert!(actions.is_empty());
                    (changes, revealed)
                };
                // The native text rail lays out localized copy before registering the row.
                // Aim at the painted field, not at the nominal minimum-height card.
                assert!(frame(vec![], old, 7, false, false, false).0.is_empty());
                let point = point_on_rail(geometry.get().expect("painted rail geometry").1);
                let moves = || vec![egui::Event::PointerMoved(point)];
                let contact = |pressed| vec![
                    egui::Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(1),
                        phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                        pos: point, force: None },
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary,
                        pressed, modifiers: egui::Modifiers::NONE },
                ];
                // One held input sees the row change while its geometry stays identical.
                assert!(frame(moves(), old, 7, false, false, false).0.is_empty());
                assert!(frame(contact(true), old, 7, false, false, false).0.is_empty());
                assert!(frame(vec![], new, 8, false, false, false).0.is_empty());
                assert!(frame(contact(false), new, 8, false, false, false).0.is_empty());
                // A stable fresh contact is admitted exactly once.
                assert!(frame(contact(true), new, 8, false, false, false).0.is_empty());
                let (changes, _) = frame(contact(false), new, 8, false, false, false);
                assert!(matches!(changes.as_slice(), [ChoiceChange::Pick(_)]), "{key}: {changes:?}");
                assert!(frame(vec![], new, 8, false, false, false).0.is_empty());
                // A new receipt can keep both the rectangle and the shown value.
                assert!(frame(contact(true), new, 8, false, false, false).0.is_empty());
                assert!(frame(contact(false), new, 9, false, false, false).0.is_empty());
                let (changes, reveal) = frame(vec![], new, 9, true, true, false);
                assert!(changes.is_empty() && reveal.is_some_and(|(target, _)| target == id));
                assert!(frame(vec![], new, 9, false, true, false).0.is_empty(), "A gives focus only");
                assert_eq!(frame(vec![], new, 9, false, false, true).0, [ChoiceChange::Step(1)]);
            }
        }
    });
}

#[test]
fn qa109_native_settings_draws_calibrated_rail_at_130_percent() {
    with_slim_settings_host(|ctx, app| {
        let mut textures = FrameTextures::default();
        i18n::set_language(i18n::Lang::SimplifiedChinese);
        ui::install_fonts(ctx);
        app.prefs.bigpicture_scale = 1.3;
        app.prefs.fps_high_contrast = true;
        app.prefs.bigpicture_instant_menus = true;
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.settings.accessibility_loaded = true;
        bp.settings.accessibility_cfg = accessibility::AccessibilityConfig::default();
        bp.open_settings_at(SYSTEM, 1.0);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 70.7), pos2(1920.0, 1009.3));
        let mut paint_page = |high_contrast, text_scale_pct, decky_high_contrast, now| {
            bp.settings.accessibility_cfg.high_contrast = high_contrast;
            bp.settings.accessibility_cfg.ui_text_scale_pct = text_scale_pct;
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), decky_high_contrast));
            bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
            let mut actions = Vec::new();
            let raw = egui::RawInput { screen_rect: Some(screen), time: Some(now),
                focused: true, ..Default::default() };
            let mut output = ctx.run_ui(raw, |ui| {
                bp.focus.begin(ui, None, false);
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.7665554, view, pad: 24.0, now, x: false, y: false, lt: false,
                    rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                page(&mut bp, ui, &mut f);
                bp.focus.end(&[], nav_id(SYSTEM));
            });
            textures.finish(&mut output);
            assert!(actions.is_empty());
            assert_eq!(bp.focus.current, Some(nav_id(SYSTEM)));
            output.shapes
        };
        // Warm the context and take the frame with real focus registered.
        paint_page(false, 100, false, 1.1);
        let shapes = paint_page(false, 100, false, 1.2);
        let cal_view = crate::bigpicture::steam_ui::settings_paint::calibrated_launcher_view(
            screen, view, 1.7665554, 1.42,
        );
        let rail_right = |shapes: &[egui::epaint::ClippedShape], expected_view: Rect| {
            shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == steam_skin_settings::COLOR_RAIL_BG
                    && (rect.rect.top() - expected_view.top()).abs() < 0.05
                    && (rect.rect.height() - expected_view.height()).abs() < 0.05
                    && rect.rect.left() == expected_view.left() => Some(rect.rect.right()),
                _ => None,
            }).expect("native Settings rail background")
        };
        assert!((rail_right(&shapes, cal_view) - 384.0).abs() < 0.01);
        let label = |name: &str| {
            shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == name
                    && text.pos.x < 384.0 && shape.clip_rect.right() <= 384.0 =>
                    Some((text.pos + text.galley.size() * 0.5,
                        text.galley.job.sections[0].format.font_id.size,
                        text.pos.y + text.galley.size().y, shape.clip_rect.bottom())),
                _ => None,
            }).unwrap_or_else(|| panic!("missing native rail label {name}"))
        };
        let first = [t!("System"), t!("Internet"), t!("Storage"), t!("Bluetooth")].map(label);
        let rail_scale = 1.42_f32;
        let active_lift = 1.55
            * (rail_scale * crate::bigpicture::steam_ui::settings_paint::CATEGORY_SCALE)
            - 0.90 * rail_scale;
        assert!((first[1].0.y - first[0].0.y - (58.85 + active_lift)).abs() < 1.0);
        for pair in first[1..].windows(2) {
            assert!((pair[1].0.y - pair[0].0.y - 58.85).abs() < 1.0);
        }
        assert!((first[0].1 - 24.992).abs() < 0.02);
        for row in &first[1..] { assert!((row.1 - 22.72).abs() < 0.02); }
        let (_, _, ink_bottom, rail_clip_bottom) = label(t!("Downloads"));
        assert!(ink_bottom <= rail_clip_bottom && rail_clip_bottom <= cal_view.bottom() + 0.05);
        // Accessibility opts out of standard geometry instead of losing its scale.
        assert!(rail_right(&paint_page(true, 100, false, 1.3), view) > 440.0);
        assert!(rail_right(&paint_page(false, 125, false, 1.4), view) > 440.0);
        assert!(rail_right(&paint_page(false, 100, true, 1.5), view) > 440.0);
        assert_eq!(rail_right(&paint_page(false, 100, false, 1.6), cal_view), 384.0);
        assert_eq!(app.prefs.bigpicture_scale, 1.3);
    });
}

#[test]
fn qa109_prefix_keeps_downloads_hit_inside_list_and_tail_scrollable() {
    use crate::bigpicture::steam_ui::settings_paint as shared;
    for ppp in [1.0, 1.25, 1.42, 2.0] {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
        let view = Rect::from_min_max(pos2(0.0, 70.7 / ppp), pos2(1920.0, 1009.3) / ppp);
        let m = shared::launcher_shell_metrics(screen, view, 1.7665554 / ppp, ppp, 1.3, 1.06).unwrap();
        let layout = steam_settings_paint_layout(view, m.page_scale, true, Some(m.rail_scale));
        let h = layout.rail_row_height(ppp);
        assert!((h * ppp - 58.85).abs() < 0.05);
        let (slots, extent) = steam_theme_nav::layout_launcher_rail_rows(
            steam_theme_nav::launcher_rail_entries(), h, m.rail_scale,
        );
        let row = |section| {
            let slot = slots.iter().find(|slot| slot.entry.section() == Some(section)).unwrap();
            shared::rail_row(layout.rail, layout.list.top() + slot.top, slot.height)
        };
        assert!(layout.list.contains_rect(row(DOWNLOADS)));
        assert!(row(CLOUD_READOUT).bottom() > layout.list.bottom());
        assert!(row(STORE_SETTINGS).top() > layout.list.bottom());
        let mut scroll = crate::bigpicture::focus::Scroller::default();
        let store = row(STORE_SETTINGS);
        scroll.reveal(store.top() - layout.list.top(), store.bottom() - layout.list.top(),
            layout.list.height(), 0.0);
        scroll.clamp(extent, layout.list.height());
        assert!(layout.list.expand(0.001).contains_rect(store.translate(vec2(0.0, -scroll.target))));
    }
}

#[test]
fn w24_settings_rail_inset_aligns_to_reference_without_moving_the_right_cards() {
    let scale = 430.0 / 240.0;
    let view = Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0));
    let old = steam_settings_layout(view, scale);
    let layout = steam_settings_paint_layout(view, scale, true, None);
    assert!((layout.list.top() - 76.0).abs() < 0.6);
    assert!((layout.list.bottom() - 1003.0).abs() < 0.6);
    assert!((layout.list.width() - 456.0).abs() < 1.0);
    assert_eq!(layout.rail_scale, old.rail_scale);
    assert_eq!(layout.rail, old.rail);
    assert_eq!(layout.pane, old.pane);
    assert_eq!((layout.content_x, layout.content_w, layout.rows_top),
               (old.content_x, old.content_w, old.rows_top));

    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let hit_h = steam_skin_settings::scaled_rail_row_height(layout.rail_scale);
    let row = Rect::from_min_size(layout.list.min, vec2(layout.list.width(), hit_h));
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        steam_skin_settings::paint_settings_rail_row(
            &ui.painter().with_clip_rect(layout.list), row,
            steam_skin_settings::SteamSettingsCategory::System, i18n::Lang::SimplifiedChinese,
            steam_skin_settings::SettingsRailRowState { selected: true, focused: true, launcher_reference_icons: true },
            layout.rail_scale, view.width(),
        );
    });
    textures.finish(&mut out);
    assert!(out.shapes.iter().any(|q| q.clip_rect == layout.list && matches!(&q.shape,
        egui::Shape::Rect(r) if r.fill == steam_skin_settings::COLOR_ACCENT
            && r.rect.min == row.min && (r.rect.height() - hit_h).abs() < 0.01)));
}

#[test]
fn w24_settings_heading_uses_larger_ink_on_the_same_column_and_keeps_the_clip() {
    let s = 430.0 / 240.0;
    let view = Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0));
    let layout = steam_settings_paint_layout(view, s, true, None);
    let (legacy, old_scale) = steam_settings_heading_geometry(layout, s, false);
    let (header, title_scale) = steam_settings_heading_geometry(layout, s, true);
    assert!((title_scale / old_scale - 1.08).abs() < 0.001);
    assert!((header.size() - legacy.size()).length() < 0.01);
    assert_eq!(header.left(), legacy.left());
    assert!((legacy.top() - header.top() - 1.0).abs() < 0.1);
    assert!(header.bottom() < layout.rows_top);
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let clip = header.shrink2(vec2(2.0, 0.0));
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        steam_skin_settings::paint_settings_page_title(
            &ui.painter().with_clip_rect(clip), header, "辅助功能", title_scale);
    });
    textures.finish(&mut out);
    assert!(out.shapes.iter().any(|q| q.clip_rect == clip
        && matches!(&q.shape, egui::Shape::Text(t) if t.galley.job.text == "辅助功能"
            && (t.galley.job.sections[0].format.font_id.size - super::super::steam_skin::SpTypography::PAGE_TITLE * title_scale).abs() < 0.01)));
}

#[test]
fn w24_settings_overlay_boundaries_and_tiny_launcher_remain_safe() {
    let tiny = Rect::from_min_size(pos2(10.0, 7.0), vec2(96.0, 28.0));
    let overlay = steam_settings_paint_layout(tiny, 3.2, false, None);
    let launcher = steam_settings_paint_layout(tiny, 3.2, true, None);
    assert_eq!(overlay.list, overlay.rail);
    let (header, scale) = steam_settings_heading_geometry(overlay, 3.2, false);
    assert_eq!(header.top(), overlay.header_top);
    assert_eq!(scale, 3.2);
    assert!(launcher.rail.contains_rect(launcher.list));
    assert!(launcher.list.height() >= 0.76 * tiny.height() - 0.01);
    assert!(launcher.list.height() <= tiny.height());
    assert_eq!(steam_settings_heading_geometry(launcher, 4.0, true).1, 4.0);
}

#[test]
fn w25_keyboard_theme_keeps_label_and_selector_left_and_reserves_matching_swatch() {
    let s = 430.0 / 240.0;
    let row = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 121.0));
    let standard = settings_dropdown_layout(row.width(), s, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
    let layout = settings_keyboard_theme_layout(standard, 242.0, true);
    let old_box = settings_dropdown_box(row, standard.paint_scale, standard.columns);
    let new_box = settings_dropdown_box(row, layout.paint_scale, layout.columns);
    let preview = settings_keyboard_theme_swatch_rect(row, layout).unwrap();
    assert_eq!(old_box.left(), new_box.left());
    assert_eq!(layout.columns.label_right, standard.columns.label_right);
    assert!((new_box.width() - 380.0).abs() < 0.4);
    assert!((new_box.right() - 1749.0).abs() < 0.5);
    assert!((preview.left() - 1768.0).abs() < 0.5);
    assert!((preview.width() - 76.0).abs() < 0.3);
    assert_eq!(preview.top(), new_box.top());
    assert!(new_box.right() < preview.left() && row.contains_rect(preview));
}

#[test]
fn w25_keyboard_theme_swatch_uses_real_preset_colors_and_respects_clip() {
    use crate::bigpicture::{osk, steam_skin_osk::OskSkinColors};
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let rect = Rect::from_min_size(pos2(100.0, 170.0), vec2(1720.0, 700.0));
    let clip = rect.shrink2(vec2(0.0, 3.0));
    let actual = OskPreferences::default();
    notifications::publish_osk_prefs(&ctx, &actual);
    // The native preview intentionally honors the supplied opacity. Exercise
    // inheriting the current default (92%), the translucent floor, and the
    // opaque Steam shell path instead of assuming that every shell is opaque.
    for opacity_pct in [actual.opacity_pct, 60, 100] {
        let mut backgrounds = Vec::new();
        for preset in OskThemePreset::ALL {
            let colors = OskSkinColors::for_preset(preset);
            let prefs = OskPreferences { theme:preset, opacity_pct, ..OskPreferences::default() };
            let expected_shell = colors.shell_bg.gamma_multiply(f32::from(opacity_pct) / 100.0);
            let mut panel = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                child.set_clip_rect(clip);
                panel = osk::paint_theme_preview(&mut child, &ui::Theme::default(), rect, 1.9, &prefs)
                    .expect("real native preview");
                assert_eq!(child.ctx().data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),
                    Some(actual.clone()), "preview must not publish its local theme or opacity");
                // Default Steam Enter is intentionally neutral when not composing.
                // Preserve the original accent-color coverage through the same
                // native active-cap painter, without fabricating an active key in
                // the real settings preview.
                let active = Rect::from_min_size(rect.min+vec2(10.,10.),vec2(60.,40.));
                use crate::bigpicture::steam_ui::osk::{self as native, SteamOskHostKey, SteamOskKeyKind};
                native::paint_host_cap(child.painter(),active,SteamOskHostKey {
                    label:"",secondary_label:None,badge:None,kind:SteamOskKeyKind::ToggleOn,
                    compact_ime_face:false
                },&colors,false,false,None,false,1.0);
            });
            textures.finish(&mut out);
            let shapes = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if rect.intersects(r.rect) => {
                    assert!(clip.contains_rect(s.clip_rect));
                    assert!(rect.contains_rect(r.rect));
                    Some(r)
                }
                _ => None,
            }).collect::<Vec<_>>();
            assert!(panel.is_positive() && rect.contains_rect(panel));
            assert_eq!(shapes.iter().filter(|r| r.fill == expected_shell && r.rect == panel).count(), 1,
                "preset {preset:?}, opacity {opacity_pct}: exactly one native shell at {panel:?} with {expected_shell:?}");
            if opacity_pct < 100 {
                assert!(!shapes.iter().any(|r| r.fill == colors.shell_bg && r.rect == panel),
                    "translucent preview must not be covered by an opaque shell");
            }
            assert!(shapes.iter().filter(|r| r.fill == colors.key_idle).count() >= 10);
            assert!(shapes.iter().any(|r| r.fill == colors.key_accent));
            if preset == OskThemePreset::SteamDeckDefault {
                assert!(shapes.iter().any(|r| panel.contains_rect(r.rect) && r.fill == colors.key_modifier));
            } else {
                assert!(shapes.iter().any(|r| panel.contains_rect(r.rect) && r.fill == colors.key_accent));
            }
            assert!(!backgrounds.contains(&expected_shell));
            backgrounds.push(expected_shell);
        }
    }
    assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(actual));
}

#[test]
fn w25_keyboard_theme_does_not_sacrifice_long_labels_or_other_selectors() {
    let s = 1.9;
    let roomy = settings_dropdown_layout(1357.0, s / 1.06, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
    let small = settings_dropdown_layout(360.0, s / 1.06, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
    for (base, label, show_theme) in [
        (roomy, 260.0, false), (small, 100.0, true), (roomy, 310.0, true), (roomy, f32::NAN, true),
    ] {
        let next = settings_keyboard_theme_layout(base, label, show_theme);
        assert!(next.theme_swatch_left.is_none());
        assert_eq!(next.columns.selector_right, base.columns.selector_right);
        assert_eq!(next.columns.label_left, base.columns.label_left);
    }
}

#[test]
fn w26_display_refresh_places_the_real_color_card_back_near_o78() {
    let s = 430.0 / 240.0;
    assert!(settings_compact_display_refresh(true, true, "disp-refresh-rate"));
    let height = settings_display_refresh_row_height(34.0, Some(25.0), s);
    let row = Rect::from_min_size(pos2(510.0, 346.0), vec2(1357.0, height));
    let columns = settings_dropdown_columns(row.width(), s, 160.0);
    let legacy = settings_dropdown_box(row, s, columns);
    let compact = settings_display_refresh_selector_box(row, s, columns);
    assert!((height - 88.0).abs() < 0.5);
    assert!((row.bottom() + SettingsPageLayout::steam_settings_card_gap(s) - 445.0).abs() < 0.6);
    assert!((compact.height() - 57.3).abs() < 0.2);
    assert!(compact.height() > 44.0 && row.contains_rect(compact));
    assert_eq!((compact.left(), compact.right(), compact.center().y),
               (legacy.left(), legacy.right(), legacy.center().y));
}

#[test]
fn w26_display_refresh_preserves_real_caption_including_wrapped_support_text() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let s = 430.0 / 240.0;
    let snippet = "出厂默认 · 120Hz 56 / 60Hz 2006";
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        let p = ui.painter();
        let label = layout_wrapped(p, "刷新率目标", w::font(16.0 * s), Color32::WHITE, 960.0, 2);
        let note = layout_wrapped(p, snippet, w::font(12.0 * s), Color32::GRAY, 960.0, 3);
        let normal = settings_display_refresh_row_height(label.size().y, Some(note.size().y), s);
        assert!((normal - 88.0).abs() < 0.5);
        let wrap = layout_wrapped(p, snippet, w::font(12.0 * s), Color32::GRAY, 125.0, 3);
        let narrow = settings_display_refresh_row_height(label.size().y, Some(wrap.size().y), s);
        assert!(wrap.size().y > note.size().y && narrow > normal);
        assert!(narrow >= label.size().y + wrap.size().y + settings_dropdown_note_gap(true, s));
        assert_eq!(wrap.job.text, snippet);
    });
    textures.finish(&mut out);
}

#[test]
fn w26_display_refresh_compaction_does_not_escape_the_single_launcher_selector() {
    for (root, listed, key) in [
        (false, true, "disp-refresh-rate"), (true, false, "disp-refresh-rate"),
        (true, true, "disp-color-preset"), (false, true, "osk-theme"),
    ] {
        assert!(!settings_compact_display_refresh(root, listed, key));
    }
    assert_eq!(settings_dropdown_note_gap(false, 1.0), 6.0);
    assert!(settings_display_refresh_row_height(10.0, None, 0.5) >= 44.0);
}

#[test]
fn w27_controller_headings_follow_real_inventory_count_and_reference_pitch() {
    let s = 430.0 / 240.0;
    let cs = steam_settings_control_scale(s, true);
    let width = 1357.0;
    let inventory = steam_controller_heading_rect(pos2(510.0, 194.0), width, cs, false);
    let gap = SettingsPageLayout::steam_settings_card_gap(s);
    let first_card = inventory.bottom() + gap;
    let pitch = settings_action_card_height(0.0, cs) + gap;
    assert!((first_card - 262.0).abs() < 0.6);
    assert!((pitch - 133.0).abs() < 0.6);
    for (pads, expected) in [(0, 498.0), (1, 631.0), (2, 764.0), (3, 897.0)] {
        // The refresh row remains one real action even with no detected pads.
        let y = first_card + (pads + 1) as f32 * pitch;
        let h = steam_controller_heading_rect(pos2(510.0, y), width, cs, true);
        assert!(h.top() > y && h.width() == width);
        assert!((h.bottom() - expected).abs() < 1.0, "pads={pads}, {h:?}");
    }
}

#[test]
fn w27_controller_headings_paint_the_real_count_and_clip_with_the_pane() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    let clip = Rect::from_min_max(pos2(204.0, 40.0), pos2(620.0, 260.0));
    let count = "7";
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        let p = ui.painter().with_clip_rect(clip);
        let inventory = steam_controller_heading_rect(pos2(210.0, 42.0), 395.0, 1.0, false);
        let advanced = steam_controller_heading_rect(pos2(210.0, 176.0), 395.0, 1.0, true);
        let outside = steam_controller_heading_rect(pos2(210.0, 270.0), 395.0, 1.0, true);
        paint_steam_controller_heading(&p, inventory, "已连接的控制器", Some((count, w::font(12.0))), 1.0);
        if advanced.is_positive() {
            paint_steam_controller_heading(&p, advanced, "高级设置", None, 1.0);
        }
        paint_steam_controller_heading(&p, outside, "off screen", None, 1.0);
    });
    textures.finish(&mut out);
    let mut found = Vec::new();
    for shape in &out.shapes {
        let egui::Shape::Text(text) = &shape.shape else { continue; };
        match text.galley.job.text.as_str() {
            "off screen" => panic!("an off-screen heading should not paint"),
            "已连接的控制器" | "高级设置" | "7" => {
                assert!(clip.contains_rect(shape.clip_rect));
                assert!(shape.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                found.push(text.galley.job.text.as_str());
            }
            _ => {}
        }
    }
    assert_eq!(found, ["已连接的控制器", count, "高级设置"]);
}

#[test]
fn w27_controller_advanced_heading_cannot_escape_its_one_existing_entry() {
    assert!(steam_controller_advanced_heading(true, CONTROLLER_CALIBRATION_ENTRY));
    assert!(!steam_controller_advanced_heading(false, CONTROLLER_CALIBRATION_ENTRY));
    for key in ["ctrl-test-fixture", "ctrl-refresh", "ctrl-advanced", "ctrl-back-calibration-test", "osk-theme"] {
        assert!(!steam_controller_advanced_heading(true, key), "key={key}");
    }
}

#[test]
fn customization_cannot_route_a_legacy_skin_picker() {
    let ctx = egui::Context::default();
    let mut bp = BigPicture::default();
    bp.open_settings_at(APPEARANCE, 0.0);
    bp.sync_skin_with_ctx(&ctx);
    let stale_id = theme_id(INTERFACE_SKIN);
    bp.focus.current = Some(stale_id);
    bp.settings.last_focus = Some(stale_id);
    assert!(!settings_dropdown_uses_compact_column(INTERFACE_SKIN));
    assert!(!settings_dropdown_open(&bp));
    assert!(!settings_dropdown_visible(&bp));
    assert!(!themed_rows(&bp, true).iter().any(|row| {
        matches!(row, Row::Choice { key, .. } if key == INTERFACE_SKIN)
    }));
    assert!(bp.is_steam_skin());
}

#[test]
fn w29_text_scale_default_marker_and_card_fit_actual_settings_ruler() {
    let s = 430.0 / 240.0;
    let cs = steam_settings_control_scale(s, true);
    let h = settings_wide_slider_row_height(WideSliderKind::TextScale, cs, true);
    let card = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, h));
    assert!((card.bottom() - 370.0).abs() < 0.6);
    assert!((card.bottom() + SettingsPageLayout::steam_settings_card_gap(s) - 382.0).abs() < 0.6);
    let (field, _) = settings_wide_slider_track(card, WideSliderKind::TextScale, cs);
    let [a, b, tip] = settings_text_scale_default_marker(card, field, cs).unwrap();
    let line = primitives::compute_sp_slider_geometry(field, 0.6, cs).track;
    assert_eq!(TEXT_SCALE_STEPS[0], accessibility::DEFAULT_UI_TEXT_SCALE_PCT);
    assert!((tip.x - line.left()).abs() < 0.01);
    assert!((tip.y - 273.0).abs() < 0.5 && (a.y - 261.0).abs() < 0.5);
    assert!((b.x - a.x - 23.0).abs() < 0.5);
    assert_eq!(settings_wide_slider_index(tip.x, 0.6, line, TEXT_SCALE_STEPS.len()), Some(0));
    assert_eq!(settings_wide_slider_index(tip.x, 0.0, line, TEXT_SCALE_STEPS.len()), None);
}

#[test]
fn w29_text_scale_default_marker_is_paint_only_and_legend_moves_within_the_card() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let k = WideSliderKind::TextScale;
    let scale = 1.9;
    let slider = WideSlider { kind: k, steps: TEXT_SCALE_STEPS.len(), enabled: true };
    let draw = |launcher| ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        let h = settings_wide_slider_row_height(k, scale, launcher);
        let card = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, h));
        let field = paint_settings_wide_slider(ui.painter(), card, slider, 0.6, "UI 比例",
            "130%", "", false, scale, launcher);
        let (old_field, _) = settings_wide_slider_track(card, k, scale);
        assert_eq!(field, old_field, "decorative marker cannot change the pointer mapping");
    });
    let mut new = draw(true);
    textures.finish(&mut new);
    let mut legacy = draw(false);
    textures.finish(&mut legacy);
    let triangle_count = |output: &egui::FullOutput| output.shapes.iter().filter(|s|
        matches!(&s.shape, egui::Shape::Path(p) if p.points.len() == 3
            && p.fill == steam_skin_settings::COLOR_TEXT_SECONDARY && p.points[2].y < 274.0
            && p.points[2].x < 534.0 && s.clip_rect.contains(p.points[2]))).count();
    let legend_top = |output: &egui::FullOutput| output.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.job.text == t!("Smaller text") => Some(t.pos.y),
        _ => None,
    }).unwrap();
    let observed = (triangle_count(&new), triangle_count(&legacy),
        legend_top(&new), legend_top(&legacy));
    assert_eq!(observed.0, 1);
    assert_eq!(observed.1, 0);
    assert!(observed.2 + 2.0 < observed.3);
}

#[test]
fn w29_text_scale_marker_does_not_affect_brightness_or_squeeze_into_tiny_cards() {
    let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(20.0, 90.0));
    let (field, _) = settings_wide_slider_track(narrow, WideSliderKind::TextScale, 1.9);
    assert!(settings_text_scale_default_marker(narrow, field, 1.9).is_none());
    for launcher in [true, false] {
        assert_eq!(
            settings_wide_slider_row_height(WideSliderKind::Brightness, 1.9, launcher),
            settings_wide_slider_height(WideSliderKind::Brightness, 1.9),
        );
    }
    assert_eq!(
        settings_wide_slider_row_height(WideSliderKind::TextScale, 1.9, false),
        settings_wide_slider_height(WideSliderKind::TextScale, 1.9),
    );
}

#[test]
fn w30_controller_compact_heading_uses_rendered_inventory_without_losing_calibration() {
    let s = 430.0 / 240.0;
    let cs = steam_settings_control_scale(s, true);
    let width = 1357.0;
    let inventory = steam_controller_heading_rect(pos2(510.0, 194.0), width, cs, false);
    let row_gap = SettingsPageLayout::steam_settings_card_gap(s);
    let first = inventory.bottom() + row_gap;
    let pitch = settings_action_card_height(0.0, cs) + row_gap;
    assert!((first - 262.0).abs() < 0.6, "R14 first card must not move");
    for (cards, expected) in [(0, 439.0), (1, 572.0), (2, 764.0), (3, 897.0)] {
        let cursor = first + (cards + 1) as f32 * pitch;
        let origin = pos2(510.0, cursor);
        let heading = steam_controller_advanced_heading_rect(origin, width, cs, cards);
        let full = steam_controller_heading_rect(origin, width, cs, true);
        assert!((heading.bottom() - expected).abs() < 1.0, "cards={cards}, {heading:?}");
        if cards < 2 {
            assert_eq!(heading.top(), cursor);
            assert!(full.bottom() - heading.bottom() > 58.0);
        } else {
            assert_eq!(heading, full);
        }
        let action_row = Rect::from_min_size(pos2(510.0, heading.bottom()),
            vec2(width, settings_action_card_height(0.0, cs)));
        let button = settings_action_field(action_row, cs).unwrap().button;
        assert!(action_row.contains_rect(button) && button.top() > heading.bottom());
    }
}

#[test]
fn w30_controller_inventory_ink_moves_and_short_group_still_paints_clipped_text() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    let pane = Rect::from_min_max(pos2(205.0, 70.0), pos2(630.0, 299.0));
    let s = 1.08;
    let inv = steam_controller_heading_rect(pos2(210.0, 77.0), 395.0, s, false);
    let group = steam_controller_advanced_heading_rect(pos2(210.0, 227.0), 395.0, s, 1);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        let p = ui.painter().with_clip_rect(pane);
        paint_steam_controller_heading(&p, inv, "已连接的控制器", Some(("1", w::font(12.0 * s))), s);
        paint_steam_controller_heading(&p, group, "高级设置", None, s);
    });
    let text = out.shapes.iter().filter_map(|s| match &s.shape {
        egui::Shape::Text(t) => Some((t.galley.job.text.clone(),
            t.galley.rect.translate(t.pos.to_vec2()), s.clip_rect)),
        _ => None,
    }).collect::<Vec<_>>();
    textures.finish(&mut out);
    assert_eq!(text.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["已连接的控制器", "1", "高级设置"]);
    assert!((text[0].1.center().y - inv.center().y - 2.0 * s).abs() < 0.8);
    assert!((text[1].1.center().y - inv.center().y - 2.0 * s).abs() < 0.8);
    assert!((text[2].1.center().y - group.center().y).abs() < 0.8);
    assert!(text.iter().all(|(_, bounds, clip)| pane.contains_rect(*clip) && clip.contains_rect(*bounds)));
}

#[test]
fn ui_w06_legacy_selection_cannot_reach_pc_rows_in_either_steam_surface() {
    for launcher in [false, true] {
        let mut state = SettingsState::default();
        for id in [GENERAL, ACCOUNT, SETTINGS_HOME, INTERFACE, VOICE_READOUT, usize::MAX] {
            state.open_at(id);
            assert!(state.initialize_section(true, launcher));
            assert_eq!(state.section, SYSTEM);
        }
        for id in [LIBRARY, STORE_SETTINGS, GAME_RECORDING, SECURITY] {
            state.open_at(id);
            assert!(!state.initialize_section(true, launcher));
            assert_eq!(state.section, id);
        }
        state.open_at(GENERAL);
        assert!(!state.initialize_section(false, launcher));
        assert_eq!(state.section, GENERAL);
    }
}

#[test]
fn w181_store_is_live_and_not_an_alias_for_general() {
    use super::steam_skin_settings::SteamSettingsCategory;
    assert_ne!(STORE_SETTINGS, FAMILY_READOUT);
    assert_eq!(section_to_steam_category(STORE_SETTINGS), SteamSettingsCategory::Store);
    assert!(is_new_local_steam_category(STORE_SETTINGS));
    assert_eq!(sections()[STORE_SETTINGS].1, t!("Store"));
}

#[test]
fn sections_constants_match_list_order() {
    let s = sections();
    assert_eq!(s[GENERAL].1, t!("General"));
    assert_eq!(s[DOWNLOADS].1, t!("Downloads"));
    assert_eq!(s[STORAGE].1, t!("Storage"));
    assert_eq!(s[LIBRARY].1, t!("Library"));
    assert_eq!(s[NOTIFICATIONS].1, t!("Notifications"));
    assert_eq!(s[CONTROLLER].1, t!("Controller"));
    assert_eq!(s[OVERLAY].1, t!("In-game overlay"));
    assert_eq!(s[APPEARANCE].1, t!("Appearance"));
    assert_eq!(s[ACCOUNT].1, t!("Account"));
    assert_eq!(s[SYSTEM].1, t!("System"));
    assert_eq!(s[FRIENDS_CHAT].1, t!("Friends & Chat"));
    assert_eq!(s[SETTINGS_HOME].1, t!("Home"));
    assert_eq!(s[INTERFACE].1, t!("Interface"));
    assert_eq!(s[CLOUD_READOUT].1, t!("Cloud"));
    assert_eq!(s[FAMILY_READOUT].1, t!("Family"));
    assert_eq!(s[STORE_SETTINGS].1, t!("Store"));
    assert_eq!(s.len(), STORE_SETTINGS + 1);
}

#[test]
fn system_mode_label_preserves_deck_desktop_and_dedicated_odin_rules() {
    let base = super::super::ModeLabelsInput {
        linux_arm64: true,
        odin_session: true,
        steam_deck: false,
        deck_preview: true,
        windowed: false,
        probe: false,
        demo: false,
    };
    assert_eq!(base.system_mode(), t!("Odin 3 game mode"));
    assert_eq!(super::super::ModeLabelsInput { windowed: true, ..base }.system_mode(), t!("Steam Deck preview"));
    assert_eq!(super::super::ModeLabelsInput { probe: true, ..base }.system_mode(), t!("Steam Deck preview"));
    assert_eq!(super::super::ModeLabelsInput { demo: true, ..base }.system_mode(), t!("Steam Deck preview"));
    assert_eq!(super::super::ModeLabelsInput { steam_deck: true, ..base }.system_mode(), t!("Steam Deck"));
    assert_eq!(super::super::ModeLabelsInput { deck_preview: false, ..base }.system_mode(), t!("Big Picture"));
}

fn installed_row(app_id: u32, lib: &str, bucket: &str, folder: &str, size_on_disk: u64) -> model::InstalledGame {
    let library = PathBuf::from(lib);
    model::InstalledGame {
        app_id,
        name: folder.into(),
        install_dir: library.join("steamapps").join(bucket).join(folder),
        library,
        size_on_disk,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    }
}

#[test]
fn storage_summaries_separate_soundtracks_from_games_per_library() {
    let lib_a = PathBuf::from("/mnt/internal/Steam");
    let lib_b = PathBuf::from("/mnt/sd/SteamLibrary");
    let copies = vec![
        installed_row(100, "/mnt/internal/Steam", "common", "Game A", 1_000),
        installed_row(101, "/mnt/internal/Steam", "common", "Game B", 2_000),
        // Soundtrack scanned under steamapps/music
        installed_row(200, "/mnt/internal/Steam", "music", "Game A OST", 500),
        // Soundtrack whose folder collided with common, classified via PICS kind
        installed_row(201, "/mnt/internal/Steam", "common", "Colliding OST", 300),
        installed_row(300, "/mnt/sd/SteamLibrary", "common", "Game C", 4_000),
    ];
    let summaries = summarize_libraries(&[lib_a.clone(), lib_b.clone()], &copies, |g| {
        local::is_soundtrack(g) || g.app_id == 201
    });
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].0, lib_a);
    assert_eq!(summaries[0].1.games, 2);
    assert_eq!(summaries[0].1.soundtracks, 2);
    assert_eq!(summaries[0].1.game_bytes, 3_000);
    assert_eq!(summaries[0].1.soundtrack_bytes, 800);
    assert_eq!(summaries[0].1.bytes(), 3_800);

    assert_eq!(summaries[1].0, lib_b);
    assert_eq!(summaries[1].1.games, 1);
    assert_eq!(summaries[1].1.soundtracks, 0);
    assert_eq!(summaries[1].1.game_bytes, 4_000);
    assert_eq!(summaries[1].1.soundtrack_bytes, 0);
}

#[test]
fn storage_detail_formats_games_and_soundtracks_separately() {
    let games_only = local::ContentSummary {
        games: 13,
        soundtracks: 0,
        game_bytes: 2 * 1024 * 1024 * 1024,
        soundtrack_bytes: 0,
    };
    let detail_games = format_storage_detail(games_only, Some(10 * 1024 * 1024 * 1024));
    assert_eq!(
        detail_games,
        format!(
            "{} · {}",
            t!("{n} games · {size}", n = 13, size = ui::bytes(games_only.bytes())),
            t!("{free} free", free = ui::bytes(10 * 1024 * 1024 * 1024)),
        )
    );

    let mixed = local::ContentSummary {
        games: 108,
        soundtracks: 1,
        game_bytes: 50 * 1024 * 1024 * 1024,
        soundtrack_bytes: 256 * 1024 * 1024,
    };
    let detail_mixed = format_storage_detail(mixed, None);
    assert_eq!(
        detail_mixed,
        format!(
            "{} · —",
            t!(
                "{n} games · {m} soundtracks · {size}",
                n = 108,
                m = 1,
                size = ui::bytes(mixed.bytes()),
            ),
        )
    );
}

#[test]
fn scale_and_scroll_speed_bounds_clamp_cleanly_and_keep_desktop_scale_independent() {
    // Out-of-bounds and non-finite scale values clamp cleanly to [0.85, 1.5] (fallback 1.0).
    assert_eq!(clamp_bp_scale(0.1), 0.85);
    assert_eq!(clamp_bp_scale(0.85), 0.85);
    assert_eq!(clamp_bp_scale(1.25), 1.25);
    assert_eq!(clamp_bp_scale(1.5), 1.5);
    assert_eq!(clamp_bp_scale(3.0), 1.5);
    assert_eq!(clamp_bp_scale(0.0), 1.0);
    assert_eq!(clamp_bp_scale(-2.0), 1.0);
    assert_eq!(clamp_bp_scale(f32::NAN), 1.0);
    assert_eq!(clamp_bp_scale(f32::INFINITY), 1.0);

    // Out-of-bounds and non-finite scroll speed values clamp cleanly to [0.75, 4.0] (fallback 2.0).
    assert_eq!(clamp_scroll_speed(0.25), 0.75);
    assert_eq!(clamp_scroll_speed(0.75), 0.75);
    assert_eq!(clamp_scroll_speed(4.0), 4.0);
    assert_eq!(clamp_scroll_speed(9.5), 4.0);
    assert_eq!(clamp_scroll_speed(0.0), 2.0);
    assert_eq!(clamp_scroll_speed(-1.0), 2.0);
    assert_eq!(clamp_scroll_speed(f32::NAN), 2.0);
    assert_eq!(clamp_scroll_speed(f32::NEG_INFINITY), 2.0);

    // Stepping clamps on Left/Right and wraps on A (delta > 1) without mutating desktop zoom.
    let mut prefs = crate::app::Prefs::default();
    prefs.zoom = 1.25;
    prefs.bigpicture_scale = 0.2;
    prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, -1);
    assert_eq!(prefs.bigpicture_scale, 0.85);
    assert_eq!(prefs.zoom, 1.25);
    for expected in [1.0, 1.15, 1.25, 1.3, 1.5, 1.5] {
        prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, 1);
        assert_eq!(prefs.bigpicture_scale, expected);
        assert_eq!(prefs.zoom, 1.25);
    }
    assert_eq!(step_bp_scale(1.3, -1), 1.25);
    assert_eq!(step_bp_scale(1.25, -1), 1.15);
    prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, 2);
    assert_eq!(prefs.bigpicture_scale, 0.85);
    assert_eq!(prefs.zoom, 1.25);

    // Scroll speed stepping bounds.
    assert_eq!(step_scroll_speed(0.5, -1), 0.75);
    assert_eq!(step_scroll_speed(0.75, 1), 1.0);
    assert_eq!(step_scroll_speed(4.0, 1), 4.0);
    assert_eq!(step_scroll_speed(4.0, 2), 0.75);
}

#[test]
fn reduced_motion_themes_and_button_hints_persist_and_preserve_focus() {
    let mut prefs = crate::app::Prefs::default();
    prefs.zoom = 1.35;
    prefs.bigpicture_scale = 1.5;
    prefs.bigpicture_instant_menus = true;
    prefs.smooth_scroll = false;
    prefs.active_theme_id = Some("odin-oled".into());
    prefs.bigpicture_hints = step_button_hints(ButtonHintMode::Auto, 1);
    assert_eq!(prefs.bigpicture_hints, ButtonHintMode::Controller);
    assert_eq!(step_button_hints(ButtonHintMode::Controller, 1), ButtonHintMode::Keyboard);
    assert_eq!(step_button_hints(ButtonHintMode::Keyboard, 1), ButtonHintMode::Keyboard);
    assert_eq!(step_button_hints(ButtonHintMode::Keyboard, 2), ButtonHintMode::Auto);
    assert_eq!(step_button_hints(ButtonHintMode::Auto, -1), ButtonHintMode::Auto);

    let encoded = serde_json::to_string(&prefs).unwrap();
    let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.zoom, 1.35);
    assert_eq!(decoded.bigpicture_scale, 1.5);
    assert!(decoded.bigpicture_instant_menus);
    assert!(!decoded.smooth_scroll);
    assert_eq!(decoded.active_theme_id.as_deref(), Some("odin-oled"));
    assert_eq!(decoded.bigpicture_hints, ButtonHintMode::Controller);

    // Gamepad focus remains on the exact row across theme/hint/scale edits,
    // and recovers to the nearest surviving row if a theme-option row vanishes.
    let r0 = Id::unique(("bp-set-row", APPEARANCE, "theme-default"));
    let r1 = Id::unique(("bp-set-row", APPEARANCE, "theme-odin-oled"));
    let r_opt = Id::unique(("bp-set-row", APPEARANCE, "theme-opt-odin-oled-glow"));
    let r2 = Id::unique(("bp-set-row", APPEARANCE, "theme-reload"));
    assert_eq!(resolve_row_focus(Some(r1), &[r0, r1, r_opt, r2], Some(1)), Some(r1));
    assert_eq!(resolve_row_focus(Some(r_opt), &[r0, r1, r2], Some(2)), Some(r2));
    assert_eq!(resolve_row_focus(Some(r_opt), &[r0, r1], Some(5)), Some(r1));
    assert_eq!(resolve_row_focus(Some(r_opt), &[], Some(0)), None);
}

#[test]
fn high_scale_layout_preserves_room_and_wraps_chinese_labels_at_150_percent() {
    for (viewport_w, s) in [(1280.0_f32, 1.38_f32), (1280.0, 1.5), (1920.0, 1.5)] {
        let pad = (48.0 * s).min(viewport_w * 0.1);
        let total_w = viewport_w - 2.0 * pad;
        let nav_w = nav_column_width(total_w, s);
        let right_w = (total_w - nav_w - 30.0 * s).min(1120.0 * s);
        // Left rail stays wide enough for Chinese section labels without starving the right pane.
        assert!(nav_w >= 240.0 * s * 0.95 && nav_w <= total_w * 0.32 + 0.5);
        assert!(right_w >= total_w * 0.58, "right pane too narrow ({right_w}) at {viewport_w} / {s}");
        let val_max = choice_value_max_width(right_w, s);
        let label_room = right_w - 48.0 * s - (val_max + 66.0 * s);
        assert!(label_room >= 200.0, "label room too narrow ({label_room}) at {viewport_w} / {s}");
    }
    // Multi-line Chinese label + note at 150% expands row height instead of clipping.
    let s = 1.5_f32;
    let single_line_h = compute_row_height(26.0 * s, 0.0, false, s);
    let wrapped_cjk_h = compute_row_height(64.0 * s, 72.0 * s, true, s);
    assert!(single_line_h >= 76.0 * s);
    assert!(wrapped_cjk_h > 98.0 * s);
    assert!(wrapped_cjk_h >= 16.0 * s + 64.0 * s + 6.0 * s + 72.0 * s + 16.0 * s);
}

#[test]
fn extended_sections_preserve_existing_indices_and_add_display_and_audio() {
    let s = sections();
    assert_eq!(s[DISPLAY].1, t!("Display"));
    assert_eq!(s[AUDIO].1, t!("Audio"));
    assert_eq!(s[BLUETOOTH].1, t!("Bluetooth"));
    assert_eq!(s[INTERNET].1, t!("Internet"));
    assert_eq!(s[POWER].1, t!("Power"));
    assert_eq!(s[SECURITY].1, t!("Security"));
    assert!(s.len() >= 16);
}

#[test]
fn night_mode_schedule_persists_and_survives_toggle() {
    let mut st = SettingsState::default();
    st.night_mode.use_schedule = true;
    st.night_mode.schedule = display_ergonomics::NightModeSchedule::from_hm(21, 0, 6, 0);
    st.night_mode.color_temp_kelvin = 3400;
    st.color_engine.settings.set_vibrancy(1.3);
    st.color_engine.settings.set_temperature_k(5500);

    // Toggling Night Mode enabled must NOT clear use_schedule.
    st.night_mode.enabled = !st.night_mode.enabled;
    assert!(st.night_mode.enabled);
    assert!(st.night_mode.use_schedule);

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("aurora-disp-color-test-{unique}"));
    let path = dir.join(DISPLAY_COLOR_FILENAME);
    let payload = DisplayColorPersist {
        color_settings: st.color_engine.settings,
        night_mode: st.night_mode,
    };
    save_display_color_to_path(&path, &payload).expect("save display-color.json");
    let loaded = load_display_color_from_path(&path);
    assert!(loaded.night_mode.enabled);
    assert!(loaded.night_mode.use_schedule);
    assert_eq!(loaded.night_mode.schedule.format_window(), "21:00 - 06:00");
    assert_eq!(loaded.night_mode.color_temp_kelvin, 3400);
    assert!((loaded.color_settings.vibrancy - 1.3).abs() < 1e-3);
    assert_eq!(loaded.color_settings.temperature_k, 5500);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audio_mixer_wpctl_empty_snapshot_does_not_panic_and_clamps_ceiling() {
    let empty = audio_mixer::parse_wpctl_status("");
    assert!(empty.sinks.is_empty());
    assert!(empty.sources.is_empty());
    assert!(empty.streams.is_empty());
    let prefs = audio_mixer::AudioUiPrefs {
        ui_sounds_enabled: true,
        auto_mute_on_unplug: true,
        max_safe_volume_pct: 250,
    };
    assert_eq!(prefs.sanitized().max_safe_volume_pct, audio_mixer::MAX_SAFE_VOLUME_PCT);
}

#[test]
fn nav_row_height_meets_44px_touch_floor_at_odin_scale() {
    let s = 0.67_f32;
    assert!(steam_skin_settings::scaled_rail_row_height(s) >= 44.0);
    assert!(compute_row_height(16.0 * s, 0.0, false, s) >= 44.0);
}

#[test]
fn bluetooth_power_commands_never_touch_wifi_or_rfkill_all() {
    let rfkill = vec![
        bluez_manager::RfkillEntry {
            index: 0,
            name: "hci0".into(),
            raw_type: "Bluetooth".into(),
            kind: bluez_manager::RfkillKind::Bluetooth,
            soft_blocked: true,
            hard_blocked: false,
        },
        bluez_manager::RfkillEntry {
            index: 1,
            name: "phy0".into(),
            raw_type: "Wireless LAN".into(),
            kind: bluez_manager::RfkillKind::Wifi,
            soft_blocked: false,
            hard_blocked: false,
        },
    ];
    for enable in [true, false] {
        let cmds = bluez_manager::build_set_adapter_power_cmds(enable, &rfkill).expect("bt cmds");
        for cmd in &cmds {
            assert!(bluez_manager::validate_safe_radio_command(cmd, &rfkill).is_ok());
            assert!(!cmd.args.iter().any(|a| a == "all" || a == "wifi" || a == "wlan" || a == "1"));
        }
    }
}

#[test]
fn hardware_npu_summary_is_strictly_read_only() {
    let npu = hardware_info::ReadOnlyNpuSummary::parse_read_only(
        "active",
        "balanced",
        Some("42500"),
        Some("41000"),
        Some("39000"),
    );
    assert!(npu.is_read_only());
    assert!(!npu.writable());
}

#[test]
fn live_skin_switch_updates_ctx_temp_data_immediately_without_restart() {
    let ctx = egui::Context::default();
    let mut st = SettingsState::default();
    // Canonical default is SteamGameMode (RE-8 Part G.1).
    assert_eq!(st.skin_store.active_skin(), ActiveSkin::SteamGameMode);

    apply_live_skin_with_path(&ctx, &mut st, ActiveSkin::AuroraDefault, None);
    assert_eq!(
        ctx.data(|d| d.get_temp::<ActiveSkin>(Id::unique(ACTIVE_SKIN_CTX_KEY))),
        Some(ActiveSkin::AuroraDefault)
    );
    assert_eq!(current_active_skin(&ctx, &mut st), ActiveSkin::AuroraDefault);

    apply_live_skin_with_path(&ctx, &mut st, ActiveSkin::SteamGameMode, None);
    assert_eq!(
        ctx.data(|d| d.get_temp::<ActiveSkin>(Id::unique(ACTIVE_SKIN_CTX_KEY))),
        Some(ActiveSkin::SteamGameMode)
    );
    assert_eq!(current_active_skin(&ctx, &mut st), ActiveSkin::SteamGameMode);
}

#[test]
fn choice_arrows_are_symmetric_and_at_least_46s_wide() {
    for s in [1.0_f32, 1.25, 1.5] {
        for val_w in [16.0 * s, 90.0 * s, 220.0 * s] {
            let (left_x, val_right_x, right_x, left_hit, right_hit) =
                choice_arrow_geometry(1000.0, 120.0, 76.0 * s, val_w, s);
            let val_left_x = val_right_x - val_w;
            // Strictly symmetric distance from value edges to left/right arrow centers.
            assert!(((val_left_x - left_x) - (right_x - val_right_x)).abs() <= 1e-3);
            // Pointer/touch hit targets meet >= 46*s QoL invariant and never overlap.
            assert!(left_hit.width() >= 46.0 * s);
            assert!(right_hit.width() >= 46.0 * s);
            assert!(left_hit.right() <= right_hit.left() + 1e-3);
        }
    }
}

#[test]
fn disabled_toggle_toast_uses_explanatory_note_or_fallback() {
    assert_eq!(
        disabled_toggle_toast("Locked while Steam is running"),
        "Locked while Steam is running"
    );
    assert!(!disabled_toggle_toast("   ").is_empty());
}

#[test]
fn steam_rail_width_uses_280px_and_clamps_on_narrow_viewports() {
    // Keep the pre-W06 CI selector, not its obsolete fixed-width assumption.
    assert_eq!(steam_rail_width(1280.0, 1.0), 256.0);
    assert_eq!(steam_rail_width(1920.0, 1.0), 384.0);
    assert!(steam_rail_width(600.0, 1.0) <= 600.0 * 0.34 + 1e-3);
}

#[test]
fn inline_clock_diag_status_reflects_sync_in_progress_and_http_skew() {
    let mut bp = BigPicture::default();
    bp.clock_recovery_status = clock_recovery::ClockRecoveryStatus::SyncInProgress;
    let in_progress = format_clock_diag_status(&bp);
    assert!(in_progress.contains("NTP"));

    bp.clock_recovery_status = clock_recovery::ClockRecoveryStatus::Synced;
    bp.settings.clock_probe = Some((
        Instant::now(),
        ClockDiagSnapshot {
            timedatectl: None,
            chrony: None,
            http_utc: Some(1_800_000_000),
            status: clock_recovery::ClockRecoveryStatus::SkewDetectedViaHttpDate {
                local_utc: 1_799_999_880,
                network_utc: 1_800_000_000,
                delta_secs: -120,
            },
            checked_unix: 1_799_999_880,
        },
    ));
    let skew = format_clock_diag_status(&bp);
    assert!(skew.contains("-120s"));
    assert!(skew.contains("HTTP Date OK"));
}

#[test]
fn family_pin_controller_mut_initializes_and_locks_when_configured() {
    let mut bp = BigPicture::default();
    {
        let ctrl = bp.pin_controller_mut();
        assert!(!ctrl.is_configured());
        assert_eq!(ctrl.state(), family_pin::PinLockState::Unlocked);

        let pin = family_pin::PinCode::from_digits("1234").expect("valid 4-digit pin");
        ctrl.set_pin(&pin);
        assert!(ctrl.is_configured());
        ctrl.lock();
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
    }
    assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings));
    assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store));
}

#[test]
fn storage_entry_drive_health_and_shader_cache_breakdown_are_consistent() {
    let mount = hardware_info::StorageMountSummary {
        label: "/run/media/mmcblk0p1/SteamLibrary".into(),
        mount_point: "/run/media/mmcblk0p1/SteamLibrary".into(),
        kind: hardware_info::classify_storage_kind(std::path::Path::new(
            "/run/media/mmcblk0p1/SteamLibrary",
        )),
        total_bytes: 512_000_000_000,
        available_bytes: 256_000_000_000,
        filesystem: "btrfs".into(),
    };
    assert_eq!(mount.kind, hardware_info::StorageKind::MicroSd);
    assert_eq!(mount.health_level(), hardware_info::DriveHealthLevel::Healthy);
    let badge = mount.format_drive_health_badge(hardware_info::DisplayLocale::En);
    assert!(badge.contains("Healthy"));
    assert!(badge.contains("btrfs"));
}

#[test]
fn keyboard_and_game_recording_sections_map_to_steam_categories() {
    let s = sections();
    assert_eq!(s[KEYBOARD].1, t!("Keyboard"));
    assert_eq!(s[GAME_RECORDING].1, t!("Game Recording"));

    use steam_skin_settings::SteamSettingsCategory as C;
    assert_eq!(section_to_steam_category(GENERAL), C::General);
    assert_eq!(section_to_steam_category(LIBRARY), C::Library);
    assert_eq!(section_to_steam_category(OVERLAY), C::Overlay);
    assert_eq!(section_to_steam_category(ACCOUNT), C::Account);
    assert_eq!(section_to_steam_category(POWER), C::Power);
    assert_eq!(section_to_steam_category(SECURITY), C::Security);
    assert_eq!(section_to_steam_category(KEYBOARD), C::Keyboard);
    assert_eq!(section_to_steam_category(ACCESSIBILITY), C::Accessibility);
    assert_eq!(section_to_steam_category(GAME_RECORDING), C::GameRecording);
    assert_eq!(section_to_steam_category(CLOUD_READOUT), C::Cloud);
    assert_eq!(section_to_steam_category(FAMILY_READOUT), C::Family);
    #[cfg(target_os = "linux")]
    assert_eq!(section_to_steam_category(COMPATIBILITY), C::Compatibility);
}

#[test]
fn keyboard_settings_state_transitions_clamp_and_preserve_languages() {
    assert_eq!(step_osk_theme(OskThemePreset::SteamDeckDefault, 1), OskThemePreset::NightShift);
    assert_eq!(step_osk_theme(OskThemePreset::OdinDark, 2), OskThemePreset::SteamDeckDefault);
    assert_eq!(step_osk_position(OskPositionMode::AutoAvoidFocus, 1), OskPositionMode::DockBottom);
    assert_eq!(step_osk_position(OskPositionMode::DockTop, 2), OskPositionMode::AutoAvoidFocus);

    assert_eq!(step_osk_scale_pct(75, -1), 75);
    assert_eq!(step_osk_scale_pct(100, 1), 105);
    assert_eq!(step_osk_scale_pct(125, 1), 125);
    assert_eq!(step_osk_opacity_pct(60, -1), 60);
    assert_eq!(step_osk_opacity_pct(90, 1), 95);
    assert_eq!(step_osk_opacity_pct(100, 1), 100);
    assert_eq!(step_osk_trackpad_sensitivity_pct(50, -1), 50);
    assert_eq!(step_osk_trackpad_sensitivity_pct(100, 1), 125);
    assert_eq!(step_osk_trackpad_sensitivity_pct(200, 1), 200);

    let mut prefs = OskPreferences::default();
    assert!(prefs.toggle_language(OskInputLanguage::RuRu));
    assert!(prefs.enabled_languages.contains(&OskInputLanguage::RuRu));
    assert!(prefs.toggle_language(OskInputLanguage::RuRu));
    assert!(!prefs.enabled_languages.contains(&OskInputLanguage::RuRu));
    assert!(prefs.toggle_language(OskInputLanguage::EnUsQwerty));
    // Final remaining language cannot be disabled.
    assert!(!prefs.toggle_language(OskInputLanguage::ZhCnPinyin));
    assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::ZhCnPinyin]);
}

#[test]
fn w201_recording_slider_focus_and_activation_are_inert() {
    // Navigation onto/away from the row has no edit intent, even if an
    // old step or an overlapping arrow response is present in that frame.
    for dir in [Some(Dir::Down), Some(Dir::Up)] {
        for pending in [None, Some(-1), Some(1)] {
            for arrows in [(false, false), (true, false), (false, true)] {
                assert_eq!(recording_slider_input_delta(dir, pending, arrows, (false, false)), None);
            }
        }
    }
    // Activation/body click has no directed tap or D-pad step.
    assert_eq!(recording_slider_input_delta(None, None, (false, false), (false, false)), None);
    // A horizontal key entering from the rail is not an edit to the new row.
    assert_eq!(recording_slider_input_delta(Some(Dir::Right), None, (false, false), (false, false)), None);
    assert_eq!(recording_slider_input_delta(Some(Dir::Left), Some(1), (false, false), (false, false)), None);
}

#[test]
fn w201_recording_slider_edits_only_the_selected_direction_once() {
    let no_tap = (false, false);
    let middle = (false, false);
    let mut quota = 8;
    let mut writes = 0;
    for (dir, pending, want) in [
        (Some(Dir::Down), None, 8),
        (Some(Dir::Left), Some(-1), 4),
        (Some(Dir::Down), None, 4),
        (None, None, 4),
        (Some(Dir::Right), Some(1), 8),
    ] {
        if let Some(delta) = recording_slider_input_delta(dir, pending, no_tap, middle) {
            quota = step_recording_storage_gb(quota, delta);
            writes += 1;
        }
        assert_eq!(quota, want);
    }
    assert_eq!(writes, 2);
    assert_eq!(recording_slider_input_delta(None, None, (true, false), middle), Some(-1));
    assert_eq!(recording_slider_input_delta(None, None, (false, true), middle), Some(1));
    assert_eq!(recording_slider_input_delta(None, None, (true, true), middle), None);
    assert_eq!(recording_slider_input_delta(Some(Dir::Left), Some(-1), no_tap, (true, false)), None);
    assert_eq!(recording_slider_input_delta(Some(Dir::Right), Some(1), no_tap, (false, true)), None);
}

#[test]
fn game_recording_and_charge_limit_state_transitions_clamp_cleanly() {
    use recording::{RecordingMode, RecordingQuality};
    assert_eq!(step_recording_mode(RecordingMode::Off, 1), RecordingMode::Manual);
    assert_eq!(step_recording_mode(RecordingMode::Manual, 1), RecordingMode::Background);
    assert_eq!(step_recording_mode(RecordingMode::Background, 1), RecordingMode::Background);
    assert_eq!(step_recording_mode(RecordingMode::Background, 2), RecordingMode::Off);
    assert_eq!(recording_mode_label(RecordingMode::Off), t!("Off"));
    assert_eq!(recording_mode_label(RecordingMode::Manual), t!("Manual recording"));
    assert_eq!(recording_mode_label(RecordingMode::Background), t!("Background recording"));

    assert_eq!(step_recording_quality(RecordingQuality::Low, 1), RecordingQuality::Medium);
    assert_eq!(step_recording_quality(RecordingQuality::Medium, 1), RecordingQuality::High);
    assert_eq!(step_recording_quality(RecordingQuality::High, 2), RecordingQuality::Low);
    assert_eq!(recording_quality_label(RecordingQuality::Low), t!("Low"));
    assert_eq!(recording_quality_label(RecordingQuality::Medium), t!("Normal"));
    assert_eq!(recording_quality_label(RecordingQuality::High), t!("High"));

    assert_eq!(step_recording_buffer_minutes(5, -1), 5);
    assert_eq!(step_recording_buffer_minutes(30, 1), 45);
    assert_eq!(step_recording_buffer_minutes(120, 1), 120);
    assert_eq!(step_recording_storage_gb(1, -1), 1);
    assert_eq!(step_recording_storage_gb(16, 1), 32);
    assert_eq!(step_recording_storage_gb(64, 1), 64);

    assert_eq!(step_charge_limit_pct(60, -1), 60);
    assert_eq!(step_charge_limit_pct(80, 1), 85);
    assert_eq!(step_charge_limit_pct(100, 1), 100);
}

#[test]
fn fps_overlay_contrast_never_suppresses_native_settings_reference() {
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let mut bp = BigPicture::default();
    bp.settings.accessibility_loaded = true;
    bp.settings.accessibility_cfg = accessibility::AccessibilityConfig::default();
    let mut prefs = crate::app::Prefs::default();
    prefs.bigpicture_scale = 1.0;
    prefs.fps_high_contrast = true;
    let acc = bp.settings.ensure_accessibility_loaded();
    assert_eq!(super::super::publish_decky_live_accessibility_keys(&ctx, &prefs, acc).1, false);
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(settings_reference_accessible(&mut bp, ui));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let metrics = crate::bigpicture::steam_ui::settings_paint::launcher_shell_metrics(
            screen, screen, 1.765, 1.0, 1.0, steam_settings_reference_scale(1.0),
        ).unwrap();
        assert_eq!(steam_rail_width(screen.width(), metrics.rail_scale), 384.0);
    });
    textures.finish(&mut out);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_theme_css"), "cached-css".to_owned()));
    prefs.fps_high_contrast = false;
    assert!(!super::super::publish_decky_live_accessibility_keys(&ctx, &prefs,
        bp.settings.ensure_accessibility_loaded()).1);
    assert_eq!(ctx.data(|d| d.get_temp::<String>(Id::unique("aurora_decky_live_theme_css"))).as_deref(), Some("cached-css"));
    bp.settings.accessibility_cfg.high_contrast = true;
    assert!(super::super::publish_decky_live_accessibility_keys(&ctx, &prefs,
        bp.settings.ensure_accessibility_loaded()).1);
    assert!(ctx.data(|d| d.get_temp::<String>(Id::unique("aurora_decky_live_theme_css"))).is_none());
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(!settings_reference_accessible(&mut bp, ui));
    });
    textures.finish(&mut out);
}

#[test]
fn active_color_pass_plan_loads_accessibility_without_clobbering_merged_decky_keys() {
    let ctx = egui::Context::default();
    let mut settings = SettingsState::default();
    settings.accessibility_loaded = true;
    settings.accessibility_cfg = accessibility::AccessibilityConfig {
        high_contrast: true,
        reduced_motion: false,
        ui_text_scale_pct: 125,
        colorblind_mode: accessibility::ColorblindFilterMode::Deuteranopia,
        colorblind_strength: 1.0,
        ..Default::default()
    };
    settings.color_loaded = true;

    let mut prefs = crate::app::Prefs::default();
    prefs.bigpicture_instant_menus = true;
    prefs.fps_high_contrast = false;
    prefs.bigpicture_scale = 1.0;

    let published = super::super::publish_decky_live_accessibility_keys(
        &ctx,
        &prefs,
        settings.ensure_accessibility_loaded(),
    );
    assert_eq!(published, (true, true, 125));
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique("aurora_decky_live_theme_css"), "cached-css".to_owned());
    });

    let plan = settings.active_color_pass_plan(&ctx, "12:00");
    assert!(
        matches!(plan, color_pass::ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0),
        "expected active Deuteranopia plan, got {plan:?}"
    );

    let (rm, hc, sc, css) = ctx.data(|d| {
        (
            d.get_temp::<bool>(Id::unique("aurora_decky_live_reduced_motion")),
            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")),
            d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct")),
            d.get_temp::<String>(Id::unique("aurora_decky_live_theme_css")),
        )
    });
    assert_eq!(rm, Some(true));
    assert_eq!(hc, Some(true));
    assert_eq!(sc, Some(125));
    assert_eq!(css.as_deref(), Some("cached-css"));
}

#[test]
fn family_pin_rows_includes_remove_pin_only_when_configured_and_unlocked() {
    let mut bp = BigPicture::default();
    // Unconfigured -> no Remove PIN button.
    let rows_unconfigured = family_pin_rows(&mut bp, "test-pin");
    assert!(!rows_unconfigured.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));

    // Configured & Unlocked -> Remove PIN button present.
    let pin = family_pin::PinCode::from_digits("2468").expect("valid pin");
    bp.pin_controller_mut().set_pin(&pin);
    let rows_unlocked = family_pin_rows(&mut bp, "test-pin");
    assert!(rows_unlocked.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));

    // Locked -> Remove PIN button hidden until unlocked.
    bp.pin_controller_mut().lock();
    let rows_locked = family_pin_rows(&mut bp, "test-pin");
    assert!(!rows_locked.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));
}

#[test]
fn power_sleep_policy_contract_round_trip_clamping_and_atomic_save() {
    let def = PowerSleepPolicy::default();
    assert_eq!(def.version, 1);
    assert_eq!(def.ac_sleep_mins, 0);
    assert_eq!(def.battery_sleep_mins, 15);
    assert_eq!(def.ac_dim_mins, 0);
    assert_eq!(def.battery_dim_mins, 5);
    assert!(def.inhibit_during_activity);
    assert_eq!(def.inhibit_what, display_ergonomics::KeepAliveWhat::IdleAndSleep);

    let raw = r#"{
        "version": 99,
        "ac_sleep_mins": 999,
        "battery_sleep_mins": 30,
        "ac_dim_mins": 500,
        "battery_dim_mins": 10,
        "inhibit_during_activity": false,
        "inhibit_what": "bogus",
        "unknown_future_field": true
    }"#;
    let parsed: PowerSleepPolicy = serde_json::from_str::<PowerSleepPolicy>(raw)
        .expect("parse power_sleep_policy.json")
        .sanitized();
    assert_eq!(parsed.version, 99);
    assert_eq!(parsed.ac_sleep_mins, POWER_SLEEP_MAX_MINS);
    assert_eq!(parsed.battery_sleep_mins, 30);
    assert_eq!(parsed.ac_dim_mins, POWER_SLEEP_MAX_MINS);
    assert_eq!(parsed.battery_dim_mins, 10);
    assert!(!parsed.inhibit_during_activity);
    assert_eq!(parsed.inhibit_what, display_ergonomics::KeepAliveWhat::IdleAndSleep);

    let idle_only = PowerSleepPolicy {
        inhibit_what: display_ergonomics::KeepAliveWhat::Idle,
        ..Default::default()
    }
    .sanitized();
    assert_eq!(idle_only.inhibit_what, display_ergonomics::KeepAliveWhat::Idle);

    // Atomic write + read round-trip to temp path.
    let dir = std::env::temp_dir().join(format!(
        "aurora-power-sleep-policy-test-{}",
        std::process::id()
    ));
    let path = dir.join(POWER_SLEEP_POLICY_FILENAME);
    let custom = PowerSleepPolicy {
        version: 1,
        ac_sleep_mins: 0,
        battery_sleep_mins: 30,
        ac_dim_mins: 15,
        battery_dim_mins: 5,
        inhibit_during_activity: true,
        inhibit_what: display_ergonomics::KeepAliveWhat::IdleAndSleep,
    };
    custom.save_to_path(&path).expect("save power_sleep_policy.json");
    let loaded = PowerSleepPolicy::read_preference(&path)
        .expect("read saved power_sleep_policy.json")
        .expect("saved power_sleep_policy.json exists");
    assert_eq!(loaded, custom);
    let _ = std::fs::remove_dir_all(&dir);

    // Preset stepping and label formatting.
    assert_eq!(step_power_sleep_preset(0, 1), 5);
    assert_eq!(step_power_sleep_preset(5, -1), 0);
    assert_eq!(step_power_sleep_preset(60, 1), 60);
    assert_eq!(format_power_sleep_mins(0, false), t!("Never sleep"));
    assert_eq!(format_power_sleep_mins(0, true), t!("Never dim"));
}

#[test]
fn active_color_pass_plan_gates_dock_hdr_on_docked_mode() {
    let ctx = egui::Context::default();
    let mut settings = SettingsState::default();
    settings.color_loaded = true;
    settings.accessibility_loaded = true;
    settings.night_mode.enabled = true;
    settings.night_mode.use_schedule = false;
    settings.night_mode.color_temp_kelvin = 3400;

    let mut dock = dock_profile::DockStateMachine::with_defaults();
    let dp_hdr = [dock_profile::ExternalDisplayProbe {
        connector_id: "DP-1".into(),
        connected: true,
        mode: Some(dock_profile::DisplayMode::new(2560, 1440, 120)),
        hdr_active: true,
    }];
    let _ = dock.reconcile_hotplug(&dp_hdr);
    settings.dock_machine = Some(dock);

    assert_eq!(
        settings.active_color_pass_plan(&ctx, "12:00"),
        color_pass::ColorPassPlan::BypassedForHdr
    );

    // Undock -> Handheld SDR must resume Tier-2 color pass instead of staying HDR-bypassed.
    let _ = settings
        .dock_machine
        .as_mut()
        .expect("dock machine")
        .reconcile_hotplug(&[]);
    assert!(matches!(
        settings.active_color_pass_plan(&ctx, "12:00"),
        color_pass::ColorPassPlan::Tier2ViewportOverlay {
            tint_rgba: [_, _, _, a],
            ..
        } if a > 0
    ));

    // Re-dock on DP-1 -> saved per-connector HDR flag re-engages BypassedForHdr.
    let dp_redock = [dock_profile::ExternalDisplayProbe {
        connector_id: "DP-1".into(),
        connected: true,
        mode: Some(dock_profile::DisplayMode::new(2560, 1440, 120)),
        hdr_active: false,
    }];
    let _ = settings
        .dock_machine
        .as_mut()
        .expect("dock machine")
        .reconcile_hotplug(&dp_redock);
    assert_eq!(
        settings.active_color_pass_plan(&ctx, "12:00"),
        color_pass::ColorPassPlan::BypassedForHdr
    );
}

#[test]
fn dock_scaling_label_covers_all_variants() {
    let mut seen = std::collections::HashSet::new();
    for mode in dock_profile::ScalingMode::ALL {
        let label = dock_scaling_label(mode);
        assert!(!label.is_empty());
        assert!(seen.insert(label), "duplicate scaling label: {label}");
    }
    assert_eq!(seen.len(), dock_profile::ScalingMode::ALL.len());
}

#[test]
fn leading_info_top_reveal_and_wrapped_row_height() {
    let first_id = Id::unique("rec-mode");
    let second_id = Id::unique("rec-quality");
    let first_row = Some((first_id, 106.0, 178.0));

    // Returning focus to first_row with a leading Row::Info above it reveals from 0.0
    // when 0.0..=bottom fits in the viewport, so the scroller returns all the way to 0.0.
    let adjusted = adjust_first_row_reveal(Some((106.0, 178.0)), Some(first_id), first_row, 520.0);
    assert_eq!(adjusted, Some((0.0, 178.0)));
    let mut bp = BigPicture::default();
    let sc = bp.scroller("rows");
    sc.target = 200.0;
    let (a, b) = adjusted.expect("adjusted span");
    sc.reveal(a, b, 520.0, 20.0);
    assert_eq!(sc.target, 0.0);

    // If leading info rows exceed the viewport, keep the original first_row span.
    assert_eq!(
        adjust_first_row_reveal(Some((480.0, 560.0)), Some(first_id), Some((first_id, 480.0, 560.0)), 520.0),
        Some((480.0, 560.0))
    );

    // Non-first rows and paused/manual scroll (None) remain unchanged.
    assert_eq!(
        adjust_first_row_reveal(Some((188.0, 260.0)), Some(second_id), first_row, 520.0),
        Some((188.0, 260.0))
    );
    assert_eq!(adjust_first_row_reveal(None, Some(first_id), first_row, 520.0), None);

    // Wrapped SteamOS Row::Info height enforces the standard floor and expands for multi-line text.
    let min_h = SettingsPageLayout::steam_wrapped_info_row_height(10.0, 10.0, 1.0);
    assert!(min_h >= steam_skin_settings::STANDARD_ROW_HEIGHT);
    let two_line_h = SettingsPageLayout::steam_wrapped_info_row_height(20.0, 42.0, 1.0);
    assert_eq!(two_line_h, 20.0 + 6.0 + 42.0 + 24.0);
    let three_line_h = SettingsPageLayout::steam_wrapped_info_row_height(20.0, 63.0, 1.0);
    assert!(three_line_h > two_line_h);
}

mod w183_controller_hub_tests {
    use super::*;
    use client::pads::templates::ControllerTemplateId as Template;

    #[test]
    fn w200_gap2_system_preserves_update_group_before_session_clock() {
        let fact = |name: &str| Row::Info { label: name.into(), value: String::new() };
        let mut rows = vec![fact("language"), Row::SystemGroupHeading { group: SystemGroup::Updates },
            fact("policy"), fact("owner"), Row::SystemGroupHeading { group: SystemGroup::Device }, fact("battery")];
        let slot = gap2_system_clock_slot(&rows);
        assert_eq!(slot, 4);
        rows.insert(slot, gap2_timezone_row(0));
        assert!(matches!(&rows[3], Row::Info { label, .. } if label == "owner"));
        assert!(matches!(&rows[4], Row::Choice { key, .. } if key == "sys-launcher-clock-zone"));
        assert!(matches!(&rows[5], Row::SystemGroupHeading { group: SystemGroup::Device }));
        assert_eq!(gap2_system_clock_slot(&[fact("language"), fact("other")]), 1);
        assert_eq!(gap2_system_clock_slot(&[]), 0);
    }

    #[test]
    fn w201_gap2_reference_navigation_reaches_clock_after_update_facts() {
        let fact = |name: &str| Row::Info { label: name.to_owned(), value: format!("value:{name}") };
        let mut rows = system_update_summary_rows(vec![fact("battery"), fact("wifi")], 1,
            fact("policy"), [fact("repo"), fact("branch"), fact("archive"), fact("pending"), fact("owner")],
            true, true);
        rows.insert(0, fact("language"));
        insert_gap2_clock(&mut rows, 4);

        // Follow Settings -> System -> content down from language: decorative
        // section headings are not focus stops. All real facts still appear once.
        let stops: Vec<&str> = rows.iter().filter_map(|r| match r {
            Row::Info { label, value } => { assert_eq!(*value, format!("value:{label}")); Some(label.as_str()) },
            Row::Choice { key, step, .. } => {
                assert_eq!(step.menu.as_ref().unwrap().selected, Some(4));
                Some(key.as_str())
            }
            Row::SystemGroupHeading { .. } => None,
            _ => panic!("unexpected action in system update/clock projection"),
        }).collect();
        assert_eq!(stops, ["language","policy","owner","archive","pending","sys-launcher-clock-zone",
            "battery","wifi","repo","branch"]);
        let groups: Vec<_> = rows.iter().filter_map(|r| match r {
            Row::SystemGroupHeading { group } => Some(*group), _ => None,
        }).collect();
        assert_eq!(groups, [SystemGroup::Updates, SystemGroup::ClientPackage, SystemGroup::Clock, SystemGroup::Device]);
        // Ungrouped profiles preserve W200: clock follows language with no new heading.
        let mut plain = vec![fact("language"), fact("device")];
        insert_gap2_clock(&mut plain, 0);
        assert!(matches!(&plain[..], [Row::Info { .. }, Row::Choice { .. }, Row::Info { .. }]));
    }

    #[test]
    fn w201_gap2_measured_cards_grow_without_clipping_wrapped_content() {
        assert!((gap2_system_card_height(89.0, 1.9, false) - 121.6).abs() < 0.01);
        assert!((gap2_system_card_height(122.0, 1.9, true) - 182.4).abs() < 0.01);
        assert_eq!(gap2_system_card_height(220.0, 1.9, true), 220.0);
    }

    #[test]
    fn w194_gap2_clock_respects_system_half_hours_and_midnight() {
        assert_eq!(gap2_clock_at(0, 86_399), None);
        assert_eq!(gap2_clock_at(usize::MAX, 0), None);
        assert_eq!(gap2_clock_at(1, 0).as_deref(), Some("00:00"));
        assert_eq!(gap2_clock_at(2, 0).as_deref(), Some("06:30"));
        assert_eq!(gap2_clock_at(4, 20 * 3600 + 59 * 60).as_deref(), Some("04:59"));
        assert_eq!(gap2_clock_at(4, u64::MAX), gap2_clock_at(5, u64::MAX));
    }

    #[test]
    fn w194_gap2_timezone_exposes_selected_value_and_help_restores_focus() {
        let Row::Choice { key, value, step, .. } = gap2_timezone_row(4) else { panic!("clock choice") };
        let menu = step.menu.expect("real local choice menu");
        assert_eq!(key, "sys-launcher-clock-zone");
        assert_eq!(menu.selected, Some(4));
        assert_eq!(menu.entries[4].1, value);
        let ctx = egui::Context::default(); let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        open_hub(&mut bp);
        bp.scroller("rows").pos = 73.0;
        bp.scroller("rows").target = 86.0;
        enter_hub_pane(&mut bp, HubPane::Help);
        assert_eq!(bp.settings.controller_hub.as_ref().unwrap().pane, HubPane::Help);
        assert!(hub_rows(HubProfile::SteamOs, HubPane::Help, Template::default(), &Default::default())
            .iter().skip(1).all(|r| matches!(r, Row::Info{..})));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(GAP2_HUB_HELP)));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (73.0, 86.0));
    }

    #[test]
    fn w183_controller_overview_contains_profile_layout_and_quick_routes() {
        let rows = hub_rows(HubProfile::Xbox, HubPane::Overview, Template::default(), &Default::default());
        assert!(matches!(&rows[0], Row::Button{key,..} if key == HUB_BACK));
        assert!(matches!(&rows[1], Row::Choice{value,step,..} if value == "Xbox" && step.menu.as_ref().unwrap().entries.len()==2));
        assert!(matches!(&rows[2], Row::Button{key,..} if key==HUB_LAYOUT));
        assert!(matches!(&rows[3], Row::Button{key,..} if key==HUB_QUICK));
    }

    #[test]
    fn w183_quick_settings_use_real_state_and_do_not_show_xbox_switch_on_steamos() {
        let mut cfg = client::ControllerSettings::default();
        cfg.families.xbox = false;
        cfg.calibration.gyro_enabled = true;
        let xbox = hub_rows(HubProfile::Xbox, HubPane::Quick, Template::default(), &cfg);
        let deck = hub_rows(HubProfile::SteamOs, HubPane::Quick, Template::default(), &cfg);
        assert!(xbox.iter().any(|r| matches!(r,Row::Toggle{key,on:false,..} if key=="ctrl-hub-xbox")));
        assert!(!deck.iter().any(|r| matches!(r,Row::Toggle{key,..} if key=="ctrl-hub-xbox")));
        assert!(deck.iter().any(|r| matches!(r,Row::Toggle{key,on:true,..} if key=="ctrl-hub-gyro")));
    }

    #[test]
    fn w183_controller_hub_back_restores_the_correct_focus_and_scroll_at_both_levels() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.settings.last_row_index = Some(3);
        bp.scroller("rows").pos = 64.0;
        let root_rows = settings_rows_for_skin(&bp, Vec::new(), true);
        assert!(root_rows.iter().any(|r| matches!(r, Row::Button {key,..} if key==HUB_ENTRY)));
        open_hub(&mut bp);
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_BACK)));
        bp.scroller("rows").pos = 32.0;
        enter_hub_pane(&mut bp, HubPane::Quick);
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_QUICK)));
        assert_eq!(bp.scroller("rows").pos, 32.0);
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_ENTRY)));
        assert_eq!(bp.scroller("rows").pos, 64.0);
    }

    #[test]
    fn w186_controller_inventory_has_all_routes_and_child_pages_are_exclusive() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let root = settings_rows_for_skin(&bp, Vec::new(), true);
        let keys: Vec<_> = root.iter().filter_map(|r| match r {
            Row::Button { key, .. } => Some(key.as_str()), _ => None,
        }).collect();
        assert_eq!(keys, [CONTROLLER_CALIBRATION_ENTRY, HUB_ENTRY,
                          panel_entry(ControllerPanel::GUIDE), panel_entry(ControllerPanel::WIZARD)]);
        open_hub(&mut bp);
        assert!(!open_controller_panel(&mut bp, ControllerPanel::GUIDE));
        assert!(consume_active_settings_back(&mut bp));
        assert!(open_controller_panel(&mut bp, ControllerPanel::GUIDE));
        open_hub(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert!(navigate_controller_panel(&mut bp, true));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(current_controller_panel(&bp), Some(ControllerPanel::GUIDE));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(current_controller_panel(&bp), None);
    }

    #[test]
    fn w183_layout_previews_all_builtin_bindings_without_an_app_id() {
        let locale = i18n::language().code();
        let expected_menu: Vec<_> = Template::ALL.iter().enumerate()
            .map(|(i, t)| (i.to_string(), t.name(locale).to_owned())).collect();
        for (index, t) in Template::ALL.into_iter().enumerate() {
            let rows = hub_rows(HubProfile::SteamOs, HubPane::Layout, t, &Default::default());
            let template = t.template();
            // Cloud status and the path to local saved layouts are read-only,
            // not another template option or a fake per-game Apply button.
            assert_eq!(rows.len(), 6 + template.bindings.len());
            assert!(matches!(&rows[0], Row::Button { key, .. } if key == HUB_BACK));
            let Row::Choice { key, value, at_start, at_end, step, .. } = &rows[1] else {
                panic!("read-only preview selector missing");
            };
            assert_eq!(key, "ctrl-hub-template");
            assert_eq!(value, t.name(locale));
            assert_eq!(*at_start, index == 0);
            assert_eq!(*at_end, index + 1 == Template::ALL.len());
            let options = step.menu.as_ref().expect("all built-in preview choices");
            assert_eq!(options.entries, expected_menu);
            assert_eq!(options.selected, Some(index));
            assert!(matches!(&rows[2], Row::Info { label, value }
                if label == t!("Layout description") && value == template.description(locale)));
            for (row, binding) in rows[3..3 + template.bindings.len()].iter().zip(&template.bindings) {
                let expected_value = super::super::controller::layout_preview_binding_value(binding);
                let debug_mode = format!("{:?}", binding.mode);
                let debug_leaked = binding.mode != client::pads::templates::BindingMode::Disabled
                    && expected_value.contains(&debug_mode);
                assert!(matches!(row, Row::Info { label, value }
                    if label == binding.source.label(locale)
                        && value == &expected_value
                        && !debug_leaked));
            }
            let tail = &rows[3 + template.bindings.len()..];
            assert!(matches!(&tail[0], Row::Info { label, value }
                if label == t!("Controller layout cloud sync")
                    && value == t!("Local layouts only; upload and restore are not supported.")));
            assert!(matches!(&tail[1], Row::Info { label, value }
                if label == t!("Saved Layouts") && value == &format!("{} → {} → {} → {} → {}",
                    t!("Game"), t!("Controller"), t!("Browse Layouts"), t!("Local Layouts"), t!("Saved Layouts"))));
            assert!(matches!(&tail[2], Row::Toggle { key, enabled: true, .. }
                if key == "ctrl-hub-face-layout"));
        }
    }

    #[test]
    fn m29i_global_layout_preview_translates_all_templates_across_five_locales_and_preserves_unknown_tokens() {
        use client::pads::templates::{BindingMode, InputBinding, InputSource};

        struct LangGuard(i18n::Lang);
        impl Drop for LangGuard {
            fn drop(&mut self) {
                i18n::set_language(self.0);
            }
        }
        let _guard = LangGuard(i18n::language());

        const RAW_KNOWN_TOKENS: [&str; 7] = [
            "right_stick_click",
            "mouse_left",
            "mouse_right",
            "camera_reset",
            "left_shift",
            "space_enter_esc_tab",
            "enter_back_tab_refresh",
        ];

        for lang in i18n::Lang::ALL {
            i18n::set_language(lang);
            let locale = lang.code();
            for t in Template::ALL {
                let rows = hub_rows(HubProfile::SteamOs, HubPane::Layout, t, &Default::default());
                let template = t.template();
                assert_eq!(rows.len(), 6 + template.bindings.len(), "row count for {t:?} in {locale}");
                let action_keys: Vec<_> = rows.iter().filter_map(|r| match r {
                    Row::Button { key, .. } | Row::Choice { key, .. } | Row::Toggle { key, .. } => Some(key.as_str()),
                    _ => None,
                }).collect();
                assert_eq!(action_keys, [HUB_BACK, "ctrl-hub-template", "ctrl-hub-face-layout"]);
                for (row, binding) in rows[3..3 + template.bindings.len()].iter().zip(&template.bindings) {
                    let Row::Info { label, value } = row else {
                        panic!("expected read-only info row for {t:?} {:?}", binding.source);
                    };
                    assert_eq!(label, binding.source.label(locale));
                    let expected = super::super::controller::layout_preview_binding_value(binding);
                    assert_eq!(value, &expected);
                    assert!(!value.trim().is_empty());
                    if binding.mode != BindingMode::Disabled {
                        assert!(
                            !value.contains(&format!("{:?}", binding.mode)),
                            "debug BindingMode leaked in {locale}: {value}"
                        );
                    }
                    for token in RAW_KNOWN_TOKENS {
                        assert!(
                            !value.contains(token),
                            "raw click_action token `{token}` leaked in {locale}: {value}"
                        );
                    }
                }
            }
            // Verify explicit locale-sensitive mode and click-action translations.
            assert_eq!(
                super::super::controller::layout_preview_binding_value(
                    &InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove)
                ),
                t!("Movement")
            );
            assert_eq!(
                super::super::controller::layout_preview_binding_value(
                    &InputBinding::new(InputSource::RightTrackpad, BindingMode::AsMouse, Some("mouse_left"), None)
                ),
                format!("{} · {}", t!("Mouse"), t!("Left mouse button"))
            );
            assert_eq!(
                super::super::controller::layout_preview_binding_value(
                    &InputBinding::simple(InputSource::FaceButtons, BindingMode::GameNativeDefault)
                ),
                t!("Game actions")
            );
        }

        // Synthetic click / no-click / unknown / sanitized / blank token cases.
        i18n::set_language(i18n::Lang::English);
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove)
            ),
            "Movement"
        );
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::new(InputSource::RightTrackpad, BindingMode::JoystickCamera, Some("right_stick_click"), Some(100))
            ),
            "Camera · Right Stick Click"
        );
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::new(InputSource::RightTrackpad, BindingMode::AsMouse, Some("mouse_right"), None)
            ),
            "Mouse · Right mouse button"
        );
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::new(InputSource::RightTrackpad, BindingMode::JoystickCamera, Some("custom_chord_trigger"), None)
            ),
            "Camera · custom_chord_trigger"
        );
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::new(InputSource::RightTrackpad, BindingMode::JoystickCamera, Some("  \u{202e}custom_token\n "), None)
            ),
            "Camera · custom_token"
        );
        assert_eq!(
            super::super::controller::layout_preview_binding_value(
                &InputBinding::new(InputSource::RightTrackpad, BindingMode::JoystickCamera, Some("  \u{202e}\t "), None)
            ),
            "Camera"
        );
    }

    #[test]
    fn m29i_global_layout_preview_ab_navigation_and_scroll_stable_at_100_125_150_zoom() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        for zoom in [1.0_f32, 1.25, 1.5] {
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.scroller("rows").pos = 48.0 * zoom;
            bp.scroller("rows").target = 48.0 * zoom;

            // A: Controller root -> Controller hub Overview -> Button layout preview.
            open_hub(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_BACK)));
            bp.scroller("rows").pos = 24.0 * zoom;
            bp.scroller("rows").target = 24.0 * zoom;
            enter_hub_pane(&mut bp, HubPane::Layout);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.settings.controller_hub.as_ref().map(|h| h.pane), Some(HubPane::Layout));
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_BACK)));

            // Layout measurement of every translated binding preview row at 100/125/150% scale.
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
            let content_width = 920.0;
            for t in Template::ALL {
                if let Some(hub) = bp.settings.controller_hub.as_mut() {
                    hub.template = t;
                }
                let rows = hub_rows(HubProfile::SteamOs, HubPane::Layout, t, &Default::default());
                let binding_count = t.template().bindings.len();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    for row in &rows[3..3 + binding_count] {
                        let Row::Info { label, value } = row else {
                            panic!("expected read-only binding preview row");
                        };
                        let layout = layout_steam_system_status(ui.painter(), label, value, content_width, zoom);
                        assert!(layout.height.is_finite() && layout.height > 0.0);
                        let value_galley = layout.value.as_ref().expect("rendered preview value");
                        assert_eq!(value_galley.job.text, *value);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }

            // B: Layout preview -> Overview restores HUB_LAYOUT focus and scroll.
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.settings.controller_hub.as_ref().map(|h| h.pane), Some(HubPane::Overview));
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_LAYOUT)));
            assert!((bp.scroller("rows").pos - 24.0 * zoom).abs() < 0.01);

            // B: Overview -> Controller root restores HUB_ENTRY focus and scroll.
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert!(bp.settings.controller_hub.is_none());
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_ENTRY)));
            assert!((bp.scroller("rows").pos - 48.0 * zoom).abs() < 0.01);
        }
    }

    #[test]
    fn w51_layout_preview_cloud_status_is_read_only_and_global_toggle_uses_real_cfg() {
        for profile in [HubProfile::SteamOs, HubProfile::Xbox] {
            for nintendo_layout in [false, true] {
                let mut cfg = client::ControllerSettings::default();
                cfg.calibration.nintendo_layout = nintendo_layout;
                let rows = hub_rows(profile, HubPane::Layout, Template::default(), &cfg);
                let info_count = rows.iter().filter(|row| matches!(row, Row::Info { label, value }
                    if label == t!("Controller layout cloud sync")
                        && value == t!("Local layouts only; upload and restore are not supported."))).count();
                assert_eq!(info_count, 1);
                let actions: Vec<_> = rows.iter().filter_map(|r| match r {
                    Row::Button { key, .. } | Row::Choice { key, .. } | Row::Toggle { key, .. } => Some(key.as_str()),
                    _ => None,
                }).collect();
                assert_eq!(actions, [HUB_BACK, "ctrl-hub-template", "ctrl-hub-face-layout"]);
                assert!(matches!(rows.last(), Some(Row::Toggle { key, label, on, enabled: true, .. })
                    if key == "ctrl-hub-face-layout"
                        && label == t!("Nintendo face-button layout (global)") && *on == nintendo_layout));
            }
        }
    }
}

mod w195_gap4_settings {
    use super::*;
    use crate::bigpicture::steam_ui::gap5_geometry::Menu;
    #[test]
    fn w195_gap4_sheet_is_scoped_to_live_ids() {
        let id = |s, key| Id::unique(("bp-set-row", s, key));
        assert_eq!(gap4_menu(SYSTEM,id(SYSTEM,"gen-lang")),Some(Menu::Language));
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-resolution")),Some(Menu::Resolution));
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-dock-mode")),Some(Menu::Resolution));
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-max-game-resolution")),Some(Menu::Resolution));
        assert_eq!(gap4_menu(GENERAL,id(GENERAL,"gen-lang")),None);
        assert_eq!(gap4_menu(DISPLAY,id(SYSTEM,"gen-lang")),None);
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-refresh-rate")),None);
    }

    #[test]
    fn w195_gap4_color_moves_as_a_group_without_unlocking_manual_resolution() {
        let current = dock_profile::OutputMode { width: 1920, height: 1080, mhz: 60000 };
        let observed = w24_mode_snapshot(7, current, true);
        let unavailable = display::unavailable_display_modes();
        for (snap, known) in [(&observed, true), (&unavailable, false)] {
            let mut rows = Vec::from(display_resolution_rows(crate::app::DisplayResolutionPrefs {
                automatic: true, ..Default::default()
            }, snap, false));
            rows.push(hub_button(DISPLAY_COLOR_DISCLOSURE, "Color", act(|_,_,_| {})));
            rows.push(hub_button("disp-color-reset", "Reset", act(|_,_,_| {})));
            // Re-projecting an already ordered list must preserve all five keys.
            for _ in 0..2 {
                gap4_display_order(&mut rows);
                assert_eq!(rows.len(), 5);
                assert!(matches!(&rows[0], Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE));
                assert!(matches!(&rows[1], Row::Button { key, .. } if key == "disp-color-reset"));
                if known {
                    assert!(matches!(&rows[2], Row::Toggle { key, on: true, enabled: false, .. }
                        if key == "disp-auto-resolution"));
                } else {
                    assert!(matches!(&rows[2], Row::Choice { key, value, at_start: true, at_end: true, step, .. }
                        if key == "disp-auto-resolution" && value == t!("Unknown") && step.menu.is_none()));
                }
                assert!(matches!(&rows[3], Row::Choice { key, at_start: true, at_end: true, step, .. }
                    if key == "disp-resolution" && step.menu.is_none()));
                assert!(matches!(&rows[4], Row::Choice { key, step, .. }
                    if key == "disp-max-game-resolution" && step.menu.as_ref().is_some_and(|m| m.denied.is_none())));
            }
        }
    }

    #[test]
    fn w195_gap4_color_needs_the_real_disclosure_and_resolution_anchor() {
        // Labels and keys on the wrong widget kind are not evidence of either row.
        let button = |key: &'static str| hub_button(key, "Color", act(|_,_,_| {}));
        let automatic = |key: &'static str| toggle_enabled(key, t!("Automatically Set Resolution"),
            "", true, false, act(|_,_,_| {}));
        let gap = "disp-auto-resolution";
        for (anchor, disclosure) in [
            (automatic("different-key"), button(DISPLAY_COLOR_DISCLOSURE)),
            (button(gap), button(DISPLAY_COLOR_DISCLOSURE)),
            (automatic(gap), button("different-key")),
            (automatic(gap), automatic(DISPLAY_COLOR_DISCLOSURE)),
        ] {
            let mut rows = vec![anchor, disclosure, button("disp-color-reset")];
            gap4_display_order(&mut rows);
            assert_eq!(rows.len(), 3);
            assert!(matches!(&rows[2], Row::Button { key, .. } if key == "disp-color-reset"));
        }
    }

    #[test]
    fn w40_refresh_pending_retires_same_pass_and_requires_new_gesture() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.0,1080.0));
        let row=Id::unique(("bp-set-row",DISPLAY,"disp-refresh-rate"));
        let mut sheet=ListedDropdown::default();
        let mut drive=|sheet:&mut ListedDropdown,open:bool,down:bool,confirm:bool,pending:bool| {
            let mut result=None;
            let mut output=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui|{
                let step=menu_step(["60 Hz","120 Hz"],Some(0),|_,_,_,_| panic!("no hardware in fixture"));
                let origin=ListedChoiceOrigin{section:DISPLAY,row,title:"Refresh rate".into(),value:"60 Hz".into(),
                    options:step.menu.clone().unwrap()};
                if !pending || sheet.is_open() { sheet.route_row(&ctx,origin,step,open); }
                // Simulate an invalidated row after it was already rendered in
                // this pass. Old fresh StepAct must be retired without applying.
                if pending {sheet.retire_row(DISPLAY,row);}
                let input=SettingsDropdownFrame{dir:down.then_some(Dir::Down),confirm,..Default::default()};
                result=sheet.draw(ui,screen,1.0,&input,None).map(|(_,id,pick)|{
                    assert_eq!(id,row);
                    pick.map(|(_,index)|index)
                });
            });
            textures.finish(&mut output);
            result
        };
        assert_eq!(drive(&mut sheet,true,false,true,true),None);
        assert!(!sheet.is_open());
        assert_eq!(drive(&mut sheet,true,false,true,false),None);
        assert!(sheet.is_open());
        drive(&mut sheet,false,false,false,false);
        drive(&mut sheet,false,true,false,false);
        assert_eq!(drive(&mut sheet,false,false,true,true),Some(None));
        assert!(!sheet.is_open());
        assert_eq!(drive(&mut sheet,false,false,true,false),None);
        assert!(!sheet.is_open());
        assert_eq!(drive(&mut sheet,true,false,true,false),None);
        drive(&mut sheet,false,false,false,false);
        drive(&mut sheet,false,true,false,false);
        assert_eq!(drive(&mut sheet,false,false,true,false),Some(Some(1)));
    }

    #[test]
    fn w40_game_cap_more_is_navigation_only_and_cancel_keeps_original_index() {
        use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
        use ResolutionPreset::*;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Every admitted edge follows a real presented frame; never spend it
        // in a discarded egui layout pass.
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        bp.settings.section = DISPLAY;
        let mut drive = |bp: &mut BigPicture, open, dir: Option<Dir>, confirm, current, back| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..std::default::Default::default()
            }, |ui| {
                let prefs = DisplayResolutionPrefs {
                    game_max: current, ..std::default::Default::default()
                };
                let Row::Choice { label: title, value, step, .. } =
                    display::resolution_choice(prefs, true) else { panic!("real cap choice") };
                let origin = ListedChoiceOrigin {
                    section: DISPLAY, row, title, value, options: step.menu.clone().unwrap()
                };
                bp.settings.listed_dropdown.route_row(&ctx, origin, step, open);
                if back {
                    // Use the same B owner as ROOT. A retained child A must
                    // not apply a cap or reopen More in the replacement frame.
                    assert!(dropdowns::consume_listed_back(bp));
                }
                let input = SettingsDropdownFrame {
                    dir, confirm, raw_move: dir.is_some(), ..std::default::Default::default()
                };
                result = bp.settings.listed_dropdown.draw(ui, screen, 1.8, &input, Some(1.0))
                    .map(|(section, id, pick)| {
                        assert_eq!((section, id), (DISPLAY, row));
                        pick.map(|(_, index)| index) // never invoke production write in this fixture
                    });
            });
            textures.finish(&mut output);
            result
        };
        let presented = |sheet: &ListedDropdown, source_index: usize, visible_index: usize| {
            let (origin, opened) = sheet.opened.as_ref().expect("live authoritative sheet");
            assert_eq!(origin.options.entries.len(), 10);
            assert_eq!(origin.options.selected, Some(source_index));
            assert_eq!(origin.options.entries[7].0,
                format!("game-cap:extra:{}", Wxga.wire().unwrap()));
            let id = row.with(("listed-options", DISPLAY, *opened)).with(visible_index);
            assert_eq!(sheet.focus.current, Some(id));
            let hit = ctx.read_response(id).expect("actual presented option").interact_rect;
            assert!(hit.is_positive() && screen.contains_rect(hit));
        };

        assert_eq!(drive(&mut bp, true, None, true, Default, false), None);
        assert_eq!(drive(&mut bp, false, None, false, Default, false), None);
        presented(&bp.settings.listed_dropdown, 0, 0);
        // Primary seven rows, then More; navigation uses the real sheet.
        for index in 1..=7 {
            assert_eq!(drive(&mut bp, false, Some(Dir::Down), false, Default, false), None);
            presented(&bp.settings.listed_dropdown, 0, index);
        }
        assert_eq!(drive(&mut bp, false, None, true, Default, false), None);
        assert!(bp.settings.listed_dropdown.resolution_more && bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.settings.listed_dropdown.opened.as_ref().unwrap().0.options.entries.len(), 10);
        assert_eq!(bp.settings.listed_dropdown.opened.as_ref().unwrap().0.options.selected, Some(0));
        assert_eq!(drive(&mut bp, false, None, false, Default, false), None);
        presented(&bp.settings.listed_dropdown, 0, 0);
        // The child contains UHD, QHD, Wxga only, in the actual projection.
        // Assert real navigation instead of overshooting seven phantom rows.
        for index in 1..=2 {
            assert_eq!(drive(&mut bp, false, Some(Dir::Down), false, Default, false), None);
            presented(&bp.settings.listed_dropdown, 0, index);
        }
        assert_eq!(drive(&mut bp, false, None, true, Default, false), Some(Some(7))); // exact 1280x800 backing index
        assert!(!bp.settings.listed_dropdown.is_open());

        // A saved extra now projects onto its real parent More row. It is
        // neither duplicated into the compact list nor automatically entered.
        assert_eq!(drive(&mut bp, true, None, true, Wxga, false), None);
        assert!(bp.settings.listed_dropdown.is_open() && !bp.settings.listed_dropdown.resolution_more);
        assert_eq!(drive(&mut bp, false, None, false, Wxga, false), None);
        presented(&bp.settings.listed_dropdown, 7, 7);
        assert_eq!(drive(&mut bp, false, None, true, Wxga, false), None);
        assert!(bp.settings.listed_dropdown.resolution_more);
        assert_eq!(drive(&mut bp, false, None, false, Wxga, false), None);
        presented(&bp.settings.listed_dropdown, 7, 2);
        // The expanded child has no fake Cancel row. B returns exactly one
        // layer to the original More option, and cannot return a StepAct.
        assert_eq!(drive(&mut bp, false, None, true, Wxga, true), None);
        assert!(bp.settings.listed_dropdown.is_open() && !bp.settings.listed_dropdown.resolution_more);
        assert_eq!(drive(&mut bp, false, None, false, Wxga, false), None);
        presented(&bp.settings.listed_dropdown, 7, 7);
        // Explicit Cancel lives in the compact parent, after More.
        assert_eq!(drive(&mut bp, false, Some(Dir::Down), false, Wxga, false), None);
        presented(&bp.settings.listed_dropdown, 7, 8);
        assert_eq!(drive(&mut bp, false, None, true, Wxga, false), Some(None));
        assert!(!bp.settings.listed_dropdown.is_open());
    }

    #[test]
    fn w195_gap4_sheet_exact_pick_cancel_and_changed_source() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.0,1080.0));
        let mut sheet=ListedDropdown::default();
        let row=Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut drive = |open: bool, dir: Option<Dir>, confirm: bool, revision: u8, focus_index: Option<usize>| {
            let mut result = None;
            let mut frame_output = ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()}, |ui| {
                let step=keyed_menu_step(["a","b","c"].into_iter().map(|s|(format!("{revision}:{s}"),s.into())),
                    Some(0),|_,_,_,_|panic!("fixture must not change settings"));
                let origin=ListedChoiceOrigin{section:DISPLAY,row,title:"Fixture".into(),value:"a".into(),
                    options:step.menu.clone().unwrap()};
                sheet.route_row(&ctx,origin,step,open);
                let input = SettingsDropdownFrame { dir, confirm, ..Default::default() };
                result=sheet.draw(ui,screen,1.8,&input,Some(1.0)).map(|(s,id,pick)|{
                    assert_eq!((s,id),(DISPLAY,row)); pick.map(|(_,index)|index)
                });
            });
            textures.finish(&mut frame_output);
            if let Some(index) = focus_index {
                let (_, at) = sheet.opened.as_ref().expect("live sheet");
                let id = row.with(("listed-options", DISPLAY, *at)).with(index);
                assert_eq!(sheet.focus.current, Some(id));
                let visible = ctx.read_response(id).expect("registered live option").interact_rect;
                assert!(visible.is_positive() && screen.contains_rect(visible));
            }
            result
        };
        // Opening A can't apply; navigate the registered production options
        // rather than assigning the superseded Gap4 widget ID by hand.
        assert_eq!(drive(true, None, true, 0, None), None);
        assert_eq!(drive(false, None, false, 0, Some(0)), None);
        assert_eq!(drive(false, Some(Dir::Down), false, 0, Some(1)), None);
        assert_eq!(drive(false, Some(Dir::Down), false, 0, Some(2)), None);
        assert_eq!(drive(false, None, true, 0, None), Some(Some(2)));
        assert_eq!(drive(true, None, true, 0, None), None);
        assert_eq!(drive(false, None, false, 0, Some(0)), None);
        for index in 1..=3 {
            assert_eq!(drive(false, Some(Dir::Down), false, 0, Some(index)), None);
        }
        assert_eq!(drive(false, None, true, 0, None), Some(None)); // explicit Cancel
        assert_eq!(drive(true, None, true, 0, None), None);
        assert_eq!(drive(false, None, false, 0, Some(0)), None);
        assert_eq!(drive(false, Some(Dir::Down), false, 0, Some(1)), None);
        assert_eq!(drive(false, None, true, 1, None), Some(None)); // changed option identities
    }
}

mod w196_gap18_tests {
    use super::*;
    #[test]
    fn w196_gap18_wells_scale_preserve_scroll_and_follow_independent_values() {
        assert_eq!(gap18_stick_geometry(1357., 1., false, 0.), Some((427.,174.,0.)));
        assert_eq!(gap18_stick_geometry(1357., 1., true, 0.5), Some((542.,174.,87.)));
        assert_eq!(gap18_stick_geometry(678.5, 0.5, true, 0.5), Some((271.,87.,43.5)));
        assert!(gap18_stick_geometry(200., 1., true, 0.1).is_none());
        assert!(gap18_stick_geometry(1357., 1., false, f32::NAN).is_none());
    }
    #[test]
    fn w196_gap18_button_size_and_gate_match_real_reference_density() {
        assert_eq!(gap18_action_bounds(1357.,166.,Some(1.)),Some([1030.,45.,304.,76.]));
        assert_eq!(gap18_action_bounds(678.5,83.,Some(0.5)),Some([515.,22.5,152.,38.]));
        assert!(gap18_action_bounds(1357.,166.,None).is_none());
        assert!(gap18_action_bounds(1357.,63.,Some(1.)).is_none());
        assert!(gap18_action_bounds(1357.,166.,Some(f32::NAN)).is_none());
    }
    #[test]
    fn w196_gap18_inventory_measures_one_cta_without_a_new_input_target() {
        let row = Rect::from_min_size(pos2(510., 240.), vec2(1357., 166.));
        let field = gap18_inventory_field(row, 1.8, Some(1.)).unwrap();
        assert_eq!(field.button, Rect::from_min_size(pos2(1540.,285.), vec2(304.,76.)));
        assert!(field.title.right() < field.button.left());
        let moved = row.translate(vec2(0., -90.));
        assert_eq!(gap18_inventory_field(moved, 1.8, Some(1.)).unwrap().button,
            field.button.translate(vec2(0.,-90.)));
        assert_eq!(gap18_inventory_field(row, 1.8, None).unwrap().button,
            settings_action_field(row, 1.8).unwrap().button);
    }
}

#[test]
fn w196_gap19_security_orders_genuine_rows_without_dropping_others() {
    let no_op = || act(|_, _, _| {});
    let mut rows = vec![
        toggle("sec-pin-login", "", "", false, no_op()),
        toggle("sec-pin-desktop", "", "", false, no_op()),
        Row::Info { label: "status".into(), value: String::new() },
        toggle("sec-pin-wake", "", "", false, no_op()),
    ];
    rows.sort_by_key(gap19_security_order);
    assert_eq!(rows.iter().map(gap8_download_key).collect::<Vec<_>>(),
               ["", "sec-pin-wake", "sec-pin-desktop", "sec-pin-login"]);
}

#[test]
fn w201_security_groups_only_known_rows_without_rewriting_policy() {
    let make = || vec![
        toggle("sec-pin-login", "startup", "startup note", true, act(|_, _, _| {})),
        toggle("sec-pin-desktop", "desktop", "desktop note", false, act(|_, _, _| {})),
        Row::Info { label: "PIN".into(), value: "real status".into() },
        toggle("sec-pin-wake", "wake", "wake note", true, act(|_, _, _| {})),
        toggle("sec-pin-restrict", "restrictions", "", false, act(|_, _, _| {})),
    ];
    let mut rows = make();
    assert!(gap19_presentation::project(&mut rows, false, w201_security_role));
    assert!(matches!(&rows[..], [Row::Info { value, .. }, Row::Toggle { key: w, on: true, note, .. },
        Row::Toggle { key: d, on: false, .. }] if value == "real status" && w == "sec-pin-wake"
            && d == "sec-pin-desktop" && note == "wake note"));
    let mut rows = make();
    assert!(gap19_presentation::project(&mut rows, true, w201_security_role));
    assert_eq!(rows.iter().map(gap8_download_key).collect::<Vec<_>>(),
        ["", "sec-pin-wake", "sec-pin-desktop", "sec-pin-login", "sec-pin-restrict"]);
    let mut other = make();
    other.retain(|row| gap8_download_key(row) != "sec-pin-wake");
    assert!(!gap19_presentation::project(&mut other, false, w201_security_role));
    assert_eq!(other.len(), 4);
    let mut future = make();
    future.push(toggle("security-new-mandatory-notice", "new notice", "", false, act(|_, _, _| {})));
    assert!(!gap19_presentation::project(&mut future, false, w201_security_role));
    assert_eq!(future.len(), 6);
}

mod responsive_display_metric_tests {
    use super::*;
    #[test]
    fn launcher_metric_is_positive_on_handheld_dock_and_ultrawide_without_a_device_or_dpi_flag() {
        for (w, h, s) in [(1280.0, 800.0, 1.25), (1920.0, 1080.0, 1.8),
            (2560.0, 1440.0, 1.5), (3440.0, 1440.0, 2.0), (800.0, 600.0, 1.0)] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
            let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(w, h - 40.0));
            let unit = launcher_settings_unit(screen, body, s).unwrap();
            assert!(unit > 0.0 && unit <= s);
            assert!(unit * 1920.0 <= w + 0.001);
            assert_eq!(launcher_settings_unit(screen, body, f32::NAN), None);
        }
    }
}

#[test]
fn wave5_settings_layout_at_desktop_and_dock_resolutions() {
    for (px_w, px_h) in [(1280.0, 720.0), (1920.0, 1080.0), (2560.0, 1440.0), (3840.0, 2160.0)] {
        for (density, zoom) in [(1.0, 1.0), (1.0, 1.5), (1.5, 1.25), (2.0, 2.0)] {
            let view = Rect::from_min_size(pos2(31.0, 17.0), vec2(px_w / density, px_h / density));
            let (aurora_rail, aurora_pane) = default_settings_columns(view, 36.0 * zoom, zoom);
            let steam = steam_settings_paint_layout(view, zoom, true, None);
            let steam_pane = Rect::from_min_max(pos2(steam.content_x, steam.pane.top()),
                pos2(steam.content_x + steam.content_w, steam.pane.bottom()));
            for (rail, pane, rail_h, row_gap, divider_h) in [
                (aurora_rail, aurora_pane, (64.0 * zoom).max(44.0), 6.0 * zoom, 0.0),
                (steam.rail, steam_pane, steam_skin_settings::scaled_rail_row_height(steam.rail_scale),
                 0.0, 16.0 * steam.rail_scale),
            ] {
                use steam_theme_nav::RailEntry::{Divider, Live};
                let entries = std::iter::once(Live(0)).chain((divider_h > 0.0).then_some(Divider))
                    .chain(std::iter::once(Live(1)));
                let (slots, extent) = steam_theme_nav::layout_rail_rows(entries, rail_h, row_gap, divider_h);
                assert_eq!(slots.iter().filter(|s| s.entry != Divider).count(), 2);
                assert!(slots.windows(2).all(|p| p[0].top + p[0].height <= p[1].top));
                let last = slots.last().unwrap();
                assert!(last.top + last.height <= extent && extent <= rail.height());
                assert!(view.contains_rect(rail) && view.contains_rect(pane));
                assert!(rail.is_positive() && rail.right() <= pane.left());
                assert!(settings_picker_fits(pane, zoom));
                let row = settings_detail_row(pane.x_range(), pane.top() + 8.0 * zoom, 80.0, zoom);
                assert!(pane.contains_rect(row) && row.height() >= 44.0);
                for preferred in [160.0, steam_skin_settings::SETTINGS_SELECTOR_WIDTH] {
                    let cols = settings_dropdown_columns(row.width(), zoom, preferred);
                    let selector = settings_dropdown_box(row, zoom, cols);
                    assert!(selector.is_positive() && row.contains_rect(selector));
                    assert!(cols.label_left <= cols.label_right && cols.label_right <= cols.selector_left);
                }
                for kind in [WideSliderKind::Brightness, WideSliderKind::TextScale] {
                    let (track, _) = settings_wide_slider_track(row, kind, zoom);
                    assert!(track.is_positive() && row.contains_rect(track));
                }
            }
            assert!(steam.rail.contains_rect(steam.list));
        }
    }
}

#[test]
fn wave5_default_geometry_and_compact_bounds() {
    let origin = pos2(19.0, 23.0);
    let wide = Rect::from_min_size(origin, vec2(1920.0, 1080.0));
    let (rail, content) = default_settings_columns(wide, 48.0, 1.0);
    assert_eq!((rail.left(), rail.width()), (origin.x + 48.0, 380.0));
    assert_eq!((content.left() - rail.right(), content.width()), (30.0, 1120.0));

    // A resized window, or a narrowly clipped card, must not retain a 160px
    // off-screen content minimum or an inverted slider track below the card.
    let small = Rect::from_min_size(origin, vec2(120.0, 70.0));
    let (rail, content) = default_settings_columns(small, 80.0, 2.0);
    assert!(small.contains_rect(rail) && small.contains_rect(content));
    assert!(content.width() > 0.0 && content.width() < 160.0 && rail.right() < content.left());
    for height in [3.0, 18.0, 40.0, 80.0] {
        let row = Rect::from_min_size(origin, vec2(50.0, height));
        for kind in [WideSliderKind::Brightness, WideSliderKind::TextScale] {
            let (track, icon) = settings_wide_slider_track(row, kind, 2.0);
            assert!(!icon && track.is_positive() && row.contains_rect(track));
        }
    }
}

#[test]
fn wave5_settings_picker_crop_boundary() {
    for zoom in [0.5, 1.0, 1.5, 2.0] {
        let origin = pos2(17.0, 39.0);
        let extent = vec2(120.0, 135.0) * zoom;
        let screen = Rect::from_min_size(origin, extent);
        assert!(settings_picker_fits(screen, zoom));
        for delta in [vec2(1.0, 0.0), vec2(0.0, 1.0)] {
            let clip = Rect::from_min_size(origin, extent - delta);
            assert!(!settings_picker_fits(screen.intersect(clip), zoom));
        }
    }
    assert!(!settings_picker_fits(Rect::NOTHING, 1.0));
    assert!(!settings_picker_fits(Rect::EVERYTHING, 1.0));
}

// Keep the original libtest path and isolated --exact child invocation while
// storing the controller fixture in this test-only file.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
macro_rules! register_wave7_root_test {
    () => {
        mod wave7_root_tests {
            #[test]
            fn root_controller_multiframe() {
                super::tests::run_root_controller_multiframe(module_path!());
            }
        }
    };
}
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub(super) use register_wave7_root_test;

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use crate::app::SteamApp;

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn draw(ctx: &egui::Context, textures: &mut FrameTextures, app: &mut SteamApp, bp: &mut BigPicture, dir: Option<Dir>, now: &mut f64) {
    let _ = draw_visible_focus(ctx, textures, app, bp, dir, now);
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn draw_visible_focus(ctx: &egui::Context, textures: &mut FrameTextures, app: &mut SteamApp, bp: &mut BigPicture, dir: Option<Dir>, now: &mut f64) -> Option<Id> {
    *now += 1.0 / 60.0;
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let mut actions = Vec::new();
    let mut dir = dir; // egui may request a second layout pass for the same input
    let mut visible_focus = None;
    // Feed a fresh fixed snapshot each frame: rendering must not spawn hardware probes.
    bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
    let raw = egui::RawInput { screen_rect: Some(view), time: Some(*now), focused: true, ..Default::default() };
    let mut frame_output = ctx.run_ui(raw, |ui| {
        bp.preferred = None;
        bp.focus.begin(ui, dir.take(), false);
        let mut frame = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
            view, pad: 24.0, now: *now, x: false, y: false, lt: false, rt: false,
            lb: false, rb: false, start: false, stick_scroll: 0.0 };
        page(bp, ui, &mut frame);
        let preferred = bp.preferred.expect("the real Settings rail supplies its selection");
        bp.focus.end(&[preferred], super::super::top_search_id());
        visible_focus = bp.focus.reader_visible_focus(ctx);
    });
    textures.finish(&mut frame_output);
    assert!(actions.is_empty(), "controller navigation may not activate a System action");
    visible_focus
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn draw_open_settings_rail(ctx: &egui::Context, textures: &mut FrameTextures, app: &mut SteamApp, bp: &mut BigPicture, now: &mut f64) {
    let rail = nav_id(bp.settings.section);
    // Arriving at a new page clears the prior geometry. Its first paint picks
    // the preferred rail at Focus::end; that does not yet register the rail
    // while it owns focus. An incoming held direction must not enter its body.
    draw(ctx, textures, app, bp, Some(Dir::Right), now);
    assert_eq!(bp.focus.current, Some(rail), "opening must not replay an old directional edge");
    // Registration, not elapsed time, ends the reveal. A repeated Right on
    // that paint must not enter the body, even if it now paints the whole rail row.
    let revealed = draw_visible_focus(ctx, textures, app, bp, Some(Dir::Right), now);
    assert_eq!(bp.focus.current, Some(rail), "the held Right must not enter on reveal");
    assert_eq!(revealed, Some(rail), "the actual rail row must finish its reveal");
    // Neutral on the reveal paint cannot retire the mapped direction: Focus
    // observes input before that row registers. Release on a distinct frame
    // after reveal; the caller's next Right is an independent fresh edge.
    let released = draw_visible_focus(ctx, textures, app, bp, None, now);
    assert_eq!(bp.focus.current, Some(rail));
    assert_eq!(released, Some(rail), "the selected rail must stay wholly visible on release");
    assert!(bp.focus.exists(rail));
    assert!(bp.focus.focused().is_some_and(|(rect, place)|
        place == Place::Bar && rect.intersect(ctx.content_rect()).is_positive()),
        "the selected rail must have a real visible registration before entering the body");
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn assert_system_readouts(ctx: &egui::Context, app: &mut SteamApp, bp: &mut BigPicture, now: f64) {
    assert_eq!(bp.settings.section, SYSTEM);
    let steam = current_active_skin(ctx, &mut bp.settings).is_steam_game_mode();
    assert_eq!(steam, bp.is_steam_skin());
    let mut actions = Vec::new();
    let mut frame = Frame { app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
        view: ctx.content_rect(), pad: 24.0, now, x: false, y: false, lt: false, rt: false,
        lb: false, rb: false, start: false, stick_scroll: 0.0 };
    let rows = SettingsPageLayout::rows(bp, &mut frame, ctx, steam, false);
    let readouts = |wanted: &str| rows.iter().filter_map(|row| match row {
        Row::Info { label, value } if label == wanted => Some(value.as_str()),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(readouts(t!("Aurora version")), [env!("CARGO_PKG_VERSION")]);
    let npu = readouts(t!("NPU power status (read-only)"));
    if steam {
        assert!(npu.is_empty(), "the compact launcher does not expose the diagnostic NPU row");
    } else {
        let hw = &bp.settings.hw_probe.as_ref().expect("offline hardware snapshot").1;
        assert!(hw.npu.is_read_only() && !hw.npu.writable());
        assert_eq!(npu, [hw.npu.format_summary(hardware_info::DisplayLocale::current()).as_str()]);
    }
    assert!(actions.is_empty());
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn reach_steam_system_version(ctx: &egui::Context, textures: &mut FrameTextures, app: &mut SteamApp, bp: &mut BigPicture, now: &mut f64) -> Id {
    assert_eq!(bp.settings.section, SYSTEM);
    assert!(bp.is_steam_skin() && !bp.in_game());
    let language = Id::unique(("bp-set-row", SYSTEM, "gen-lang"));
    assert_eq!(bp.settings.root_row_ids.first(), Some(&language));
    assert_eq!(bp.focus.current, Some(language), "Right must enter the real first control");
    let version = Id::unique(("bp-status", SYSTEM, t!("Aurora version")));
    let ids = &bp.settings.root_row_ids;
    assert_eq!(ids.iter().filter(|&&id| id == version).count(), 1, "unique read-only build row");
    let count = ids.len();
    let mut down = 0;
    while down < count && bp.focus.current != Some(version) {
        let source = bp.focus.current.expect("a registered System row");
        let old_index = bp.settings.root_row_ids.iter().position(|&id| id == source)
            .expect("the current row must belong to the System column");
        draw(ctx, textures, app, bp, Some(Dir::Down), now);
        down += 1;
        let ids = &bp.settings.root_row_ids;
        let expected_index = ids.iter().position(|&id| id == source)
            .map(|index| (index + 1).min(ids.len() - 1))
            .unwrap_or_else(|| old_index.min(ids.len().checked_sub(1).expect("real System rows")));
        let expected = ids[expected_index];
        assert_eq!(bp.focus.current, Some(expected), "Down {down} must traverse the actual System column from {source:?}");
        assert!(bp.focus.exists(expected), "the next row must register even when initially offscreen");
    }
    assert!(down > 0 && bp.focus.current == Some(version), "D-pad must reach the rendered build row");
    // Let the actual scroller paint its newly revealed row. No direct focus or
    // scroll assignment: the registered clipped hit must now be fully visible.
    assert_eq!(draw_visible_focus(ctx, textures, app, bp, None, now), Some(version), "the reached build row must be visible");
    let version_index = bp.settings.root_row_ids.iter().position(|&id| id == version).unwrap();
    let previous = bp.settings.root_row_ids[version_index.checked_sub(1).unwrap()];
    draw(ctx, textures, app, bp, Some(Dir::Up), now);
    assert_eq!(bp.focus.current, Some(previous), "Up must cross the same actual group boundary");
    draw(ctx, textures, app, bp, Some(Dir::Down), now);
    assert_eq!(bp.focus.current, Some(version), "return Down must reach the same build row");
    assert_eq!(draw_visible_focus(ctx, textures, app, bp, None, now), Some(version));
    assert_system_readouts(ctx, app, bp, *now);
    version
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn check_readouts(ctx: &egui::Context, textures: &mut FrameTextures) {
    use hardware_info::{BatteryHealthTelemetry, DisplayLocale, OdinSystemSummary, ReadOnlyNpuSummary};
    i18n::set_language(i18n::Lang::SimplifiedChinese);
    let mut snapshot = OdinSystemSummary::default();
    for original in ["", "Automatic", "GE-Proton9-20"] {
        snapshot.proton_default = original.into();
        let rows = snapshot.format_rows(DisplayLocale::ZhCn);
        let (_, value) = rows.iter().find(|(key, _)| *key == "默认 Proton").unwrap();
        if original == "GE-Proton9-20" { assert_eq!(value, original); }
        else { assert_eq!(value, t!("Automatic")); assert_ne!(value, "Automatic"); }
    }
    let battery = BatteryHealthTelemetry { temperature_deci_c: Some(370), ..Default::default() };
    let mut npu = ReadOnlyNpuSummary::default();
    npu.hvx_temp_c = Some(37.0);
    let token = "37.0\u{00a0}°C";
    assert!(battery.format_summary(DisplayLocale::ZhCn).contains(token));
    assert!(npu.format_summary(DisplayLocale::ZhCn).contains(token));
    let mut frame_output = ctx.run_ui(Default::default(), |ui| {
        // Sweep across wrap points in both stacked and side-by-side value columns.
        let text = format!("HMX 31.5\u{00a0}°C / HVX {token}");
        for width in [150.0, 156.0, 162.0, 168.0, 174.0, 180.0, 360.0, 376.0] {
            let status = layout_steam_system_status(ui.painter(), "NPU", &text, width, 1.0);
            let g = status.value.unwrap();
            assert!(!g.job.wrap.break_anywhere);
            assert!(g.rows.iter().any(|r| r.glyphs.iter().map(|c| c.chr).collect::<String>().contains(token)),
                "temperature was split or lost at field width {width}");
        }
    });
    textures.finish(&mut frame_output);
    // The same cached Automatic snapshot follows a live language change.
    snapshot.proton_default = "Automatic".into();
    i18n::set_language(i18n::Lang::English);
    assert!(snapshot.format_rows(DisplayLocale::En).iter().any(|(k, v)| *k == "Default Proton" && v == "Automatic"));
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn run_root_controller_multiframe(registered_module: &str) {
    const CHILD: &str = "AURORA_WAVE7_SETTINGS_FIXTURE";
    const DONE: &str = "wave7-settings-root-fixture-finished";
    if std::env::var_os(CHILD).is_none() {
        // Mock-client CLI flags and global locale must never leak to another libtest.
        // libtest consumes each --skip value; the application sees the literal flags.
        let (_, module) = registered_module.split_once("::").unwrap();
        let test = format!("{module}::root_controller_multiframe");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
            .env(CHILD, "1").output().expect("launch offline Settings fixture");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
    store::disable_for_preview().unwrap();
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = SteamApp::new(&cc, None);
    assert!(app.demo);
    app.prefs.bigpicture_instant_menus = true;
    check_readouts(&ctx, &mut textures);
    let mut bp = BigPicture::default();
    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(&ctx);
    let mut now = 1.0;
    bp.open_settings_at(SYSTEM, now);
    draw_open_settings_rail(&ctx, &mut textures, &mut app, &mut bp, &mut now);
    let rail = nav_id(SYSTEM);
    assert_eq!(bp.focus.current, Some(rail));
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Right), &mut now);
    assert_eq!(bp.focus.current, bp.settings.root_row_ids.first().copied());
    reach_steam_system_version(&ctx, &mut textures, &mut app, &mut bp, &mut now);
    bp.settings.root_row_ids.clear(); // a stale row cache must not trap the live focus
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Left), &mut now);
    assert_eq!(bp.focus.current, Some(rail));
    assert_eq!(bp.settings.last_row_index, None);
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Down), &mut now);
    assert_eq!(bp.settings.section, INTERNET);
    assert_eq!(bp.focus.current, Some(nav_id(INTERNET)), "Down must stay in the real launcher rail");
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Up), &mut now);
    assert_eq!(bp.focus.current, Some(rail));

    // A source can vanish between frames. The actual last non-steppable row,
    // not begin()'s provisional geometric destination, still owns Left.
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Right), &mut now);
    for _ in 0..bp.settings.root_row_ids.len() {
        if !bp.focus.current.is_some_and(|id| bp.settings.choice_can_step_left.contains(&id)) { break; }
        draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Down), &mut now);
    }
    let previous = bp.focus.current.unwrap();
    assert!(bp.settings.root_row_ids.contains(&previous) && !bp.settings.choice_can_step_left.contains(&previous));
    assert_eq!(bp.settings.last_focus, Some(previous));
    bp.settings.root_row_ids.clear();
    bp.focus.current = Some(Id::unique("wave7-row-removed-during-refresh"));
    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Left), &mut now);
    assert_eq!(bp.focus.current, Some(rail));

    draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Right), &mut now);
    assert_ne!(bp.focus.current, Some(rail));
    bp.back(now);
    assert_eq!(bp.page(), Page::Settings);
    assert_eq!(bp.focus.current, Some(rail));
    draw(&ctx, &mut textures, &mut app, &mut bp, None, &mut now);
    assert_eq!(bp.focus.current, Some(rail));
    bp.back(now);
    assert_ne!(bp.page(), Page::Settings, "second B on the rail must leave Settings");

    bp.open(Page::Settings, now);
    draw_open_settings_rail(&ctx, &mut textures, &mut app, &mut bp, &mut now);
    for replace in [false, true] {
        draw(&ctx, &mut textures, &mut app, &mut bp, None, &mut now);
        draw(&ctx, &mut textures, &mut app, &mut bp, Some(Dir::Right), &mut now);
        assert_ne!(bp.focus.current, Some(rail));
        if replace { bp.replace_top(Page::Settings, now); }
        else { bp.open(Page::Settings, now); }
        assert!(bp.settings.last_focus.is_none() && bp.settings.last_row_index.is_none());
        assert!(bp.settings.root_row_ids.is_empty() && bp.settings.nav_paused.is_none() && bp.settings.rows_paused.is_none());
        for _ in 0..2 {
            draw(&ctx, &mut textures, &mut app, &mut bp, None, &mut now);
            assert_eq!(bp.focus.current, Some(rail), "a reopened Settings body must not recover stale row focus");
        }
    }
    println!("{DONE}");
}


/// Keep the demo client, offline profile and process-wide preferences isolated
/// just like the root-controller fixture. No manager or real account is needed.
pub(super) fn with_slim_settings_host(run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp)) {
    const CHILD: &str = "AURORA_SLIM_SETTINGS_FIXTURE";
    const DONE: &str = "slim-settings-offline-fixture-finished";
    if std::env::var_os(CHILD).is_none() {
        let thread = std::thread::current();
        let exact = thread.name().expect("named Rust test");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                "--skip", "--no-auto-login"])
            // The child holds SteamApp, a separate BigPicture and the full
            // painter closure. Keep the extra stack local to this fixture.
            .env("RUST_MIN_STACK", "16777216")
            .env(CHILD, "1").output().expect("launch offline Settings fixture");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    run_slim_settings_host(run);
    println!("{DONE}");
}

// Never reserve the child-only SteamApp in the parent test's stack frame.
#[inline(never)]
fn run_slim_settings_host(run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp)) {
    let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
    store::disable_for_preview().unwrap();
    let ctx = egui::Context::default();
    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
    let mut app = crate::app::SteamApp::new(&cc, None);
    assert!(app.demo);
    app.prefs.bigpicture_instant_menus = true;
    run(&ctx, &mut app);
}

fn slim_row_pass(area: Rect, steam_skin: bool) -> SettingsRowPass {
    SettingsRowPass {
        area, rows_top: area.top(), x: area.left(), width: area.width(), header_scrolls: false,
        reduced_motion: true, steam_skin, steam_launcher: true, launcher_page_scale: None, reference: None, gap_style: None,
        gap_group: None, gap2: false, gap2_system: false, gap7_screen: false,
        gap8_downloads: false, gap1b_cards: false, gap19_security: false, download_unit: None,
        controller_inventory: false, visible_controller_cards: 0, gap18_inventory: false,
        gap18_advanced: false, security_grouped: false, security_more_open: false,
        security_more_id: Id::unique("fixture-local-options"), skin_overlay: false, dir: None,
    }
}

fn slim_rows_frame(
    ctx: &egui::Context, textures: &mut FrameTextures, app: &mut crate::app::SteamApp, bp: &mut BigPicture,
    steam: bool, width: f32, rows: impl Fn() -> Vec<Row>,
    mut check: impl FnMut(&Ui, &RenderedSettingsRows),
) {
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 1024.0));
    let area = Rect::from_min_size(pos2(32.0, 24.0), vec2(width, 900.0));
    let raw = egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() };
    let mut full = ctx.run_ui(raw, |ui| {
        let mut actions = Vec::new();
        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
            view, pad: 24.0, now: 1.0, x: false, y: false, lt: false, rt: false,
            lb: false, rb: false, start: false, stick_scroll: 0.0 };
        bp.focus.begin(ui, None, false);
        // This fixture paints the Settings body directly in an idle, focused pass.
        let body_input = super::dropdowns::W21BodyInput {
            native: steam,
            active: ui.is_enabled() && crate::bigpicture::handoff::focused(ui.ctx()),
            scrolling: false,
            direction: None,
            clip: area.intersect(ui.clip_rect()),
            reveal: std::cell::Cell::new(None),
        };
        let out = slim_row_pass(area, steam).render(bp, ui, &mut f, rows(), &body_input);
        check(ui, &out);
        assert!(out.picked.is_none() && out.picked_step.is_none() && actions.is_empty());
        assert!(body_input.reveal.get().is_none(), "idle input must not request a reveal");
        bp.focus.end(&[], nav_id(bp.settings.section));
    });
    textures.finish(&mut full);
}

#[test]
fn settings_shell_slim_preserves_aurora_default_and_steam_row_focus_ids() {
    with_slim_settings_host(|ctx, app| {
        let mut textures = FrameTextures::default();
        for steam in [false, true] {
            let mut bp = BigPicture::default();
            bp.settings.open_at(SYSTEM);
            let status = Id::unique(("bp-status", SYSTEM, "Backend"));
            let toggle_id = Id::unique(("bp-set-row", SYSTEM, "fixture-lock"));
            let button_id = Id::unique(("bp-set-row", SYSTEM, "fixture-open"));
            bp.focus.current = Some(toggle_id);
            slim_rows_frame(ctx, &mut textures, app, &mut bp, steam, 600.0, || vec![
                Row::Info { label: "Backend".into(), value: "ready".into() },
                toggle_enabled("fixture-lock", "Lock", "Unavailable now", false, false, act(|_, _, _| {})),
                action_row("fixture-open", "", "Open", act(|_, _, _| {})),
            ], |_, out| {
                assert_eq!(out.rendered_rows.iter().map(|r| r.0).collect::<Vec<_>>(), [status, toggle_id, button_id]);
                assert_eq!(out.first_row, Some(out.rendered_rows[0]));
                assert_eq!(out.reveal, Some(out.rendered_rows[1]), "disabled row must retain focus and reveal");
            });
        }
    });
}

#[test]
fn settings_extracted_row_renderer_keeps_wrapped_info_and_toggle_bounds_identical() {
    const VALUE: &str = "One\nTwo\nThree";
    const NOTE: &str = "This note wraps onto a second line at narrow widths.";
    with_slim_settings_host(|ctx, app| {
        let mut textures = FrameTextures::default();
        for steam in [false, true] {
            for width in [246.0_f32, 384.0] {
                let mut bp = BigPicture::default();
                bp.settings.open_at(GENERAL);
                let id = Id::unique(("bp-set-row", GENERAL, "fixture-toggle"));
                bp.focus.current = Some(id);
                slim_rows_frame(ctx, &mut textures, app, &mut bp, steam, width, || vec![
                    Row::Info { label: "Details".into(), value: VALUE.into() },
                    toggle("fixture-toggle", "Setting", NOTE, false, act(|_, _, _| {})),
                ], |ui, out| {
                    let measure = |text: &str, font, room, lines| {
                        layout_wrapped(ui.painter(), text, font, Color32::WHITE, room, lines).size().y
                    };
                    let (info_h, toggle_h, gap) = if steam {
                        let room = (width - 2.0 * steam_skin_settings::settings_field_inset(width, 1.0)).max(40.0);
                        let info_h = (measure("Details", w::font_semibold(16.0), room, 2) + 6.0
                            + measure(VALUE, w::font_semibold(15.0), room, 3) + 24.0).max(52.0);
                        let ctrl = steam_settings_control_scale(1.0, true);
                        let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 44.0));
                        let room = steam_skin_settings::settings_toggle_geometry(bounds, ctrl, true).label.width().max(1.0);
                        let toggle_h = steam_field_height(measure("Setting", w::font(16.0 * ctrl), room, 2),
                            measure(NOTE, w::font(12.0 * ctrl), room, 3), true, 1.0);
                        (info_h, toggle_h, SettingsPageLayout::steam_settings_card_gap(1.0))
                    } else {
                        let left = measure("Details", w::font_semibold(21.0), (width * 0.54 - 24.0).max(60.0), 2);
                        let right = measure(VALUE, w::font_medium(21.0), (width * 0.42 - 24.0).max(60.0), 3);
                        let room = (width - 134.0).max(80.0);
                        let toggle_h = (16.0 + measure("Setting", w::font_semibold(22.0), room, 2)
                            + 6.0 + measure(NOTE, w::font(17.5), room, 3) + 16.0).max(98.0);
                        ((left.max(right) + 32.0).max(76.0), toggle_h, 10.0)
                    };
                    let &[(actual, top, bottom)] = out.rendered_rows.as_slice() else {
                        panic!("unregistered Info must leave only one focus target")
                    };
                    assert_eq!(actual, id);
                    assert!((top - info_h - gap).abs() < 0.05 && (bottom - top - toggle_h).abs() < 0.05,
                        "steam={steam} width={width} toggle={top}..{bottom} expected info={info_h} gap={gap} toggle={toggle_h}");
                    assert_eq!(out.reveal, Some((id, top, bottom)));
                });
            }
        }
    });
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[test]
fn settings_slim_zero_focus_loss_on_skin_switch_and_section_reentry() {
    with_slim_settings_host(|ctx, app| {
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut now = 1.0;
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.open_settings_at(SYSTEM, now);
        draw_open_settings_rail(ctx, &mut textures, app, &mut bp, &mut now);
        draw(ctx, &mut textures, app, &mut bp, Some(Dir::Right), &mut now);
        let version = reach_steam_system_version(ctx, &mut textures, app, &mut bp, &mut now);
        // The full diagnostics page may request a clock probe: keep it pending, never run it.
        let (_clock_sender, clock_receiver) = std::sync::mpsc::channel();
        bp.settings.clock_rx = Some(clock_receiver);
        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            // A legacy fixture may publish either context value, but the live
            // Big Picture frame must republish its canonical SteamGameMode.
            apply_live_skin_with_path(ctx, &mut bp.settings, skin, None);
            assert_eq!(current_active_skin(ctx, &mut bp.settings), skin);
            assert_eq!(bp.focus.current, Some(version), "publishing a context must not move focus");
            bp.sync_skin_with_ctx(ctx);
            draw(ctx, &mut textures, app, &mut bp, None, &mut now);
            assert_eq!(bp.skin.active_skin(), ActiveSkin::SteamGameMode);
            assert_eq!(current_active_skin(ctx, &mut bp.settings), ActiveSkin::SteamGameMode);
            assert_eq!(bp.focus.current, Some(version), "normalizing either request must keep the same real status row");
            assert_system_readouts(ctx, app, &mut bp, now);
        }
        draw(ctx, &mut textures, app, &mut bp, Some(Dir::Left), &mut now);
        assert_eq!(bp.focus.current, Some(nav_id(SYSTEM)));
        draw(ctx, &mut textures, app, &mut bp, Some(Dir::Down), &mut now);
        assert_eq!(bp.settings.section, INTERNET);
        assert_eq!(bp.focus.current, Some(nav_id(INTERNET)));
        draw(ctx, &mut textures, app, &mut bp, Some(Dir::Up), &mut now);
        assert_eq!(bp.settings.section, SYSTEM);
        assert_eq!(bp.focus.current, Some(nav_id(SYSTEM)));
        draw(ctx, &mut textures, app, &mut bp, Some(Dir::Right), &mut now);
        assert_eq!(bp.settings.root_row_ids.first(), Some(&Id::unique(("bp-set-row", SYSTEM, "gen-lang"))));
        assert_eq!(bp.focus.current, bp.settings.root_row_ids.first().copied());
    });
}


#[test]
fn m33g_real_keyboard_settings_distinguishes_auto_density_from_manual_and_text() {
    use crate::bigpicture::{
        Press,
        steam_ui::{chrome, settings_paint},
        system::{
            CurrentOutputDensityReadback as Density, OutputDensityUnavailableReason,
            OutputRotation, VerifiedOutputDensity, VerifiedOutputIdentity,
            display_ergonomics::ViewScalePreference as V,
        },
    };
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FixtureViewer { Demo, Missing, Current }
    with_slim_settings_host(|_, app| {
        // The isolated client stays offline; only give the local fixture the
        // synthetic viewer identity that production Preview actually requires.
        // Demo/no-owner must remain rejected, and no Store route is admitted.
        assert!(app.demo);
        app.demo = false;
        app.state = client::State::default();
        for event in [
            client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: 17, account: "keyboard-scale-fixture".into() },
            client::Event::LaunchEpoch { owner: 17, epoch: 3 },
            client::Event::Link(client::Link::Offline),
        ] { app.state.apply(&event); }
        assert_eq!(crate::builtin::store::Store::native_theme_points_session(&app.state), None);
        assert!(!app.state.online());
        app.prefs.bigpicture_scale = 1.0; // legacy value must not override committed mode
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let output = VerifiedOutputIdentity {
            generation: 1,
            connector: "DSI-1".into(),
            output_node: Some(10),
            mode_px: (1080, 1920),
            rotation: OutputRotation::Rotate90,
        };
        let verified = Density::Verified(VerifiedOutputDensity {
            output: output.clone(),
            ppi: 367.0,
        });
        // A neutral ROOT scale is a valid Auto fallback, not proof of Manual 100%.
        let no_provider = Density::Unavailable(OutputDensityUnavailableReason::MissingProvider);
        let auto = V::Auto { restore: 1.50 };
        for (mode, density, text, root_px, chrome_px, css_px) in [
            (V::Manual(1.0), &verified, 100, 1.0, 1.0, 1.06),
            // At stock text the live ROOT ruler is independent of both
            // the density provider and the saved Manual restore value.
            (auto, &no_provider, 100, 1.0, 1.42, 1.42),
            (V::Auto { restore: 1.0 }, &no_provider, 100, 1.0, 1.42, 1.42),
            (auto, &verified, 100, 1.38, 1.42, 1.42),
            (V::Manual(1.50), &verified, 100, 1.50, 1.50, 1.59),
            (auto, &verified, 150, 1.38, 1.42, 1.4628),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.open_settings_at(KEYBOARD, 1.0);
            bp.settings.publish_view_scale_config(accessibility::AccessibilityConfig {
                ui_view_scale: Some(mode),
                ui_text_scale_pct: text,
                ..Default::default()
            });
            bp.settings.osk_prefs_loaded = true;
            let before = bp.settings.osk_prefs.clone();
            notifications::publish_osk_prefs(&ctx, &before);
            let category = nav_id(KEYBOARD);
            let theme = osk_position_dropdown::theme_root_focus_id();
            let preview = osk_position_dropdown::theme_preview_focus_id();
            let shop = Id::unique(("bp-set-row", KEYBOARD, "osk-points-shop"));
            let mut now = 1.0;
            let publish_root = std::cell::Cell::new(true);
            let mut frame = |bp: &mut BigPicture, dir: Option<Dir>, b: bool, events, viewer: FixtureViewer| {
                now += 0.1;
                app.demo = viewer == FixtureViewer::Demo;
                app.state.steam_id = if viewer == FixtureViewer::Missing { 0 } else { 17 };
                assert!(!app.state.online());
                bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
                let mut actions = Vec::new();
                let mut presses = if b { vec![(Press::B, false)] } else { Vec::new() };
                let mut receipt = None;
                let mut direction = dir;
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(now), events,
                    ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    let mut paint = bp.root_view_scale_paint_for_output(
                        screen, ctx.pixels_per_point(), ctx.zoom_factor(),
                        app.prefs.bigpicture_scale, density, Some(&output),
                    );
                    let (s, text_pct) = bp.finalize_root_view_scale_paint(&mut paint);
                    settings_paint::publish_native_text_scale(ctx, text_pct);
                    if publish_root.get() {
                        chrome::publish_root_launcher_geometry_with_text(
                            ctx, screen, paint.committed, paint.picture,
                            settings_paint::text_scale_factor(text_pct),
                        );
                    }
                    let glass = chrome::root_launcher_glass_scale(ctx);
                    // Hold the reserved bands fixed when withholding the new
                    // ROOT sample. Only its presence should change the rail.
                    let u = glass.unwrap_or(chrome_px);
                    let view = Rect::from_min_max(pos2(0.0, 40.0 * u),
                        pos2(screen.right(), screen.bottom() - 41.5 * u));
                    let input = capture_settings_dropdown(bp, ctx, &mut presses, true, true);
                    if input.blocks_background {
                        bp.focus.pause_frame();
                    } else {
                        bp.focus.begin(ui, direction.take(), false);
                    }
                    presses.clear();
                    let mut f = Frame {
                        app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s, view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                        lb: false, rb: false, start: false, stick_scroll: 0.0,
                    };
                    if viewer != FixtureViewer::Current {
                        assert!(keyboard_preview::scope(bp, &f, ui.ctx()).is_none(),
                            "the production preview gate rejects {viewer:?}");
                    }
                    page(bp, ui, &mut f);
                    draw_settings_dropdown(bp, ui, &mut f, screen, &input, |_| {});
                    bp.focus.end(&[category], super::super::top_search_id());
                    // end_pass swaps widget registries. A post-pass read_response
                    // can pair the current scale with the previous Keyboard row.
                    let ctx = ui.ctx();
                    let rail = ctx.viewport(|v| v.this_pass.widgets.get(category)
                        .map(|w| (w.id, w.rect, w.interact_rect, w.enabled)));
                    let sample = (ctx.viewport_id(), ctx.cumulative_pass_nr(), rail);
                    receipt = Some((paint.committed, paint.picture, glass,
                        settings_paint::settings_scale_readback(ctx), view, sample));
                });
                textures.finish(&mut out);
                assert!(actions.is_empty(), "preview must not dispatch Store, OSK, or save actions");
                assert_eq!(bp.settings.osk_prefs, before);
                assert_eq!(bp.page(), Page::Settings);
                assert_eq!(bp.settings.section, KEYBOARD);
                assert!(!bp.settings.root_row_ids.contains(&shop), "offline Store row must not be actionable");
                (receipt.unwrap(), bp.focus.current, bp.settings.keyboard_preview.is_open())
            };
            frame(&mut bp, None, false, vec![], FixtureViewer::Current);
            let checked_rail = |(viewport, pass, widget): (egui::ViewportId, u64, Option<(Id, Rect, Rect, bool)>)| {
                assert_eq!(viewport, egui::ViewportId::ROOT);
                let (id, rect, hit, enabled) = widget.expect("current Keyboard rail target");
                assert_eq!(id, category);
                assert!(enabled && rect.is_positive());
                assert_eq!(hit, rect, "complete Keyboard hit target on pass {pass}");
                (pass, rect)
            };
            let ((committed, picture, glass, settings, view, sample), focus, opened) =
                frame(&mut bp, None, false, vec![], FixtureViewer::Current);
            assert_eq!(committed, Some(mode));
            assert!((picture - root_px).abs() < 0.001, "{mode:?}, T={text}: {picture}");
            assert!((glass.unwrap() - chrome_px).abs() < 0.001);
            let (painted_text, _, css, draft) = settings.expect("real, settled Settings paint receipt");
            assert_eq!(painted_text, text);
            assert!(!draft);
            assert!((css - css_px).abs() < 0.001, "{mode:?}, T={text}: {css}");
            assert_eq!((focus, opened), (Some(category), false));

            let (live_pass, rail) = checked_rail(sample);
            assert!(view.expand(0.5).contains_rect(rail), "{mode:?}, T={text}: {rail:?}");
            assert!((40.0 * css_px - 1.0..=42.0 * css_px + 1.0).contains(&rail.height()));
            if matches!(density, Density::Unavailable(_)) {
                // The immediately preceding ROOT sample must expire on a
                // pass with the same viewport but no fresh publication.
                publish_root.set(false);
                let ((saved, neutral, stale, read, same_view, withheld), focus, opened) =
                    frame(&mut bp, None, false, vec![], FixtureViewer::Current);
                assert_eq!((saved, stale, same_view), (Some(mode), None, view));
                assert_eq!((focus, opened), (Some(category), false));
                assert!((neutral - root_px).abs() < 0.001);
                let (pct, _, fallback, draft) = read.expect("painted without a fresh ROOT sample");
                assert_eq!((pct, draft), (100, false));
                assert!((fallback - 1.06).abs() < 0.001);
                let (fallback_pass, small) = checked_rail(withheld);
                assert!(fallback_pass > live_pass);
                assert!(view.expand(0.5).contains_rect(small));
                assert!(small.height() < rail.height());

                publish_root.set(true);
                let ((_, _, fresh, read, current_view, republished), focus, opened) =
                    frame(&mut bp, None, false, vec![], FixtureViewer::Current);
                assert_eq!((current_view, focus, opened), (view, Some(category), false));
                assert!((fresh.expect("renewed ROOT sample") - chrome_px).abs() < 0.001);
                let (pct, _, restored, draft) = read.expect("restored Settings paint");
                assert_eq!((pct, draft), (100, false));
                assert!((restored - css_px).abs() < 0.001);
                let (renewed_pass, renewed) = checked_rail(republished);
                assert!(renewed_pass > fallback_pass);
                assert!(view.expand(0.5).contains_rect(renewed));
                assert!((renewed.height() - rail.height()).abs() < 0.1);
            }
            assert_eq!(frame(&mut bp, Some(Dir::Right), false, vec![], FixtureViewer::Current).1, Some(theme));
            frame(&mut bp, None, false, vec![], FixtureViewer::Current);
            let button = ctx.read_response(preview).expect("visible native preview button").rect;
            assert!(button.left() > rail.right() && view.contains_rect(button));
            let pos = button.center();
            let touch = |pressed| vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), pos, force: None,
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                },
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            for denied in [FixtureViewer::Demo, FixtureViewer::Missing] {
                // The visible button's previous permission is not a grant for
                // a newly invalid owner. A late release and a distinct fresh
                // contact must both be rejected on the actual Settings page.
                assert!(!frame(&mut bp, None, false, touch(true), FixtureViewer::Current).2);
                assert!(!frame(&mut bp, None, false, touch(false), denied).2);
                frame(&mut bp, None, false, vec![], denied);
                assert!(!frame(&mut bp, None, false, touch(true), denied).2);
                assert!(!frame(&mut bp, None, false, touch(false), denied).2);
                // Re-establish the production button's adjacent owner/rect
                // witness across two distinct neutral frames, not a delay.
                frame(&mut bp, None, false, vec![], FixtureViewer::Current);
                frame(&mut bp, None, false, vec![], FixtureViewer::Current);
                let current = ctx.read_response(preview).expect("repainted current-owner preview").rect;
                assert_eq!(current, button);
            }
            assert!(!frame(&mut bp, None, false, touch(true), FixtureViewer::Current).2);
            assert!(frame(&mut bp, None, false, touch(false), FixtureViewer::Current).2);
            frame(&mut bp, None, false, vec![], FixtureViewer::Current);
            let (_, focus, opened) = frame(&mut bp, None, true, vec![], FixtureViewer::Current);
            assert_eq!((focus, opened), (Some(preview), false));
        }
    });
}

// Drive the actual Keyboard page, not a hand-built row list or a forced target.
// Inputs are synthetic; never select the Points Shop or dispatch an OSK key.
#[test]
fn w52_keyboard_preview_dpad_root_modal_return_and_touch() {
    use crate::bigpicture::Press;
    with_slim_settings_host(|_, app| {
        // Keep the offline fixture client and isolated preview profile. Only its
        // in-memory frame snapshot is signed in, so the real gated shop row exists.
        app.demo = false;
        app.state = client::State::default();
        for event in [client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: 17, account: "keyboard-fixture".into() },
            client::Event::LaunchEpoch { owner: 17, epoch: 3 },
            client::Event::Link(client::Link::Online)] { app.state.apply(&event); }
        assert_eq!(crate::builtin::store::Store::native_theme_points_session(&app.state), Some((17,3,9)));
        for (scale, density, text_scale) in [
            (1.0_f32, 1.0_f32, 100),
            (1.42, 1.42, 100),
            (1.42, 1.5, 100),
            (1.5, 1.0, 100),
            (1.0, 1.0, 150),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.open_settings_at(KEYBOARD, 1.0);
            bp.settings.accessibility_loaded = true;
            bp.settings.accessibility_cfg.ui_text_scale_pct = text_scale;
            bp.settings.osk_prefs_loaded = true;
            let before = bp.settings.osk_prefs.clone();
            notifications::publish_osk_prefs(&ctx, &before);
            let theme = osk_position_dropdown::theme_root_focus_id();
            let preview = osk_position_dropdown::theme_preview_focus_id();
            let shop = Id::unique(("bp-set-row", KEYBOARD, "osk-points-shop"));
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
            let mut now = 1.0;
            let mut paint = |bp: &mut BigPicture, direction: Option<Dir>, a: bool, b: bool,
                events: Vec<egui::Event>, dpr: f32| {
                now += 0.1;
                bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
                let mut raw = egui::RawInput { focused: true, screen_rect: Some(screen),
                    time: Some(now), events, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut direction = direction;
                let mut presses: Vec<_> = [(Press::A, a), (Press::B, b)].into_iter()
                    .filter_map(|(p, down)| down.then_some((p, false))).collect();
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    let input = capture_settings_dropdown(bp, ui.ctx(), &mut presses, true, true);
                    if input.blocks_background { bp.focus.pause_frame(); } else {
                        bp.focus.begin(ui, direction.take(), presses.iter().any(|(p, _)| *p == Press::A));
                    }
                    presses.clear();
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: scale, view: screen, pad: 24.0, now, x: false, y: false, lt: false,
                        rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    page(bp, ui, &mut f);
                    draw_settings_dropdown(bp, ui, &mut f, screen, &input, |_| {});
                    bp.focus.end(&[nav_id(KEYBOARD)], super::super::top_search_id());
                });
                textures.finish(&mut out);
                assert!(actions.is_empty(), "preview must not dispatch a keyboard, preferences or Store action");
                assert_eq!(bp.page(), Page::Settings);
                assert_eq!(bp.settings.section, KEYBOARD);
                assert_eq!(bp.settings.osk_prefs, before);
                assert!(!bp.settings.osk_theme_dropdown.is_open() && !bp.osk_open());
                (bp.focus.current, bp.settings.keyboard_preview.is_open())
            };
            let neutral = |bp: &mut BigPicture, frame: &mut dyn FnMut(&mut BigPicture,
                Option<Dir>, bool, bool, Vec<egui::Event>, f32) -> (Option<Id>, bool)| {
                frame(bp, None, false, false, vec![], density);
            };
            neutral(&mut bp, &mut paint);
            neutral(&mut bp, &mut paint);
            assert!(bp.settings.root_rendered && bp.settings.root_row_ids.windows(3)
                .any(|group| group==[theme,preview,shop]),
                "the real rendered and permitted theme/preview/shop rows must be adjacent");
            // M28G: real provider and body registration order, including the last
            // stock layout/trackpad controls and the later appearance extensions.
            let row_id = |key: &str| Id::unique(("bp-set-row", KEYBOARD, key));
            let haptic = row_id("osk-haptic-strength");
            let desktop = osk_position_dropdown::root_focus_id();
            let overlay = row_id("osk-position-overlay");
            let edit = row_id(dropdowns::keyboard_layout_picker::EDIT_KEY);
            let trigger = row_id("osk-trigger-clicks");
            let sensitivity = row_id("osk-trackpad-sens");
            let extensions = [row_id("osk-scale"), row_id("osk-opacity")];
            let visit = osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx);
            let mut stock = vec![theme, preview, shop, haptic, desktop, overlay, edit];
            stock.extend(before.enabled_languages.iter().map(|layout|
                row_id(&visit.option_key(&format!("osk-current:{}", layout.bcp47())))));
            stock.extend([trigger, sensitivity]);
            let ids = &bp.settings.root_row_ids;
            let index = |id| ids.iter().position(|row| *row == id).expect("actual keyboard row");
            assert!(stock.windows(2).all(|pair| index(pair[1]) == index(pair[0]) + 1),
                "official controls must stay contiguous, not be displaced by extension rails");
            assert_eq!(&ids[ids.len()-2..], &extensions);
            assert!(index(sensitivity) < index(extensions[0]));
            for i in 1..=8 {
                let quick = row_id(&format!("osk-quick-chat-{i}"));
                if ids.contains(&quick) {
                    assert!(index(sensitivity) < index(quick) && index(quick) < index(extensions[0]));
                }
            }
            assert_eq!(paint(&mut bp, Some(Dir::Right), false, false, vec![], density), (Some(theme), false));
            neutral(&mut bp, &mut paint);
            assert_eq!(paint(&mut bp, Some(Dir::Down), false, false, vec![], density), (Some(shop), false));
            assert_eq!(paint(&mut bp, Some(Dir::Up), false, false, vec![], density), (Some(theme), false));
            assert_eq!(paint(&mut bp, Some(Dir::Right), true, false, vec![], density), (Some(preview), false),
                "moving horizontally must not replay mixed A");
            assert_eq!(paint(&mut bp, Some(Dir::Left), false, false, vec![], density), (Some(theme), false));
            assert_eq!(paint(&mut bp, Some(Dir::Right), false, false, vec![], density), (Some(preview), false));
            neutral(&mut bp, &mut paint);
            assert!(paint(&mut bp, None, true, false, vec![], density).1, "fresh A must open the preview");
            neutral(&mut bp, &mut paint);
            // B is owned by the open read-only preview even when density
            // invalidates its old hit rectangles on this very frame.
            assert_eq!(paint(&mut bp, None, true, true, vec![], density + 0.125),
                (Some(preview), false));
            neutral(&mut bp, &mut paint);
            assert_eq!(paint(&mut bp, Some(Dir::Down), false, false, vec![], density), (Some(shop), false));

            // Use the exact *painted* button, not a reference pixel, at each
            // scale. Releasing an old contact after a settled DPR change cannot
            // open; a separate fresh touchscreen tap must still work.
            neutral(&mut bp, &mut paint);
            let pos = ctx.read_response(preview).expect("visible independent button").rect.center();
            let touch = |pos, pressed| vec![
                egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                    pos, force: None },
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
            ];
            assert!(!paint(&mut bp, None, false, false, touch(pos, true), density).1);
            let new_dpr = density + 0.25;
            for _ in 0..2 { assert!(!paint(&mut bp, None, false, false, vec![], new_dpr).1); }
            assert!(!paint(&mut bp, None, false, false, touch(pos, false), new_dpr).1);
            paint(&mut bp, None, false, false, vec![], new_dpr);
            let pos = ctx.read_response(preview).expect("new density button").rect.center();
            assert!(!paint(&mut bp, None, false, false, touch(pos, true), new_dpr).1);
            assert!(paint(&mut bp, None, false, false, touch(pos, false), new_dpr).1);
            let shop_rect = ctx.read_response(shop).expect("painted backing shop row").rect;
            paint(&mut bp, None, false, false, vec![], new_dpr);
            let pos = shop_rect.center();
            // Coordinates that were owned by the settings body before
            // opening the modal cannot dispatch the backing shop action.
            paint(&mut bp, None, false, false, touch(pos, true), new_dpr);
            paint(&mut bp, None, false, false, touch(pos, false), new_dpr);
            assert!(!crate::builtin::store::Store::native_points_present(&ctx));

            // Close the preview and walk the real ordered root to the position
            // dropdown and the layout editor. Their B paths must restore the
            // semantic row and actual scroll target, without touching prefs.
            assert_eq!(paint(&mut bp, None, false, true, vec![], new_dpr), (Some(preview), false));
            for target in [shop, haptic, desktop] {
                for _ in 0..4 { paint(&mut bp, None, false, false, vec![], new_dpr); }
                assert_eq!(paint(&mut bp, Some(Dir::Down), false, false, vec![], new_dpr), (Some(target), false));
            }
            for _ in 0..8 { paint(&mut bp, None, false, false, vec![], new_dpr); }
            let desktop_scroll = bp.scroller("rows").target;
            paint(&mut bp, None, true, false, vec![], new_dpr);
            assert!(bp.settings.osk_position_dropdown.is_open());
            paint(&mut bp, None, false, false, vec![], new_dpr);
            assert_eq!(paint(&mut bp, None, false, true, vec![], new_dpr), (Some(desktop), false));
            assert!(!bp.settings.osk_position_dropdown.is_open());
            assert_eq!(bp.scroller("rows").target, desktop_scroll);

            for target in [overlay, edit] {
                for _ in 0..4 { paint(&mut bp, None, false, false, vec![], new_dpr); }
                assert_eq!(paint(&mut bp, Some(Dir::Down), false, false, vec![], new_dpr), (Some(target), false));
            }
            for _ in 0..8 { paint(&mut bp, None, false, false, vec![], new_dpr); }
            let edit_scroll = bp.scroller("rows").target;
            assert!(edit_scroll >= desktop_scroll);
            paint(&mut bp, None, true, false, vec![], new_dpr);
            assert!(settings_dropdown_open(&bp), "actual layout editor opens");
            paint(&mut bp, None, false, false, vec![], new_dpr);
            assert_eq!(paint(&mut bp, None, false, true, vec![], new_dpr), (Some(edit), false));
            assert!(!settings_dropdown_open(&bp));
            assert_eq!(bp.scroller("rows").target, edit_scroll);
        }
    });
}
