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
    output.textures_delta.clear();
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
