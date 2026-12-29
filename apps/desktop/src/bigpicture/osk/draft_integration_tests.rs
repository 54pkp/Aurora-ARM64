//! Full desktop OSK draft integration; the headless crate retains the pure text tests.
use egui::{Context, Event, ImeEvent};
use super::super::osk_draft_text::{DraftTextInput, tests::{backspace, enter, enter_up, preedit, run}};

#[test]
fn w52_retired_ime_batches_never_reach_the_new_mixed_draft() {
    use super::{OskState, insert_text_at_caret};

    for replace in [false, true] {
        for split_terminal in [false, true] {
            let ctx = Context::default();
            let mut state = DraftTextInput::default();
            let blocked = (String::new(), true, Vec::new());
            let mut field = "前👩‍💻tail".to_owned();
            let mut keyboard = OskState::default();
            keyboard.caret = "前👩‍💻".chars().count();
            let anchor = keyboard.caret;

            let uncertain = Event::Ime(ImeEvent::Preedit {
                text: "ni👩‍💻e".into(),
                active_range_chars: Some(2..5),
            });
            assert_eq!(run(&mut state, &ctx, vec![uncertain], true), blocked);
            let _ = run(&mut state, &ctx, vec![], false);
            if replace {
                state = DraftTextInput::default();
            }

            if split_terminal {
                assert_eq!(run(&mut state, &ctx, vec![preedit(""), Event::Ime(ImeEvent::Disabled)], true), blocked);
                assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Enabled)], true), blocked);
                // A marker and a gap do not identify a later old terminal.
                assert_eq!(run(&mut state, &ctx, vec![], true), (String::new(), false, vec![]));
            }
            let mut terminal = if split_terminal {
                Vec::new()
            } else {
                vec![Event::Ime(ImeEvent::Disabled), Event::Ime(ImeEvent::Enabled)]
            };
            terminal.extend([
                Event::Ime(ImeEvent::Commit("旧🧪x".into())),
                Event::Ime(ImeEvent::Commit("旧🧪x".into())),
                enter(), enter_up(), backspace(true, false), backspace(false, false),
            ]);
            let (stale, reserved, keys) = run(&mut state, &ctx, terminal, true);
            assert!(reserved && keys.is_empty());
            assert!(!insert_text_at_caret(&mut keyboard, &mut field, &stale, Some(64), false));
            assert_eq!(field, "前👩‍💻tail");
            assert_eq!(keyboard.caret, anchor);

            let _ = run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Enabled), preedit("xin")], true);
            let current = "新🦀e\u{301}";
            let (text, reserved, keys) = run(&mut state, &ctx, vec![
                Event::Ime(ImeEvent::Commit(current.into())), enter(), enter_up(),
            ], true);
            assert_eq!(text, current);
            assert!(reserved && keys.is_empty());
            assert!(insert_text_at_caret(&mut keyboard, &mut field, &text, Some(64), false));
            let (english, _, _) = run(&mut state, &ctx, vec![Event::Text("Z".into())], true);
            assert!(insert_text_at_caret(&mut keyboard, &mut field, &english, Some(64), false));
            assert_eq!(field, format!("前👩‍💻{current}Ztail"));
            assert_eq!(keyboard.caret, anchor + current.chars().count() + 1);
            assert_eq!(run(&mut state, &ctx, vec![enter(), enter_up()], true),
                (String::new(), false, vec![enter(), enter_up()]));
        }
    }
}
