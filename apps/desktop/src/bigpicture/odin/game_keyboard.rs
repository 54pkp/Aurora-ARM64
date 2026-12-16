//! Guide + X on a native game. Compose into a disposable, local draft and
//! commit the entire string to the active Wayland field only on confirmation.
//! This is independent of the Steamworks request-and-callback API.
use super::super::{
    Press,
    osk::{self, OskInput, OskState},
    paint,
};
use super::pinyin_probe;
use crate::odin_layer::text::Status;
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::{Theme, widgets as w};

// Even 1000 four-byte characters fit in the Wayland 4000 byte payload.
const MAX_CHARS: usize = 1000;

pub(super) struct Editor {
    osk: OskState,
    draft: String,
    status: Status,
    since: Option<f64>,
    closed: bool,
    submit: bool,
    too_long: bool,
    // Only advanced by the fixed demo destination in a virtual session.
    exercise: Option<u8>,
    budget: u8,
}

impl Editor {
    pub(super) fn new() -> Self {
        Self {
            osk: OskState::game_draft(),
            draft: String::new(),
            status: Status::Waiting,
            since: None,
            closed: false,
            submit: false,
            too_long: false,
            exercise: None,
            budget: 0,
        }
    }
    fn discard_draft(&mut self) {
        self.draft = String::new();
        self.osk = OskState::game_draft();
        self.osk.discard_presses();
        self.too_long = false;
        self.submit = false;
        self.exercise = None;
        self.budget = 0;
    }

    fn cancel(&mut self) {
        self.discard_draft();
        self.closed = true;
    }

    pub(super) fn change(&mut self, status: Status) {
        if self.status == status {
            return;
        }
        self.since = None;
        if self.status == Status::Active && status != Status::Active {
            // The new field must not see the previous field's draft, even
            // momentarily, and must not inherit a pending button release.
            self.discard_draft();
        }
        self.status = status;
        self.closed |= status == Status::Lost;
    }

    pub(super) fn label(&self) -> Option<&'static str> {
        if self.closed {
            return None;
        }
        Some(match self.status {
            Status::Waiting => "text-waiting",
            Status::Busy => "text-busy",
            Status::Protected => "text-protected",
            Status::Unsupported => "text-unsupported",
            Status::Lost => return None,
            Status::Active => match (self.exercise, self.draft.as_str()) {
                (Some(4), "你好游戏库") => "text-composed",
                (Some(_), _) => "text-typing",
                _ => "text-ready",
            },
        })
    }

    pub(super) fn take_submission(&mut self) -> Option<String> {
        if self.submit && self.closed && self.status == Status::Active && !self.too_long
            && !self.osk.composing() && !self.draft.is_empty() && self.draft.chars().count() <= MAX_CHARS
        {
            let text = std::mem::take(&mut self.draft);
            self.discard_draft();
            Some(text)
        } else {
            None
        }
    }

    fn apply_actions(&mut self, actions: &[osk::OverlayAction]) -> bool {
        use osk::OverlayAction::Char;
        if self.closed || self.status != Status::Active {
            return false;
        }
        if actions.iter().any(|a| matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape)) {
            self.cancel();
            return true;
        }
        let mut repaint = false;
        let mut checked_until = 0;
        for (i, &action) in actions.iter().enumerate() {
            // A word may be followed by Submit in the same frame. A Ctrl shortcut
            // consumes its Char and can change the selection before the next run.
            if i >= checked_until && matches!(action, Char(_)) && !self.osk.ctrl {
                let count = actions[i..].iter().take_while(|a| matches!(a, Char(_))).count();
                let used = if self.osk.selected_all { 0 } else { self.draft.chars().count() };
                if used + count > MAX_CHARS {
                    self.too_long = true;
                    return true;
                }
                checked_until = i + count;
            }
            let result = osk::apply_overlay_action(&mut self.osk, &mut self.draft, action, Some(MAX_CHARS), false);
            if result.hide {
                self.cancel();
                break;
            }
            if result.changed {
                self.too_long = false;
                repaint = true;
            }
            if result.submitted && !self.too_long && !self.osk.composing() && !self.draft.is_empty() {
                self.submit = true;
                self.closed = true;
                return true;
            }
        }
        repaint
    }

    fn finish_frame(&mut self, spelling: Option<super::super::pinyin::Spelling>, actions: &[osk::OverlayAction]) -> bool {
        if self.apply_actions(actions) {
            if self.too_long {
                self.osk.retry_rejected_word(spelling, actions);
            }
            true
        } else if self.too_long && spelling.is_some() && !self.osk.composing() {
            // Cancelling or erasing the rejected Pinyin syllable restores a submittable draft.
            self.too_long = false;
            true
        } else {
            false
        }
    }

    pub(super) fn preview(&mut self, finish: bool) {
        if self.closed || self.status != Status::Active {
            return;
        }
        match (finish, self.exercise, self.draft.as_str()) {
            (false, None, "") => {
                self.exercise = Some(0);
                self.budget = 160;
            }
            (true, Some(4), "你好游戏库") => {
                self.exercise = Some(5);
                self.budget = 1;
            }
            _ => {}
        }
    }

    fn demo_key(&mut self) -> Option<Press> {
        if self.budget == 0 {
            return None;
        }
        self.budget -= 1;
        let (raw, _) = self.osk.demo_composition()?;
        match (self.exercise?, self.draft.as_str(), raw) {
            (0, "", "nihao") => {
                self.exercise = Some(1);
                Some(Press::Y)
            }
            (0, "", _) => pinyin_probe::letter(&self.osk, "nihao"),
            (1, "你好", _) => {
                self.exercise = Some(2);
                pinyin_probe::letter(&self.osk, "youxiku")
            }
            (2, "你好", "youxiku") => {
                self.exercise = Some(3);
                Some(Press::Rt)
            }
            (2, "你好", _) => pinyin_probe::letter(&self.osk, "youxiku"),
            (3, "你好游戏库", "") => {
                self.exercise = Some(4);
                None
            }
            (5, "你好游戏库", "") => Some(Press::Rt),
            _ => None,
        }
    }

    pub(super) fn frame(&mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64, keys: &mut Vec<Press>) {
        if self.closed {
            return;
        }
        let p = ui.painter();
        if self.status != Status::Active {
            let elapsed = now - *self.since.get_or_insert(now);
            if elapsed >= 2.3
                || keys
                    .iter()
                    .any(|k| matches!(k, Press::B | Press::ToggleOsk | Press::Guide | Press::QuickAccess))
            {
                keys.clear();
                self.cancel();
                return;
            }
            keys.clear();
            let msg = match self.status {
                Status::Busy => t!("Another input method is already active."),
                Status::Protected => t!("Use the game keyboard for this protected field."),
                Status::Unsupported => t!("This window does not support Wayland text input."),
                _ => t!("Select a text field in the game, then press Guide + X."),
            };
            let size = vec2((840.0 * s).min(screen.width() * 0.94), 78.0 * s);
            let box_ = Rect::from_center_size(pos2(screen.center().x, screen.bottom() - 94.0 * s), size);
            p.rect_filled(box_, paint::radius(16.0 * s), t.surface);
            paint::line(
                p,
                box_.center(),
                Align2::CENTER_CENTER,
                msg,
                w::font_semibold(22.0 * s),
                t.text,
                box_.width() - 30.0 * s,
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64((2.3 - elapsed).max(0.01)));
            return;
        }
        self.osk.allow_pinyin(i18n::language() == i18n::Lang::SimplifiedChinese);
        self.osk.sync_target(Id::unique("odin-native-draft"), &self.draft);
        if self.exercise.is_some()
            && keys.is_empty()
            && let Some(key) = self.demo_key()
        {
            keys.push(key);
        }
        if self.exercise.is_some_and(|step| step < 4) && self.budget > 0 {
            ui.ctx().request_repaint();
        }
        let mut input = OskInput::default();
        for press in keys.drain(..) {
            if matches!(press, Press::Guide | Press::QuickAccess | Press::ToggleOsk) {
                self.cancel();
                return;
            }
            input.handle_press(press, false);
        }
        let top = screen.bottom() - osk::overlay_height(screen, s, &self.osk);
        let box_ = Rect::from_min_max(
            pos2(screen.left(), (top - 92.0 * s).max(screen.top())),
            pos2(screen.right(), top),
        );
        p.rect_filled(box_, 0.0, t.bg);
        let caption = paint::line(
            p,
            pos2(box_.left() + 30.0 * s, box_.center().y),
            Align2::LEFT_CENTER,
            if self.too_long { t!("Text too long") } else { t!("Game keyboard") },
            w::font_semibold(24.0 * s),
            t.text,
            box_.width() * 0.30,
        );
        let field = Rect::from_min_max(
            pos2(caption.right() + 25.0 * s, box_.top() + 14.0 * s),
            pos2(box_.right() - 28.0 * s, box_.bottom() - 14.0 * s),
        );
        p.rect_filled(field, paint::radius(12.0 * s), t.surface);
        osk::paint_single_line_field(
            p,
            field.shrink2(vec2(18.0 * s, 2.0 * s)),
            &self.draft,
            t!("Enter text to insert into the game"),
            w::font(23.0 * s),
            t,
            now,
            true,
            self.osk.caret,
            self.osk.selected_all,
        );
        let spelling = self.osk.draft_spelling();
        let actions = osk::draw_overlay(&mut self.osk, ui, t, s, screen, now, t!("Insert text"), input);
        if self.finish_frame(spelling, &actions) {
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_word_limit_rejects_partial_name_and_allows_correction() {
        use osk::OverlayAction::{Backspace, Char, Submit};
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "甲".repeat(999);
        e.osk.caret = 999;
        let word = [Char('你'), Char('好')];
        assert!(e.apply_actions(&word));
        assert!(e.too_long && e.draft.chars().count() == 999);
        e.apply_actions(&[Submit]);
        assert!(!e.closed && e.take_submission().is_none());
        e.apply_actions(&[Backspace]);
        e.apply_actions(&word);
        e.apply_actions(&[Submit]);
        assert!(e.take_submission().unwrap().ends_with("你好"));
    }

    #[test]
    fn cancelling_game_name_drops_draft_before_the_layer_retires() {
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "玩家".into();
        e.osk.caret = 2;
        e.apply_actions(&[osk::OverlayAction::Hide]);
        assert!(e.closed && e.draft.is_empty() && e.take_submission().is_none());
        assert_eq!(e.osk.caret, 0);
    }

    #[test]
    fn draft_is_never_replayed_on_field_change_or_after_delivery() {
        for state in [Status::Protected, Status::Busy, Status::Lost, Status::Unsupported] {
            let mut e = Editor::new();
            e.change(Status::Active);
            e.draft = "test".into();
            e.submit = true;
            e.change(state);
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "你好".into();
        e.submit = true;
        assert!(e.take_submission().is_none());
        e.closed = true;
        assert_eq!(e.take_submission().as_deref(), Some("你好"));
        assert_eq!(e.take_submission(), None);
    }

    #[test]
    fn focus_loss_while_composing_discards_draft_and_blocks_stale_actions() {
        use osk::OverlayAction::{Char, Submit};
        let mut e = Editor::new();
        assert!(!e.apply_actions(&[Char('a'), Submit]));
        assert!(e.draft.is_empty() && !e.closed);

        e.change(Status::Active);
        assert!(e.apply_actions(&[Char('玩'), Char('家')]));
        assert_eq!(e.draft, "玩家");

        e.change(Status::Waiting);
        assert!(e.draft.is_empty() && e.osk.caret == 0 && !e.closed);
        assert!(!e.apply_actions(&[Submit]));

        e.change(Status::Active);
        assert!(e.draft.is_empty());
        assert!(e.apply_actions(&[Char('新'), Submit]));
        assert!(e.closed && e.submit);
        e.change(Status::Lost);
        assert!(e.draft.is_empty() && e.closed && e.take_submission().is_none());
        e.change(Status::Active);
        assert!(!e.apply_actions(&[Char('a')]));
        assert!(e.closed && e.draft.is_empty());
    }

    #[test]
    fn mixed_word_and_submit_respect_the_entire_wayland_budget() {
        use osk::OverlayAction::{Char, Hide, Submit};
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "😀".repeat(999);
        e.osk.caret = 999;
        assert!(e.apply_actions(&[Char('你'), Char('好'), Submit]));
        assert!(e.too_long && !e.closed && e.draft == "😀".repeat(999));
        assert!(e.take_submission().is_none());
        assert!(e.apply_actions(&[Char('😀'), Submit]));
        assert_eq!(e.take_submission().unwrap().len(), 4000);
        assert!(e.take_submission().is_none());

        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "旧".repeat(MAX_CHARS);
        e.osk.ctrl = true;
        assert!(e.apply_actions(&[Char('a'), Char('你'), Char('好'), Submit]));
        assert_eq!(e.take_submission().as_deref(), Some("你好"));

        let mut e = Editor::new();
        e.change(Status::Active);
        assert!(e.apply_actions(&[Char('名'), Submit, Hide]));
        assert!(e.closed && e.draft.is_empty() && e.take_submission().is_none());
    }

    fn composing_nihao(draft: String) -> (Editor, impl Fn(&mut Editor, OskInput, f64) -> bool) {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut e = Editor::new();
        e.change(Status::Active);
        e.osk.allow_pinyin(true);
        e.osk.caret = draft.chars().count();
        e.draft = draft;

        let step = move |e: &mut Editor, input, now| {
            let mut changed = false;
            let mut pending = Some(input);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    let spelling = e.osk.draft_spelling();
                    let actions = osk::draw_overlay(&mut e.osk, ui, &theme, 0.72, screen, now, "Insert text", input);
                    changed = e.finish_frame(spelling, &actions);
                }
            }).textures_delta.clear();
            changed
        };

        assert!(!step(&mut e, OskInput::default(), 1.0));
        let keys = [
            Id::unique(("bp-osk-k", 3usize, 6usize)), // n
            Id::unique(("bp-osk-k", 1usize, 8usize)), // i
            Id::unique(("bp-osk-k", 2usize, 6usize)), // h
            Id::unique(("bp-osk-k", 2usize, 1usize)), // a
            Id::unique(("bp-osk-k", 1usize, 9usize)), // o
        ];
        for (i, id) in keys.into_iter().enumerate() {
            e.osk.focus.current = Some(id);
            assert!(!step(&mut e, OskInput { confirm: true, ..Default::default() }, 1.3 + i as f64 * 0.1));
        }
        assert_eq!(e.osk.demo_composition(), Some(("nihao", 1)));
        (e, step)
    }

    #[test]
    fn one_rt_squeeze_selects_pinyin_without_submitting_across_frames() {
        use super::super::{bridge, gate::{Gate, Key, Step}};
        use std::time::Instant;

        for cancel in [false, true] {
            let t = Instant::now();
            let mut gate = Gate::default();
            assert_eq!(gate.event("ui_guide", 1.0, t), Step::Acquire);
            assert_eq!(gate.event("ui_action", 1.0, t), Step::Key(Key::Keyboard));
            gate.mapped();
            assert_eq!(gate.event("ui_action", 0.0, t), Step::Ignore);
            assert_eq!(gate.event("ui_guide", 0.0, t), Step::Ignore);

            let (mut e, step) = composing_nihao(String::new());
            let mut frame = |e: &mut Editor, action, value, now| {
                let mut input = OskInput::default();
                if let Step::Key(key) = gate.event(action, value, t) {
                    input.handle_press(bridge::decode(key as u8, false).unwrap(), false);
                    gate.ack();
                }
                step(e, input, now);
            };
            // A slightly uneven squeeze crosses 0.5 twice, on separate frames.
            for (i, value) in [0.50, 0.49, 0.52, 0.21, 1.0].into_iter().enumerate() {
                frame(&mut e, "ui_r2", value, 1.8 + i as f64 * 0.02);
                assert_eq!(e.draft, "你好");
                assert!(!e.osk.composing() && !e.closed && e.take_submission().is_none());
            }
            let finish = if cancel { "ui_back" } else { "ui_r2" };
            if !cancel {
                frame(&mut e, "ui_r2", 0.20, 1.9);
            }
            frame(&mut e, finish, 1.0, 2.0);
            assert!(e.closed);
            assert_eq!(e.take_submission().as_deref(), (!cancel).then_some("你好"));
            assert!(e.draft.is_empty() && e.take_submission().is_none());

            // A held trigger must not leak into the game after dismissal.
            assert_eq!(gate.closed(t), Step::Ignore);
            if cancel {
                assert_eq!(gate.event("ui_back", 0.0, t), Step::Ignore);
            }
            assert_eq!(gate.event("ui_r2", 0.49, t), Step::Ignore);
            assert_eq!(gate.event("ui_r2", 0.0, t), Step::Release);
            assert!(gate.deadline().is_none());
        }
    }

    #[test]
    fn cancelling_rejected_pinyin_syllable_clears_limit_and_preserves_draft() {
        let expected = format!("{}！", "甲".repeat(MAX_CHARS - 2));
        let (mut e, step) = composing_nihao(expected.clone());

        // Committing "你好" exceeds MAX_CHARS: rejected and restored to preedit.
        assert!(step(&mut e, OskInput { rt: true, ..Default::default() }, 1.8));
        assert!(e.too_long && !e.closed && e.draft == expected);
        assert_eq!(e.osk.demo_composition(), Some(("nihao", 1)));

        // Cancelling the unfinished syllable with B clears the limit warning and keeps the draft.
        assert!(step(&mut e, OskInput { back: true, ..Default::default() }, 1.9));
        assert!(!e.too_long && !e.closed && !e.osk.composing());
        assert_eq!(e.draft, expected);

        // Confirming now submits the preserved draft cleanly and retires the layer.
        assert!(step(&mut e, OskInput { rt: true, ..Default::default() }, 2.0));
        assert!(e.closed && e.label().is_none());
        assert_eq!(e.take_submission().as_deref(), Some(expected.as_str()));
        assert_eq!(e.take_submission(), None);
    }

    #[test]
    fn dismiss_and_protected_status_retire_without_submitting() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));

        let mut e = Editor::new();
        e.change(Status::Protected);
        let mut keys = vec![Press::B];
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
        }).textures_delta.clear();
        assert!(keys.is_empty() && e.closed && e.label().is_none() && e.take_submission().is_none());

        for dismiss in [Press::ToggleOsk, Press::Guide, Press::QuickAccess] {
            let mut e = Editor::new();
            e.change(Status::Active);
            e.draft = "原稿，".into();
            e.osk.caret = 3;
            let mut keys = vec![dismiss];
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
            }).textures_delta.clear();
            assert!(keys.is_empty() && e.closed && e.label().is_none());
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
    }
}
