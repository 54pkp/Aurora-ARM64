//! Physical text for an already-authorized, native OSK draft.
//! Event::Text and platform IME Commit are literal, already committed text.
//! Clipboard and uncommitted IME text never enter this route.

use egui::{Context, Event, Id, ImeEvent, Key};

#[derive(Default)]
pub(super) struct DraftTextInput {
    frame: Option<u64>,
    inhibits_confirmation: bool,
    platform_preedit: bool,
    // A canceled platform composition can still emit its terminal Commit
    // on a later accepted frame. Do not confuse it with new literal text.
    retired_preedit: bool,
    // A lifecycle marker is recorded by this owner only. It can qualify
    // a new nonempty preedit on a later frame, not an untagged Commit.
    retired_boundary: bool,
    ime_owns_backspace: bool,
    // Repeats belong to the draft that received the original down edge.
    draft_backspace_down: bool,
}

/// Match one adjacent Text echo to each platform Commit, in either order.
/// No text history is kept: an independent key or next-frame Text still edits.
fn adjacent_commit_echoes(events: &[Event]) -> Vec<usize> {
    let mut echoes = Vec::new();
    let mut i = 0;
    while let (Some(first), Some(second)) = (events.get(i), events.get(i + 1)) {
        let echo = match (first, second) {
            (Event::Text(literal), Event::Ime(ImeEvent::Commit(commit))) if literal == commit => {
                Some(i)
            }
            (Event::Ime(ImeEvent::Commit(commit)), Event::Text(literal)) if literal == commit => {
                Some(i + 1)
            }
            _ => None,
        };
        if let Some(echo) = echo {
            echoes.push(echo);
            i += 2;
        } else {
            i += 1;
        }
    }
    echoes
}

impl DraftTextInput {
    /// Consume this owner's text while it owns the keyboard, even when the
    /// opening edge, a blur or a protected field must discard the text.
    pub(super) fn take_frame(&mut self, ctx: &Context, accept: bool) -> (String, bool) {
        let frame = ctx.cumulative_frame_nr();
        // Keep only a Boolean ownership fence in the same viewport. A new
        // draft can replace this struct on close before the platform's
        // outstanding preedit emits its terminal event. Never retain text.
        let pending = Id::new(("native-osk-retired-ime",ctx.viewport_id()));
        if self.frame.is_none() {
            self.retired_preedit = ctx.data(|data| data.get_temp::<bool>(pending).unwrap_or(false));
        }
        let replay = self.frame == Some(frame);
        if !replay {
            if frame.checked_sub(1) != self.frame {
                self.draft_backspace_down = false;
            }
            self.frame = Some(frame);
            self.inhibits_confirmation = self.platform_preedit;
            self.ime_owns_backspace = self.platform_preedit;
        }
        if !accept {
            self.retired_preedit |= self.platform_preedit;
            self.retired_boundary = false;
            self.platform_preedit = false;
        }
        let can_rearm = accept && !replay && self.retired_boundary;
        let mut boundary_seen = false;
        let mut drained_terminal = false;
        let mut text = String::new();
        ctx.input_mut(|input| {
            let mut echoes = adjacent_commit_echoes(&input.events).into_iter().peekable();
            // Without surrounding text this draft cannot safely perform the
            // deletion half of a replacement. Reject the commit half too.
            let replacement = input
                .events
                .iter()
                .any(|event| matches!(event, Event::Ime(ImeEvent::DeleteSurrounding { .. })));
            let mut index = 0;
            input.events.retain(|event| {
                let at = index;
                index += 1;
                let committed = match event {
                    Event::Text(_) if replacement || echoes.peek() == Some(&at) => {
                        if !replacement { echoes.next(); }
                        return false;
                    }
                    Event::Text(text) => text,
                    Event::Ime(ImeEvent::Commit(text)) => {
                        self.ime_owns_backspace = true;
                        self.inhibits_confirmation = true;
                        let retired = self.retired_preedit;
                        if !replay {
                            self.platform_preedit = false;
                            drained_terminal |= retired;
                        }
                        // Keep the entire old terminal batch retired, even
                        // if the backend coalesces more than one Commit.
                        if retired || replacement { return false; }
                        text
                    }
                    Event::Ime(ImeEvent::Preedit { text: preedit, .. }) => {
                        self.inhibits_confirmation = true;
                        self.ime_owns_backspace = true;
                        if !replay {
                            if !accept && !preedit.is_empty() {
                                self.retired_preedit = true;
                                self.retired_boundary = false;
                                drained_terminal = false;
                            }
                            self.platform_preedit = accept && !preedit.is_empty()
                                && (!self.retired_preedit || can_rearm);
                        }
                        return false;
                    }
                    Event::Ime(ImeEvent::Enabled) => {
                        // Enabled has no draft identity and can be followed
                        // by an old Commit, in this frame or a later one.
                        if self.retired_preedit {
                            self.inhibits_confirmation = true;
                            self.ime_owns_backspace = true;
                        }
                        if !replay && accept {
                            boundary_seen = true;
                            self.platform_preedit = false;
                        }
                        return false;
                    }
                    Event::Ime(ImeEvent::Disabled) => {
                        // A canceled preedit can report Disabled after the
                        // draft accepts input again. Its terminal frame still
                        // owns Backspace and confirmation, even after a handoff.
                        if self.platform_preedit || self.retired_preedit {
                            self.inhibits_confirmation = true;
                            self.ime_owns_backspace = true;
                        }
                        if !replay {
                            self.platform_preedit = false;
                            boundary_seen |= accept;
                        }
                        return false;
                    }

                    Event::Paste(_) | Event::Copy | Event::Cut => {
                        self.inhibits_confirmation = true;
                        return false;
                    }
                    Event::Ime(ImeEvent::DeleteSurrounding { .. }) => {
                        // This draft does not expose surrounding text to
                        // the platform IME. Discard its deletion request,
                        // but do not let Enter/RT or Backspace reinterpret
                        // the same native edit batch on our private draft.
                        self.inhibits_confirmation = true;
                        self.ime_owns_backspace = true;
                        return false;
                    }
                    // A held physical confirmation can outlast an IME
                    // commit or language/page change. The OSK treats it as
                    // one-shot; consume repeat tails at the text boundary too.
                    Event::Key { key: Key::Enter, pressed: true, repeat: true, .. } => {
                        self.inhibits_confirmation = true;
                        return false;
                    }
                    _ => return true,
                };
                self.inhibits_confirmation = true;
                if accept && !replay {
                    text.extend(committed.chars().filter(|c| {
                        !c.is_control() && !matches!(*c, '\u{2028}' | '\u{2029}')
                    }));
                }
                false
            });
            // The IME can finish while Backspace is still held. A repeat
            // after commit/cancel must not start deleting the committed text,
            // including when the window has already opened another draft.
            let editable = accept && !self.ime_owns_backspace;
            if !editable {
                self.draft_backspace_down = false;
            }
            input.events.retain(|event| match event {
                Event::Key { key: Key::Enter, .. } => !self.inhibits_confirmation,
                Event::Key { key: Key::Backspace, pressed, repeat, .. } => {
                    if !editable || replay {
                        return false;
                    }
                    if *pressed && *repeat {
                        return self.draft_backspace_down;
                    }
                    self.draft_backspace_down = *pressed;
                    true
                }
                _ => true,
            });
        });
        // A marker alone is not a terminal packet. Resume only after draining
        // the old batch, or after a nonempty preedit following an owner-local
        // marker from an earlier frame. No text or cursor data is persisted.
        if !replay {
            if drained_terminal || (can_rearm && self.platform_preedit) {
                self.retired_preedit = false;
                self.retired_boundary = false;
            } else if self.retired_preedit {
                self.retired_boundary |= boundary_seen;
            }
        }
        ctx.data_mut(|data| data.insert_temp(pending,self.platform_preedit || self.retired_preedit));
        (text, self.inhibits_confirmation)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) fn enter() -> Event {
        Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    pub(in super::super) fn enter_up() -> Event {
        let mut event = enter();
        if let Event::Key { pressed, .. } = &mut event { *pressed = false; }
        event
    }

    pub(in super::super) fn run(state: &mut DraftTextInput, ctx: &Context, events: Vec<Event>, accept: bool) -> (String, bool, Vec<Event>) {
        let mut result = None;
        let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            if result.is_none() {
                let (text, blocked) = state.take_frame(ui.ctx(), accept);
                result = Some((text, blocked, ui.input(|i| i.events.clone())));
            }
        });
        frame.textures_delta.clear();
        result.unwrap()
    }

    #[test]
    fn physical_search_is_literal_and_cannot_also_confirm() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        assert_eq!(run(&mut state, &ctx, vec![Event::Text("firefox".into()), enter(), enter_up()], true),
            ("firefox".into(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![enter()], true), (String::new(), false, vec![enter()]));
    }

    #[test]
    fn ime_preedit_blocks_enter_across_frames_until_commit() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        for events in [vec![Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None })], vec![enter(), enter_up()]] {
            assert_eq!(run(&mut state, &ctx, events, true), (String::new(), true, Vec::new()));
        }
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit("你🦀".into())), enter(), enter_up()], true),
            ("你🦀".into(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![enter()], true), (String::new(), false, vec![enter()]));
    }

    pub(in super::super) fn backspace(pressed: bool, repeat: bool) -> Event {
        Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        }
    }

    pub(in super::super) fn preedit(text: &str) -> Event {
        Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None })
    }

    #[test]
    fn m25l_game_draft_commit_and_adjacent_text_are_one_mixed_edit() {
        let value = "新e\u{301}👩‍💻";
        for mirror_first in [false, true] {
            let ctx = Context::default();
            let mut state = DraftTextInput::default();
            let empty = (String::new(), true, Vec::new());
            assert_eq!(run(&mut state, &ctx, vec![preedit("xin")], true), empty);
            let literal = Event::Text(value.into());
            let commit = Event::Ime(ImeEvent::Commit(value.into()));
            let mut events = if mirror_first {
                vec![literal.clone(), commit]
            } else {
                vec![commit, literal.clone()]
            };
            // Only one Text belongs to the Commit; an independent equal Text
            // and the nonmatching prefix/suffix must retain their order.
            events.insert(0, Event::Text("A".into()));
            events.extend([literal.clone(), Event::Text("尾".into()), enter(), enter_up()]);
            assert_eq!(
                run(&mut state, &ctx, events, true),
                (format!("A{value}{value}尾"), true, Vec::new()),
            );
            assert_eq!(
                run(&mut state, &ctx, vec![literal], true),
                (value.into(), true, Vec::new()),
            );
        }
    }

    #[test]
    fn m25l_game_draft_retirement_and_opaque_replacement_drop_commit_echo() {
        let value = "旧👩‍💻";
        let empty = (String::new(), true, Vec::new());
        for mirror_first in [false, true] {
            for retired in [false, true] {
                for delete_at in [0, 1, 2] {
                    let ctx = Context::default();
                    let mut state = DraftTextInput::default();
                    assert_eq!(run(&mut state, &ctx, vec![preedit("jiu")], true), empty);
                    if retired {
                        assert_eq!(run(&mut state, &ctx, vec![], false), empty);
                        state = DraftTextInput::default(); // new owner
                    }
                    let literal = Event::Text(value.into());
                    let commit = Event::Ime(ImeEvent::Commit(value.into()));
                    let mut events = if mirror_first { vec![literal, commit] } else { vec![commit, literal] };
                    if !retired {
                        let delete = Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 3, after_chars: 1 });
                        events.insert(delete_at, delete);
                    }
                    events.extend([enter(), backspace(true, false), enter_up(), backspace(false, false)]);
                    assert_eq!(run(&mut state, &ctx, events, true), empty);
                    let fresh = vec![backspace(true, false), backspace(false, false)];
                    assert_eq!(run(&mut state, &ctx, fresh.clone(), true), (String::new(), false, fresh));
                    assert_eq!(
                        run(&mut state, &ctx, vec![Event::Text(value.into())], true),
                        (value.into(), true, Vec::new()),
                    );
                }
            }
        }
    }

    #[test]
    fn w40_ime_backspace_does_not_edit_the_committed_draft() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let down = backspace(true, false);
        let up = backspace(false, false);
        let repeat = backspace(true, true);
        // Hold the key into the repeat frame; egui derives repeat from its key state.
        assert_eq!(run(&mut state, &ctx, vec![down.clone(), preedit("ni")], true),
            (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![repeat, up.clone()], true),
            (String::new(), true, Vec::new()));
        // The ending frame owns both edges; the following press is genuinely fresh.
        assert_eq!(run(&mut state, &ctx, vec![preedit(""), down.clone(), up.clone()], true),
            (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![down.clone(), up.clone()], true),
            (String::new(), false, vec![down, up]));
    }

    #[test]
    fn w51_held_ime_backspace_cannot_erase_a_commit_or_cross_drafts() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let down = backspace(true, false);
        let up = backspace(false, false);
        let repeat = backspace(true, true);
        let _ = run(&mut state, &ctx, vec![preedit("ni"), down.clone()], true);
        let commit = Event::Ime(ImeEvent::Commit("你你👩‍💻".into()));
        assert_eq!(run(&mut state, &ctx, vec![commit], true),
            ("你你👩‍💻".into(), true, vec![]));
        assert_eq!(run(&mut state, &ctx, vec![repeat.clone()], true).2, vec![]);
        let _ = run(&mut state, &ctx, vec![up.clone()], true);
        assert_eq!(run(&mut state, &ctx, vec![down.clone()], true).2, vec![down.clone()]);
        assert_eq!(run(&mut state, &ctx, vec![repeat.clone()], true).2, vec![repeat.clone()]);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        assert!(run(&mut state, &ctx, vec![repeat.clone()], true).2.is_empty());
        let _ = run(&mut state, &ctx, vec![up.clone(), down.clone()], true);
        let _ = run(&mut state, &ctx, vec![], false);
        assert_eq!(run(&mut state, &ctx, vec![repeat.clone()], true).2, vec![]);
        let mut next = DraftTextInput::default();
        assert_eq!(run(&mut next, &ctx, vec![repeat], true).2, vec![]);
        let _ = run(&mut next, &ctx, vec![up], true);
        assert_eq!(run(&mut next, &ctx, vec![down.clone()], true).2, vec![down]);
    }

    #[test]
    fn w52_native_ime_delete_cannot_become_draft_confirm_or_backspace() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        // No preedit and no Commit: this standalone IME edit must still
        // reserve this frame (the caller uses blocked to fence RT too).
        let deletion = Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 1, after_chars: 0 });
        let bs = backspace(true, false);
        let bs_up = backspace(false, false);
        assert_eq!(run(&mut state, &ctx,
            vec![enter(), bs.clone(), deletion.clone(), enter_up(), bs_up.clone()], true),
            (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![deletion, enter(), enter_up()], false),
            (String::new(), true, Vec::new()));
        let fresh = vec![enter(), enter_up(), bs, bs_up];
        assert_eq!(run(&mut state, &ctx, fresh.clone(), true), (String::new(), false, fresh));
    }

    #[test]
    fn w40_ime_disabled_without_commit_releases_confirmation_next_frame() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        assert_eq!(run(&mut state, &ctx, vec![preedit("shi")], true), (String::new(), true, Vec::new()));
        let disabled = Event::Ime(ImeEvent::Disabled);
        assert_eq!(run(&mut state, &ctx, vec![disabled, enter(), enter_up(), backspace(true, false), backspace(false, false)], true),
            (String::new(), true, Vec::new()));
        let fresh = vec![enter(), backspace(true, false)];
        assert_eq!(run(&mut state, &ctx, fresh.clone(), true), (String::new(), false, fresh));
    }

    #[test]
    fn w52_late_ime_disabled_fences_the_terminal_frame_across_drafts() {
        for replace in [false, true] {
            let ctx = Context::default();
            let mut state = DraftTextInput::default();
            let empty = (String::new(), true, Vec::new());
            assert_eq!(run(&mut state, &ctx, vec![preedit("ni")], true), empty);
            // Losing ownership (e.g. on a language change) can precede the
            // platform's terminal event. A reopened draft can be a new owner.
            assert_eq!(run(&mut state, &ctx, vec![], false), empty);
            if replace {
                state = DraftTextInput::default();
            }
            let down = backspace(true, false);
            let up = backspace(false, false);
            let terminal = vec![down.clone(), enter(), Event::Ime(ImeEvent::Disabled),
                up.clone(), enter_up()];
            assert_eq!(run(&mut state, &ctx, terminal, true), empty);

            // The terminal packet must neither touch the old draft nor disable
            // a genuinely new key edge on the following frame.
            let fresh = vec![enter(), enter_up(), down, up];
            assert_eq!(run(&mut state, &ctx, fresh.clone(), true),
                (String::new(), false, fresh));
        }
    }

    #[test]
    fn w40_cancelled_ime_commit_is_never_the_next_draft() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let joined = "\u{1f469}\u{200d}\u{1f4bb}";
        assert_eq!(run(&mut state, &ctx, vec![preedit("ni")], true), (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit("你".into())), enter(), enter_up()], false),
            (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit(joined.into())), enter(), enter_up()], true),
            (joined.into(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![enter()], true), (String::new(), false, vec![enter()]));
    }

    #[test]
    fn w45_late_platform_commit_after_rejected_frame_never_enters_reopened_draft() {
        let ctx=Context::default();
        let mut state=DraftTextInput::default();
        assert_eq!(run(&mut state,&ctx,vec![preedit("ni")],true),(String::new(),true,Vec::new()));
        let _=run(&mut state,&ctx,vec![],false);
        // A real close may replace the draft input object, not the window.
        let mut next=DraftTextInput::default();
        assert_eq!(run(&mut next,&ctx,vec![Event::Ime(ImeEvent::Commit("old".into())),enter(),enter_up()],true),
            (String::new(),true,Vec::new()));
        assert_eq!(run(&mut next,&ctx,vec![Event::Ime(ImeEvent::Enabled),preedit("new")],true),
            (String::new(),true,Vec::new()));
        assert_eq!(run(&mut next,&ctx,vec![Event::Ime(ImeEvent::Commit("fresh".into())),enter(),enter_up()],true),
            ("fresh".into(),true,Vec::new()));
    }

    #[test]
    fn w45_replacement_without_cancel_frame_and_repeat_confirmation_remain_exclusive() {
        let ctx=Context::default();
        let mut state=DraftTextInput::default();
        let _=run(&mut state,&ctx,vec![preedit("old")],true);
        let mut next=DraftTextInput::default();
        // A delayed old preedit continuation does not arm this new owner.
        assert_eq!(run(&mut next,&ctx,vec![preedit("late")],true),(String::new(),true,Vec::new()));
        assert_eq!(run(&mut next,&ctx,vec![Event::Ime(ImeEvent::Commit("old".into())),enter()],true),
            (String::new(),true,Vec::new()));
        let mut repeat=enter();
        if let Event::Key { repeat: flag, .. }=&mut repeat {*flag=true;}
        assert_eq!(run(&mut next,&ctx,vec![repeat,enter_up()],true),(String::new(),true,Vec::new()));
        assert_eq!(run(&mut next,&ctx,vec![enter(),enter_up()],true),
            (String::new(),false,vec![enter(),enter_up()]));
    }

    #[test]
    fn w52_retired_preedit_cleared_in_the_same_frame_does_not_rearm() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let blocked = (String::new(), true, Vec::new());
        assert_eq!(run(&mut state, &ctx, vec![preedit("old")], true), blocked);
        let _ = run(&mut state, &ctx, vec![], false);
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Enabled)], true), blocked);
        // A nonempty update that is already gone by the end of the batch
        // cannot prove the next frame belongs to this draft.
        assert_eq!(run(&mut state, &ctx, vec![preedit("late"), preedit("")], true), blocked);
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit("旧".into()))], true), blocked);
        assert_eq!(run(&mut state, &ctx, vec![preedit("now")], true), blocked);
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit("今".into()))], true),
            ("今".into(), true, Vec::new()));
    }

    #[test]
    fn w52_fresh_preedit_rearms_without_waiting_for_a_cancelled_commit() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let blocked = (String::new(), true, Vec::new());
        assert_eq!(run(&mut state, &ctx, vec![preedit("old")], true), blocked);
        let _ = run(&mut state, &ctx, vec![], false);
        // Preserve standalone literal typing while the old IME owns only
        // its own late lifecycle/terminal packets.
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Disabled),
            Event::Text("e🧪中".into())], true), ("e🧪中".into(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Enabled), preedit("new")], true), blocked);
        assert_eq!(run(&mut state, &ctx, vec![Event::Ime(ImeEvent::Commit("今".into()))], true),
            ("今".into(), true, Vec::new()));
    }

    #[test]
    fn unopened_or_protected_draft_discards_text_exclusively() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        assert_eq!(run(&mut state, &ctx, vec![Event::Text("stale".into()), enter()], false),
            (String::new(), true, Vec::new()));
        assert_eq!(run(&mut state, &ctx, vec![], true), (String::new(), false, Vec::new()));
    }

    #[test]
    fn ignores_clipboard_and_strips_line_or_control_characters() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        assert_eq!(run(&mut state, &ctx, vec![Event::Paste("unrelated".into()), Event::Copy, Event::Cut,
            Event::Text("A\nB\u{2028}C\u{2029}\u{001b}".into())], true), ("ABC".into(), true, Vec::new()));
    }

    #[test]
    fn w52_m28o_long_mixed_en_zh_draft_preserves_full_text_across_ime_echoes_and_retirement() {
        let ctx = Context::default();
        let mut state = DraftTextInput::default();
        let blocked = (String::new(), true, Vec::new());
        let long_zh = "这是一段用于验证高缩放与长文本输入框边界的中文混合草稿_e\u{301}👩‍💻_结尾".repeat(3);
        let long_en = " LongEnglishQuerySegment_0123456789".repeat(3);
        let long_en_raw = format!("{long_en}\n\u{2028}\u{001b}");

        assert_eq!(run(&mut state, &ctx, vec![preedit("changwenben")], true), blocked);
        let commit_events = vec![
            Event::Ime(ImeEvent::Commit(long_zh.clone())),
            Event::Text(long_zh.clone()),
            Event::Text(long_en_raw),
            enter(),
            enter_up(),
        ];
        assert_eq!(
            run(&mut state, &ctx, commit_events, true),
            (format!("{long_zh}{long_en}"), true, Vec::new()),
        );
        assert_eq!(
            run(&mut state, &ctx, vec![enter(), enter_up()], true),
            (String::new(), false, vec![enter(), enter_up()]),
        );

        // Retire an in-flight composition across owner replacement (e.g. dock/focus switch)
        // and verify stale long commits, echoes, and held Backspace repeats cannot leak.
        assert_eq!(run(&mut state, &ctx, vec![preedit("jiu")], true), blocked);
        assert_eq!(run(&mut state, &ctx, vec![], false), blocked);
        let mut next = DraftTextInput::default();
        let stale_batch = vec![
            Event::Ime(ImeEvent::Commit(long_zh.clone())),
            Event::Text(long_zh),
            backspace(true, true),
            enter(),
            enter_up(),
        ];
        assert_eq!(run(&mut next, &ctx, stale_batch, true), blocked);
        assert_eq!(run(&mut next, &ctx, vec![Event::Ime(ImeEvent::Enabled), preedit("xin")], true), blocked);
        assert_eq!(
            run(&mut next, &ctx, vec![
                Event::Ime(ImeEvent::Commit("新长文本".into())),
                Event::Text("新长文本".into()),
                Event::Text("_OK".into()),
            ], true),
            ("新长文本_OK".into(), true, Vec::new()),
        );
    }
}
