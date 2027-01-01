//! Disposable single-line editor for a WebKit host, independent of plugins.
//! Only an explicit confirmation returns a replacement value. The host owns
//! the element identity and must recheck it before delivering the result.

use super::{
    Press,
    nav_sound,
    osk::{self, OskInput, OskState, OverlayAction},
    paint,
    quick_access::web_input_guard::{
        DirectEdit, RawWebKey, admit_input_type, plan_physical_web_frame,
    },
};
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::VecDeque,
    time::{Duration, Instant},
};
use ui::{Theme, widgets as w};

const MAX_UNITS: usize = 4096;
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const DOM_ACK_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_WEB_ID: u64 = (1 << 53) - 1;

struct AwaitingDomAck {
    attempt: u64,
    deadline: Instant,
}

/// One per view. Never reuse a focus generation, including after cancellation.
#[derive(Default)]
pub(crate) struct WebInput {
    generation: u64,
    last_web_id: u64,
    last_dom_attempt: u64,
    draft: Option<Box<Draft>>,
}

/// Deliberately no Debug, logging, clipboard or deferred delivery queue.
pub(crate) struct WebCommit {
    pub(crate) focus: u64,
    pub(crate) value: String,
    /// Collapsed DOM selection, in UTF-16 code units.
    pub(crate) caret: usize,
    dom_attempt: Option<u64>,
    secret: bool,
}

fn wipe_string(s: &mut String) {
    // SAFETY: overwriting initialized UTF-8 bytes with ASCII NUL keeps valid UTF-8;
    // volatile writes prevent dead-store elimination before clearing.
    for byte in unsafe { s.as_bytes_mut() } {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

impl Drop for WebCommit {
    fn drop(&mut self) {
        if self.secret {
            wipe_string(&mut self.value);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum PreviewContact {
    Pointer,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, PartialEq)]
struct PreviewHit {
    inner: Rect,
    clip: Rect,
    keyboard: Rect,
    layer: egui::LayerId,
    viewport: egui::ViewportId,
    scale: f32,
    pixels_per_point: f32,
    // This receipt belongs to this ordinary Draft only, never a secret.
    revision: Id,
}

#[derive(Default)]
struct PreviewTap {
    presented: Option<(u64, PreviewHit)>,
    down: Option<(PreviewContact, egui::Pos2)>,
}

impl PreviewTap {
    /// A preview edge can inhibit Done, but only an admitted release moves
    /// the caret. Both edges have to belong to the same painted draft.
    fn release(&mut self, ctx: &egui::Context, hit: PreviewHit, allowed: bool)
        -> (bool, Option<egui::Pos2>)
    {
        use egui::{Event, PointerButton, TouchPhase};
        let frame = ctx.cumulative_frame_nr();
        let previous = self.presented;
        ctx.input(|input| {
            let events = &input.events;
            let competed = self.down.is_some() || events.iter().any(|event| match *event {
                Event::Touch { pos, .. } | Event::PointerButton { pos, button: PointerButton::Primary, .. } =>
                    hit.clip.contains(pos),
                _ => false,
            });
            if !allowed {
                *self = Self::default();
                return (competed, None);
            }
            self.presented = Some((frame, hit));
            if previous.is_some_and(|(f, _)| f == frame) {
                if previous != self.presented { *self = Self::default(); }
                return (competed, None); // egui re-pass, not a new edge
            }
            if !previous.is_some_and(|(f, old)| f.checked_add(1) == Some(frame) && old == hit) {
                self.down = None;
                return (competed, None);
            }
            let native_touch = self.down.is_some_and(|(kind, _)| matches!(kind, PreviewContact::Touch(..)))
                || events.iter().any(|event| matches!(event, Event::Touch { .. }));
            let mut release = None;
            for event in events {
                let edge = match *event {
                    Event::Touch { device_id, id, phase, pos, .. } =>
                        Some((PreviewContact::Touch(device_id, id), phase, pos)),
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }
                        if !native_touch && modifiers.is_none() =>
                        Some((PreviewContact::Pointer, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos)),
                    Event::PointerMoved(pos) if !native_touch && self.down.is_some() =>
                        Some((PreviewContact::Pointer, TouchPhase::Move, pos)),
                    Event::PointerGone if native_touch => None, // projected mouse teardown
                    Event::PointerGone | Event::WindowFocused(false) | Event::MouseWheel { .. } | Event::Zoom(_) => {
                        self.down = None;
                        return (competed, None);
                    }
                    _ => None,
                };
                let Some((kind, phase, at)) = edge else { continue; };
                let same_contact = self.down.is_some_and(|(pressed, origin)|
                    pressed == kind && hit.clip.contains(at) && origin.distance(at) < 8.0);
                match phase {
                    TouchPhase::Start if self.down.is_none() && release.is_none() && hit.clip.contains(at) =>
                        self.down = Some((kind, at)),
                    TouchPhase::Move if same_contact => {}
                    TouchPhase::End if same_contact && release.is_none() => {
                        self.down = None;
                        release = Some(at);
                    }
                    _ => {
                        self.down = None;
                        return (competed, None);
                    }
                }
            }
            (competed, release)
        })
    }
}

// Only UI-state witnesses are retained; no text/candidate bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WebBackspaceDomain {
    language: &'static str,
    local: bool,
    caret: usize,
    has_selection: bool,
    symbols: bool,
    emoji: bool,
}

impl WebBackspaceDomain {
    fn current(draft: &Draft) -> Self {
        Self {
            language: draft.osk.qa_language(),
            local: draft.osk.composing(),
            caret: draft.osk.caret,
            has_selection: draft.anchor.is_some() || draft.osk.selected_all,
            symbols: draft.osk.symbols,
            emoji: draft.osk.emoji_mode,
        }
    }
}

struct Draft {
    osk: OskState,
    web_id: Option<u64>,
    value: String,
    secret: bool,
    fresh: bool,
    web_open_frame: Option<u64>,
    physical_preedit: bool,
    physical_backspace: Option<WebBackspaceDomain>,
    physical_backspace_frame: Option<u64>,
    preview_tap: PreviewTap,
    dom_ack_capable: bool,
    needs_dom_ack: bool,
    awaiting_dom_ack: Option<AwaitingDomAck>,
    dom_rejected: bool,
    // A selection always ends at osk.caret. Both offsets count Rust chars.
    anchor: Option<usize>,
    limit: usize,
    too_long: bool,
    expires: Instant,
}

impl Drop for Draft {
    fn drop(&mut self) {
        if self.secret {
            wipe_string(&mut self.value);
        }
    }
}

/// Reject a split surrogate pair rather than silently moving the cursor.
fn scalar_offset(text: &str, mut units: usize) -> Option<usize> {
    let mut offset = 0;
    for ch in text.chars() {
        if units == 0 {
            break;
        }
        units = units.checked_sub(ch.len_utf16())?;
        offset += 1;
    }
    (units == 0).then_some(offset)
}

impl Draft {
    fn from_request(focus: u64, msg: &Value, ui_language: i18n::Lang) -> Option<Self> {
        if msg.get("type")?.as_str()? != "keyboard" {
            return None;
        }
        let secret = msg.get("secret")?.as_bool()?;
        for flag in ["disabled", "readOnly", "readonly", "protected", "sensitive", "password", "isPassword", "bIsPassword"] {
            if let Some(value) = msg.get(flag)
                && value.as_bool()?
            {
                return None;
            }
        }
        let input_type = match msg.get("inputType") {
            Some(v) => Some(v.as_str()?),
            None => None,
        };
        if !admit_input_type(secret, input_type) {
            return None;
        }
        for key in ["autocomplete", "autoComplete"] {
            if let Some(hint) = msg.get(key)
                && !matches!(hint.as_str()?, "" | "off" | "on")
            {
                return None;
            }
        }

        let value = msg.get("value")?.as_str()?;
        if secret && !value.is_empty() {
            return None;
        }
        let limit = match msg.get("maxLength") {
            None => MAX_UNITS,
            Some(n) => match n.as_i64()? {
                -1 => MAX_UNITS,
                n => usize::try_from(n).ok()?.min(MAX_UNITS),
            },
        };
        // Cap work before walking a possibly oversized payload. Valid UTF-8
        // never needs more than three bytes per UTF-16 unit.
        if value.len() > 3 * limit || value.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
            return None;
        }
        let units = value.encode_utf16().count();
        if units > limit {
            return None;
        }
        let start = match msg.get("selectionStart") {
            Some(n) => usize::try_from(n.as_u64()?).ok()?,
            None if msg.get("selectionEnd").is_none() => units,
            None => return None,
        };
        let end = match msg.get("selectionEnd") {
            Some(n) => usize::try_from(n.as_u64()?).ok()?,
            None => start,
        };
        if start > end || end > units {
            return None;
        }
        let mut first = scalar_offset(value, start)?;
        let mut last = scalar_offset(value, end)?;
        if let Some(all) = msg.get("selectAll")
            && all.as_bool()?
        {
            first = 0;
            last = value.chars().count();
        }
        // The DOM owns the original value; like a game field, cancellation is final.
        let mut osk = OskState::game_draft();
        osk.configure_private_field_pinyin(!secret, ui_language == i18n::Lang::SimplifiedChinese);
        osk.sync_target(Id::unique(("web-input", focus)), value);
        osk.caret = last;
        Some(Self {
            osk,
            web_id: None,
            value: value.to_owned(),
            secret,
            fresh: true,
            web_open_frame: None,
            physical_preedit: false,
            physical_backspace: None,
            physical_backspace_frame: None,
            preview_tap: PreviewTap::default(),
            dom_ack_capable: false,
            needs_dom_ack: false,
            awaiting_dom_ack: None,
            dom_rejected: false,
            anchor: (first != last).then_some(first),
            limit,
            too_long: false,
            expires: Instant::now() + IDLE_TIMEOUT,
        })
    }

    fn replace(&mut self, insert: &str) {
        let first = self.anchor.unwrap_or(self.osk.caret);
        let start = osk::char_to_byte(&self.value, first);
        let end = osk::char_to_byte(&self.value, self.osk.caret);
        let units = self.value[..start].encode_utf16().count()
            + insert.encode_utf16().count()
            + self.value[end..].encode_utf16().count();
        self.too_long = units > self.limit;
        if !self.too_long {
            self.value.replace_range(start..end, insert);
            self.osk.caret = first + insert.chars().count();
            self.anchor = None;
            self.dom_rejected = false;
        }
    }

    fn replace_composed(&mut self, insert: &str) {
        self.replace(insert);
        if !self.too_long && insert.encode_utf16().count() > 1 {
            self.needs_dom_ack = true;
        }
    }

    fn reject_dom_attempt(&mut self) {
        self.awaiting_dom_ack = None;
        self.physical_backspace = None;
        self.physical_backspace_frame = None;
        self.preview_tap = PreviewTap::default();
        self.dom_rejected = true;
        self.osk.discard_presses();
        self.osk.cancel_confirm();
        self.fresh = true;
    }

    fn edit(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        match action {
            Char(ch) if !ch.is_control() => {
                self.replace_composed(ch.encode_utf8(&mut [0; 4]));
                self.osk.shift = false;
            }
            SelectAll => {
                self.osk.caret = self.value.chars().count();
                self.anchor = (!self.value.is_empty()).then_some(0);
            }
            Backspace | ForwardDelete if self.anchor.is_some() => self.replace(""),
            CaretLeft | CaretRight if self.anchor.is_some() => {
                if action == CaretLeft
                    && let Some(first) = self.anchor
                {
                    self.osk.caret = first;
                }
                self.anchor = None;
            }
            Home | End | CaretLeft | CaretRight | Backspace | ForwardDelete => {
                self.anchor = None;
                if osk::apply_overlay_action(&mut self.osk, &mut self.value, action, None, false).changed {
                    self.too_long = false;
                }
            }
            _ => {}
        }
    }

    fn preview_text(&self) -> Cow<'_, str> {
        if self.secret {
            Cow::Owned("•".repeat(self.value.chars().count()))
        } else {
            Cow::Borrowed(&self.value)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(&mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64, input: OskInput, allow_tap: bool)
        -> (Vec<OverlayAction>, bool)
    {
        self.osk.sync_prefs(ui.ctx());
        let dock_top = osk::overlay_dock_at_top_for_ctx(ui.ctx(), screen, s, &self.osk);
        let popup_before = self.osk.has_extended_popup();
        let actions = osk::draw_overlay(&mut self.osk, ui, t, s, screen, now, t!("Done"), input);
        let Some(keyboard) = osk::painted_keyboard_rect(ui.ctx()) else {
            self.preview_tap = PreviewTap::default();
            return (actions, false);
        };
        let bar = web_preview_rect(screen, keyboard, dock_top, 92.0 * s).intersect(ui.clip_rect());
        if !ui.is_visible() || !bar.is_finite() || !bar.is_positive() {
            self.preview_tap = PreviewTap::default();
            return (actions, false);
        }
        // A Decky panel can be a clipped child of a much wider viewport.
        // Keep the preview in the same foreground order as the keyboard.
        let layer = egui::LayerId::new(egui::Order::Foreground, Id::unique("web-input-preview"));
        let p = &ui.ctx().layer_painter(layer).with_clip_rect(bar);
        p.rect_filled(bar, 0.0, t.bg);
        osk::reserve_keyboard_rect(ui.ctx(), bar);
        let caption = paint::line(
            p,
            pos2(bar.left() + 28.0 * s, bar.center().y),
            Align2::LEFT_CENTER,
            if self.too_long {
                t!("Text too long")
            } else if self.awaiting_dom_ack.is_some() {
                t!("Waiting for the active field")
            } else if self.dom_rejected {
                t!("Text insertion not confirmed")
            } else if self.secret {
                t!("Password input")
            } else {
                t!("Web keyboard")
            },
            w::font_semibold(23.0 * s),
            if self.too_long || self.dom_rejected { t.accent } else { t.text },
            bar.width() * 0.32,
        );
        let field = Rect::from_min_max(
            pos2(caption.right() + 24.0 * s, bar.top() + 14.0 * s),
            pos2(bar.right() - 28.0 * s, bar.bottom() - 14.0 * s),
        );
        p.rect_filled(field, paint::radius(12.0 * s), t.surface);
        let inner = field.shrink2(vec2(18.0 * s, 2.0 * s));
        let font = w::font(23.0 * s);
        {
            let preview = self.preview_text();
            osk::paint_single_line_selection(
                p, inner, &preview, "", font.clone(), t, now, true, self.osk.caret,
                self.anchor.map(|start| start..self.osk.caret),
            );
        }
        let clip = inner.intersect(bar);
        if self.secret || !ui.is_enabled() || !clip.is_finite()
            || clip.width() < 4.0 || clip.height() < 4.0 || clip.intersect(keyboard).is_positive()
        {
            self.preview_tap = PreviewTap::default();
            return (actions, false);
        }
        let hit = PreviewHit {
            inner, clip, keyboard, layer: ui.layer_id(), viewport: ui.ctx().viewport_id(),
            scale: s, pixels_per_point: ui.ctx().pixels_per_point(),
            revision: Id::new((&self.value, self.osk.caret, self.anchor)),
        };
        let (competed, at) = self.preview_tap.release(
            ui.ctx(), hit,
            allow_tap && actions.is_empty() && !self.osk.composing()
                && !popup_before && !self.osk.has_extended_popup(),
        );
        if let Some(at) = at {
            // Invert the same galley, scroll and scalar/cluster coordinates
            // as the existing single-line OSK painter.
            self.osk.caret = osk::library_launcher_caret_at(
                p, inner, &self.value, font, t.text, self.osk.caret, at,
            );
            self.anchor = None;
            ui.ctx().request_repaint();
        }
        (actions, competed)
    }
}

fn web_preview_rect(screen: Rect, keyboard: Rect, dock_top: bool, height: f32) -> Rect {
    // Preview follows the actual animated edge, not a bottom-only estimate.
    let (top, bottom) = if dock_top {
        (keyboard.bottom(), keyboard.bottom() + height)
    } else {
        (keyboard.top() - height, keyboard.top())
    };
    Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), bottom)).intersect(screen)
}

#[test]
fn w15_web_preview_uses_the_actual_edge_for_both_docks() {
    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
    let top = Rect::from_min_max(pos2(80.0, 0.0), pos2(1200.0, 240.0));
    let bottom = Rect::from_min_max(pos2(80.0, 560.0), pos2(1200.0, 800.0));
    let above = web_preview_rect(screen, bottom, false, 84.0);
    let below = web_preview_rect(screen, top, true, 84.0);
    assert_eq!((above.top(), above.bottom()), (476.0, 560.0));
    assert_eq!((below.top(), below.bottom()), (240.0, 324.0));
}

// The host batches button edges until the next WebKit keyboard frame.
// Page/caret navigation must not also accept the old word or field. A
// deliberate cap activation takes priority over the first-word shortcut.
fn web_shortcuts(mut input: OskInput, composing: bool) -> OskInput {
    if input.lb || input.rb || input.confirm || input.y || input.lt || input.l3 || input.dir.is_some() {
        input.rt = false;
    }
    // Outside composition Y edits the draft. Keep it so a simultaneous
    // activation of Done cannot submit instead of inserting the space.
    if input.lb || input.rb || (composing && input.confirm) {
        input.y = false;
    }
    input
}

// All actual editor exits share the existing closed-draft raw input drain.
// The cue pass belongs to the retired editor, not to the native destination.
fn retire_web_frame(ctx: &egui::Context) {
    osk::drain_closed_draft_edges(ctx);
    nav_sound::seal_input_handoff(ctx);
}

impl WebInput {
    /// One editor per WebKit process/document. Forward only foreground
    /// keyboard events from a user-activated, writable view. A page request id
    /// correlates replies; it never selects the Rust target or another view.
    pub(crate) fn message(&mut self, msg: &Value) -> Option<Value> {
        self.message_with_ui_language(msg, i18n::language())
    }

    // Locale is a trusted caller snapshot, never a field supplied by web JSON.
    fn message_with_ui_language(&mut self, msg: &Value, ui_language: i18n::Lang) -> Option<Value> {
        if msg.get("type")?.as_str()? != "keyboard" {
            return None;
        }
        let id = msg.get("id")?.as_u64()?;
        if !(1..=MAX_WEB_ID).contains(&id) {
            return None;
        }
        // The verified bridge negotiates this version and is the only source
        // of a DOM acknowledgement. A packet is never a new focus request,
        // even if its id or acknowledgement fields are malformed.
        if msg.get("domAckAttempt").is_some() || msg.get("domAccepted").is_some() {
            if let (Some(attempt), Some(accepted), None) = (
                msg.get("domAckAttempt").and_then(Value::as_u64),
                msg.get("domAccepted").and_then(Value::as_bool),
                msg.get("cancel"),
            ) {
                self.dom_ack(id, attempt, accepted, Instant::now());
            }
            return None;
        }
        if msg.get("cancel") == Some(&Value::Bool(true)) {
            // A revoke may arrive before its matching open. Retire the ID
            // even with no draft, and never clear a newer or non-web field.
            self.last_web_id = self.last_web_id.max(id);
            if self.draft.as_ref().and_then(|d| d.web_id).is_some_and(|open| open <= id) {
                self.cancel();
            }
            return None;
        }
        if id <= self.last_web_id {
            return None;
        }
        self.last_web_id = id;
        if msg.get("cancel").is_some() {
            self.cancel();
            return Some(serde_json::json!({"id": id, "cancel": true}));
        }
        if !self.open_with_ui_language(self.generation.checked_add(1)?, msg, ui_language) {
            return Some(serde_json::json!({"id": id, "cancel": true}));
        }
        let draft = self.draft.as_deref_mut()?;
        draft.web_id = Some(id);
        draft.dom_ack_capable = msg.get("domAckVersion").and_then(Value::as_u64) == Some(1);
        None
    }

    fn dom_ack(&mut self, id: u64, attempt: u64, applied: bool, at: Instant) {
        let Some(draft) = self.draft.as_deref_mut() else { return; };
        if draft.web_id != Some(id)
            || draft.awaiting_dom_ack.as_ref().is_none_or(|pending|
                pending.attempt != attempt || at >= pending.deadline || at >= draft.expires)
        {
            return;
        }
        if applied {
            self.cancel();
        } else {
            draft.reject_dom_attempt();
        }
    }

    /// Withdraw this exact WebKit field when a native surface takes over.
    /// An old platform IME or pointer release still belongs to this draft.
    #[cfg(target_os = "linux")]
    pub(crate) fn revoke_web_frame(&mut self, ctx: &egui::Context) -> Option<Value> {
        let id = self.draft.as_ref()?.web_id?;
        self.cancel();
        retire_web_frame(ctx);
        Some(serde_json::json!({"id": id, "cancel": true}))
    }

    /// Send the returned object once via `action: "input"` on this view.
    /// Drain focus-change messages before the frame, including cancellations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn web_frame(
        &mut self,
        ui: &Ui,
        screen: Rect,
        s: f32,
        t: &Theme,
        now: f64,
        keys: &mut Vec<Press>,
        physical: bool,
    ) -> Option<Value> {
        let id = self.draft.as_ref()?.web_id?;
        let generation = self.generation;
        if let Some(done) = self.frame(ui, screen, s, t, now, keys, Some(generation), physical) {
            if done.focus != generation {
                return Some(serde_json::json!({"id": id, "cancel": true}));
            }
            if let Some(attempt) = done.dom_attempt {
                // Do not send Enter while writing or awaiting proof. The
                // bridge must hold this exact owner until its DOM readback.
                return Some(serde_json::json!({
                    "id": id, "value": &done.value, "caret": done.caret,
                    "domAckAttempt": attempt, "submit": false,
                }));
            }
            return Some(serde_json::json!({"id": id, "value": &done.value, "caret": done.caret}));
        }
        (!self.is_open()).then(|| serde_json::json!({"id": id, "cancel": true}))
    }

    /// Only the trusted host assigns this increasing id. Never take the
    /// generation from plugin data. A rejected new field also revokes the old.
    pub(crate) fn open(&mut self, focus: u64, msg: &Value) -> bool {
        self.open_with_ui_language(focus, msg, i18n::language())
    }

    fn open_with_ui_language(&mut self, focus: u64, msg: &Value, ui_language: i18n::Lang) -> bool {
        if focus <= self.generation {
            return false; // A delayed open/replay cannot retire its successor.
        }
        self.cancel();
        self.generation = focus;
        self.draft = Draft::from_request(focus, msg, ui_language).map(Box::new);
        self.is_open()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(mut draft) = self.draft.take()
            && draft.secret
        {
            wipe_string(&mut draft.value);
        }
    }

    fn current(&mut self, focus: Option<u64>, at: Instant) -> Option<&mut Draft> {
        if focus.is_some_and(|id| id < self.generation) {
            return None; // Old frame, not a notification that the current field blurred.
        }
        if focus != Some(self.generation) || at >= self.draft.as_ref()?.expires {
            self.cancel();
        }
        let draft = self.draft.as_deref_mut()?;
        if draft.awaiting_dom_ack.as_ref().is_some_and(|pending| at >= pending.deadline) {
            draft.reject_dom_attempt();
        }
        Some(draft)
    }

    fn apply(&mut self, focus: Option<u64>, actions: &[OverlayAction], at: Instant) -> Option<WebCommit> {
        use OverlayAction::*;
        let generation = self.generation;
        let next_dom_attempt = self.last_dom_attempt.checked_add(1).filter(|id| *id <= MAX_WEB_ID);
        let draft = self.current(focus, at)?;
        if actions.iter().any(|a| matches!(a, Hide | Escape)) {
            self.cancel();
            return None;
        }
        if draft.awaiting_dom_ack.is_some() {
            return None;
        }
        // A candidate is emitted as a run of Char actions. Keep it intact
        // when the remaining maxlength budget is shorter than the word.
        if actions.len() > 1 && actions.iter().all(|a| matches!(a, Char(_) | Submit)) {
            let word: String = actions
                .iter()
                .filter_map(|a| match a {
                    Char(c) if !c.is_control() => Some(*c),
                    _ => None,
                })
                .collect();
            if !word.is_empty() {
                draft.replace_composed(&word);
                draft.osk.shift = false;
            }
            return None;
        }
        for &action in actions {
            if action == Submit {
                // Only a separate, unambiguous confirmation may leave this editor.
                if actions.len() != 1 { continue; }
                if draft.too_long || draft.osk.composing() {
                    return None;
                }
                let end = osk::char_to_byte(&draft.value, draft.osk.caret);
                let caret = draft.value[..end].encode_utf16().count();
                if draft.needs_dom_ack && draft.web_id.is_some() {
                    // Old bridges have no proof of a successful compound write.
                    // A failure leaves the exact editable value and selection.
                    let Some(attempt) = next_dom_attempt.filter(|_| draft.dom_ack_capable && !draft.secret) else {
                        draft.reject_dom_attempt();
                        return None;
                    };
                    let value = draft.value.clone();
                    draft.awaiting_dom_ack = Some(AwaitingDomAck { attempt, deadline: at + DOM_ACK_TIMEOUT });
                    self.last_dom_attempt = attempt;
                    return Some(WebCommit { focus: generation, value, caret, dom_attempt: Some(attempt), secret: false });
                }
                let mut draft = self.draft.take()?;
                let value = std::mem::take(&mut draft.value);
                return Some(WebCommit {
                    focus: generation,
                    caret,
                    value,
                    dom_attempt: None,
                    secret: draft.secret,
                });
            }
            draft.edit(action);
        }
        None
    }

    /// Route presses here exclusively while open, before page navigation.
    /// The UI clock animates keys. Deadlines use a separate monotonic clock.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame(
        &mut self,
        ui: &Ui,
        screen: Rect,
        s: f32,
        t: &Theme,
        now: f64,
        keys: &mut Vec<Press>,
        focus: Option<u64>,
        physical: bool,
    ) -> Option<WebCommit> {
        if !self.is_open() {
            return None;
        }
        let at = Instant::now();
        let Some(draft) = self.current(focus, at) else {
            keys.clear();
            // An older frame must not retire a newer draft's authority, but
            // an actual focus loss or expiry must drain the same raw edges
            // as explicit cancel/commit before native controls see them.
            if !self.is_open() {
                retire_web_frame(ui.ctx());
            }
            ui.ctx().request_repaint();
            return None;
        };
        if !screen.is_finite() || !screen.is_positive() || !draft.osk.accepts_input(ui.ctx()) {
            // This frame still belongs to the retiring draft. The mapped
            // presses have not reached the drain below, even if focus returns.
            keys.clear();
            self.cancel();
            retire_web_frame(ui.ctx());
            ui.ctx().request_repaint();
            return None;
        }
        let frame_nr = ui.ctx().cumulative_frame_nr();
        if draft.web_id.is_some() && (draft.fresh || draft.web_open_frame == Some(frame_nr)) {
            // The trusted WebKit binding has changed, but queued input belongs
            // to the old presentation until the successor has drawn once. In
            // particular, do this before mapped Back and physical Escape can
            // close the new field. A second pass of the same frame stays inert.
            draft.fresh = false;
            draft.web_open_frame = Some(frame_nr);
            draft.physical_backspace = None;
            draft.physical_backspace_frame = None;
            keys.clear();
            retire_web_frame(ui.ctx());
            // frame() receives a shared &Ui from both platform routes.
            // egui 0.37's scope()/new_child() require &mut Ui; a separate
            // paint-only surface preserves the real caller and its clip.
            if ui.is_visible() {
                let mut passive = Ui::new(
                    ui.ctx().clone(), ui.id().with(("web-input-opening", draft.web_id)),
                    egui::UiBuilder::new().max_rect(ui.max_rect()).layer_id(ui.layer_id())
                        .style(ui.style().clone()).disabled(),
                );
                passive.set_clip_rect(ui.clip_rect());
                let _ = draft.draw(&passive, screen, s, t, now, OskInput::default(), false);
            }
            ui.ctx().request_repaint();
            return None;
        }
        let mut input = OskInput::default();
        let mapped_input = !keys.is_empty();
        let mut active = mapped_input;
        for press in keys.drain(..) {
            if matches!(press, Press::B | Press::Guide | Press::QuickAccess | Press::ToggleOsk) {
                self.cancel();
                retire_web_frame(ui.ctx());
                ui.ctx().request_repaint();
                return None;
            }
            input.handle_press(press, false);
        }
        // The key that opened a field, or a late press from its predecessor,
        // must not edit or immediately confirm a freshly bound draft.
        let fresh = std::mem::take(&mut draft.fresh);
        if fresh {
            input = OskInput::default();
        }
        let waiting_for_dom = draft.awaiting_dom_ack.is_some();
        if draft
            .physical_backspace_frame
            .is_some_and(|prev| prev != frame_nr && prev.checked_add(1) != Some(frame_nr))
        {
            draft.physical_backspace = None;
            draft.physical_backspace_frame = None;
        }
        let mut batch = collect_raw_web_keys(ui.ctx());
        let from_ime = batch
            .raw
            .iter()
            .any(|event| matches!(event, RawWebKey::ImeCommit(_)));
        let physical_allowed = physical && !waiting_for_dom && !input.back && ui.is_enabled();
        let had_physical_preedit = draft.physical_preedit;
        let plan = plan_physical_web_frame(
            &batch.raw,
            fresh,
            physical_allowed,
            draft.secret,
            had_physical_preedit,
        );
        draft.physical_preedit = plan.preedit_active;
        if plan.cancel {
            self.cancel();
            retire_web_frame(ui.ctx());
            ui.ctx().request_repaint();
            return None;
        }
        let accept_physical_edits = physical_allowed && !fresh && !draft.secret;
        let distinct_pad = mapped_input
            || input.back
            || input.confirm
            || input.dir.is_some()
            || input.x
            || input.y
            || input.toggle
            || input.l3
            || input.lt
            || input.lb
            || input.rb
            || input.rt;
        if !accept_physical_edits
            || distinct_pad
            || batch.distinct_input
            || plan.preedit_active
            || draft
                .physical_backspace
                .is_some_and(|old| old != WebBackspaceDomain::current(draft))
        {
            draft.physical_backspace = None;
        }
        let physical_changed = !plan.edits.is_empty();
        // A frame that retires preedit still owns any simultaneous release.
        let physical_owner = physical_changed || had_physical_preedit || plan.preedit_active || waiting_for_dom;
        if physical_owner {
            draft.osk.reserve_physical_draft_frame(ui.ctx());
        }
        let composing_before_draw = draft.osk.composing();
        // Keep physical Key::Enter ONLY when Pinyin composition is active and an
        // isolated unmodified Enter is picking candidate #1 inside `draw_overlay`.
        // In all other cases scrub Key::Enter so it can never leak or double-fire.
        if !(plan.submit && composing_before_draw) {
            ui.ctx().input_mut(|i| {
                i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Enter, .. }));
            });
        }
        // A physical edit or a platform IME preedit may race Enter, a
        // trigger, or a touch on Done. Only a later confirmation submits.
        if plan.inhibit_submit {
            input.rt = false;
        }
        active |= physical_changed || plan.consumed_any;
        let spelling = draft.osk.draft_spelling();
        let input = web_shortcuts(input, composing_before_draw);
        let navigating = input.dir.is_some() || input.lt || input.l3;
        let allow_tap = !fresh && !mapped_input && !physical_owner && batch.raw.is_empty()
            && !composing_before_draw;
        let (mut actions, preview_competed) = draft.draw(ui, screen, s, t, now, input, allow_tap);
        if preview_competed {
            // A preview edge is not Done. A competing RT/Enter cannot write.
            draft.osk.cancel_confirm();
        }
        if preview_competed || !actions.is_empty() {
            draft.physical_backspace = None;
        }
        // Draw first, so an actual Cancel release can outrank the proposed
        // physical edit. No other overlay operation may share its frame.
        if physical_owner && draft.osk.physical_draft_frame(ui.ctx()) && actions.is_empty() {
            for edit in plan.edits {
                match edit {
                    DirectEdit::InsertText(text) => {
                        draft.physical_backspace = None;
                        if from_ime {
                            draft.replace_composed(&text);
                        } else {
                            draft.replace(&text);
                        }
                        if !draft.too_long {
                            draft.osk.retire_for_physical_text();
                        } else {
                            // Rejected literal did not commit any text:
                            // keep the spelling, page, caret and selection,
                            // but retire old touch/confirmation capabilities.
                            draft.osk.cancel_confirm();
                            draft.osk.discard_presses();
                        }
                    }
                    DirectEdit::Backspace => {
                        let Some(bs) = batch.backspace_presses.pop_front() else {
                            continue;
                        };
                        if bs.released_before {
                            draft.physical_backspace = None;
                        }
                        let domain = WebBackspaceDomain::current(draft);
                        if bs.repeat && draft.physical_backspace != Some(domain) {
                            draft.physical_backspace = None;
                            continue;
                        }
                        let deletion = draft.osk.physical_draft_backspace();
                        for action in deletion {
                            draft.edit(action);
                        }
                        let after = WebBackspaceDomain::current(draft);
                        draft.physical_backspace = ((domain.local || !domain.has_selection)
                            && domain.local == after.local
                            && domain.language == after.language
                            && domain.symbols == after.symbols
                            && domain.emoji == after.emoji)
                            .then_some(after);
                    }
                    DirectEdit::ForwardDelete => {
                        draft.physical_backspace = None;
                        draft.osk.retire_for_physical_text();
                        draft.edit(OverlayAction::ForwardDelete);
                    }
                    DirectEdit::Home => {
                        draft.physical_backspace = None;
                        draft.osk.retire_for_physical_text();
                        draft.edit(OverlayAction::Home);
                    }
                    DirectEdit::End => {
                        draft.physical_backspace = None;
                        draft.osk.retire_for_physical_text();
                        draft.edit(OverlayAction::End);
                    }
                    DirectEdit::SelectAll => {
                        draft.physical_backspace = None;
                        draft.osk.retire_for_physical_text();
                        draft.edit(OverlayAction::SelectAll);
                    }
                }
            }
        } else if physical_owner {
            draft.physical_backspace = None;
        }
        if batch.backspace_released_tail {
            draft.physical_backspace = None;
        }
        draft.physical_backspace_frame = draft.physical_backspace.is_some().then_some(frame_nr);
        // A shoulder shortcut and a tap on Done can both emit actions.
        // Deliver only an isolated confirmation, never a mixed edit.
        if plan.inhibit_submit || navigating || preview_competed || actions.len() > 1 {
            actions.retain(|action| *action != OverlayAction::Submit);
        }
        if plan.submit && !composing_before_draw && !navigating && !preview_competed && actions.is_empty() {
            actions.push(OverlayAction::Submit);
        }
        active |= preview_competed || !actions.is_empty() || ui.input(|i| i.pointer.primary_pressed());
        if active {
            draft.expires = at + IDLE_TIMEOUT;
        }
        let result = self.apply(focus, &actions, Instant::now());
        if !self.is_open() {
            retire_web_frame(ui.ctx());
        }
        if let Some(draft) = &mut self.draft
            && draft.too_long
        {
            draft.osk.retry_rejected_word(spelling, &actions);
        }
        if physical_changed || !actions.is_empty() || !self.is_open() {
            ui.ctx().request_repaint();
        } else if let Some(draft) = &self.draft {
            let deadline = draft.awaiting_dom_ack.as_ref()
                .map_or(draft.expires, |pending| draft.expires.min(pending.deadline));
            ui.ctx().request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
        result
    }
}

struct WebBackspacePress {
    repeat: bool,
    released_before: bool,
}

#[derive(Default)]
struct RawWebKeyBatch {
    raw: Vec<RawWebKey>,
    backspace_presses: VecDeque<WebBackspacePress>,
    backspace_released_tail: bool,
    distinct_input: bool,
}

fn collect_raw_web_keys(ctx: &egui::Context) -> RawWebKeyBatch {
    let mut batch = RawWebKeyBatch::default();
    let mut released_since_last_bs = false;
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            match event {
                egui::Event::Text(text) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::Text(text.clone()));
                    false
                }
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::ImeCommit(text.clone()));
                    false
                }
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::ImePreedit(text.clone()));
                    false
                }
                #[allow(deprecated)]
                egui::Event::Ime(egui::ImeEvent::Disabled) => {
                    batch.distinct_input = true;
                    // Hosts may end composition without sending empty preedit.
                    // Normalize it to the same non-submitting boundary.
                    batch.raw.push(RawWebKey::ImePreedit(String::new()));
                    false
                }
                egui::Event::Ime(_) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::ImeOther);
                    false
                }
                egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::Clipboard);
                    false
                }
                e if osk::draft_escape_edge(e) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::Escape);
                    false
                }
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    pressed: false,
                    ..
                } => {
                    released_since_last_bs = true;
                    false
                }
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    if modifiers.matches_logically(egui::Modifiers::NONE) {
                        batch.backspace_presses.push_back(WebBackspacePress {
                            repeat: *repeat,
                            released_before: std::mem::take(&mut released_since_last_bs),
                        });
                        batch.raw.push(RawWebKey::Backspace);
                        false
                    } else {
                        released_since_last_bs = true;
                        batch.distinct_input = true;
                        true
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Delete,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.matches_logically(egui::Modifiers::NONE) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::Delete);
                    false
                }
                egui::Event::Key {
                    key: egui::Key::Home,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.matches_logically(egui::Modifiers::NONE) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::Home);
                    false
                }
                egui::Event::Key {
                    key: egui::Key::End,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.matches_logically(egui::Modifiers::NONE) => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::End);
                    false
                }
                egui::Event::Key {
                    key: egui::Key::A,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.command_only() => {
                    batch.distinct_input = true;
                    batch.raw.push(RawWebKey::SelectAll);
                    false
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    batch.raw.push(RawWebKey::Enter {
                        repeat: *repeat,
                        unmodified: modifiers.matches_logically(egui::Modifiers::NONE),
                    });
                    // Keep Key::Enter temporarily until we know whether Pinyin
                    // composition needs it to pick candidate #1.
                    true
                }
                egui::Event::PointerButton { pressed: true, .. }
                | egui::Event::Touch { phase: egui::TouchPhase::Start, .. }
                | egui::Event::WindowFocused(false) => {
                    batch.distinct_input = true;
                    true
                }
                egui::Event::Key { key, pressed: true, .. }
                    if *key != egui::Key::Backspace && *key != egui::Key::Enter =>
                {
                    batch.distinct_input = true;
                    true
                }
                _ => true,
            }
        });
    });
    batch.backspace_released_tail = released_since_last_bs;
    batch
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    use OverlayAction::*;
    use serde_json::json;
    const ZH: i18n::Lang = i18n::Lang::SimplifiedChinese;
    const EN: i18n::Lang = i18n::Lang::English;

    fn request() -> Value {
        json!({"type":"keyboard","secret":false,"value":"A😀中","selectionStart":1,"selectionEnd":3})
    }

    #[test]
    fn webkit_packets_bind_to_one_view_and_cannot_revoke_a_newer_field() {
        let mut editor = WebInput::default();
        let mut msg = request();
        for id in [json!(0), json!(-1), json!(1u64 << 53), json!("1")] {
            msg["id"] = id;
            assert!(editor.message(&msg).is_none() && !editor.is_open());
        }
        msg["id"] = json!(21);
        assert!(editor.message(&msg).is_none() && editor.is_open());
        let revoke = json!({"type":"keyboard","id":21,"cancel":true});
        msg["id"] = json!(22);
        assert!(editor.message(&msg).is_none());
        assert!(editor.message(&revoke).is_none() && editor.is_open());
        msg["id"] = json!(21);
        assert!(editor.message(&msg).is_none());
        assert_eq!(editor.draft.as_ref().unwrap().web_id, Some(22));
        msg["id"] = json!(23);
        msg["secret"] = json!(true);
        assert_eq!(editor.message(&msg), Some(json!({"id":23,"cancel":true})));
        assert!(!editor.is_open());
        msg["secret"] = json!(false);
        assert!(editor.message(&msg).is_none() && !editor.is_open());
        msg["id"] = json!(24);
        assert!(editor.message(&msg).is_none() && editor.is_open());
        assert!(editor.message(&json!({"type":"keyboard","id":24,"cancel":true})).is_none());
        assert!(!editor.is_open());
    }

    #[test]
    fn revoked_id_cannot_reopen_if_the_request_arrives_late() {
        let mut editor = WebInput::default();
        let mut msg = request();
        msg["id"] = json!(7);
        let cancel = json!({"type":"keyboard","id":7,"cancel":true});
        assert!(editor.message(&cancel).is_none());
        assert!(editor.message(&msg).is_none());
        assert!(!editor.is_open());
        assert!(editor.apply(Some(editor.generation), &[Submit], Instant::now()).is_none());

        msg["id"] = json!(8);
        assert!(editor.message(&msg).is_none() && editor.is_open());
        assert!(editor.message(&cancel).is_none() && editor.is_open());
        assert!(editor.message(&json!({"type":"keyboard","id":9,"cancel":true})).is_none());
        assert!(!editor.is_open());
        msg["id"] = json!(9);
        assert!(editor.message(&msg).is_none() && !editor.is_open());
    }

    #[test]
    fn refused_replacement_only_returns_cancel() {
        for (flag, value) in [
            ("protected", json!(true)), ("sensitive", json!(true)), ("password", json!(true)),
            ("autocomplete", json!("current-password")), ("secret", Value::Null),
            ("bIsPassword", json!(true)), ("isPassword", json!(true)),
            ("isPassword", json!("false")), ("cancel", json!(false)), ("cancel", Value::Null),
        ] {
            let mut editor = WebInput::default();
            let mut msg = request();
            msg["id"] = json!(1);
            assert!(editor.message(&msg).is_none() && editor.is_open());
            let previous = editor.generation;
            msg["id"] = json!(2);
            msg[flag] = value;
            assert_eq!(editor.message(&msg), Some(json!({"id":2,"cancel":true})));
            assert!(!editor.is_open());
            assert!(editor.apply(Some(previous), &[Submit], Instant::now()).is_none());
            msg.as_object_mut().unwrap().remove(flag);
            assert!(editor.message(&msg).is_none() && !editor.is_open());
        }
    }

    #[test]
    fn switching_web_targets_discards_preedit_and_only_confirms_the_new_field() {
        let mut pad = Pad::default();
        let mut msg = request();
        msg["id"] = json!(11);
        assert!(pad.editor.message_with_ui_language(&msg, ZH).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::Rt);
        pad.type_letters("shi");
        pad.press(Press::Rb);
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("shi", 2)));

        let next = json!({"type":"keyboard","id":12,"secret":false,"value":"新"});
        assert!(pad.editor.message_with_ui_language(&next, ZH).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::Rt);
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("", 0)));
        assert!(pad.editor.message(&json!({"type":"keyboard","id":11,"cancel":true})).is_none());
        assert!(pad.editor.message(&msg).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().web_id, Some(12));
        let generation = pad.editor.generation;
        let done = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!((done.focus, done.value.as_str(), done.caret), (generation, "新", 1));
        assert!(pad.editor.apply(Some(generation), &[Submit], Instant::now()).is_none());
    }

    #[test]
    fn m24t_web_handover_quarantines_opening_frame_and_old_revoke() {
        for (mapped_back, reopened) in [(true, false), (false, true)] {
            let mut pad = Pad::default();
            let old = json!({"type":"keyboard","id":31,"secret":false,"value":"old"});
            assert!(pad.editor.message_with_ui_language(&old, ZH).is_none());
            pad.press(Press::Rt);
            pad.type_letters("shi");
            pad.press(Press::Rb);
            assert_eq!(
                pad.editor.draft.as_ref().unwrap().osk.demo_composition(),
                Some(("shi", 2)),
            );
            // A different field replaces the old binding. A late revoke and
            // duplicate open from the old field are not a blur of this one.
            let revoke = json!({"type":"keyboard","id":31,"cancel":true});
            if reopened {
                assert!(pad.editor.message(&revoke).is_none());
                assert!(!pad.editor.is_open());
            }
            let next = json!({"type":"keyboard","id":32,"secret":false,"value":"new"});
            assert!(pad.editor.message_with_ui_language(&next, ZH).is_none());
            assert!(pad.editor.message(&revoke).is_none());
            assert!(pad.editor.message(&old).is_none());

            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
            let mut raw = if mapped_back {
                vec![egui::Event::Text("old draft".into())]
            } else {
                vec![
                    egui::Event::Ime(egui::ImeEvent::Commit("old candidate".into())),
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            raw.push(egui::Event::PointerButton {
                pos: pos2(35.0, 755.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            let mut frame_output = pad.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(pad.now + 0.3),
                    focused: true,
                    events: raw,
                    ..Default::default()
                },
                |ui| {
                    for _ in 0..2 {
                        let mut keys = if mapped_back {
                            vec![Press::B, Press::Rt]
                        } else {
                            vec![Press::Rt]
                        };
                        assert!(pad.editor.web_frame(
                            ui, screen, 0.72, &Theme::default(), pad.now + 0.3, &mut keys, true,
                        ).is_none());
                        assert!(keys.is_empty());
                        assert!(pad.editor.is_open());
                        assert!(!ui.ctx().input(|i| i.events.iter().any(|event| matches!(event,
                            egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Key { .. }
                            | egui::Event::PointerButton { .. }
                        ))));
                    }
                },
            );
            pad.textures.finish(&mut frame_output);
            pad.now += 0.3;
            let draft = pad.editor.draft.as_ref().unwrap();
            assert_eq!(draft.web_id, Some(32));
            assert_eq!(draft.value, "new");
            assert_eq!(draft.osk.demo_composition(), Some(("", 0)));
            assert!(!draft.physical_preedit);
            let confirmed = pad.frame(&[Press::Rt], true).unwrap();
            assert_eq!(confirmed.value, "new");
            assert_eq!(confirmed.caret, 3);
        }
    }


    #[test]
    fn webkit_reply_distinguishes_empty_replacement_from_cancel() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut editor = WebInput::default();
        let mut msg = json!({"type":"keyboard","id":7,"secret":false,"value":"😀","selectAll":true});
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut now = 0.0;
        let mut run = |editor: &mut WebInput, key| {
            now += 0.32;
            let mut reply = None;
            let mut keys = Some(vec![key]);
            let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                if let Some(mut keys) = keys.take() {
                    reply = editor.web_frame(ui, screen, 0.72, &Theme::default(), now, &mut keys, true);
                }
            });
            textures.finish(&mut frame_output);
            reply
        };
        assert!(editor.message(&msg).is_none());
        assert_eq!(run(&mut editor, Press::Rt), None);
        assert_eq!(run(&mut editor, Press::X), None);
        assert_eq!(run(&mut editor, Press::Rt), Some(json!({"id":7,"value":"","caret":0})));
        assert_eq!(run(&mut editor, Press::Rt), None);
        msg["id"] = json!(8);
        assert!(editor.message(&msg).is_none());
        // A predecessor's Back may arrive in the successor's opening batch.
        // The new field survives that batch; its next Back still cancels.
        assert_eq!(run(&mut editor, Press::B), None);
        assert!(editor.is_open());
        assert_eq!(run(&mut editor, Press::B), Some(json!({"id":8,"cancel":true})));
        assert_eq!(run(&mut editor, Press::B), None);
    }

    #[test]
    fn w12_web_composite_waits_for_correlated_dom_ack_and_preserves_failed_draft() {
        let mut editor = WebInput::default();
        let at = Instant::now();
        let original = json!({"type":"keyboard","id":71,"secret":false,"value":"x"});
        assert!(editor.message(&original).is_none());
        assert!(editor.apply(Some(1), &[Char('👩'), Char('\u{200d}'), Char('💻')], at).is_none());
        assert!(editor.apply(Some(1), &[Submit], at).is_none());
        assert_eq!(editor.draft.as_ref().unwrap().value, "x👩‍💻");
        assert!(editor.draft.as_ref().unwrap().dom_rejected);

        let mut capable = original;
        capable["id"] = json!(72);
        capable["domAckVersion"] = json!(1);
        assert!(editor.message(&capable).is_none());
        assert!(editor.apply(Some(2), &[Char('👩'), Char('\u{200d}'), Char('💻')], at).is_none());
        let first = editor.apply(Some(2), &[Submit], at).unwrap();
        assert_eq!((first.value.as_str(), first.caret), ("x👩‍💻", 6));
        let attempt = first.dom_attempt.unwrap();
        assert!(editor.is_open());
        assert!(editor.apply(Some(2), &[Char('!'), Submit], at).is_none());
        editor.dom_ack(71, attempt, true, at);
        editor.dom_ack(72, attempt + 1, true, at);
        assert!(editor.is_open());
        editor.dom_ack(72, attempt, false, at);
        assert_eq!(editor.draft.as_ref().unwrap().value, "x👩‍💻");
        assert!(editor.apply(Some(2), &[Char('!')], at).is_none());
        let second = editor.apply(Some(2), &[Submit], at).unwrap();
        let next_attempt = second.dom_attempt.unwrap();
        assert_ne!(next_attempt, attempt);
        editor.dom_ack(72, attempt, true, at);
        assert!(editor.is_open());
        assert!(editor.message(&json!({
            "type":"keyboard","id":72,"domAckAttempt":next_attempt,"domAccepted":true
        })).is_none());
        assert!(!editor.is_open());
        assert!(editor.apply(Some(2), &[Submit], at).is_none());
    }

    #[test]
    fn w12_web_missing_receipt_timeout_never_replays_or_drops_value() {
        let mut editor = WebInput::default();
        assert!(editor.message(&json!({
            "type":"keyboard","id":73,"secret":false,"value":"","domAckVersion":1
        })).is_none());
        let at = Instant::now();
        assert!(editor.apply(Some(1), &[Char('甲'), Char('乙')], at).is_none());
        let commit = editor.apply(Some(1), &[Submit], at).unwrap();
        let late = at + DOM_ACK_TIMEOUT;
        editor.dom_ack(73, commit.dom_attempt.unwrap(), true, late);
        assert!(editor.apply(Some(1), &[], late).is_none());
        let draft = editor.draft.as_ref().unwrap();
        assert_eq!(draft.value, "甲乙");
        assert!(draft.dom_rejected && draft.awaiting_dom_ack.is_none());
    }

    #[test]
    fn utf16_selection_limits_and_explicit_empty_commit() {
        let mut editor = WebInput::default();
        let mut msg = request();
        msg["maxLength"] = json!(4);
        assert!(editor.open(1, &msg));
        let at = Instant::now();
        assert!(editor.apply(Some(1), &[Char('游'), Char('戏'), Char('库')], at).is_none());
        assert_eq!(editor.draft.as_ref().unwrap().value, "A😀中");
        assert!(editor.apply(Some(1), &[Submit], at).is_none());
        assert!(editor.is_open());
        assert!(editor.apply(Some(1), &[Char('𠮷'), Submit], at).is_none());
        let done = editor.apply(Some(1), &[Submit], at).unwrap();
        assert_eq!((done.focus, done.value.as_str(), done.caret), (1, "A𠮷中", 3));
        assert!(editor.apply(Some(1), &[Submit], at).is_none());
        assert!(editor.open(2, &msg));
        assert!(editor.apply(Some(2), &[SelectAll, Backspace, Submit], at).is_none());
        let done = editor.apply(Some(2), &[Submit], at).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("", 0));
        assert_eq!(msg["value"], "A😀中");
    }

    #[test]
    fn refused_fields_revoke_previous_draft() {
        for (key, invalid) in [
            ("secret", json!(true)),
            ("secret", json!("false")),
            ("inputType", json!("password")),
            ("autocomplete", json!("one-time-code")),
            ("readOnly", json!(true)),
            ("disabled", json!(true)),
            ("selectionEnd", json!(2)),
            ("selectionStart", json!(4)),
            ("value", json!("a\nb")),
            ("value", json!("a\u{2028}b")),
            ("value", json!("a".repeat(MAX_UNITS + 1))),
        ] {
            let mut editor = WebInput::default();
            let mut msg = request();
            assert!(editor.open(1, &msg));
            msg[key] = invalid;
            assert!(!editor.open(2, &msg));
            assert!(!editor.is_open());
            assert!(editor.apply(Some(1), &[Submit], Instant::now()).is_none());
        }
        assert!(!WebInput::default().open(1, &json!({"type":"keyboard","value":""})));
    }

    #[test]
    fn focus_loss_cancel_and_timeout_are_final() {
        let mut editor = WebInput::default();
        for id in 1..=4 {
            assert!(editor.open(id, &request()));
            let at = Instant::now();
            let result = match id {
                1 => editor.apply(None, &[Submit], at),
                2 => editor.apply(Some(3), &[Submit], at),
                3 => editor.apply(Some(id), &[Submit], at + IDLE_TIMEOUT),
                _ => editor.apply(Some(id), &[Hide, Submit], at),
            };
            assert!(result.is_none() && !editor.is_open());
            assert!(!editor.open(id, &request()));
            assert!(editor.apply(Some(id), &[Submit], at).is_none());
        }
    }

    #[test]
    fn w12_physical_edit_does_not_share_frame_with_overlay_pad_or_done() {
        let mut pad = Pad::default();
        assert!(pad.editor.open(1, &json!({"type":"keyboard","secret":false,"value":""})));
        assert!(pad.frame(&[], true).is_none());
        assert!(pad.frame_with_events(
            &[Press::Y, Press::Rt],
            true,
            vec![egui::Event::Text("a".into())],
        ).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "a");
        let done = pad.frame(&[Press::Rt], true).expect("separate submit");
        assert_eq!(done.value, "a");
    }

    // Drive real OSK hit testing with synthetic D-pad presses, no hardware.
    fn choose_rendered_key<T>(
        fixture: &mut T,
        id: Id,
        read_osk: impl Fn(&T) -> &OskState,
        mut step: impl FnMut(&mut T, &[Press]),
    ) {
        let osk = read_osk(fixture);
        // Opening quarantines the first press; a language change can retain
        // a logical focus ID while retiring its entire visible-key graph.
        if osk.rendered_key_bounds().is_none() || osk.focus.focused().is_none() {
            step(fixture, &[]);
        }
        // Let the freshly restored opener be witnessed by a registration
        // pass with no held direction. The next A/Move is a real fresh edge.
        step(fixture, &[]);
        let osk = read_osk(fixture);
        assert!(osk.rendered_key_bounds().is_some() && osk.focus.focused().is_some(),
            "neutral frame must register the current keyboard and focus");
        for _ in 0..32 {
            let osk = read_osk(fixture);
            if osk.focus.current == Some(id) {
                assert!(osk.focus.exists(id), "confirm only an actually registered key");
                step(fixture, &[Press::A]);
                return;
            }
            let dir = osk.demo_direction(id).expect("reachable visible keyboard key");
            step(fixture, &[Press::Move(dir)]);
            // One physical down/release per intended move; a repeat during
            // opener reveal must never be mistaken for fresh navigation.
            // This is still at most 32 real move attempts, not a larger retry.
            step(fixture, &[]);
        }
        panic!("could not navigate to a keyboard key");
    }

    #[derive(Default)]
    struct Pad {
        ctx: egui::Context,
        textures: FrameTextures,
        editor: WebInput,
        now: f64,
        repaint: Duration,
        clip: Option<Rect>,
    }

    impl Pad {
        fn frame(&mut self, pressed: &[Press], focused: bool) -> Option<WebCommit> {
            self.frame_with_events(pressed, focused, Vec::new())
        }

        fn frame_with_events(&mut self, pressed: &[Press], focused: bool, events: Vec<egui::Event>) -> Option<WebCommit> {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
            self.now += 0.3;
            let raw = egui::RawInput { time: Some(self.now), screen_rect: Some(screen), focused, events, ..Default::default() };
            let mut keys = Some(pressed.to_vec());
            let mut done = None;
            let mut out = self.ctx.run_ui(raw, |ui| {
                if let Some(clip) = self.clip {
                    ui.set_clip_rect(ui.clip_rect().intersect(clip));
                }
                if let Some(mut keys) = keys.take() {
                    let focus = Some(self.editor.generation);
                    done = self.editor.frame(ui, screen, 0.72, &Theme::default(), self.now, &mut keys, focus, true);
                    assert!(keys.is_empty());
                }
            });
            self.textures.finish(&mut out);
            self.repaint = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            done
        }

        fn press(&mut self, key: Press) {
            assert!(self.frame(&[key], true).is_none());
        }

        fn choose(&mut self, id: Id) {
            choose_rendered_key(self, id, |pad| &pad.editor.draft.as_ref().unwrap().osk,
                |pad, keys| assert!(pad.frame(keys, true).is_none()));
        }

        fn type_letters(&mut self, letters: &str) {
            for letter in letters.chars() {
                let (row, col) = ["qwertyuiop", "asdfghjkl", "zxcvbnm"]
                    .iter()
                    .enumerate()
                    .find_map(|(r, keys)| keys.find(letter).map(|c| (r + 1, c + 1)))
                    .unwrap();
                self.choose(Id::unique(("bp-osk-k", row, col)));
            }
        }
    }

    fn w53_web_preview_edge(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w53_web_preview_uses_visible_clusters_and_never_commits_a_tap() {
        let mut pad = Pad::default();
        let value = "A\u{4e2d}e\u{301}\u{1f469}\u{200d}\u{1f4bb}".repeat(32);
        let request = json!({"type":"keyboard","secret":false,"value":&value,
            "selectionStart":0,"selectionEnd":value.encode_utf16().count()});
        assert!(pad.editor.open(1, &request));
        for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }
        let draft = pad.editor.draft.as_deref().unwrap();
        assert_eq!(draft.anchor, Some(0));
        let hit = draft.preview_tap.presented.unwrap().1;
        // Near the visible left of a horizontally scrolled text field,
        // not a proportional estimate from the entire draft.
        let pos = pos2(hit.clip.left() + hit.clip.width() * 0.30, hit.clip.center().y);
        assert!(pad.frame_with_events(&[], true, vec![w53_web_preview_edge(pos, true)]).is_none());
        assert!(pad.frame_with_events(&[], true, vec![w53_web_preview_edge(pos, false)]).is_none());
        let draft = pad.editor.draft.as_deref().unwrap();
        let caret = draft.osk.caret;
        assert_eq!(draft.value, value);
        assert_eq!(draft.anchor, None);
        assert!(caret < value.chars().count());
        assert!(matches!(caret % 7, 0 | 1 | 2 | 4));
        let done = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!(done.value, value);
        assert_eq!(done.caret, value.chars().take(caret).map(char::len_utf16).sum::<usize>());
    }

    #[test]
    fn w53_web_preview_old_release_and_competing_rt_or_b_have_no_edit_or_commit() {
        let mut pad = Pad::default();
        let req = json!({"type":"keyboard","secret":false,"value":"old draft"});
        assert!(pad.editor.open(1, &req));
        for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }
        let hit = pad.editor.draft.as_deref().unwrap().preview_tap.presented.unwrap().1;
        let pos = pos2(hit.clip.left() + 2.0, hit.clip.center().y);
        assert!(pad.frame_with_events(&[], true, vec![w53_web_preview_edge(pos, true)]).is_none());
        let req = json!({"type":"keyboard","secret":false,"value":"replacement"});
        assert!(pad.editor.open(2, &req));
        assert!(pad.frame_with_events(&[Press::Rt], true, vec![w53_web_preview_edge(pos, false)]).is_none());
        assert_eq!(pad.editor.draft.as_deref().unwrap().osk.caret, 11);
        for _ in 0..3 { assert!(pad.frame(&[], true).is_none()); }
        let hit = pad.editor.draft.as_deref().unwrap().preview_tap.presented.unwrap().1;
        let pos = pos2(hit.clip.left() + 2.0, hit.clip.center().y);
        // Same-frame down/up cannot become a deferred write via RT.
        assert!(pad.frame_with_events(&[Press::Rt], true,
            vec![w53_web_preview_edge(pos, true), w53_web_preview_edge(pos, false)]).is_none());
        let draft = pad.editor.draft.as_deref().unwrap();
        assert_eq!((draft.value.as_str(), draft.osk.caret), ("replacement", 11));
        for _ in 0..2 { assert!(pad.frame(&[], true).is_none()); }
        assert!(pad.frame_with_events(&[], true, vec![w53_web_preview_edge(pos, true)]).is_none());
        assert!(pad.frame_with_events(&[Press::Rt, Press::B], true, vec![w53_web_preview_edge(pos, false)]).is_none());
        assert!(!pad.editor.is_open());
    }

    #[test]
    fn w53_web_preview_contact_does_not_survive_clipping_or_touch_id_change() {
        use egui::{TouchDeviceId, TouchId, TouchPhase};
        let mut pad = Pad::default();
        let req = json!({"type":"keyboard","secret":false,"value":"touch owner"});
        assert!(pad.editor.open(1, &req));
        for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }
        let hit = pad.editor.draft.as_deref().unwrap().preview_tap.presented.unwrap().1;
        let pos = pos2(hit.clip.left() + 2.0, hit.clip.center().y);
        let touch = |id, phase| egui::Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        assert!(pad.frame_with_events(&[], true,
            vec![touch(1, TouchPhase::Start), w53_web_preview_edge(pos, true)]).is_none());
        assert!(pad.frame_with_events(&[], true,
            vec![touch(2, TouchPhase::End), w53_web_preview_edge(pos, false)]).is_none());
        assert_eq!(pad.editor.draft.as_deref().unwrap().osk.caret, 11);
        assert!(pad.frame_with_events(&[], true, vec![touch(3, TouchPhase::Start)]).is_none());
        pad.clip = Some(Rect::from_min_max(pos2(pos.x + 10.0, 0.0), pos2(1280.0, 800.0)));
        assert!(pad.frame_with_events(&[], true, vec![touch(3, TouchPhase::End)]).is_none());
        assert_eq!(pad.editor.draft.as_deref().unwrap().osk.caret, 11);
    }

    #[test]
    fn w53_web_preview_ignores_waiting_dom_ack_and_secret_fields() {
        let mut pad = Pad::default();
        let req = json!({"type":"keyboard","id":1,"secret":false,"inputType":"text",
            "value":"simple draft","domAckVersion":1});
        assert!(pad.editor.message(&req).is_none() && pad.editor.is_open());
        for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }
        let hit = pad.editor.draft.as_deref().unwrap().preview_tap.presented.unwrap().1;
        let pos = pos2(hit.clip.left() + 2.0, hit.clip.center().y);
        pad.editor.draft.as_deref_mut().unwrap().needs_dom_ack = true;
        let request = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!(request.dom_attempt, Some(1));
        assert!(pad.frame_with_events(&[], true,
            vec![w53_web_preview_edge(pos, true), w53_web_preview_edge(pos, false)]).is_none());
        let draft = pad.editor.draft.as_deref().unwrap();
        assert_eq!(draft.osk.caret, 12);
        assert!(draft.awaiting_dom_ack.is_some() && draft.preview_tap.presented.is_none());
        assert!(pad.editor.open(2, &json!({"type":"keyboard","secret":true,"inputType":"password","value":""})));
        assert!(pad.editor.apply(Some(2), &[Char('x')], Instant::now()).is_none());
        for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }
        assert!(pad.frame_with_events(&[], true,
            vec![w53_web_preview_edge(pos, true), w53_web_preview_edge(pos, false)]).is_none());
        let draft = pad.editor.draft.as_deref().unwrap();
        assert_eq!(draft.osk.caret, 1);
        assert!(draft.preview_tap.presented.is_none());
    }

    #[test]
    fn w15_web_input_locale_selects_initial_layout_without_redefining_permission() {
        use crate::bigpicture::osk_prefs::{OskInputLanguage, OskPreferences};

        // Synthetic per-context menu, not the process-global UI locale or saved settings.
        let mut pad = Pad::default();
        pad.ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_osk_prefs"), OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        }));
        let mut msg = json!({"type":"keyboard","id":1,"secret":false,"inputType":"search","value":"","language":"zh-CN"});
        assert!(pad.editor.message_with_ui_language(&msg, EN).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "EnUsQwerty");
        assert!(pad.frame(&[], true).is_none());
        pad.type_letters("shi");
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "shi");
        assert!(!pad.editor.draft.as_ref().unwrap().osk.composing());
        pad.press(Press::B);

        // A normal English field still offers Pinyin as a real language cap.
        msg["id"] = json!(2);
        assert!(pad.editor.message_with_ui_language(&msg, EN).is_none());
        assert!(pad.frame(&[], true).is_none());
        pad.choose(Id::unique(("bp-osk-k", 4usize, 1usize)));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.type_letters("shi");
        let draft = pad.editor.draft.as_ref().unwrap();
        assert_eq!(draft.osk.demo_composition(), Some(("shi", 1)));
        assert_eq!(draft.value, "");
        pad.press(Press::B);

        // A new Chinese-UI draft starts in Pinyin, but an EN-only menu or
        // sensitive field stays literal; no stale preedit crosses targets.
        msg["id"] = json!(3);
        assert!(pad.editor.message_with_ui_language(&msg, ZH).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("", 0)));
        pad.ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_osk_prefs"), OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty],
            ..Default::default()
        }));
        assert!(pad.frame(&[], true).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "EnUsQwerty");
        pad.press(Press::B);

        let secret = json!({"type":"keyboard","id":4,"secret":true,"inputType":"password","value":""});
        pad.ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_osk_prefs"), OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        }));
        assert!(pad.editor.message_with_ui_language(&secret, ZH).is_none());
        assert!(pad.frame(&[], true).is_none());
        let draft = pad.editor.draft.as_ref().unwrap();
        assert!(draft.secret);
        assert_eq!(draft.osk.qa_language(), "EnUsQwerty");
        assert!(!draft.osk.composing());
        pad.press(Press::B);
    }

    #[test]
    fn candidate_paging_wins_over_a_trigger_and_a_chooses_the_highlighted_word() {
        let mut pad = Pad::default();
        assert!(pad.editor.open_with_ui_language(1, &request(), ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::A);
        pad.type_letters("shi");
        assert!(pad.frame(&[Press::Rt, Press::Rb], true).is_none());
        let draft = pad.editor.draft.as_ref().unwrap();
        assert_eq!(draft.osk.demo_composition(), Some(("shi", 2)));
        assert_eq!(draft.value, "A😀中");
        assert!(pad.frame(&[Press::Lb, Press::Y], true).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("shi", 1)));
        pad.press(Press::Rb);
        assert!(pad.frame(&[], true).is_none());
        pad.editor.draft.as_mut().unwrap().osk.focus.current = Some(Id::unique(("bp-osk-pinyin", 3usize)));
        assert!(pad.frame(&[Press::A, Press::Rt], true).is_none());
        let done = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("A实中", 2));
    }

    #[test]
    fn web_caret_or_space_cannot_submit_on_the_same_frame() {
        let mut pad = Pad::default();
        assert!(pad.editor.open(1, &request()));
        pad.press(Press::A);
        assert!(pad.frame(&[Press::L3, Press::Rt], true).is_none());
        assert!(pad.frame(&[Press::L3, Press::Rt], true).is_none());
        assert!(pad.frame(&[Press::Lb, Press::Rt], true).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.caret, 1);
        pad.editor.draft.as_mut().unwrap().osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 12usize)));
        assert!(pad.frame(&[Press::A, Press::Rb], true).is_none());
        assert!(pad.frame(&[Press::Rt, Press::Y], true).is_none());
        assert!(pad.frame(&[Press::Y, Press::A], true).is_none());
        let done = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("A😀  中", 5));
    }

    #[test]
    fn web_back_wins_over_candidate_and_trigger_without_replacing_original() {
        let mut pad = Pad::default();
        let mut msg = request();
        msg["id"] = json!(1);
        assert!(pad.editor.message_with_ui_language(&msg, ZH).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::A);
        pad.type_letters("shi");
        assert!(pad.frame(&[Press::Rt, Press::B, Press::L3], true).is_none());
        assert!(!pad.editor.is_open());
        assert_eq!(msg["value"], "A😀中");
        assert!(pad.editor.apply(Some(1), &[Submit], Instant::now()).is_none());
    }

    #[test]
    fn backspace_prevents_same_frame_draft_submission() {
        let mut pad = Pad::default();
        assert!(pad.editor.open(1, &request()));
        pad.press(Press::A); // consumed on open
        assert!(pad.frame(&[Press::Rt, Press::X], true).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "A中");
        assert_eq!(pad.frame(&[Press::Rt], true).unwrap().value, "A中");
    }

    #[test]
    fn idle_keyboard_schedules_only_the_expiry_after_animation() {
        let mut pad = Pad::default();
        assert!(pad.editor.open(1, &request()));
        for _ in 0..10 {
            assert!(pad.frame(&[], true).is_none());
        }
        assert!(pad.repaint > IDLE_TIMEOUT / 2 && pad.repaint <= IDLE_TIMEOUT);
        pad.editor.draft.as_mut().unwrap().expires = Instant::now();
        assert!(pad.frame(&[Press::Rt], true).is_none());
        assert!(!pad.editor.is_open());
    }

    #[test]
    fn rejected_word_preserves_its_page_for_a_shorter_choice() {
        let mut pad = Pad::default();
        let mut msg = request();
        msg["maxLength"] = json!(3);
        msg["value"] = json!("A旧中");
        msg["selectionEnd"] = json!(2);
        assert!(pad.editor.open_with_ui_language(1, &msg, ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::A);
        pad.type_letters("fa");
        pad.press(Press::Rb);
        pad.press(Press::Rb);
        pad.press(Press::Rt);
        let d = pad.editor.draft.as_ref().unwrap();
        assert!(d.too_long && d.value == "A旧中");
        assert_eq!(d.osk.demo_composition(), Some(("fa", 3)));
        pad.press(Press::Lb);
        pad.press(Press::Rt);
        assert_eq!(pad.frame(&[Press::Rt], true).unwrap().value, "A阀中");
    }

    #[test]
    fn shorter_candidate_page_keeps_the_controller_on_a_word() {
        let mut pad = Pad::default();
        assert!(pad.editor.open_with_ui_language(1, &request(), ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::A);
        pad.type_letters("fa");
        pad.press(Press::Rb);
        assert!(pad.frame(&[], true).is_none());
        pad.editor.draft.as_mut().unwrap().osk.focus.current = Some(Id::unique(("bp-osk-pinyin", 6usize)));
        pad.press(Press::Rb);
        assert!(pad.frame(&[], true).is_none());
        let current = pad.editor.draft.as_ref().unwrap().osk.focus.current;
        assert_eq!(current, Some(Id::unique(("bp-osk-pinyin", 4usize))));
        pad.press(Press::A);
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "A法案中");
    }

    #[test]
    fn controller_pages_commits_a_word_switches_to_english_then_confirms() {
        let mut pad = Pad::default();
        assert!(pad.editor.open_with_ui_language(1, &request(), ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::Rt); // stale on open
        pad.type_letters("shi");
        pad.press(Press::Rb);
        let draft = pad.editor.draft.as_ref().unwrap();
        assert_eq!(draft.osk.demo_composition(), Some(("shi", 2)));
        assert_eq!((draft.value.as_str(), draft.osk.caret), ("A😀中", 2));
        pad.press(Press::Lb);
        pad.press(Press::Rb);
        assert!(pad.frame(&[], true).is_none()); // draw the newly selected candidate page
        pad.choose(Id::unique(("bp-osk-pinyin", 3usize)));
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "A实中");
        pad.press(Press::X);
        pad.type_letters("nihao");
        pad.press(Press::Rt);
        pad.choose(Id::unique(("bp-osk-k", 4usize, 1usize)));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "EnUsQwerty");
        pad.type_letters("hi");
        let done = pad.frame(&[Press::Rt], true).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("A你好hi中", 5));
        assert!(!pad.editor.is_open());
    }

    #[test]
    fn cancel_discards_the_draft_and_lost_focus_swallows_submit() {
        let mut pad = Pad::default();
        assert!(pad.editor.open_with_ui_language(1, &request(), ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        pad.press(Press::A);
        pad.type_letters("ni");
        pad.press(Press::B);
        assert!(!pad.editor.is_open());
        assert!(pad.editor.open(2, &request()));
        pad.press(Press::Rt);
        assert!(pad.frame(&[Press::Rt], false).is_none());
        assert!(!pad.editor.is_open());
        assert!(pad.editor.open(3, &request()));
        assert!(pad.frame(&[Press::Rt, Press::Guide], true).is_none());
        assert!(!pad.editor.is_open());
    }

    #[test]
    fn w53_webkit_blur_retires_both_input_streams_before_reentry() {
        let mut pad = Pad::default();
        let old = json!({"type":"keyboard","id":41,"secret":false,"value":"old"});
        assert!(pad.editor.message_with_ui_language(&old, EN).is_none());
        assert!(pad.frame(&[], true).is_none());
        assert!(pad.frame_with_events(&[], true, vec![egui::Event::Text("-draft".into())]).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "old-draft");

        // The final viewport snapshot is focused again, but this batch crossed
        // a blur. Neither the mapped trigger nor the physical Enter is a submit.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        pad.now += 0.3;
        let raw = egui::RawInput {
            time: Some(pad.now), screen_rect: Some(screen), focused: true,
            events: vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true),
                egui::Event::Text("stale".into()), enter_edge(), enter_up()],
            ..Default::default()
        };
        let mut batch = Some(vec![Press::Rt, Press::A]);
        let mut reply = None;
        let mut frame_output = pad.ctx.run_ui(raw, |ui| {
            if let Some(mut keys) = batch.take() {
                reply = pad.editor.web_frame(ui, screen, 0.72, &Theme::default(), pad.now, &mut keys, true);
                assert!(keys.is_empty());
                assert!(!ui.input(|i| i.events.iter().any(|e|
                    matches!(e, egui::Event::Text(_) | egui::Event::Key { .. })
                )));
            }
        });
        pad.textures.finish(&mut frame_output);
        assert_eq!(reply, Some(json!({"id":41,"cancel":true})));
        assert!(pad.editor.message_with_ui_language(&old, EN).is_none());
        assert!(!pad.editor.is_open(), "retired request cannot reopen");

        let next = json!({"type":"keyboard","id":42,"secret":false,"value":"next"});
        assert!(pad.editor.message_with_ui_language(&next, EN).is_none());
        assert!(pad.frame_with_events(&[Press::B, Press::Rt], true,
            vec![egui::Event::Text("late".into()), enter_edge(), enter_up()]).is_none());
        let done = pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).unwrap();
        assert_eq!((done.focus, done.value.as_str(), done.caret), (2, "next", 4));
        assert!(!pad.editor.is_open());
    }

    #[test]
    #[allow(deprecated)]
    fn m46u_web_platform_composition_release_needs_a_fresh_submit() {
        use egui::{Event, ImeEvent};
        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit {
            text: text.into(), active_range_chars: None,
        });
        for terminal in [Event::Ime(ImeEvent::Disabled), preedit("")] {
            let mut pad = Pad::default();
            let req = json!({"type":"keyboard", "id": 63, "secret": false, "value": "base"});
            assert!(pad.editor.message_with_ui_language(&req, EN).is_none());
            for _ in 0..4 { assert!(pad.frame(&[], true).is_none()); }

            let draft = pad.editor.draft.as_deref().unwrap();
            let hit = draft.preview_tap.presented.unwrap().1;
            let at = pos2(hit.clip.left() + 2.0, hit.clip.center().y);
            assert!(pad.frame_with_events(&[], true, vec![w53_web_preview_edge(at, true)]).is_none());
            assert!(pad.editor.draft.as_deref().unwrap().preview_tap.down.is_some());

            // IME opens while the previous press is still down.
            assert!(pad.frame_with_events(&[], true, vec![preedit("old")]).is_none());
            assert!(pad.editor.draft.as_deref().unwrap().physical_preedit);
            assert!(pad.frame_with_events(&[Press::Y, Press::Rt], true, vec![
                w53_web_preview_edge(at, false), terminal, enter_edge(), enter_up()
            ]).is_none());
            let draft = pad.editor.draft.as_deref().unwrap();
            assert!(!draft.physical_preedit);
            assert!(draft.preview_tap.down.is_none());
            assert_eq!((draft.value.as_str(), draft.osk.caret), ("base", 4));

            let done = pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()])
                .expect("a fresh independent Enter can now confirm");
            assert_eq!((done.focus, done.value.as_str(), done.caret), (1, "base", 4));
            assert!(pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).is_none());
            assert!(!pad.editor.is_open());
        }
    }

    #[test]
    fn stale_frame_cannot_cancel_the_new_field_and_physical_escape_never_commits() {
        let mut pad = Pad::default();
        let old = request();
        assert!(pad.editor.open(3, &old));
        let new = json!({"type":"keyboard", "secret":false, "value":"原名"});
        assert!(pad.editor.open(4, &new));
        assert!(!pad.editor.open(3, &old));
        assert!(pad.editor.apply(Some(3), &[Escape, Submit], Instant::now()).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "原名");
        let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        assert!(pad.frame_with_events(&[Press::Rt], true, vec![escape]).is_none());
        assert!(!pad.editor.is_open());
        assert_eq!(new["value"], "原名");
    }

    #[test]
    fn w40_terminal_web_focus_loss_drains_old_raw_release_and_seals_cues() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut editor = WebInput::default();
        let policy = nav_sound::PlaybackPolicy { ui_nav_sounds: true,
            do_not_disturb: false, system_muted: false, volume_percent: Some(50) };
        assert!(editor.open(1, &request()));
        let raw = || egui::RawInput {
            screen_rect: Some(screen), events: vec![
                egui::Event::Text("stale".into()), enter_edge(),
                egui::Event::PointerButton { pos: pos2(20.0, 20.0),
                    button: egui::PointerButton::Primary, pressed: false,
                    modifiers: egui::Modifiers::NONE },
            ], ..Default::default()
        };
        let (_, cues) = nav_sound::record_test_cues(|| {
            let mut frame_output = ctx.run_ui(raw(), |ui| {
                let _frame = nav_sound::input_frame(ui.ctx());
                let snapshot = nav_sound::set_input_policy(ui.ctx(), policy);
                let mut keys = vec![Press::B, Press::A, Press::Move(super::super::Dir::Down)];
                // The real terminal current(None) branch used to clear only
                // mapped presses, never the raw touch/key stream.
                assert!(editor.frame(ui, screen, 0.72, &Theme::default(), 1.0,
                    &mut keys, None, true).is_none());
                assert!(!editor.is_open());
                assert!(keys.is_empty());
                assert!(!ui.ctx().input(|i| i.events.iter().any(|event| matches!(event,
                    egui::Event::Text(_) | egui::Event::Key { .. } | egui::Event::PointerButton { .. }
                ))));
                assert!(!nav_sound::play_with_policy(nav_sound::Cue::Confirm, snapshot));
            });
            textures.finish(&mut frame_output);
            assert!(editor.open(2, &request()));
            let mut frame_output = ctx.run_ui(raw(), |ui| {
                let _frame = nav_sound::input_frame(ui.ctx());
                nav_sound::set_input_policy(ui.ctx(), policy);
                let mut keys = vec![Press::B];
                // Old focus generation cannot cancel or seal its successor.
                assert!(editor.frame(ui, screen, 0.72, &Theme::default(), 2.0,
                    &mut keys, Some(1), true).is_none());
                assert!(editor.is_open());
                assert!(keys.is_empty());
                assert!(nav_sound::play_input_cue(ui.ctx(), nav_sound::Cue::Back, true));
            });
            textures.finish(&mut frame_output);
        });
        assert_eq!(cues, [nav_sound::Cue::Back]);
    }

    #[test]
    fn physical_enter_ignores_opening_and_repeat_and_picks_a_word_before_submit() {
        let mut pad = Pad::default();
        assert!(pad.editor.open_with_ui_language(1, &request(), ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        let enter = |pressed, repeat| egui::Event::Key { key: egui::Key::Enter, physical_key: None,
            pressed, repeat, modifiers: egui::Modifiers::NONE };
        assert!(pad.frame_with_events(&[], true, vec![enter(true, false)]).is_none());
        assert!(pad.frame_with_events(&[], true, vec![enter(false, false)]).is_none());
        pad.type_letters("nihao");
        assert!(pad.frame_with_events(&[], true, vec![enter(true, false)]).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "A你好中");
        assert!(pad.frame_with_events(&[], true, vec![enter(true, true)]).is_none());
        assert!(pad.frame_with_events(&[], true, vec![enter(false, false)]).is_none());
        let done = pad.frame_with_events(&[], true, vec![enter(true, false)]).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("A你好中", 3));
    }

    fn enter_edge() -> egui::Event {
        egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE }
    }

    fn enter_up() -> egui::Event {
        let mut event = enter_edge();
        if let egui::Event::Key { pressed, .. } = &mut event { *pressed = false; }
        event
    }

    #[test]
    fn qa102_physical_search_only_submits_the_later_enter() {
        let mut pad = Pad::default();
        let msg = json!({"type":"keyboard","secret":false,"inputType":"search","value":""});
        assert!(pad.editor.open_with_ui_language(9, &msg, ZH));
        assert_eq!(pad.editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        assert!(pad.frame_with_events(&[], true, vec![egui::Event::Text("old owner".into()), enter_edge(), enter_up()]).is_none());
        assert_eq!(pad.editor.draft.as_ref().unwrap().value, "");
        pad.type_letters("ni"); // An old OSK preedit must not change literal physical text.
        assert!(pad.frame_with_events(&[Press::Rt], true, vec![egui::Event::Text("firefox".into()), enter_edge(), enter_up()]).is_none());
        let draft = pad.editor.draft.as_ref().unwrap();
        assert_eq!(draft.value, "firefox");
        assert!(!draft.osk.composing());
        let done = pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).unwrap();
        assert_eq!((done.focus, done.value.as_str(), done.caret), (9, "firefox", 7));
        assert!(pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).is_none());
    }

    #[test]
    fn qa102_physical_ime_is_atomic_and_keeps_the_document_selection() {
        let mut pad = Pad::default();
        let mut msg = request();
        msg["maxLength"] = json!(4);
        assert!(pad.editor.open(1, &msg));
        pad.press(Press::A);
        let commit = |value: &str| egui::Event::Ime(egui::ImeEvent::Commit(value.into()));
        assert!(pad.frame_with_events(&[], true, vec![commit("長度超出"), enter_edge(), enter_up()]).is_none());
        let draft = pad.editor.draft.as_ref().unwrap();
        assert!(draft.too_long);
        assert_eq!((draft.value.as_str(), draft.anchor, draft.osk.caret), ("A😀中", Some(1), 2));
        assert!(pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).is_none());
        assert!(pad.frame_with_events(&[], true, vec![commit("🦀"), enter_edge(), enter_up()]).is_none());
        let done = pad.frame_with_events(&[], true, vec![enter_edge(), enter_up()]).unwrap();
        assert_eq!((done.value.as_str(), done.caret), ("A🦀中", 3));
    }

    #[test]
    fn qa102_physical_text_cannot_escape_after_cancel_or_blur() {
        for (focused, keys) in [(true, &[Press::B, Press::Rt][..]), (false, &[][..])] {
            let mut pad = Pad::default();
            assert!(pad.editor.open(1, &request()));
            pad.press(Press::A);
            assert!(pad.frame_with_events(keys, focused,
                vec![egui::Event::Text("do not deliver".into()), enter_edge(), enter_up()]).is_none());
            assert!(!pad.editor.is_open());
        }
    }

    #[test]
    fn masked_password_accepts_only_empty_password_request_and_renders_dots() {
        let mut editor = WebInput::default();
        let valid = json!({
            "type": "keyboard",
            "id": 1,
            "secret": true,
            "inputType": "password",
            "value": "",
            "selectionStart": 0,
            "selectionEnd": 0,
            "maxLength": 32,
        });
        assert!(editor.message(&valid).is_none() && editor.is_open());
        let draft = editor.draft.as_ref().unwrap();
        assert!(draft.secret);
        assert_eq!(draft.preview_text(), "");

        let at = Instant::now();
        for key in [Char('p'), Char('w'), Char('1')] {
            assert!(editor.apply(Some(editor.generation), &[key], at).is_none());
        }
        let draft = editor.draft.as_ref().unwrap();
        assert_eq!(draft.preview_text(), "•••");
        assert!(!draft.preview_text().contains('p'));

        let done = editor.apply(Some(editor.generation), &[Submit], at).unwrap();
        assert!(done.secret);
        assert_eq!((done.value.as_str(), done.caret), ("pw1", 3));
        assert!(!editor.is_open());
        drop(done);

        // Compound synthetic secret input must not bypass the DOM proof guard.
        let mut compound = WebInput::default();
        assert!(compound.message(&valid).is_none() && compound.is_open());
        assert!(compound.apply(Some(compound.generation), &[Char('p'), Char('w'), Char('1')], at).is_none());
        assert_eq!(compound.draft.as_ref().unwrap().preview_text(), "•••");
        assert!(compound.apply(Some(compound.generation), &[Submit], at).is_none());
        assert!(compound.is_open());
        let draft = compound.draft.as_ref().unwrap();
        assert!(draft.dom_rejected && draft.awaiting_dom_ack.is_none());
        compound.cancel();
        assert!(!compound.is_open());

        // Reject non-empty secret, mismatched inputType, or missing inputType.
        for bad in [
            json!({"type": "keyboard", "id": 2, "secret": true, "inputType": "password", "value": "x"}),
            json!({"type": "keyboard", "id": 3, "secret": true, "inputType": "text", "value": ""}),
            json!({"type": "keyboard", "id": 4, "secret": true, "value": ""}),
            json!({"type": "keyboard", "id": 5, "secret": false, "inputType": "password", "value": ""}),
            json!({"type": "keyboard", "id": 6, "secret": true, "inputType": "password", "value": "", "password": true}),
            json!({"type": "keyboard", "id": 7, "secret": true, "inputType": "password", "value": "", "autocomplete": "current-password"}),
        ] {
            let id = bad["id"].as_u64().unwrap();
            assert_eq!(editor.message(&bad), Some(json!({"id": id, "cancel": true})));
            assert!(!editor.is_open());
        }
    }

    #[test]
    fn wipe_string_clears_buffer() {
        let mut secret = String::from("top-secret-token");
        wipe_string(&mut secret);
        assert!(secret.is_empty());
    }

    #[test]
    fn s23_store_search_osk_enter_done_chinese_english_backspace_and_b_cancel() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut editor = WebInput::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut now = 1.0_f64;
        let mut run = |editor: &mut WebInput, pressed: &[Press], events: Vec<egui::Event>| {
            now += 0.25;
            let mut reply = None;
            let mut keys = Some(pressed.to_vec());
            let mut frame_output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    if let Some(mut keys) = keys.take() {
                        reply = editor.web_frame(ui, screen, 0.72, &Theme::default(), now, &mut keys, true);
                    }
                },
            );
            textures.finish(&mut frame_output);
            reply
        };
        fn choose_web_key(
            editor: &mut WebInput,
            id: Id,
            run: &mut impl FnMut(&mut WebInput, &[Press], Vec<egui::Event>) -> Option<Value>,
        ) {
            choose_rendered_key(editor, id, |editor| &editor.draft.as_ref().unwrap().osk,
                |editor, keys| assert_eq!(run(editor, keys, Vec::new()), None));
        }

        let bs = || egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        // 1. Armada Store search input: physical typing + physical Backspace correction + Enter submit.
        let search = json!({"type":"keyboard","id":41,"secret":false,"inputType":"search","value":"","selectionStart":0,"selectionEnd":0});
        assert!(editor.message_with_ui_language(&search, EN).is_none() && editor.is_open());
        assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "EnUsQwerty");
        assert_eq!(run(&mut editor, &[], vec![enter_edge(), enter_up()]), None); // opening frame ignores Enter
        assert_eq!(run(&mut editor, &[], vec![egui::Event::Text("firefoxx".into()), enter_edge(), enter_up()]), None);
        assert_eq!(editor.draft.as_ref().unwrap().value, "firefoxx");
        // Physical Backspace fixes typo and blocks same-frame Enter submit.
        assert_eq!(run(&mut editor, &[], vec![bs(), enter_edge(), enter_up()]), None);
        assert_eq!(editor.draft.as_ref().unwrap().value, "firefox");
        assert_eq!(
            run(&mut editor, &[], vec![enter_edge(), enter_up()]),
            Some(json!({"id": 41, "value": "firefox", "caret": 7}))
        );
        assert!(!editor.is_open());

        // 2. Chinese Pinyin (`ceshi` -> 测试) + Done/RT submit without premature submission.
        let zh_search = json!({"type":"keyboard","id":42,"secret":false,"inputType":"search","value":"","selectionStart":0,"selectionEnd":0,"domAckVersion":1});
        assert!(editor.message_with_ui_language(&zh_search, ZH).is_none() && editor.is_open());
        assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        assert_eq!(run(&mut editor, &[], vec![]), None);
        for (row, col) in [(3usize, 3usize), (1, 3), (2, 2), (2, 6), (1, 8)] {
            choose_web_key(&mut editor, Id::unique(("bp-osk-k", row, col)), &mut run);
        }
        assert_eq!(editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("ceshi", 1)));
        // First Enter picks candidate #1 ("测试") and stays open.
        assert_eq!(run(&mut editor, &[], vec![enter_edge(), enter_up()]), None);
        assert!(editor.is_open());
        assert_eq!(editor.draft.as_ref().unwrap().value, "测试");
        assert!(!editor.draft.as_ref().unwrap().osk.composing());
        // Next Enter/Done commits "测试" cleanly.
        assert_eq!(
            run(&mut editor, &[], vec![enter_edge(), enter_up()]),
            Some(json!({"id": 42, "value": "测试", "caret": 2, "domAckAttempt":1, "submit":false}))
        );
        assert!(editor.is_open());
        assert!(editor.message(&json!({
            "type":"keyboard","id":42,"domAckAttempt":1,"domAccepted":true
        })).is_none());
        assert!(!editor.is_open());

        // 3. B cancels immediately even during uncommitted Pinyin preedit.
        let cancel_search = json!({"type":"keyboard","id":43,"secret":false,"inputType":"search","value":"firefox","selectionStart":7,"selectionEnd":7});
        assert!(editor.message_with_ui_language(&cancel_search, ZH).is_none() && editor.is_open());
        assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");
        assert_eq!(run(&mut editor, &[], vec![]), None);
        choose_web_key(&mut editor, Id::unique(("bp-osk-k", 3usize, 3usize)), &mut run);
        assert!(editor.draft.as_ref().unwrap().osk.composing());
        assert_eq!(
            run(&mut editor, &[Press::Rt, Press::B], vec![]),
            Some(json!({"id": 43, "cancel": true}))
        );
        assert!(!editor.is_open());
    }

    #[test]
    fn w53_osk_popup_layers_above_foreground_draft_and_blocks_preview_tap() {
        use super::super::osk_prefs::{OskInputLanguage, OskPositionMode, OskPreferences, OskThemePreset};
        use super::super::steam_skin_switch::{ActiveSkin, publish_active_skin};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let key_e = Id::unique(("bp-osk-k", 1usize, 3usize));
        let fg_cover_color = egui::Color32::from_rgb(35, 38, 46);
        let pointer_edge = |pos: egui::Pos2, pressed: bool| {
            vec![egui::Event::PointerMoved(pos), w53_web_preview_edge(pos, pressed)]
        };
        let mut now = 1.0_f64;

        let mut run_frame = |editor: &mut WebInput, scale: f32, dt: f64, events: Vec<egui::Event>, paint_fg_cover: bool| {
            now += dt;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut pending = Some(Vec::<Press>::new());
            let mut commit = None;
            let mut out = ctx.run_ui(raw, |ui| {
                if let Some(mut keys) = pending.take() {
                    let focus = Some(editor.generation);
                    commit = editor.frame(ui, screen, scale, &theme, now, &mut keys, focus, true);
                    assert!(keys.is_empty());
                }
                if paint_fg_cover {
                    let cover_layer = egui::LayerId::new(
                        egui::Order::Foreground,
                        Id::unique("w53-foreground-draft-cover"),
                    );
                    ui.ctx().layer_painter(cover_layer).rect_filled(screen, 0.0, fg_cover_color);
                }
            });
            textures.finish(&mut out);
            (commit, out)
        };

        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            for scale in [1.0_f32, 1.5_f32] {
                for lang in [EN, ZH] {
                    publish_active_skin(&ctx, skin);
                    let prefs = OskPreferences {
                        position: OskPositionMode::DockBottom,
                        overlay_position: Some(OskPositionMode::DockBottom),
                        scale_pct: 100,
                        theme: OskThemePreset::SteamDeckDefault,
                        current_layout: None,
                        enabled_languages: vec![
                            OskInputLanguage::ZhCnPinyin,
                            OskInputLanguage::EnUsQwerty,
                        ],
                        ..Default::default()
                    };
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_osk_prefs"), prefs));

                    let mut editor = WebInput::default();
                    let initial = "alpha beta gamma";
                    let initial_chars = initial.chars().count();
                    let req = json!({
                        "type": "keyboard",
                        "secret": false,
                        "value": initial,
                        "selectionStart": initial_chars,
                        "selectionEnd": initial_chars,
                    });
                    assert!(editor.open_with_ui_language(1, &req, lang));
                    assert_eq!(
                        editor.draft.as_deref().unwrap().osk.qa_language(),
                        if lang == ZH { "ZhCnPinyin" } else { "EnUsQwerty" }
                    );

                    // Settle opening frames and arm both OSK hits and preview_tap.
                    for _ in 0..3 {
                        assert!(run_frame(&mut editor, scale, 0.3, vec![], false).0.is_none());
                    }
                    assert!(editor.draft.as_deref().unwrap().preview_tap.presented.is_some());
                    let e_rect = ctx.read_response(key_e).expect("key 'e' must be painted").rect;
                    let e_pos = e_rect.center();

                    // Real pointer long-press on 'e' opens extended_popup.
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(e_pos, true), false).0.is_none());
                    assert!(run_frame(&mut editor, scale, 0.5, vec![], false).0.is_none());
                    assert!(editor.draft.as_deref().unwrap().osk.has_extended_popup());
                    let (commit, open_out) =
                        run_frame(&mut editor, scale, 0.1, pointer_edge(e_pos, false), true);
                    assert!(commit.is_none());
                    assert!(editor.draft.as_deref().unwrap().osk.has_extended_popup());

                    // Extended popup rect and variant glyph must paint strictly above
                    // both web-input-preview and a competing Order::Foreground dialog.
                    let preview_clip = open_out.shapes.iter().rev()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(text) if text.galley.job.text == initial => Some(s.clip_rect),
                            _ => None,
                        })
                        .expect("web-input-preview text must paint on Foreground");
                    let preview_last = open_out.shapes.iter().enumerate()
                        .filter_map(|(i, s)| match &s.shape {
                            egui::Shape::Text(text) if text.galley.job.text == initial => Some(i),
                            egui::Shape::LineSegment { .. } if s.clip_rect == preview_clip => Some(i),
                            egui::Shape::Rect(r) if r.fill == theme.bg && r.rect == s.clip_rect
                                && r.rect.contains_rect(preview_clip) => Some(i),
                            _ => None,
                        })
                        .max()
                        .expect("web-input-preview must paint on Foreground");
                    let fg_cover_idx = open_out.shapes.iter().enumerate()
                        .filter_map(|(i, s)| match &s.shape {
                            egui::Shape::Rect(r) if r.rect == screen && r.fill == fg_cover_color => Some(i),
                            _ => None,
                        })
                        .max()
                        .expect("competing Foreground cover must paint");
                    let (popup_glyph_idx, glyph_center) = open_out.shapes.iter().enumerate()
                        .find_map(|(i, s)| match &s.shape {
                            egui::Shape::Text(text) if text.galley.job.text == "é" => {
                                Some((i, text.galley.rect.translate(text.pos.to_vec2()).center()))
                            }
                            _ => None,
                        })
                        .expect("extended popup variant glyph 'é' must paint");
                    let (popup_rect_idx, pill_rect) = open_out.shapes[..popup_glyph_idx].iter().enumerate().rev()
                        .find_map(|(i, s)| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.fill != egui::Color32::TRANSPARENT && r.rect.contains(glyph_center) =>
                            {
                                Some((i, r.rect))
                            }
                            _ => None,
                        })
                        .expect("extended popup variant pill rect must paint before its glyph");
                    assert!(
                        popup_rect_idx > preview_last && popup_glyph_idx > preview_last,
                        "popup rect ({popup_rect_idx}) and glyph ({popup_glyph_idx}) must layer above web-input-preview ({preview_last}) for {skin:?} scale={scale} lang={lang:?}"
                    );
                    assert!(
                        popup_rect_idx > fg_cover_idx && popup_glyph_idx > fg_cover_idx,
                        "popup rect ({popup_rect_idx}) and glyph ({popup_glyph_idx}) must layer above Foreground dialog ({fg_cover_idx}) for {skin:?} scale={scale} lang={lang:?}"
                    );

                    // Clicking the 'é' pill selects only the variant and does not move web_input caret.
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(pill_rect.center(), true), false).0.is_none());
                    assert!(editor.draft.as_deref().unwrap().preview_tap.down.is_none());
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(pill_rect.center(), false), false).0.is_none());
                    let expected_after = format!("{initial}é");
                    {
                        let draft = editor.draft.as_deref().unwrap();
                        assert!(!draft.osk.has_extended_popup());
                        assert_eq!(draft.value, expected_after);
                        assert_eq!(draft.osk.caret, initial_chars + 1);
                    }

                    // Once closed, the Tooltip popup layer emits no variant glyphs.
                    let (commit, closed_out) = run_frame(&mut editor, scale, 0.1, vec![], false);
                    assert!(commit.is_none());
                    assert!(
                        !closed_out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text) if text.galley.job.text == "é")),
                        "closed popup must not leave Tooltip shapes behind"
                    );

                    // Reopen extended_popup: tapping inside web-input-preview dismisses popup
                    // without moving the web_input caret (fenced by has_extended_popup).
                    assert!(editor.draft.as_deref_mut().unwrap().osk.open_extended_popup(key_e, e_rect, 'e'));
                    let (commit, reopen_out) = run_frame(&mut editor, scale, 0.1, vec![], false);
                    assert!(commit.is_none());
                    assert!(editor.draft.as_deref().unwrap().osk.has_extended_popup());
                    let open_preview_clip = reopen_out.shapes.iter().rev()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(text) if text.galley.job.text == expected_after => Some(s.clip_rect),
                            _ => None,
                        })
                        .expect("reopened web-input-preview text must paint");
                    let preview_pos = pos2(open_preview_clip.left() + 8.0, open_preview_clip.center().y);
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(preview_pos, true), false).0.is_none());
                    assert!(
                        editor.draft.as_deref().unwrap().preview_tap.down.is_none(),
                        "preview tap must stay fenced while extended popup is open"
                    );
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(preview_pos, false), false).0.is_none());
                    {
                        let draft = editor.draft.as_deref().unwrap();
                        assert!(!draft.osk.has_extended_popup());
                        assert_eq!(draft.value, expected_after);
                        assert_eq!(draft.osk.caret, initial_chars + 1);
                    }

                    // After dismissal, a fresh tap on web-input-preview moves caret normally again.
                    assert!(run_frame(&mut editor, scale, 0.1, vec![], false).0.is_none());
                    let fresh_hit = editor.draft.as_deref().unwrap().preview_tap.presented
                        .expect("preview tap must re-arm after popup closes").1;
                    let fresh_pos = pos2(fresh_hit.clip.left() + 8.0, fresh_hit.clip.center().y);
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(fresh_pos, true), false).0.is_none());
                    assert!(run_frame(&mut editor, scale, 0.1, pointer_edge(fresh_pos, false), false).0.is_none());
                    assert!(
                        editor.draft.as_deref().unwrap().osk.caret < initial_chars + 1,
                        "fresh preview tap after popup dismissal must move caret"
                    );
                }
            }
        }
    }

    #[test]
    fn w53_web_pinyin_physical_backspace_edits_preedit_and_fences_repeat_and_rejected_literal() {
        use super::super::osk_prefs::{OskInputLanguage, OskPreferences};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut now = 1.0_f64;

        let bs = |pressed: bool, repeat: bool| egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };

        let mut run = |editor: &mut WebInput, scale: f32, pressed: &[Press], events: Vec<egui::Event>| {
            now += 0.25;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut reply = None;
            let mut keys = Some(pressed.to_vec());
            let mut out = ctx.run_ui(raw, |ui| {
                if let Some(mut keys) = keys.take() {
                    reply = editor.web_frame(ui, screen, scale, &theme, now, &mut keys, true);
                }
            });
            textures.finish(&mut out);
            reply
        };

        let type_pinyin = |editor: &mut WebInput, scale: f32, letters: &str,
                           run: &mut dyn FnMut(&mut WebInput, f32, &[Press], Vec<egui::Event>) -> Option<Value>| {
            let mut preedit = String::new();
            for letter in letters.chars() {
                // The native Steam matrix places semicolon before apostrophe.
                // Using the compact matrix here would commit the prior syllable.
                let (row, col) = ["qwertyuiop", "asdfghjkl;'", "zxcvbnm"]
                    .iter()
                    .enumerate()
                    .find_map(|(r, keys)| keys.find(letter).map(|c| (r + 1, c + 1)))
                    .unwrap();
                choose_rendered_key(
                    editor,
                    Id::unique(("bp-osk-k", row, col)),
                    |e| &e.draft.as_ref().unwrap().osk,
                    |e, keys| assert_eq!(run(e, scale, keys, Vec::new()), None),
                );
                preedit.push(letter);
                let draft = editor.draft.as_ref().unwrap();
                assert_eq!(
                    draft.osk.demo_composition().map(|(spelling, _)| spelling),
                    Some(preedit.as_str()),
                    "the rendered cap must append {letter:?} without committing the prefix",
                );
            }
        };

        let prefs = OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        };
        let prefs_key = Id::unique("aurora_osk_prefs");
        ctx.data_mut(|d| d.insert_temp(prefs_key, prefs));

        let mut next_id = 100u64;
        for scale in [1.0_f32, 1.5_f32] {
            for lang in [ZH, EN] {
                let mut editor = WebInput::default();
                let initial = "前👩‍💻";
                let initial_u16 = initial.encode_utf16().count();
                let initial_chars = initial.chars().count();
                assert_eq!((initial_u16, initial_chars), (6, 4));

                // 1. Segmented preedit `fan'gan` -> physical Backspace -> `fan'ga`,
                //    then single-letter `n` held repeat must not cross into `👩‍💻`,
                //    and release + fresh press deletes `👩‍💻` as one grapheme cluster.
                next_id += 1;
                let msg = json!({
                    "type": "keyboard",
                    "id": next_id,
                    "secret": false,
                    "inputType": "search",
                    "value": initial,
                    "selectionStart": initial_u16,
                    "selectionEnd": initial_u16,
                    "maxLength": 8,
                });
                assert!(editor.message_with_ui_language(&msg, lang).is_none() && editor.is_open());
                assert_eq!(run(&mut editor, scale, &[], vec![]), None);
                if lang == EN {
                    assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "EnUsQwerty");
                    choose_rendered_key(
                        &mut editor,
                        Id::unique(("bp-osk-k", 4usize, 1usize)),
                        |e| &e.draft.as_ref().unwrap().osk,
                        |e, keys| assert_eq!(run(e, scale, keys, Vec::new()), None),
                    );
                }
                assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");

                type_pinyin(&mut editor, scale, "fan'gan", &mut run);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert_eq!(draft.osk.demo_composition(), Some(("fan'gan", 1)));
                    assert_eq!(draft.value, initial);
                }

                // Single physical Backspace trims only the trailing preedit letter.
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, false), bs(false, false)]), None);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert_eq!(draft.osk.demo_composition(), Some(("fan'ga", 1)));
                    assert_eq!(draft.value, initial);
                    assert_eq!(draft.osk.caret, initial_chars);
                }

                // Held repeat continues inside preedit, then stops at the preedit boundary.
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, false)]), None);
                assert_eq!(editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("fan'g", 1)));
                for expected in ["fan'", "fan", "fa", "f"] {
                    assert_eq!(run(&mut editor, scale, &[], vec![bs(true, true)]), None);
                    assert_eq!(editor.draft.as_ref().unwrap().osk.demo_composition(), Some((expected, 1)));
                }
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, true)]), None);
                assert_eq!(editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("", 0)));
                assert_eq!(editor.draft.as_ref().unwrap().value, initial);
                // Continuing to hold repeat after preedit empties must NOT delete `👩‍💻`.
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, true)]), None);
                assert_eq!(editor.draft.as_ref().unwrap().value, initial);
                assert_eq!(run(&mut editor, scale, &[], vec![bs(false, false)]), None);

                // Single-letter `n`: press erases `n`, held repeat cannot delete `👩‍💻`,
                // release + fresh press deletes `👩‍💻` leaving `前`.
                type_pinyin(&mut editor, scale, "n", &mut run);
                assert_eq!(editor.draft.as_ref().unwrap().osk.demo_composition(), Some(("n", 1)));
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, false)]), None);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert!(!draft.osk.composing());
                    assert_eq!(draft.value, initial);
                    assert_eq!(draft.osk.caret, initial_chars);
                }
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, true)]), None);
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, true)]), None);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert_eq!(draft.value, initial);
                    assert_eq!(draft.osk.caret, initial_chars);
                }
                assert_eq!(run(&mut editor, scale, &[], vec![bs(false, false)]), None);
                assert_eq!(run(&mut editor, scale, &[], vec![bs(true, false), bs(false, false)]), None);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert_eq!(draft.value, "前");
                    assert_eq!(draft.osk.caret, 1);
                }
                assert_eq!(
                    run(&mut editor, scale, &[Press::B], vec![]),
                    Some(json!({"id": next_id, "cancel": true}))
                );
                assert!(!editor.is_open());

                // 2. Over-limit physical Text and IME Commit must preserve original draft,
                //    active Pinyin preedit on candidate page 2, and `too_long`.
                next_id += 1;
                let msg2 = json!({
                    "type": "keyboard",
                    "id": next_id,
                    "secret": false,
                    "inputType": "text",
                    "value": initial,
                    "selectionStart": initial_u16,
                    "selectionEnd": initial_u16,
                    "maxLength": 8,
                });
                assert!(editor.message_with_ui_language(&msg2, lang).is_none() && editor.is_open());
                assert_eq!(run(&mut editor, scale, &[], vec![]), None);
                if lang == EN {
                    choose_rendered_key(
                        &mut editor,
                        Id::unique(("bp-osk-k", 4usize, 1usize)),
                        |e| &e.draft.as_ref().unwrap().osk,
                        |e, keys| assert_eq!(run(e, scale, keys, Vec::new()), None),
                    );
                }
                assert_eq!(editor.draft.as_ref().unwrap().osk.qa_language(), "ZhCnPinyin");

                type_pinyin(&mut editor, scale, "shi", &mut run);
                assert_eq!(run(&mut editor, scale, &[Press::Rb], vec![]), None);
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert_eq!(draft.osk.demo_composition(), Some(("shi", 2)));
                    assert_eq!(draft.value, initial);
                    assert!(!draft.too_long);
                }

                // Rejected physical Text preserves preedit + page 2 + draft + too_long.
                assert_eq!(
                    run(&mut editor, scale, &[], vec![egui::Event::Text("超限文本".into())]),
                    None
                );
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert!(draft.too_long);
                    assert_eq!(draft.value, initial);
                    assert_eq!(draft.osk.demo_composition(), Some(("shi", 2)));
                }

                // Rejected platform IME Commit also preserves preedit + page 2 + draft + too_long.
                assert_eq!(
                    run(&mut editor, scale, &[], vec![egui::Event::Ime(egui::ImeEvent::Commit("超限提交".into()))]),
                    None
                );
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert!(draft.too_long);
                    assert_eq!(draft.value, initial);
                    assert_eq!(draft.osk.demo_composition(), Some(("shi", 2)));
                }

                // Accepted fitting literal commits, clears too_long, and retires preedit.
                assert_eq!(
                    run(&mut editor, scale, &[], vec![egui::Event::Text("好".into())]),
                    None
                );
                {
                    let draft = editor.draft.as_ref().unwrap();
                    assert!(!draft.too_long);
                    assert_eq!(draft.value, "前👩‍💻好");
                    assert!(!draft.osk.composing());
                }
                assert_eq!(
                    run(&mut editor, scale, &[Press::B], vec![]),
                    Some(json!({"id": next_id, "cancel": true}))
                );
                assert!(!editor.is_open());
            }
        }
    }
}
