//! WebInput OSK input-ownership, physical key ordering, and Enter-leak guards
//! for Decky plugin views (W91-A4 / QA-AGY009).
//!
//! Root causes addressed:
//! 1. Opening-frame & post-close Enter/key leak: `BigPicture::frame()` previously
//!    only reserved `Key::Enter` and physical letters while `WebInput::is_open()`
//!    was already `true`. On the frame `Notice::Keyboard` sat queued in
//!    `Host::events` (before `Host::update()`) and on frames immediately after
//!    `WebInput` closed/revoked, trailing physical keys (`Key::M` -> `Press::Start`
//!    -> `open_menu`, `Key::E` -> `Press::Rb`, `Key::Enter` -> `Press::A`)
//!    escaped QAM and activated the underlying `Game` / `CommunityNews` screen.
//! 2. Physical Backspace + Text same-frame race & slide-in drop: `WebInput::frame()`
//!    previously applied `DraftTextInput` text first and routed `Key::Backspace`
//!    later through `OskInput::x -> draw_overlay()`, deleting newly typed text
//!    on same-frame `Backspace + Text` bursts and dropping `Backspace` during
//!    Steam OSK slide-in (`!armed`).
//! 3. Touch-cancel gesture wipe: `Host::point()` calling `cancel_touch()` on a
//!    transient `!rows.active` frame cleared a recent gamepad/keyboard `Press::A`
//!    gesture before WebKit's `Notice::Keyboard` arrived over IPC.
//! 4. HTML5 `inputType` validation: non-secret `url`, `email`, `number`, `tel`,
//!    and `textarea` types must be accepted without weakening password/secret
//!    isolation.

use std::time::{Duration, Instant};

/// Bounded user-interaction window permitting modal/input keyboard opens while
/// still rejecting unsolicited background keyboard popups.
pub(crate) const KEYBOARD_GESTURE_WINDOW: Duration = Duration::from_millis(2500);

/// Grace window after an explicit WebInput commit (`Enter` / `Done` / `RT`) during
/// which duplicate physical `Enter`, fallback `]`, or residual text keys cannot
/// leak to QAM, Left Menu, or underlying launcher screens.
pub(crate) const POST_COMMIT_SHIELD_WINDOW: Duration = Duration::from_millis(120);

/// Grace window after a WebInput cancellation or WebKit revocation (`cancel: true`)
/// during which an in-flight physical typing burst (e.g. URL characters `m`, `e`,
/// `a`, `s`, `d`, `Space`, `Enter`) cannot trigger `open_menu()`, switch tabs,
/// or activate the underlying launcher screen.
pub(crate) const POST_REVOKE_SHIELD_WINDOW: Duration = Duration::from_millis(350);

/// Why a Decky `WebInput` session closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseReason {
    /// Explicit user confirmation (`Enter` / `RT` / `Done`).
    Commit,
    /// Explicit user cancellation (`B` / `Escape` / `Hide`).
    Cancelled,
    /// Revoked by host focus loss, timeout, or WebKit `cancel: true`.
    Revoked,
}

/// Active input-ownership phase for Decky `WebInput`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum WebInputPhase {
    #[default]
    Idle,
    /// `Notice::Keyboard` is queued in `Host::events` and not yet drained into `WebInput`.
    OpeningPending,
    /// `WebInput::is_open()` is `true`.
    Active,
    /// `WebInput` just closed; absorb trailing physical keys/Enter.
    PostCloseShield {
        armed_frame: u64,
        until: Instant,
        reason: CloseReason,
    },
}

/// How `BigPicture::frame()` should translate raw physical keyboard events this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardRouteMode {
    /// Ordinary Big Picture / QAM keyboard mapping (`input::keyboard(ctx, typing)`).
    Normal,
    /// Exclusive WebInput draft mode: reserve raw text, `Enter`, `Backspace`,
    /// `Delete`, `Home`, `End`, `Ctrl+A`, and letter keys for `WebInput`.
    /// Never map `Key::Enter` -> `Press::A`, `Key::M`/`Key::F1` -> `Press::Start`,
    /// or `Key::Home` -> `Press::Guide`.
    WebDraftExclusive,
    /// Post-close drain: scrub trailing physical `Enter`, `Text`, `Backspace`,
    /// and letter-mapped shortcuts (`M`, `E`, `Q`, `W/A/S/D`, `X`, `Y`, `Space`, `[`, `]`)
    /// while preserving `F2` (`Press::QuickAccess`) and fresh gamepad input.
    PostCloseDrain,
}

/// Stateful per-QAM guard tracking WebInput opening, active, and post-close frames.
#[derive(Clone, Debug, Default)]
pub(crate) struct WebInputKeyShield {
    phase: WebInputPhase,
}

impl WebInputKeyShield {
    pub(crate) fn phase(&self) -> WebInputPhase {
        self.phase
    }

    /// Reconcile shield state at the start of a UI frame, BEFORE `BigPicture`
    /// translates physical keyboard events into `Press` actions.
    pub(crate) fn begin_frame(
        &mut self,
        frame_nr: u64,
        now: Instant,
        editing: bool,
        has_pending_keyboard_notice: bool,
    ) {
        if editing {
            self.phase = WebInputPhase::Active;
            return;
        }
        match self.phase {
            WebInputPhase::Active => {
                // Only an actually active draft can produce trailing edit
                // input. Preserve its real close fence even if another open
                // is queued but has not yet become Active.
                self.on_closed(frame_nr, now, CloseReason::Revoked);
            }
            WebInputPhase::PostCloseShield { armed_frame, until, .. }
                if frame_nr <= armed_frame.saturating_add(1) || now < until => {}
            _ => {
                // A proposed open rejected before activation never owned a
                // visible editor. No fake close burst may eat native input.
                self.phase = if has_pending_keyboard_notice {
                    WebInputPhase::OpeningPending
                } else {
                    WebInputPhase::Idle
                };
            }
        }
    }

    /// Explicitly record that `WebInput` closed on `frame_nr` at `now`.
    pub(crate) fn on_closed(&mut self, frame_nr: u64, now: Instant, reason: CloseReason) {
        let grace = match reason {
            CloseReason::Commit => POST_COMMIT_SHIELD_WINDOW,
            CloseReason::Cancelled | CloseReason::Revoked => POST_REVOKE_SHIELD_WINDOW,
        };
        self.phase = WebInputPhase::PostCloseShield {
            armed_frame: frame_nr,
            until: now + grace,
            reason,
        };
    }

    /// Clear all shield state when QAM closes or the Decky host tears down.
    pub(crate) fn reset(&mut self) {
        self.phase = WebInputPhase::Idle;
    }

    /// Determine physical keyboard routing for the current frame.
    ///
    /// Notice: even when `authorized_owner` is temporarily `false` (for example,
    /// during a brief Steam CM reconnect while `WebInput` is still open), we still
    /// reserve/drain keys rather than letting `Enter` or `M` leak into the
    /// underlying launcher screen! `WebInput::frame()` separately gates whether
    /// physical text actually mutates the draft.
    pub(crate) fn route_mode(&self, frame_nr: u64, now: Instant) -> KeyboardRouteMode {
        match self.phase {
            WebInputPhase::Active | WebInputPhase::OpeningPending => {
                KeyboardRouteMode::WebDraftExclusive
            }
            WebInputPhase::PostCloseShield { armed_frame, until, .. } => {
                if frame_nr <= armed_frame.saturating_add(1) || now < until {
                    KeyboardRouteMode::PostCloseDrain
                } else {
                    KeyboardRouteMode::Normal
                }
            }
            WebInputPhase::Idle => KeyboardRouteMode::Normal,
        }
    }

    /// True while `Press::Start` / `Press::Guide` MUST NOT hijack QAM via
    /// `BigPicture::open_menu(now)` (which destroys `self.quick_access`!).
    pub(crate) fn blocks_menu_hijack(&self, frame_nr: u64, now: Instant) -> bool {
        self.route_mode(frame_nr, now) != KeyboardRouteMode::Normal
    }

    /// Whether a press event (tagged with `from_keyboard`) should be absorbed by
    /// the post-close shield instead of reaching QAM / Left Menu / underlying page.
    pub(crate) fn absorb_post_close_press(
        &self,
        frame_nr: u64,
        now: Instant,
        kind: ShieldPressKind,
        from_keyboard: bool,
    ) -> bool {
        let WebInputPhase::PostCloseShield { armed_frame, until, reason } = self.phase else {
            return false;
        };
        if kind == ShieldPressKind::QuickAccess {
            // Never trap the user's explicit QAM toggle (`F2` / Guide+A).
            return false;
        }
        let same_or_next_frame = frame_nr <= armed_frame.saturating_add(1);
        let in_grace = now < until;
        if !same_or_next_frame && !in_grace {
            return false;
        }
        if !from_keyboard {
            // Press was flattened by drain_presses (pad and footer hints
            // both have from_keyboard=false). It carries neither a repeat
            // flag nor a physical release. Never send a potentially old
            // B/confirm/direction/trigger to the native owner on the closing
            // frame. Cancel/revoke also reserve the first receiving frame
            // to restore focus, but do not extend the pad drain to the
            // physical typing grace interval. An explicit commit still lets
            // a real next-frame pad step proceed.
            let closing_owner = frame_nr == armed_frame
                || (reason != CloseReason::Commit && same_or_next_frame);
            return closing_owner && matches!(
                kind,
                ShieldPressKind::Confirm | ShieldPressKind::Back
                    | ShieldPressKind::MenuHijack | ShieldPressKind::RightTriggerFallback
                    | ShieldPressKind::LetterNavOrShortcut
            );
        }
        // Physical keyboard events during the grace window:
        match reason {
            CloseReason::Commit => matches!(
                kind,
                ShieldPressKind::Confirm
                    | ShieldPressKind::MenuHijack
                    | ShieldPressKind::RightTriggerFallback
                    | ShieldPressKind::LetterNavOrShortcut
            ),
            CloseReason::Cancelled | CloseReason::Revoked => matches!(
                kind,
                ShieldPressKind::Confirm
                    | ShieldPressKind::MenuHijack
                    | ShieldPressKind::RightTriggerFallback
                    | ShieldPressKind::LetterNavOrShortcut
                    | ShieldPressKind::Back
            ),
        }
    }
}

/// Abstract classification of a `bigpicture::Press` for `WebInputKeyShield`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShieldPressKind {
    /// `Press::A` (including `Key::Enter` / `Key::Space`).
    Confirm,
    /// `Press::B` (`Key::Escape`).
    Back,
    /// `Press::Start` (`Key::M` / `Key::F1`) or `Press::Guide` (`Key::Home`).
    MenuHijack,
    /// `Press::QuickAccess` (`Key::F2` / Guide+A).
    QuickAccess,
    /// `Press::Rt` (`Key::CloseBracket` `]`).
    RightTriggerFallback,
    /// Letter-mapped navigation/shortcuts (`W/A/S/D`, `Q/E`, `X/Y`, `[`).
    LetterNavOrShortcut,
    /// Arrow / shoulder / scroll navigation not mapped from printable letters.
    Other,
}

/// Platform-independent key token for chronological physical editing inside `WebInput`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RawWebKey {
    Text(String),
    ImeCommit(String),
    ImePreedit(String),
    ImeOther,
    Backspace,
    Delete,
    Home,
    End,
    SelectAll,
    Enter { repeat: bool, unmodified: bool },
    Escape,
    Clipboard,
}

/// Direct single-line edit applied to `WebInput`'s `Draft` in exact arrival order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DirectEdit {
    InsertText(String),
    Backspace,
    ForwardDelete,
    Home,
    End,
    SelectAll,
}

/// Output of processing one frame's physical keyboard events for an active `WebInput`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PhysicalEditPlan {
    /// Ordered draft mutations to apply directly to `Draft` (preserving exact
    /// chronological order across interleaved `Backspace` and `Text` events, and
    /// independent of Steam OSK slide-in `armed` state).
    pub(crate) edits: Vec<DirectEdit>,
    /// True if physical Escape requested immediate cancellation.
    pub(crate) cancel: bool,
    /// True if an isolated, unmodified, non-repeat physical Enter should submit
    /// (never true on `fresh`, `cancel`, `inhibit_submit`, or active IME preedit).
    pub(crate) submit: bool,
    /// True if any text/IME/edit/clipboard event arrived that inhibits same-frame
    /// confirmation (including controller `RT` or touching `Done`).
    pub(crate) inhibit_submit: bool,
    /// True if platform IME preedit remains open at the end of this frame.
    pub(crate) preedit_active: bool,
    /// True if at least one raw event was consumed (should scrub `Key::Enter` &
    /// raw text from `egui::Context` so zero events leak).
    pub(crate) consumed_any: bool,
}

/// Filter committed physical text using the same single-line safety rule as
/// `DraftTextInput` (rejecting ASCII control chars and Unicode line separators).
pub(crate) fn sanitize_single_line_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{2028}' | '\u{2029}'))
        .collect()
}

/// Plan one frame of physical keyboard handling for `WebInput` in exact arrival order.
///
/// Key invariants:
/// - `fresh == true` or `!accept_physical`: consumes all events (never leaks `Enter`
///   or text!) while emitting zero edits and `submit == false`.
/// - `secret == true`: `accept_physical` must be `false` for text/edits, EXCEPT an
///   isolated unmodified physical `Enter` (when `!fresh && physical_allowed && !prior_preedit`)
///   may still confirm a secret draft typed via gamepad OSK caps, matching `QA-AGY009`
///   and `osk::draw_overlay`!
/// - `Backspace` followed by `Text("a")` in the SAME frame deletes the old character
///   FIRST, then inserts `"a"` (fixing the reverse-order race where `DraftTextInput`
///   inserted `"a"` before `OskInput::x` deleted it).
/// - Any text/edit/preedit/clipboard event in the same frame inhibits `submit` so
///   a fast typing burst + `Enter` never submits prematurely.
pub(crate) fn plan_physical_web_frame(
    events: &[RawWebKey],
    fresh: bool,
    physical_allowed: bool,
    secret: bool,
    prior_preedit: bool,
) -> PhysicalEditPlan {
    let mut plan = PhysicalEditPlan {
        inhibit_submit: prior_preedit,
        preedit_active: prior_preedit,
        ..Default::default()
    };

    if events.is_empty() {
        return plan;
    }
    plan.consumed_any = true;

    let accept_edits = physical_allowed && !fresh && !secret;
    let accept_enter = physical_allowed && !fresh;
    if !accept_edits {
        plan.preedit_active = false;
    }

    let mut saw_valid_enter = false;
    for event in events {
        match event {
            RawWebKey::Escape => {
                plan.cancel = true;
                plan.edits.clear();
                plan.submit = false;
                plan.inhibit_submit = true;
                plan.preedit_active = false;
                return plan;
            }
            RawWebKey::Text(s) => {
                plan.inhibit_submit = true;
                if accept_edits {
                    let clean = sanitize_single_line_text(s);
                    if !clean.is_empty() {
                        plan.edits.push(DirectEdit::InsertText(clean));
                    }
                }
            }
            RawWebKey::ImeCommit(s) => {
                plan.inhibit_submit = true;
                plan.preedit_active = false;
                if accept_edits {
                    let clean = sanitize_single_line_text(s);
                    if !clean.is_empty() {
                        plan.edits.push(DirectEdit::InsertText(clean));
                    }
                }
            }
            RawWebKey::ImePreedit(pre) => {
                plan.inhibit_submit = true;
                plan.preedit_active = accept_edits && !pre.is_empty();
            }
            RawWebKey::ImeOther | RawWebKey::Clipboard => {
                plan.inhibit_submit = true;
            }
            RawWebKey::Backspace => {
                plan.inhibit_submit = true;
                if accept_edits {
                    plan.edits.push(DirectEdit::Backspace);
                }
            }
            RawWebKey::Delete => {
                plan.inhibit_submit = true;
                if accept_edits {
                    plan.edits.push(DirectEdit::ForwardDelete);
                }
            }
            RawWebKey::Home => {
                plan.inhibit_submit = true;
                if accept_edits {
                    plan.edits.push(DirectEdit::Home);
                }
            }
            RawWebKey::End => {
                plan.inhibit_submit = true;
                if accept_edits {
                    plan.edits.push(DirectEdit::End);
                }
            }
            RawWebKey::SelectAll => {
                plan.inhibit_submit = true;
                if accept_edits {
                    plan.edits.push(DirectEdit::SelectAll);
                }
            }
            RawWebKey::Enter { repeat, unmodified } => {
                if accept_enter && !*repeat && *unmodified {
                    saw_valid_enter = true;
                }
            }
        }
    }

    plan.submit = saw_valid_enter && !plan.inhibit_submit && !plan.preedit_active;
    plan
}

/// Validate the `inputType` field of a WebKit `type: "keyboard"` request.
///
/// - Secret fields MUST declare `"password"`.
/// - Non-secret fields admit omitted `inputType` or any standard HTML5 single-line
///   editable type (`text`, `search`, `url`, `email`, `number`, `tel`, `textarea`),
///   and ALWAYS reject `"password"` or unknown types.
pub(crate) fn admit_input_type(secret: bool, input_type: Option<&str>) -> bool {
    if secret {
        input_type == Some("password")
    } else {
        match input_type {
            None => true,
            Some(kind) => matches!(
                kind,
                "text" | "search" | "url" | "email" | "number" | "tel" | "textarea"
            ),
        }
    }
}

/// Origin of the user interaction that armed a Decky keyboard gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GestureOrigin {
    /// Gamepad button / directional navigation (`Press::A`, etc.).
    PadOrKey,
    /// Touch tap on the embedded WebKit surface.
    Touch,
}

/// Bounded one-shot user-gesture guard separating touch cancellations from
/// gamepad/keyboard activations.
///
/// Fixes the race where `Host::point()` called `cancel_touch()` on a transient
/// `!rows.active` frame and wiped a legitimate gamepad `Press::A` gesture before
/// WebKit's `Notice::Keyboard` arrived over IPC.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GestureWindow {
    armed: Option<(Instant, GestureOrigin)>,
}

impl GestureWindow {
    pub(crate) fn arm(&mut self, origin: GestureOrigin, now: Instant) {
        self.armed = Some((now, origin));
    }

    /// Clear ALL gestures (e.g. on view pause, teardown, or consent review takeover).
    pub(crate) fn clear_all(&mut self) {
        self.armed = None;
    }

    /// Called by `Host::cancel_touch()`. Only clears a `Touch`-origin gesture (or
    /// when a touch contact was actually active), preserving an in-flight
    /// `PadOrKey` gesture while WebKit replies with `Notice::Keyboard`.
    pub(crate) fn on_cancel_touch(&mut self, had_touch_contact: bool) {
        if had_touch_contact
            || matches!(self.armed, Some((_, GestureOrigin::Touch)))
        {
            self.armed = None;
        }
    }

    /// Atomically consume a valid gesture within `KEYBOARD_GESTURE_WINDOW`.
    pub(crate) fn take_valid(&mut self, now: Instant) -> bool {
        self.armed
            .take()
            .is_some_and(|(at, _)| now.saturating_duration_since(at) <= KEYBOARD_GESTURE_WINDOW)
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }
}

/// How `Host::input(press)` should handle an incoming press when `Host::events`
/// may be non-empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostEventQueueAction {
    /// Normal dispatch (queue is empty, or editing owns the press).
    Continue,
    /// Queue press directly into `Host::keys` for `WebInput`.
    QueueForWebInput,
    /// Defer/swallow press so a pending consent review or keyboard open settles first.
    DeferForNotice,
}

/// Decide press routing when `Host::events` is non-empty.
///
/// Previously `if !self.events.is_empty() { return true; }` dropped gamepad OSK
/// presses even while `WebInput` was already open if any unrelated notice arrived.
pub(crate) fn route_press_with_pending_events(
    events_non_empty: bool,
    editing: bool,
    has_pending_review: bool,
) -> HostEventQueueAction {
    if has_pending_review {
        return HostEventQueueAction::DeferForNotice;
    }
    if editing {
        return HostEventQueueAction::QueueForWebInput;
    }
    if events_non_empty {
        return HostEventQueueAction::DeferForNotice;
    }
    HostEventQueueAction::Continue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_pending_and_active_reserve_keyboard_and_block_menu_hijack() {
        let mut shield = WebInputKeyShield::default();
        let t0 = Instant::now();
        assert_eq!(shield.route_mode(1, t0), KeyboardRouteMode::Normal);
        assert!(!shield.blocks_menu_hijack(1, t0));

        // Frame 2: Notice::Keyboard is queued in Host::events before Host::update().
        shield.begin_frame(2, t0, false, true);
        assert_eq!(shield.phase(), WebInputPhase::OpeningPending);
        assert_eq!(shield.route_mode(2, t0), KeyboardRouteMode::WebDraftExclusive);
        assert!(shield.blocks_menu_hijack(2, t0));

        // Frame 3: WebInput::is_open() is now true.
        shield.begin_frame(3, t0 + Duration::from_millis(16), true, false);
        assert_eq!(shield.phase(), WebInputPhase::Active);
        assert_eq!(
            shield.route_mode(3, t0 + Duration::from_millis(16)),
            KeyboardRouteMode::WebDraftExclusive
        );
        assert!(shield.blocks_menu_hijack(3, t0 + Duration::from_millis(16)));
    }

    #[test]
    fn w53_rejected_open_returns_idle_but_active_close_keeps_its_shield() {
        let mut shield = WebInputKeyShield::default();
        let t = Instant::now();
        shield.begin_frame(1, t, false, true);
        assert_eq!(shield.phase(), WebInputPhase::OpeningPending);
        let first = t + Duration::from_millis(16);
        shield.begin_frame(2, first, false, false);
        assert_eq!(shield.phase(), WebInputPhase::Idle);
        assert_eq!(shield.route_mode(2, first), KeyboardRouteMode::Normal);
        assert!(!shield.blocks_menu_hijack(2, first));
        for kind in [ShieldPressKind::Confirm, ShieldPressKind::Back,
            ShieldPressKind::MenuHijack, ShieldPressKind::LetterNavOrShortcut,
            ShieldPressKind::RightTriggerFallback] {
            for keyboard in [false, true] {
                assert!(!shield.absorb_post_close_press(2, first, kind, keyboard));
            }
        }

        shield.begin_frame(3, first, false, true);
        shield.begin_frame(4, first, true, false);
        assert_eq!(shield.phase(), WebInputPhase::Active);
        // A separately proposed open must not erase an actually active
        // editor's close burst; it can take ownership once truly Active.
        shield.begin_frame(5, first, false, true);
        assert!(matches!(shield.phase(), WebInputPhase::PostCloseShield {
            armed_frame: 5, reason: CloseReason::Revoked, ..
        }));
        let next = first + Duration::from_millis(16);
        shield.begin_frame(6, next, false, false);
        assert_eq!(shield.route_mode(6, next), KeyboardRouteMode::PostCloseDrain);
        assert!(shield.absorb_post_close_press(6, next, ShieldPressKind::Confirm, false));
        assert!(shield.absorb_post_close_press(6, next, ShieldPressKind::Back, true));
        assert!(!shield.absorb_post_close_press(6, next, ShieldPressKind::QuickAccess, true));
        let before = first + POST_REVOKE_SHIELD_WINDOW - Duration::from_millis(1);
        shield.begin_frame(7, before, false, false);
        assert_eq!(shield.route_mode(7, before), KeyboardRouteMode::PostCloseDrain);
        let expired = first + POST_REVOKE_SHIELD_WINDOW;
        shield.begin_frame(8, expired, false, false);
        assert_eq!(shield.phase(), WebInputPhase::Idle);
        assert_eq!(shield.route_mode(8, expired), KeyboardRouteMode::Normal);
    }

    #[test]
    fn post_commit_shield_blocks_trailing_enter_and_menu_hijack_but_allows_next_gamepad_step() {
        let mut shield = WebInputKeyShield::default();
        let t0 = Instant::now();
        shield.begin_frame(10, t0, true, false);
        shield.on_closed(10, t0, CloseReason::Commit);

        // Same frame (10): physical Enter/M AND gamepad Confirm are absorbed.
        assert_eq!(shield.route_mode(10, t0), KeyboardRouteMode::PostCloseDrain);
        assert!(shield.blocks_menu_hijack(10, t0));
        assert!(shield.absorb_post_close_press(10, t0, ShieldPressKind::Confirm, true));
        assert!(shield.absorb_post_close_press(10, t0, ShieldPressKind::MenuHijack, true));
        assert!(shield.absorb_post_close_press(10, t0, ShieldPressKind::RightTriggerFallback, true));
        assert!(shield.absorb_post_close_press(10, t0, ShieldPressKind::Confirm, false));
        // F2 QuickAccess toggle is never trapped.
        assert!(!shield.absorb_post_close_press(10, t0, ShieldPressKind::QuickAccess, true));

        // Next frame (11, +16ms): trailing physical Enter/M/letters still absorbed,
        // while fresh gamepad DPAD/Confirm (e.g. clicking Clash Download button) passes!
        let t1 = t0 + Duration::from_millis(16);
        shield.begin_frame(11, t1, false, false);
        assert_eq!(shield.route_mode(11, t1), KeyboardRouteMode::PostCloseDrain);
        assert!(shield.absorb_post_close_press(11, t1, ShieldPressKind::Confirm, true));
        assert!(shield.absorb_post_close_press(11, t1, ShieldPressKind::MenuHijack, true));
        assert!(!shield.absorb_post_close_press(11, t1, ShieldPressKind::Confirm, false));
        assert!(!shield.absorb_post_close_press(11, t1, ShieldPressKind::Other, false));

        // After commit grace window (130ms, frame 15): back to Normal.
        let t2 = t0 + Duration::from_millis(130);
        shield.begin_frame(15, t2, false, false);
        assert_eq!(shield.phase(), WebInputPhase::Idle);
        assert_eq!(shield.route_mode(15, t2), KeyboardRouteMode::Normal);
        assert!(!shield.blocks_menu_hijack(15, t2));
    }

    #[test]
    fn w40_cancel_revoke_cut_old_pad_suffix_before_first_native_focus() {
        let t0 = Instant::now();
        let risky = [ShieldPressKind::Back, ShieldPressKind::Confirm,
            ShieldPressKind::LetterNavOrShortcut, ShieldPressKind::RightTriggerFallback,
            ShieldPressKind::MenuHijack];
        for reason in [CloseReason::Cancelled, CloseReason::Revoked, CloseReason::Commit] {
            let mut shield = WebInputKeyShield::default();
            shield.begin_frame(9, t0, true, false);
            shield.on_closed(10, t0, reason);
            for (frame, time, blocked) in [
                (10, t0, true),
                (11, t0 + Duration::from_millis(16), reason != CloseReason::Commit),
                (12, t0 + Duration::from_millis(32), false),
            ] {
                shield.begin_frame(frame, time, false, false);
                for kind in risky {
                    assert_eq!(shield.absorb_post_close_press(frame, time, kind, false), blocked);
                }
                // Do not trap a subsequent real pad step for the entire
                // physical-text grace window, or swallow unknown system actions.
                assert!(!shield.absorb_post_close_press(frame, time, ShieldPressKind::QuickAccess, false));
                assert!(!shield.absorb_post_close_press(frame, time, ShieldPressKind::Other, false));
            }
        }
    }

    #[test]
    fn unexpected_mid_typing_revoke_absorbs_yaml_burst_m_e_enter_preventing_game_community_news_leak() {
        // Reproduces QA-AGY009 failure chain: WebInput revokes mid-URL typing while
        // VirtualKeyboard sends trailing ".yaml" ('a', 'm' -> Start, 'e' -> RB) + Enter.
        let mut shield = WebInputKeyShield::default();
        let t0 = Instant::now();
        shield.begin_frame(20, t0, true, false);

        // Next frame: WebInput became false unexpectedly (e.g. remote revoke).
        let t1 = t0 + Duration::from_millis(16);
        shield.begin_frame(21, t1, false, false);
        assert!(matches!(
            shield.phase(),
            WebInputPhase::PostCloseShield { reason: CloseReason::Revoked, .. }
        ));
        assert!(shield.blocks_menu_hijack(21, t1));

        // Within 350ms revoke grace window, every dangerous trailing physical key
        // from ".yaml" + Enter is absorbed.
        let t_burst = t1 + Duration::from_millis(200);
        shield.begin_frame(30, t_burst, false, false);
        assert!(shield.absorb_post_close_press(30, t_burst, ShieldPressKind::LetterNavOrShortcut, true));
        assert!(shield.absorb_post_close_press(30, t_burst, ShieldPressKind::MenuHijack, true));
        assert!(shield.absorb_post_close_press(30, t_burst, ShieldPressKind::Confirm, true));
        assert!(shield.absorb_post_close_press(30, t_burst, ShieldPressKind::RightTriggerFallback, true));

        // After 360ms revoke window expires, normal input resumes cleanly.
        let t_done = t1 + Duration::from_millis(360);
        shield.begin_frame(45, t_done, false, false);
        assert_eq!(shield.phase(), WebInputPhase::Idle);
        assert!(!shield.blocks_menu_hijack(45, t_done));

        // Explicit user Cancel (B/Escape) also shields Back/Enter/MenuHijack until reset() or expiry.
        shield.begin_frame(50, t_done, true, false);
        shield.on_closed(50, t_done, CloseReason::Cancelled);
        assert!(shield.absorb_post_close_press(51, t_done + Duration::from_millis(16), ShieldPressKind::Back, true));
        assert!(shield.absorb_post_close_press(51, t_done + Duration::from_millis(16), ShieldPressKind::Confirm, true));
        shield.reset();
        assert_eq!(shield.phase(), WebInputPhase::Idle);
        assert!(!shield.absorb_post_close_press(51, t_done + Duration::from_millis(16), ShieldPressKind::Back, true));
    }

    #[test]
    fn chronological_backspace_then_text_preserves_exact_order_and_blocks_same_frame_enter() {
        let events = vec![
            RawWebKey::Backspace,
            RawWebKey::Text("http://127.0.0.1:40597/agy-test-sub-1.yaml".into()),
            RawWebKey::Enter { repeat: false, unmodified: true },
        ];
        let plan = plan_physical_web_frame(&events, false, true, false, false);
        assert_eq!(
            plan.edits,
            vec![
                DirectEdit::Backspace,
                DirectEdit::InsertText("http://127.0.0.1:40597/agy-test-sub-1.yaml".into()),
            ]
        );
        assert!(!plan.submit, "same-frame text + Enter must not prematurely submit");
        assert!(plan.inhibit_submit);
        assert!(plan.consumed_any);

        // Next frame: isolated Enter submits cleanly.
        let submit_plan = plan_physical_web_frame(
            &[RawWebKey::Enter { repeat: false, unmodified: true }],
            false,
            true,
            false,
            false,
        );
        assert!(submit_plan.submit);
        assert!(submit_plan.edits.is_empty());
        assert!(submit_plan.consumed_any);
    }

    #[test]
    fn secret_field_blocks_physical_text_but_allows_isolated_enter_and_escape_cancel() {
        let typing = plan_physical_web_frame(
            &[
                RawWebKey::Text("secret".into()),
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            false,
            true,
            true,
            false,
        );
        assert!(typing.edits.is_empty());
        assert!(!typing.submit);
        assert!(typing.inhibit_submit);
        assert!(typing.consumed_any);

        // Isolated Enter after gamepad OSK typing confirms secret field.
        let confirm = plan_physical_web_frame(
            &[RawWebKey::Enter { repeat: false, unmodified: true }],
            false,
            true,
            true,
            false,
        );
        assert!(confirm.submit);
        assert!(confirm.edits.is_empty());

        // Repeat or modified Enter never submits.
        assert!(!plan_physical_web_frame(
            &[RawWebKey::Enter { repeat: true, unmodified: true }],
            false,
            true,
            true,
            false,
        ).submit);
        assert!(!plan_physical_web_frame(
            &[RawWebKey::Enter { repeat: false, unmodified: false }],
            false,
            true,
            true,
            false,
        ).submit);

        // Escape wins over everything and cancels.
        let esc = plan_physical_web_frame(
            &[
                RawWebKey::Text("abc".into()),
                RawWebKey::Escape,
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            false,
            true,
            false,
            false,
        );
        assert!(esc.cancel);
        assert!(esc.edits.is_empty());
        assert!(!esc.submit);
    }

    #[test]
    fn fresh_frame_and_preedit_suppress_text_and_enter_without_leaking() {
        let fresh_plan = plan_physical_web_frame(
            &[
                RawWebKey::Text("stale".into()),
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            true,
            true,
            false,
            false,
        );
        assert!(fresh_plan.edits.is_empty());
        assert!(!fresh_plan.submit);
        assert!(fresh_plan.consumed_any);

        // IME preedit blocks Enter across frames until Commit.
        let pre = plan_physical_web_frame(
            &[RawWebKey::ImePreedit("ni".into())],
            false,
            true,
            false,
            false,
        );
        assert!(pre.preedit_active);
        assert!(!pre.submit);

        let enter_during_pre = plan_physical_web_frame(
            &[RawWebKey::Enter { repeat: false, unmodified: true }],
            false,
            true,
            false,
            pre.preedit_active,
        );
        assert!(!enter_during_pre.submit);
        assert!(enter_during_pre.preedit_active);

        let commit = plan_physical_web_frame(
            &[
                RawWebKey::ImeCommit("你\n好\u{2028}!".into()),
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            false,
            true,
            false,
            enter_during_pre.preedit_active,
        );
        assert_eq!(commit.edits, vec![DirectEdit::InsertText("你好!".into())]);
        assert!(!commit.preedit_active);
        assert!(!commit.submit);

        // Other IME control events (e.g. Enabled/Disabled/DeleteSurrounding) inhibit same-frame Enter.
        let ime_other = plan_physical_web_frame(
            &[
                RawWebKey::ImeOther,
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            false,
            true,
            false,
            false,
        );
        assert!(!ime_other.submit);
        assert!(ime_other.inhibit_submit);
    }

    #[test]
    fn home_end_delete_select_all_and_clipboard_handling() {
        let plan = plan_physical_web_frame(
            &[
                RawWebKey::Home,
                RawWebKey::Delete,
                RawWebKey::End,
                RawWebKey::SelectAll,
                RawWebKey::Clipboard,
                RawWebKey::Enter { repeat: false, unmodified: true },
            ],
            false,
            true,
            false,
            false,
        );
        assert_eq!(
            plan.edits,
            vec![
                DirectEdit::Home,
                DirectEdit::ForwardDelete,
                DirectEdit::End,
                DirectEdit::SelectAll,
            ]
        );
        assert!(!plan.submit);
        assert!(plan.inhibit_submit);
    }

    #[test]
    fn input_type_policy_admits_html5_url_and_preserves_password_isolation() {
        for kind in ["text", "search", "url", "email", "number", "tel", "textarea"] {
            assert!(admit_input_type(false, Some(kind)), "should admit {kind}");
            assert!(!admit_input_type(true, Some(kind)), "secret must reject {kind}");
        }
        assert!(admit_input_type(false, None));
        assert!(!admit_input_type(false, Some("password")));
        assert!(!admit_input_type(false, Some("hidden")));
        assert!(admit_input_type(true, Some("password")));
        assert!(!admit_input_type(true, None));
    }

    #[test]
    fn gesture_window_preserves_pad_gesture_across_non_touch_cancel_but_clears_touch_and_expiry() {
        let mut g = GestureWindow::default();
        let t0 = Instant::now();
        assert!(!g.take_valid(t0));

        // Gamepad A arms gesture; transient !rows.active cancel_touch (with no touch contact)
        // MUST NOT wipe it before WebKit sends Notice::Keyboard.
        g.arm(GestureOrigin::PadOrKey, t0);
        g.on_cancel_touch(false);
        assert!(g.is_armed());
        assert!(g.take_valid(t0 + Duration::from_millis(400)));
        assert!(!g.take_valid(t0 + Duration::from_millis(450)), "one-shot consume");

        // Active touch contact cancel DOES wipe gesture (swipe protection preserved).
        g.arm(GestureOrigin::PadOrKey, t0);
        g.on_cancel_touch(true);
        assert!(!g.is_armed());

        // Touch-origin gesture is cleared by cancel_touch even without active contact.
        g.arm(GestureOrigin::Touch, t0);
        g.on_cancel_touch(false);
        assert!(!g.is_armed());

        // Expired gesture (> 2500ms) is rejected.
        g.arm(GestureOrigin::PadOrKey, t0);
        assert!(!g.take_valid(t0 + Duration::from_millis(2600)));

        // Explicit clear_all() (pause, teardown, review takeover) wipes even a fresh PadOrKey gesture.
        g.arm(GestureOrigin::PadOrKey, t0);
        g.clear_all();
        assert!(!g.is_armed());
        assert!(!g.take_valid(t0 + Duration::from_millis(10)));
    }

    #[test]
    fn pending_events_never_drop_active_web_input_presses_unless_review_pending() {
        assert_eq!(
            route_press_with_pending_events(true, true, false),
            HostEventQueueAction::QueueForWebInput
        );
        assert_eq!(
            route_press_with_pending_events(true, true, true),
            HostEventQueueAction::DeferForNotice
        );
        assert_eq!(
            route_press_with_pending_events(true, false, false),
            HostEventQueueAction::DeferForNotice
        );
        assert_eq!(
            route_press_with_pending_events(false, false, false),
            HostEventQueueAction::Continue
        );
    }

    #[test]
    fn cancelled_web_editor_keeps_ownership_through_repaint_and_resumes_at_native_boundary() {
        let mut shield = WebInputKeyShield::default();
        let now = Instant::now();
        shield.begin_frame(12, now, true, false);
        shield.on_closed(12, now, CloseReason::Cancelled);

        // A slow re-paint can exceed the wall-clock shield while still being
        // the same closing frame or the first native focus-restoring frame.
        let slow = now + POST_REVOKE_SHIELD_WINDOW + Duration::from_millis(1);
        for frame in [12, 12, 13, 13] {
            shield.begin_frame(frame, slow, false, false);
            assert_eq!(shield.route_mode(frame, slow), KeyboardRouteMode::PostCloseDrain);
            for from_keyboard in [false, true] {
                assert!(shield.absorb_post_close_press(frame, slow, ShieldPressKind::Back, from_keyboard));
                assert!(shield.absorb_post_close_press(frame, slow, ShieldPressKind::LetterNavOrShortcut, from_keyboard));
                assert!(!shield.absorb_post_close_press(frame, slow, ShieldPressKind::QuickAccess, from_keyboard));
            }
        }
        shield.begin_frame(14, slow, false, false);
        assert_eq!(shield.route_mode(14, slow), KeyboardRouteMode::Normal);
        assert!(!shield.absorb_post_close_press(14, slow, ShieldPressKind::Back, false));
        assert!(!shield.blocks_menu_hijack(14, slow));
    }

    #[test]
    fn accepted_successor_takes_focus_then_commit_and_native_navigation_are_distinct() {
        let mut shield = WebInputKeyShield::default();
        let now = Instant::now();
        shield.begin_frame(20, now, true, false);
        shield.on_closed(20, now, CloseReason::Revoked);
        let t1 = now + Duration::from_millis(16);
        shield.begin_frame(21, t1, false, true);
        assert_eq!(shield.route_mode(21, t1), KeyboardRouteMode::PostCloseDrain);
        assert_eq!(route_press_with_pending_events(true, false, false), HostEventQueueAction::DeferForNotice);

        let t2 = now + Duration::from_millis(32);
        shield.begin_frame(22, t2, true, false);
        assert_eq!(shield.route_mode(22, t2), KeyboardRouteMode::WebDraftExclusive);
        assert_eq!(route_press_with_pending_events(true, true, false), HostEventQueueAction::QueueForWebInput);
        assert_eq!(route_press_with_pending_events(true, true, true), HostEventQueueAction::DeferForNotice);
        assert!(!shield.absorb_post_close_press(22, t2, ShieldPressKind::Confirm, false));

        shield.on_closed(23, t2, CloseReason::Commit);
        let next = t2 + Duration::from_millis(16);
        shield.begin_frame(24, next, false, false);
        assert_eq!(shield.route_mode(24, next), KeyboardRouteMode::PostCloseDrain);
        assert!(shield.absorb_post_close_press(24, next, ShieldPressKind::Confirm, true));
        assert!(!shield.absorb_post_close_press(24, next, ShieldPressKind::LetterNavOrShortcut, false));
        let expiry = t2 + POST_COMMIT_SHIELD_WINDOW;
        shield.begin_frame(25, expiry, false, false);
        assert_eq!(shield.route_mode(25, expiry), KeyboardRouteMode::Normal);
        assert_eq!(route_press_with_pending_events(false, false, false), HostEventQueueAction::Continue);
    }
}
