use super::tests::{m5_steam_context, preedit, w41_steam_fixture};
use super::*;

fn frame(
    ctx: &egui::Context,
    state: &mut OskState,
    target: Id,
    text: &mut String,
    scale: f32,
    now: f64,
    input: OskInput,
    events: Vec<egui::Event>,
) -> Option<GlobeLayoutSwitch> {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let mut input = Some(input);
    let mut receipt = None;
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            events,
            ..Default::default()
        },
        |ui| {
            if let Some(input) = input.take() {
                state.route_activity_ime(ctx, target);
                edit_template_search_physical(state, text, ctx, false);
                state.observe_activity_selection(ctx, target);
                state.set_confirm_down(input.confirm);
                let actions = draw_overlay(
                    state,
                    ui,
                    &Theme::default(),
                    scale,
                    screen,
                    now,
                    "Done",
                    input,
                );
                assert!(actions.is_empty(), "{actions:?}");
                receipt = state.take_globe_switch(ctx);
            }
        },
    );
    crate::test_textures::finish_frame(ctx, &mut output);
    receipt
}

#[test]
#[allow(deprecated)]
fn w52_globe_switch_retires_platform_ime_without_replacing_activity_selection_at_two_scales() {
    use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, ZhCnPinyin as Zh};
    use egui::{Event, ImeEvent};
    for scale in [1.0, 1.5] {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        state.allow_pinyin(true);
        let saved = OskPreferences {
            enabled_languages: vec![Zh, En, Fr],
            current_layout: Some(Zh),
            scale_pct: if scale > 1.0 { 150 } else { 100 },
            ..Default::default()
        };
        state.apply_preferences(saved);
        let target = Id::unique("synthetic-activity-globe-owner");
        let mut text = "甲e\u{301}末".to_owned();
        state.sync_target(target, &text);
        state.caret = 3;
        state.chat_selection = Some(ChatSelection {
            anchor: 1,
            active: 3,
            revision: Id::new(&text),
        });
        let idle = OskInput::default();
        let confirm = OskInput {
            confirm: true,
            ..Default::default()
        };
        let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
        let tick = |state: &mut OskState, text: &mut String, time, input, events| {
            frame(&ctx, state, target, text, scale, time, input, events)
        };
        assert!(tick(&mut state, &mut text, 1.0, idle, vec![]).is_none());
        assert!(
            tick(
                &mut state,
                &mut text,
                1.1,
                idle,
                vec![Event::Ime(ImeEvent::Enabled)]
            )
            .is_none()
        );
        assert!(state.activity_ime_armed);
        assert!(
            state
                .last_caps
                .iter()
                .any(|(cap, rect)| *cap == globe && rect.is_positive())
        );
        state.focus.current = Some(globe);
        let receipt = tick(&mut state, &mut text, 1.2, confirm, vec![]).expect("visible Globe");
        assert_eq!((receipt.from, receipt.to), (Zh, En));
        assert_eq!(
            (state.caret, state.activity_selection_range(&text)),
            (3, Some(1..3))
        );
        let mut confirmed = receipt.before;
        confirmed.current_layout = Some(En);
        state.accept_globe_confirmation(confirmed);
        // A terminal packet can include an old Enabled/empty preedit and a
        // mirrored Text. None is authority to replace the selection.
        tick(
            &mut state,
            &mut text,
            1.3,
            idle,
            vec![
                Event::Ime(ImeEvent::Enabled),
                Event::Ime(ImeEvent::Preedit {
                    text: String::new(),
                    active_range_chars: None,
                }),
                Event::Ime(ImeEvent::Commit("旧".into())),
                Event::Text("旧".into()),
            ],
        );
        assert_eq!(text, "甲e\u{301}末");
        assert_eq!(
            (state.caret, state.activity_selection_range(&text)),
            (3, Some(1..3))
        );
        // Real Emoji entry and ABC return keep the English matrix and the
        // same field selection. Neither moves the caret or applies an edit.
        let emoji = SteamExtraPage::Emoji.entry_id();
        state.focus.current = Some(emoji);
        tick(&mut state, &mut text, 1.34, confirm, vec![]);
        assert_eq!(state.steam_extra_page, SteamExtraPage::Emoji);
        tick(&mut state, &mut text, 1.35, idle, vec![]);
        state.focus.current = Some(emoji);
        tick(&mut state, &mut text, 1.36, confirm, vec![]);
        assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
        assert_eq!(state.current_language(), En);
        assert_eq!(state.activity_selection_range(&text), Some(1..3));
        tick(&mut state, &mut text, 1.37, idle, vec![]);
        // Cycle through a genuinely different direct matrix and back.
        for (time, expected) in [(1.4, Fr), (1.6, Zh)] {
            state.focus.current = Some(globe);
            let receipt = tick(&mut state, &mut text, time, confirm, vec![]).expect("fresh Globe");
            assert_eq!(receipt.to, expected);
            assert_eq!(state.activity_selection_range(&text), Some(1..3));
            tick(&mut state, &mut text, time + 0.1, idle, vec![]);
        }
        // A fresh preedit and terminal event still replace exactly the
        // original selected grapheme, once.
        tick(
            &mut state,
            &mut text,
            1.8,
            idle,
            vec![Event::Ime(ImeEvent::Preedit {
                text: "xin".into(),
                active_range_chars: None,
            })],
        );
        tick(
            &mut state,
            &mut text,
            1.9,
            idle,
            vec![
                Event::Ime(ImeEvent::Commit("新".into())),
                Event::Text("新".into()),
            ],
        );
        assert_eq!((text.as_str(), state.caret), ("甲新末", 2));
        assert!(state.activity_selection_range(&text).is_none());
    }
}

#[test]
fn w52_same_chat_close_reopens_selected_text_without_restoring_uncommitted_word() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
    let mut state = w41_steam_fixture();
    state.allow_pinyin(true);
    state.apply_preferences(OskPreferences {
        enabled_languages: vec![Zh, En],
        current_layout: Some(Zh),
        ..Default::default()
    });
    let target = Id::unique("synthetic-chat-layout-owner");
    let text = "甲e\u{301}末";
    state.sync_target(target, text);
    state.caret = 2;
    state.selected_all = true;
    preedit(&mut state, "nihao");
    assert!(state.composing());
    state.reset_chat_focus(target); // the same caller is used for opening and closing
    state.sync_target(target, text);
    state.reset_chat_focus(target);
    assert_eq!(state.current_language(), Zh);
    assert!(!state.composing());
    assert!(state.selected_all);
    assert_eq!(state.caret, 2);

    state.sync_target(Id::unique("different-draft-layout-owner"), text);
    assert!(!state.selected_all);
    assert_eq!(state.caret, text.chars().count());
}

#[test]
fn m25l_paged_candidate_replaces_one_mixed_selection() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
    use egui::{Event, Key, Modifiers};

    let event = |key, pressed, repeat| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
    };
    for (scale, scale_pct) in [(1.0, 100), (1.5, 150)] {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        state.allow_pinyin(true);
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![Zh, En],
            current_layout: Some(Zh),
            scale_pct,
            ..Default::default()
        });
        let target = Id::unique("m25l-mixed-phrase-selection");
        let selected = "A\u{301}👩‍💻字";
        let original = format!("前{selected}TAIL后");
        let mut text = original.clone();
        state.sync_target(target, &text);
        state.caret = 1 + selected.chars().count();
        state.chat_selection = Some(ChatSelection {
            anchor: 1,
            active: state.caret,
            revision: Id::new(&text),
        });

        preedit(&mut state, "shi");
        let tick = |state: &mut OskState, text: &mut String, now, events| {
            frame(&ctx, state, target, text, scale, now, OskInput::default(), events)
        };
        assert!(tick(&mut state, &mut text, 2.0, vec![]).is_none());
        assert!(tick(&mut state, &mut text, 2.1, vec![event(Key::ArrowRight, true, false)]).is_none());
        assert_eq!(state.pinyin.page(), 2);
        assert_eq!(text, original);
        assert_eq!(state.activity_selection_range(&text), Some(1..state.caret));

        let mut expected = state.pinyin.clone();
        let word = expected.commit(0).expect("painted candidate on page 2");
        let old_space = || vec![
            event(Key::Space, true, false), Event::Text(" ".into()),
            event(Key::Space, true, true), Event::Text(" ".into()),
            event(Key::Space, false, false),
        ];
        assert!(tick(&mut state, &mut text, 2.2, old_space()).is_none());
        assert_eq!(text, format!("前{word}TAIL后"));
        assert_eq!(state.caret, 1 + word.chars().count());
        assert_eq!(state.activity_selection_range(&text), None);
        assert_eq!(state.pinyin.preedit(), expected.preedit());

        assert!(!state.composing(), "first candidate on this full-spelling page consumes shi");
        let undo = |pressed, repeat| Event::Key {
            key: Key::Z, physical_key: None, pressed, repeat, modifiers: Modifiers::COMMAND,
        };
        assert!(tick(&mut state, &mut text, 2.23, vec![undo(true, false)]).is_none());
        assert_eq!(text, original);
        assert_eq!(state.activity_selection_range(&text), Some(1..1 + selected.chars().count()));
        assert!(tick(&mut state, &mut text, 2.24, vec![undo(true, true), undo(false, false)]).is_none());
        assert_eq!(text, original, "held Undo cannot perform any second edit");

        preedit(&mut state, "shi");
        assert!(tick(&mut state, &mut text, 2.25, vec![event(Key::ArrowRight, false, false), event(Key::ArrowRight, true, false)]).is_none());
        assert_eq!(state.pinyin.page(), 2);
        assert!(tick(&mut state, &mut text, 2.26, old_space()).is_none());
        assert_eq!(text, format!("前{word}TAIL后"));

        // A Backspace that erased the last local syllable cannot continue into
        // the selected word after the layout switch; a new press can edit it.
        state.cancel_preedit();
        preedit(&mut state, "n");
        let edited = text.clone();
        assert!(tick(&mut state, &mut text, 2.3, vec![event(Key::Backspace, true, false)]).is_none());
        assert!(!state.composing());
        state.switch_layout();
        assert_eq!(state.current_language(), En);
        assert!(tick(&mut state, &mut text, 2.4, vec![event(Key::Backspace, true, true)]).is_none());
        assert_eq!(text, edited);
        assert!(tick(&mut state, &mut text, 2.5, vec![event(Key::Backspace, false, false)]).is_none());
        assert!(tick(&mut state, &mut text, 2.6, vec![event(Key::Backspace, true, false)]).is_none());
        let (last, _) = word.char_indices().last().expect("nonempty Chinese candidate");
        assert_eq!(text, format!("前{}TAIL后", &word[..last]));
    }
}

#[test]
fn m26j_held_triggers_retire_across_layout_candidate_emoji_and_reopen() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};

    let held = client::TouchpadFinger { down: true, x: 0.25, y: 0.75, click: false };
    let live = [held; 2];
    let neutral = [client::TouchpadFinger::default(); 2];
    let frame = |n| (egui::ViewportId::ROOT, n);

    for boundary in 0..5 {
        let mut state = w41_steam_fixture();
        state.allow_pinyin(true);
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![Zh, En],
            current_layout: Some(Zh),
            ..Default::default()
        });
        let target = Id::unique(("m26j-trigger-owner", boundary));
        state.sync_target(target, "existing draft");
        preedit(&mut state, "ni");
        if boundary == 4 {
            state.set_steam_extra_page(SteamExtraPage::Emoji);
            assert!(state.extra_spelling.is_some());
        }

        state.update_touchpads(live, true);
        assert_eq!(state.trigger_click.plan(frame(1), true, [true; 2], live),
            ([true; 2], [true; 2]), "both fresh sides can select");
        let mut edits = Vec::new();
        match boundary {
            0 => {
                state.switch_layout();
            }
            1 => {
                commit_candidate(&mut state, 0, &mut edits);
            }
            2 => {
                state.cancel_preedit();
                state.set_steam_extra_page(SteamExtraPage::Emoji);
            }
            3 => {
                state.reset_focus();
                state.sync_target(target, "existing draft");
            }
            4 => {
                state.switch_layout_from_globe(&m5_steam_context());
                assert_eq!(state.current_language(), En);
                assert!(state.extra_spelling.is_none());
            }
            _ => unreachable!(),
        }
        if boundary == 1 {
            assert!(!edits.is_empty() && edits.iter().all(|action| matches!(action, OverlayAction::Char(_))));
        } else {
            assert!(edits.is_empty(), "changing the cap map cannot commit preedit");
            assert!(!state.composing(), "only unsubmitted spelling is cancelled");
        }

        state.update_touchpads(live, true);
        assert_eq!(state.trigger_click.plan(frame(2), true, [true; 2], live),
            ([false; 2], [true; 2]), "old cap map still owned by both held contacts");
        state.update_touchpads(neutral, true);
        state.update_touchpads(live, true);
        assert_eq!(state.trigger_click.plan(frame(3), true, [true; 2], live),
            ([false; 2], [true; 2]), "neutral and reacquire in the same batch cannot retarget");
        assert_eq!(state.trigger_click.plan(frame(3), false, [true; 2], live),
            ([false; 2], [true; 2]), "no egui re-pass replay");
        assert_eq!(state.trigger_click.plan(frame(4), true, [false, true], live),
            ([false, true], [false, true]), "a later distinct trigger is accepted");
    }
}

#[allow(clippy::too_many_arguments)]
fn w53_render(
    ctx: &egui::Context,
    textures: &mut crate::test_textures::FrameTextures,
    state: &mut OskState,
    target: Id,
    text: &mut String,
    screen: Rect,
    scale: f32,
    now: f64,
    input: OskInput,
) -> (Option<GlobeLayoutSwitch>, Vec<egui::epaint::ClippedShape>) {
    let mut input = Some(input);
    let mut receipt = None;
    let mut actions = Vec::new();
    let mut output = ctx.run_ui(egui::RawInput {
        screen_rect: Some(screen), time: Some(now), ..Default::default()
    }, |ui| {
        if let Some(input) = input.take() {
            state.route_activity_ime(ctx, target);
            edit_template_search_physical(state, text, ctx, false);
            state.observe_activity_selection(ctx, target);
            state.set_confirm_down(input.confirm);
            actions = draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Search", input);
            receipt = state.take_globe_switch(ctx);
        }
    });
    textures.finish(&mut output);
    assert!(actions.is_empty(), "{actions:?}");
    (receipt, output.shapes)
}

#[test]
fn w53_emoji_language_control_never_inserts_space_or_replays_candidate() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
    let idle = OskInput::default();
    for scale in [1.0, 1.5] {
        for layouts in [vec![Zh, En], vec![Zh]] {
            let multi = layouts.len() > 1;
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            state.allow_pinyin(true);
            state.apply_preferences(OskPreferences {
                enabled_languages: layouts,
                current_layout: Some(Zh),
                scale_pct: 125,
                trigger_clicks: true,
                ..Default::default()
            });
            let target = Id::unique("w53-emoji-layout-synthetic-owner");
            let mut draft = "AabcdZ".to_owned();
            state.sync_target(target, &draft);
            state.caret = 1;
            state.chat_selection = Some(ChatSelection {
                anchor: 5, active: 1, revision: Id::new(&draft),
            });
            preedit(&mut state, "shi");
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let mut tick = |state: &mut OskState, draft: &mut String, now, input|
                w53_render(&ctx, &mut textures, state, target, draft, screen, scale / 1.25, now, input).0;
            assert!(tick(&mut state, &mut draft, 1.0, idle).is_none());
            assert!(tick(&mut state, &mut draft, 1.1, idle).is_none());

            state.focus.current = Some(SteamExtraPage::Emoji.entry_id());
            assert!(tick(&mut state, &mut draft, 1.2,
                OskInput { confirm: true, rt: true, ..Default::default() }).is_none());
            assert_eq!(state.steam_extra_page, SteamExtraPage::Emoji);
            assert!(!state.composing() && state.extra_spelling.is_some());
            assert!(tick(&mut state, &mut draft, 1.3, idle).is_none());
            let language = emoji_layout_key_id();
            let space = super::tests::w41_cap_rect(&state, Id::unique(("bp-osk-k", 4usize, 2usize)));
            assert_eq!(state.focus.exists(language), multi);
            if !multi {
                assert_eq!(state.current_language(), Zh);
                assert!(state.extra_spelling.is_some(), "no fake language action for one layout");
                continue;
            }
            let cap = super::tests::w41_cap_rect(&state, language);
            assert!(cap.is_positive() && space.is_positive() && cap.right() < space.left());
            // A held reticle from this visit cannot lend a release+RT to the
            // replacement QWERTY keyboard or fall through to Submit.
            let pad = client::TouchpadFinger { down: true, click: false, x: 0.5, y: 0.5 };
            state.update_touchpads([Default::default(), pad], true);
            state.focus.current = Some(language);
            let revision = state.native_layout_revision;
            let receipt = tick(&mut state, &mut draft, 1.4,
                OskInput { confirm: true, rt: true, y: true, ..Default::default() })
                .expect("explicit, visible language action");
            assert_eq!((receipt.from, receipt.to), (Zh, En));
            assert_eq!(state.native_layout_revision, revision.wrapping_add(1));
            assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
            assert!(!state.composing() && state.extra_spelling.is_none());
            state.update_touchpads(Default::default(), true);
            let mut release = OskInput::default();
            release.handle_press(super::super::input::Press::Rt, false);
            assert!(tick(&mut state, &mut draft, 1.5, release).is_none());
            assert_eq!(state.current_language(), En);
            assert_eq!(state.native_layout_revision, revision.wrapping_add(1));
            assert_eq!(draft, "AabcdZ");
            let selection = state.chat_selection.expect("unchanged reverse selection");
            assert_eq!((selection.anchor, selection.active), (5, 1));
        }
    }
}

#[test]
fn w53_pinyin_narrow_preedit_keeps_edit_tail_and_limit_receipt() {
    use OskInputLanguage::ZhCnPinyin as Zh;
    // Drive the real OSK X hold across capacity at narrow widths. The
    // companion measured painter test isolates the same 300/460 rail.
    for (width, scale) in [(300.0, 1.5), (460.0, 1.875)] {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        state.allow_pinyin(true);
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![Zh],
            current_layout: Some(Zh),
            scale_pct: 125,
            ..Default::default()
        });
        let target = Id::unique("w53-pinyin-capacity-owner");
        let mut draft = "AabcdZ".to_owned();
        state.sync_target(target, &draft);
        state.caret = 1;
        state.chat_selection = Some(ChatSelection {
            anchor: 5, active: 1, revision: Id::new(&draft),
        });
        let raw = format!("{}shiz", "shi'".repeat(15));
        preedit(&mut state, &raw);
        assert!(state.pinyin.at_capacity());
        let idle = OskInput::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 1080.0));
        let mut tick = |state: &mut OskState, draft: &mut String, now, input|
            w53_render(&ctx, &mut textures, state, target, draft, screen, scale / 1.25, now, input).1;
        let _ = tick(&mut state, &mut draft, 1.0, idle);
        let filled = tick(&mut state, &mut draft, 1.1, idle);
        assert_eq!(state.pinyin.preedit(), raw);
        let candidate = super::tests::w41_cap_rect(&state, Id::unique(("bp-osk-pinyin", 2usize)));
        let limit = t!("Pinyin limit reached");
        let has_ink = |shapes: &[egui::epaint::ClippedShape], label: &dyn Fn(&str) -> bool| {
            shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(ink)
                if shape.clip_rect.right() <= candidate.left()
                    && (shape.clip_rect.center().y - candidate.center().y).abs() < 0.01
                    && shape.clip_rect.contains_rect(ink.galley.mesh_bounds.translate(ink.pos.to_vec2()))
                    && !ink.galley.elided && label(ink.galley.text())))
        };
        let warning = |label: &str| label == "!" || label == limit;
        assert!(has_ink(&filled, &warning), "visible, separately clipped limit receipt");
        assert!(has_ink(&filled, &|label| label.ends_with('z')), "at-cap active letter");
        state.set_launcher_osk_x_down(true);
        let _ = tick(&mut state, &mut draft, 2.0, OskInput { x: true, ..Default::default() });
        assert!(!state.pinyin.at_capacity());
        assert_eq!(state.pinyin.preedit(), &raw[..raw.len() - 1]);
        let repeated = tick(&mut state, &mut draft, 2.5, idle);
        // Paint precedes the dispatched repeat in this same production frame.
        assert!(!has_ink(&repeated, &warning), "do not retain a stale saturation receipt");
        assert!(has_ink(&repeated, &|label| label.ends_with('i')), "post-limit active letter");
        assert_eq!(state.pinyin.preedit(), &raw[..raw.len() - 2]);
        state.set_launcher_osk_x_down(false);
        let _ = tick(&mut state, &mut draft, 3.0, idle);
        assert_eq!(state.pinyin.preedit(), &raw[..raw.len() - 2]);
        assert_eq!(draft, "AabcdZ");
        assert_eq!(state.activity_selection_range(&draft), Some(1..5));
    }
}


#[test]
fn w53_toggle_lang_multipass_fences_double_flip_and_same_frame_rt() {
    use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, ZhCnPinyin as Zh};
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
    for (scale, pct) in [(1.0, 100), (1.42, 142), (1.5, 150)] {
        for cycle in [vec![Zh, En], vec![Zh, En, Fr]] {
            let ctx = m5_steam_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = w41_steam_fixture();
            state.allow_pinyin(true);
            state.apply_preferences(OskPreferences {
                enabled_languages: cycle.clone(), current_layout: Some(Zh), scale_pct: pct,
                ..Default::default()
            });
            state.sync_target(Id::unique("w53-multipass-owner"), "甲\n乙");
            let mut tick = |state: &mut OskState, now, activate: bool, discard: bool| {
                let mut passes = 0usize;
                let mut actions = Vec::new();
                let mut views = Vec::new();
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), ..Default::default()
                }, |ui| {
                    state.set_confirm_down(activate);
                    actions.extend(draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Done",
                        OskInput { confirm: activate, rt: activate, ..Default::default() }));
                    views.push((state.current_language(), state.globe_switch.as_ref().map(|r| (r.from, r.to))));
                    passes += 1;
                    if discard && passes == 1 { ui.ctx().request_discard("w53 candidate bar reflow"); }
                });
                textures.finish(&mut output);
                (passes, actions, views)
            };
            tick(&mut state, 1.0, false, false);
            tick(&mut state, 1.2, false, false);
            let mut now = 1.5;
            for (from, to) in cycle.iter().copied().zip(cycle.iter().copied().cycle().skip(1)) {
                state.focus.current = Some(globe);
                let (passes, actions, views) = tick(&mut state, now, true, true);
                assert!(passes >= 2, "discard must exercise a real second pass");
                assert!(actions.is_empty(), "RT cannot submit on the replacement matrix: {actions:?}");
                assert!(views.iter().all(|v| *v == (to, Some((from, to)))), "{views:?}");
                // take_globe_switch still rejects consumption on a different pass.
                let mut confirmed = state.prefs.clone();
                confirmed.current_layout = Some(to);
                state.accept_globe_confirmation(confirmed);
                tick(&mut state, now + 0.08, false, false);
                now += 0.2;
            }
            assert_eq!(state.current_language(), Zh);
            preedit(&mut state, "shi");
            tick(&mut state, now, false, false);
            assert!(state.composing());
            state.focus.current = Some(globe);
            let (passes, actions, views) = tick(&mut state, now + 0.1, true, true);
            assert!(passes >= 2 && actions.is_empty(), "{passes} {actions:?}");
            assert!(views.iter().all(|v| *v == (En, None)), "preedit retires durable writes: {views:?}");
            assert!(!state.composing());
        }
    }
}

#[test]
fn m55o_owned_cancel_batch_retires_word_submit_and_preserves_request_original() {
    use client::ingame::{TextInputRequest, TextInputSession};
    use OverlayAction::{Char, Escape, Hide, Submit};
    for terminal in [Escape, Hide] {
        let request = || TextInputRequest {
            app_id: 7, floating: true, password: false, multiline: false,
            description: "synthetic draft".into(), max_chars: Some(20),
            original_text: "original".into(),
        };
        let mut session = TextInputSession::begin(request());
        let mut pinyin = super::super::pinyin::Pinyin::default();
        for ch in "nihao".chars() { pinyin.push(ch); }
        let word = pinyin.commit(0).expect("real candidate");
        let mut actions: Vec<_> = word.chars().map(Char).chain([Submit]).collect();
        let unchanged = actions.clone();
        assert!(!queue_owned_draft_cancel(false, terminal, &mut actions));
        assert_eq!(actions, unchanged, "unbound editor is not owned-cancel");
        assert!(!queue_owned_draft_cancel(true, Submit, &mut actions));
        assert_eq!(actions, unchanged, "Submit alone is not Cancel");
        assert!(queue_owned_draft_cancel(true, terminal, &mut actions));
        assert_eq!(actions, [terminal], "no old word or Submit leaves the batch");

        // A draft may have earlier accepted edits. Cancellation of the actual
        // TextInputSession still returns the original and no submitted bytes.
        session.draft_mut().push_str(word);
        let cancelled = session.cancel();
        assert!(!cancelled.submitted);
        assert_eq!(cancelled.text, "original");
        assert_eq!(cancelled.utf8_len_with_nul(), 0);
        let mut next = TextInputSession::begin(request());
        next.draft_mut().push('X');
        let fresh = next.submit();
        assert!(fresh.submitted);
        assert_eq!(fresh.text, "originalX");
    }
}

#[test]
fn m55o_owned_osk_language_switch_release_with_b_and_fresh_reopen() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
    use client::ingame::{TextInputRequest, TextInputSession};
    use super::tests::{w18_osk_pointer_edge, w41_cap_rect};
    let idle = OskInput::default();
    let confirm = OskInput { confirm: true, ..Default::default() };
    let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
    let letter = Id::unique(("bp-osk-k", 2usize, 5usize));
    for (scale, pct) in [(1.0, 100), (1.5, 150)] {
        let ctx = m5_steam_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(true);
        let saved = OskPreferences {
            enabled_languages: vec![Zh, En], current_layout: Some(Zh), scale_pct: pct,
            ..Default::default()
        };
        state.apply_preferences(saved.clone());
        publish_overlay_preferences_for_test(&ctx, saved);
        let request = || TextInputRequest {
            app_id: 7, floating: true, password: false, multiline: false,
            description: "synthetic draft".into(), max_chars: Some(20),
            original_text: "original".into(),
        };
        let mut session = TextInputSession::begin(request());
        let original_target = Id::unique(("m55o-owned", 1));
        state.sync_target(original_target, session.draft());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut tick = |state: &mut OskState, now, input: OskInput, events| {
            let mut pending = Some(input);
            let mut actions = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), events, focused: true,
                ..Default::default()
            }, |ui| {
                if let Some(input) = pending.take() {
                    state.set_confirm_down(input.confirm);
                    actions = draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Insert text", input);
                }
            });
            textures.finish(&mut output);
            actions
        };
        assert!(tick(&mut state, 1.0, idle, vec![]).is_empty());
        preedit(&mut state, "nihao");
        assert!(state.composing());
        assert!(tick(&mut state, 1.2, idle, vec![]).is_empty());
        assert!(w41_cap_rect(&state, globe).is_positive());
        state.focus.current = Some(globe);
        assert!(tick(&mut state, 1.4, confirm, vec![]).is_empty());
        assert_eq!(state.current_language(), En);
        assert!(!state.composing(), "old Pinyin must retire on real layout switch");
        assert!(state.globe_switch.is_none(), "composing switch is local only");
        assert!(tick(&mut state, 1.5, idle, vec![]).is_empty());
        assert!(tick(&mut state, 1.6, idle, vec![]).is_empty());
        let pos = w41_cap_rect(&state, letter).center();
        assert!(tick(&mut state, 1.7, idle, w18_osk_pointer_edge(pos, true)).is_empty());
        let cancel = tick(&mut state, 1.8, OskInput { back: true, rt: true, ..Default::default() },
            w18_osk_pointer_edge(pos, false));
        assert_eq!(cancel, [OverlayAction::Hide], "same-frame Up and RT cannot beat B");
        let max = session.max_chars();
        let outcome = apply_overlay_action(&mut state, session.draft_mut(), cancel[0], max, false);
        assert!(outcome.hide && !outcome.changed && !outcome.submitted);
        assert_eq!(session.draft(), "original");
        assert!(!state.composing() && state.focus.current.is_none());
        let result = session.cancel();
        assert!(!result.submitted && result.text == "original");
        assert_eq!(result.utf8_len_with_nul(), 0);

        let mut next = TextInputSession::begin(request());
        state.sync_target(Id::unique(("m55o-owned", 2)), next.draft());
        assert!(tick(&mut state, 2.0, idle, w18_osk_pointer_edge(pos, false)).is_empty());
        assert!(tick(&mut state, 2.2, idle, vec![]).is_empty());
        assert!(!state.composing());
        assert!(!state.last_caps.is_empty());
        assert_eq!(next.draft(), "original");
        // Fresh live English layout activation has an independent action.
        // A cancelled spelling cannot become a word merely by reopening.
        if state.current_language() == Zh {
            state.focus.current = Some(globe);
            assert!(tick(&mut state, 2.3, confirm, vec![]).is_empty());
            assert!(tick(&mut state, 2.4, idle, vec![]).is_empty());
            assert!(tick(&mut state, 2.5, idle, vec![]).is_empty());
        }
        assert_eq!(state.current_language(), En);
        assert!(w41_cap_rect(&state, letter).is_positive());
        state.focus.current = Some(letter);
        let mut actions = tick(&mut state, 2.6, confirm, vec![]);
        actions.extend(tick(&mut state, 2.7, idle, vec![]));
        assert_eq!(actions, [OverlayAction::Char('g')]);
        let max = next.max_chars();
        let edit = apply_overlay_action(&mut state, next.draft_mut(), actions[0], max, false);
        assert!(edit.changed && !edit.submitted && !edit.hide);
        assert_eq!(next.draft(), "originalg");
    }
}
