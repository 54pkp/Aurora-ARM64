//! Physical text for an already-authorized, native OSK draft.
//! Event::Text and platform IME Commit are literal, already committed text.
//! Clipboard and uncommitted IME text never enter this route.

use egui::{Context, Event, ImeEvent, Key};

#[derive(Default)]
pub(super) struct DraftTextInput {
    frame: Option<u64>,
    inhibits_confirmation: bool,
    platform_preedit: bool,
}

impl DraftTextInput {
    /// Consume this owner's text while it owns the keyboard, even when the
    /// opening edge, a blur or a protected field must discard the text.
    pub(super) fn take_frame(&mut self, ctx: &Context, accept: bool) -> (String, bool) {
        let frame = ctx.cumulative_frame_nr();
        let replay = self.frame == Some(frame);
        if !replay {
            self.frame = Some(frame);
            self.inhibits_confirmation = self.platform_preedit;
        }
        if !accept {
            self.platform_preedit = false;
        }
        let mut text = String::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let committed = match event {
                    Event::Text(text) => text,
                    Event::Ime(ImeEvent::Commit(text)) => {
                        if !replay { self.platform_preedit = false; }
                        text
                    }
                    Event::Ime(ImeEvent::Preedit { text: preedit, .. }) => {
                        self.inhibits_confirmation = true;
                        if !replay { self.platform_preedit = accept && !preedit.is_empty(); }
                        return false;
                    }

                    Event::Paste(_) | Event::Copy | Event::Cut => {
                        self.inhibits_confirmation = true;
                        return false;
                    }
                    Event::Ime(_) => return false,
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
            if self.inhibits_confirmation {
                input.events.retain(|event| !matches!(event, Event::Key { key: Key::Enter, .. }));
            }
        });
        (text, self.inhibits_confirmation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enter() -> Event {
        Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    fn enter_up() -> Event {
        let mut event = enter();
        if let Event::Key { pressed, .. } = &mut event { *pressed = false; }
        event
    }

    fn run(state: &mut DraftTextInput, ctx: &Context, events: Vec<Event>, accept: bool) -> (String, bool, Vec<Event>) {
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
}
