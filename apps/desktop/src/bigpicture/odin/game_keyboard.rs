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
// Brief settle window before assuming an XWayland/Proton window does not
// expose zwp_text_input_v3 and switching to InputPlumber virtual keyboard
// fallback dispatch.
const FALLBACK_WAIT_SECS: f64 = 0.18;
const INPUTPLUMBER_BUS: &str = "org.shadowblip.InputPlumber";
const INPUTPLUMBER_DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
const INPUTPLUMBER_COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";

/// Map a printable ASCII character (or newline) to an InputPlumber virtual
/// keyboard capability name and whether LeftShift must be held.
fn inputplumber_key_for_char(ch: char) -> Option<(&'static str, bool)> {
    let pair = match ch {
        'a' => ("Keyboard:KeyA", false),
        'b' => ("Keyboard:KeyB", false),
        'c' => ("Keyboard:KeyC", false),
        'd' => ("Keyboard:KeyD", false),
        'e' => ("Keyboard:KeyE", false),
        'f' => ("Keyboard:KeyF", false),
        'g' => ("Keyboard:KeyG", false),
        'h' => ("Keyboard:KeyH", false),
        'i' => ("Keyboard:KeyI", false),
        'j' => ("Keyboard:KeyJ", false),
        'k' => ("Keyboard:KeyK", false),
        'l' => ("Keyboard:KeyL", false),
        'm' => ("Keyboard:KeyM", false),
        'n' => ("Keyboard:KeyN", false),
        'o' => ("Keyboard:KeyO", false),
        'p' => ("Keyboard:KeyP", false),
        'q' => ("Keyboard:KeyQ", false),
        'r' => ("Keyboard:KeyR", false),
        's' => ("Keyboard:KeyS", false),
        't' => ("Keyboard:KeyT", false),
        'u' => ("Keyboard:KeyU", false),
        'v' => ("Keyboard:KeyV", false),
        'w' => ("Keyboard:KeyW", false),
        'x' => ("Keyboard:KeyX", false),
        'y' => ("Keyboard:KeyY", false),
        'z' => ("Keyboard:KeyZ", false),
        'A' => ("Keyboard:KeyA", true),
        'B' => ("Keyboard:KeyB", true),
        'C' => ("Keyboard:KeyC", true),
        'D' => ("Keyboard:KeyD", true),
        'E' => ("Keyboard:KeyE", true),
        'F' => ("Keyboard:KeyF", true),
        'G' => ("Keyboard:KeyG", true),
        'H' => ("Keyboard:KeyH", true),
        'I' => ("Keyboard:KeyI", true),
        'J' => ("Keyboard:KeyJ", true),
        'K' => ("Keyboard:KeyK", true),
        'L' => ("Keyboard:KeyL", true),
        'M' => ("Keyboard:KeyM", true),
        'N' => ("Keyboard:KeyN", true),
        'O' => ("Keyboard:KeyO", true),
        'P' => ("Keyboard:KeyP", true),
        'Q' => ("Keyboard:KeyQ", true),
        'R' => ("Keyboard:KeyR", true),
        'S' => ("Keyboard:KeyS", true),
        'T' => ("Keyboard:KeyT", true),
        'U' => ("Keyboard:KeyU", true),
        'V' => ("Keyboard:KeyV", true),
        'W' => ("Keyboard:KeyW", true),
        'X' => ("Keyboard:KeyX", true),
        'Y' => ("Keyboard:KeyY", true),
        'Z' => ("Keyboard:KeyZ", true),
        '0' => ("Keyboard:Key0", false),
        '1' => ("Keyboard:Key1", false),
        '2' => ("Keyboard:Key2", false),
        '3' => ("Keyboard:Key3", false),
        '4' => ("Keyboard:Key4", false),
        '5' => ("Keyboard:Key5", false),
        '6' => ("Keyboard:Key6", false),
        '7' => ("Keyboard:Key7", false),
        '8' => ("Keyboard:Key8", false),
        '9' => ("Keyboard:Key9", false),
        ')' => ("Keyboard:Key0", true),
        '!' => ("Keyboard:Key1", true),
        '@' => ("Keyboard:Key2", true),
        '#' => ("Keyboard:Key3", true),
        '$' => ("Keyboard:Key4", true),
        '%' => ("Keyboard:Key5", true),
        '^' => ("Keyboard:Key6", true),
        '&' => ("Keyboard:Key7", true),
        '*' => ("Keyboard:Key8", true),
        '(' => ("Keyboard:Key9", true),
        ' ' => ("Keyboard:KeySpace", false),
        '-' => ("Keyboard:KeyMinus", false),
        '_' => ("Keyboard:KeyMinus", true),
        '=' => ("Keyboard:KeyEqual", false),
        '+' => ("Keyboard:KeyEqual", true),
        '[' => ("Keyboard:KeyLeftBrace", false),
        '{' => ("Keyboard:KeyLeftBrace", true),
        ']' => ("Keyboard:KeyRightBrace", false),
        '}' => ("Keyboard:KeyRightBrace", true),
        '\\' => ("Keyboard:KeyBackslash", false),
        '|' => ("Keyboard:KeyBackslash", true),
        ';' => ("Keyboard:KeySemicolon", false),
        ':' => ("Keyboard:KeySemicolon", true),
        '\'' => ("Keyboard:KeyApostrophe", false),
        '"' => ("Keyboard:KeyApostrophe", true),
        '`' => ("Keyboard:KeyGrave", false),
        '~' => ("Keyboard:KeyGrave", true),
        ',' => ("Keyboard:KeyComma", false),
        '<' => ("Keyboard:KeyComma", true),
        '.' => ("Keyboard:KeyDot", false),
        '>' => ("Keyboard:KeyDot", true),
        '/' => ("Keyboard:KeySlash", false),
        '?' => ("Keyboard:KeySlash", true),
        '\n' | '\r' => ("Keyboard:KeyEnter", false),
        _ => return None,
    };
    Some(pair)
}

/// Encode UTF-8 text into a sequence of `(capability, pressed_value)` events
/// for InputPlumber's virtual keyboard. Returns `None` if any character cannot
/// be represented as an InputPlumber keystroke (e.g. non-ASCII/CJK).
fn encode_inputplumber_text(text: &str) -> Option<Vec<(&'static str, f64)>> {
    if text.is_empty() {
        return None;
    }
    let mut ops = Vec::with_capacity(text.len() * 2);
    for ch in text.chars() {
        let (key, shift) = inputplumber_key_for_char(ch)?;
        if shift {
            ops.push(("Keyboard:KeyLeftShift", 1.0));
        }
        ops.push((key, 1.0));
        ops.push((key, 0.0));
        if shift {
            ops.push(("Keyboard:KeyLeftShift", 0.0));
        }
    }
    Some(ops)
}

fn xwayland_fallback_allowed() -> bool {
    std::env::var_os("AURORA_ISOLATED_PROBE").is_none()
        && std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

async fn send_inputplumber_ops(ops: &[(&'static str, f64)]) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;
    use zbus::{
        Connection, Proxy,
        proxy::{CacheProperties, MethodFlags},
        zvariant::Value,
    };
    let bus = Connection::system().await?;
    let dbus = zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination("org.freedesktop.DBus")?
        .path("/org/freedesktop/DBus")?
        .interface("org.freedesktop.DBus")?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let unique = dbus
        .call_with_flags::<_, _, String>(
            "GetNameOwner",
            MethodFlags::NoAutoStart.into(),
            &(INPUTPLUMBER_BUS,),
        )
        .await?
        .ok_or("InputPlumber unavailable")?;
    if !unique.starts_with(':') {
        return Err("unexpected InputPlumber bus owner".into());
    }
    let composite = zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination(unique.as_str())?
        .path(INPUTPLUMBER_DEVICE)?
        .interface(INPUTPLUMBER_COMPOSITE)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    for &(cap, value) in ops {
        let _ = composite
            .call_with_flags::<_, _, ()>(
                "SendEvent",
                MethodFlags::NoAutoStart.into(),
                &(cap, Value::F64(value)),
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    Ok(())
}

fn dispatch_x11_tool_fallback(text: &str) {
    let Ok(display) = std::env::var("DISPLAY") else {
        return;
    };
    if display.is_empty() || !std::path::Path::new("/usr/bin/xdotool").is_file() {
        return;
    }
    let _ = std::process::Command::new("/usr/bin/xdotool")
        .env("DISPLAY", display)
        .args(["type", "--clearmodifiers", "--delay", "12", "--", text])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Dispatch confirmed game-keyboard text to an XWayland/Proton window off the
/// UI thread via InputPlumber's virtual keyboard (with safe X11 fallback for
/// non-ASCII text or when InputPlumber is unavailable).
fn dispatch_fallback_text(text: String) {
    if text.is_empty() || text.chars().any(|c| c.is_control() && c != '\n' && c != '\r') {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("odin-vkbd".into())
        .spawn(move || {
            // Let the overlay surface unmap before synthesizing keystrokes so
            // the XWayland game window receives every event cleanly.
            std::thread::sleep(std::time::Duration::from_millis(35));
            if let Some(ops) = encode_inputplumber_text(&text)
                && let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
            {
                let budget = std::time::Duration::from_secs(5);
                if matches!(
                    rt.block_on(tokio::time::timeout(budget, send_inputplumber_ops(&ops))),
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            dispatch_x11_tool_fallback(&text);
        });
}

pub(super) struct Editor {
    osk: OskState,
    draft: String,
    status: Status,
    fallback: bool,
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
            fallback: false,
            since: None,
            closed: false,
            submit: false,
            too_long: false,
            exercise: None,
            budget: 0,
        }
    }
    fn can_edit(&self) -> bool {
        self.status == Status::Active || self.fallback
    }

    fn try_enable_fallback(&mut self, elapsed: f64, allowed: bool) -> bool {
        if self.closed || self.fallback || !allowed {
            return false;
        }
        let ready = match self.status {
            Status::Unsupported => true,
            Status::Waiting => elapsed >= FALLBACK_WAIT_SECS,
            Status::Active | Status::Busy | Status::Protected | Status::Lost => false,
        };
        if ready {
            self.fallback = true;
            self.since = None;
        }
        ready
    }

    fn discard_draft(&mut self) {
        self.draft = String::new();
        self.osk = OskState::game_draft();
        self.osk.discard_presses();
        self.fallback = false;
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
        if self.can_edit() && status != Status::Active {
            // The new field must not see the previous field's draft, even
            // momentarily, and must not inherit a pending button release.
            self.discard_draft();
        } else if self.fallback && status == Status::Active {
            self.discard_draft();
        }
        self.status = status;
        self.closed |= status == Status::Lost;
    }

    pub(super) fn label(&self) -> Option<&'static str> {
        if self.closed {
            return None;
        }
        if self.fallback {
            return Some("text-ready");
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

    fn take_confirmed_draft(&mut self) -> Option<(String, bool)> {
        if self.submit && self.closed && self.can_edit() && !self.too_long
            && !self.osk.composing() && !self.draft.is_empty() && self.draft.chars().count() <= MAX_CHARS
        {
            let text = std::mem::take(&mut self.draft);
            let via_fallback = self.fallback;
            self.discard_draft();
            Some((text, via_fallback))
        } else {
            None
        }
    }

    pub(super) fn take_submission(&mut self) -> Option<String> {
        let (text, via_fallback) = self.take_confirmed_draft()?;
        if via_fallback {
            dispatch_fallback_text(text);
            None
        } else {
            Some(text)
        }
    }

    fn apply_actions(&mut self, actions: &[osk::OverlayAction]) -> bool {
        use osk::OverlayAction::Char;
        if self.closed || !self.can_edit() {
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
        if !self.can_edit() {
            let elapsed = now - *self.since.get_or_insert(now);
            if !self.try_enable_fallback(elapsed, xwayland_fallback_allowed()) {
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
                let next_wait = if self.status == Status::Waiting && xwayland_fallback_allowed() {
                    (FALLBACK_WAIT_SECS - elapsed).max(0.01)
                } else {
                    (2.3 - elapsed).max(0.01)
                };
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(next_wait));
                return;
            }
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

    #[test]
    fn inputplumber_key_mapping_covers_ascii_and_shifted_symbols() {
        let ops = encode_inputplumber_text("Hi!").expect("ASCII text should encode");
        assert_eq!(
            ops,
            vec![
                ("Keyboard:KeyLeftShift", 1.0),
                ("Keyboard:KeyH", 1.0),
                ("Keyboard:KeyH", 0.0),
                ("Keyboard:KeyLeftShift", 0.0),
                ("Keyboard:KeyI", 1.0),
                ("Keyboard:KeyI", 0.0),
                ("Keyboard:KeyLeftShift", 1.0),
                ("Keyboard:Key1", 1.0),
                ("Keyboard:Key1", 0.0),
                ("Keyboard:KeyLeftShift", 0.0),
            ]
        );
        assert!(encode_inputplumber_text("").is_none());
        assert!(encode_inputplumber_text("你好").is_none());
    }

    #[test]
    fn xwayland_fallback_composes_and_respects_protected_or_lost_fields() {
        use osk::OverlayAction::{Char, Submit};

        // Protected, Busy, and Lost fields never enter fallback mode.
        for blocked in [Status::Protected, Status::Busy, Status::Lost] {
            let mut e = Editor::new();
            e.change(blocked);
            assert!(!e.try_enable_fallback(1.0, true));
            assert!(!e.can_edit());
        }

        // Waiting stays in native wait during the initial settle window, then enters fallback.
        let mut e = Editor::new();
        assert!(!e.try_enable_fallback(0.05, true));
        assert!(!e.can_edit());
        assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
        assert!(e.can_edit());
        assert_eq!(e.label(), Some("text-ready"));

        assert!(e.apply_actions(&[Char('G'), Char('G'), Submit]));
        assert!(e.closed);
        assert_eq!(e.take_confirmed_draft(), Some(("GG".into(), true)));
        assert_eq!(e.take_confirmed_draft(), None);

        // Unsupported XWayland window enters fallback immediately when allowed.
        let mut u = Editor::new();
        u.change(Status::Unsupported);
        assert!(u.try_enable_fallback(0.0, true));
        assert!(u.can_edit());
    }
}
