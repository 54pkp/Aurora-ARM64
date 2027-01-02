//! Identity for one host-side game text input. It is not a substitute for the
//! IPC server's existing launch authentication. Never print the launch token.
use std::{collections::VecDeque, fmt};

#[derive(Clone, PartialEq, Eq)]
pub struct TextRequestKey {
    pub app_id: u32,
    pub token: String,
    pub pid: u32,
    pub request_id: u64,
}

impl fmt::Debug for TextRequestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextRequestKey")
            .field("app_id", &self.app_id)
            .field("pid", &self.pid)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

impl TextRequestKey {
    fn from_source(&self, app: u32, launch: &str, pid: u32) -> bool {
        self.app_id == app && self.token == launch && self.pid == pid
    }
}

/// Conservative client-local bounds of a Steamworks floating field.
/// The guest may submit physical or logical coordinates; the compositor only
/// provides an upper bound on its scale. Keep every plausible visible piece
/// inside the verified client, including partially scrolled fields at 150%.
/// Pure geometry: the caller independently authenticates the window/output.
pub fn floating_client_bounds(
    (x, y, width, height): (i32, i32, i32, i32),
    [window_w, window_h]: [u32; 2],
    max_game_pixel_scale: u32,
) -> Option<[f64; 4]> {
    if width <= 0 || height <= 0 || window_w == 0 || window_h == 0
        || !(1..=8).contains(&max_game_pixel_scale) {
        return None;
    }
    // Signed, possibly negative origins; widen before adding the far edge.
    let (left, top) = (f64::from(x), f64::from(y));
    let (right, bottom) = (left + f64::from(width), top + f64::from(height));
    let (ww, wh) = (f64::from(window_w), f64::from(window_h));
    let max_scale = f64::from(max_game_pixel_scale);
    if right <= 0.0 || bottom <= 0.0 || left >= ww * max_scale || top >= wh * max_scale {
        return None;
    }
    // The near edge (not the far edge) must intersect on both axes at the
    // same scale. Use that shared lower bound for the farthest visible corner.
    let min_scale = 1.0_f64.max(left / ww).max(top / wh);
    let bounds = [left.max(0.0) / max_scale, top.max(0.0) / max_scale,
                  (right / min_scale).min(ww), (bottom / min_scale).min(wh)];
    (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some(bounds)
}

/// Validate a draft against the live Wayland route *before* closing the
/// editor. Steamworks modal callbacks have a different (caller-owned) limit.
pub fn game_keyboard_wire_text(text: &str, fallback: bool) -> bool {
    !text.is_empty() && text.len() <= 4000 && text.chars().all(|c|
        !c.is_control() || fallback && matches!(c, '\n' | '\r' | '\t'))
}

enum Delivery<E> {
    Waiting,
    Ready(E),
    Retired,
}

struct Entry<E> {
    key: TextRequestKey,
    floating: bool,
    delivery: Delivery<E>,
}

/// Owned by a single authenticated launch. Unlike launch-wide events, keyboard
/// replies must remain available to the particular originating guest process.
/// Replacing a request drops a still-buffered reply for that process and mode.
/// Keep one small generation marker until the entire launch is forgotten, so
/// a late open cannot resurrect a completed request. Guest IDs start at one
/// and increase within their process; a fresh launch starts a fresh namespace.
pub(crate) struct TextRequests<E>(VecDeque<Entry<E>>);

impl<E> Default for TextRequests<E> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<E> TextRequests<E> {
    pub(crate) fn begin(&mut self, key: TextRequestKey, floating: bool) -> bool {
        if key.app_id == 0 || key.token.is_empty() || key.pid == 0 || key.request_id == 0 {
            return false;
        }
        // Both Steamworks modes take their IDs from one sequence in the
        // guest process. A delayed old open must not be resurrected just by
        // changing mode after its per-mode entry has been replaced.
        if self.0.iter().any(|entry| entry.key.from_source(key.app_id, &key.token, key.pid)
            && entry.key.request_id >= key.request_id) {
            return false;
        }
        if let Some(index) = self.0.iter().position(|entry| {
            entry.floating == floating && entry.key.from_source(key.app_id, &key.token, key.pid)
        }) {
            self.0.remove(index);
        } else if self.0.len() >= 128 {
            return false;
        }
        self.0.push_back(Entry {
            key,
            floating,
            delivery: Delivery::Waiting,
        });
        true
    }

    pub(crate) fn dismiss(&mut self, key: &TextRequestKey) -> bool {
        let Some(entry) = self
            .0
            .iter_mut()
            .find(|entry| &entry.key == key && !matches!(entry.delivery, Delivery::Retired))
        else {
            return false;
        };
        entry.delivery = Delivery::Retired;
        true
    }

    pub(crate) fn complete(&mut self, key: &TextRequestKey, floating: bool, event: E) -> bool {
        let Some(index) = self.0.iter().position(|entry| {
            entry.floating == floating
                && &entry.key == key
                && matches!(entry.delivery, Delivery::Waiting)
        }) else {
            return false;
        };
        let mut entry = self
            .0
            .remove(index)
            .expect("entry selected under exclusive borrow");
        entry.delivery = Delivery::Ready(event);
        self.0.push_back(entry); // preserve order of completion among ready entries
        true
    }

    pub(crate) fn take_ready(&mut self, app: u32, launch: &str, pid: u32) -> Vec<E> {
        let mut ready = Vec::new();
        for entry in &mut self.0 {
            if entry.key.from_source(app, launch, pid)
                && matches!(entry.delivery, Delivery::Ready(_))
                && let Delivery::Ready(event) =
                    std::mem::replace(&mut entry.delivery, Delivery::Retired)
            {
                ready.push(event);
            }
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w36a_wire_drafts_name_chat_and_cancel_bounds() {
        assert!(game_keyboard_wire_text("玩家🌱", false));
        assert!(game_keyboard_wire_text("群聊\n二行", true));
        assert!(!game_keyboard_wire_text("群聊\n二行", false));
        assert!(game_keyboard_wire_text(&"🌱".repeat(1000), true));
        for draft in ["".to_owned(), "a\0b".into(), "🌱".repeat(1001)] {
            for fallback in [true, false] { assert!(!game_keyboard_wire_text(&draft, fallback)); }
        }
    }

    fn key(app_id: u32, launch: &str, pid: u32, request_id: u64) -> TextRequestKey {
        TextRequestKey {
            app_id,
            token: launch.into(),
            pid,
            request_id,
        }
    }

    #[test]
    fn g11_identity_requires_all_four_fields_and_current_mode() {
        let a = key(1, "sample-a", 10, 2);
        let mut state = TextRequests::default();
        assert!(state.begin(a.clone(), false));
        for b in [
            key(2, "sample-a", 10, 2),
            key(1, "sample-b", 10, 2),
            key(1, "sample-a", 11, 2),
            key(1, "sample-a", 10, 3),
        ] {
            assert!(!state.dismiss(&b));
            assert!(!state.complete(&b, false, 4));
        }
        assert!(!state.complete(&a, true, 4));
        assert!(state.complete(&a, false, 4));
        assert!(!state.complete(&a, false, 5));
        assert_eq!(state.take_ready(1, "sample-a", 10), [4]);
        assert!(state.take_ready(1, "sample-a", 10).is_empty());
    }

    #[test]
    fn g11_retired_or_replaced_request_has_no_pending_reply() {
        let a = key(1, "sample-a", 10, 2);
        let b = key(1, "sample-a", 10, 3);
        let mut state = TextRequests::default();
        assert!(state.begin(a.clone(), false));
        assert!(state.complete(&a, false, 5));
        assert!(state.begin(b.clone(), false));
        assert!(state.take_ready(1, "sample-a", 10).is_empty());
        assert!(!state.complete(&a, false, 6));
        assert!(!state.dismiss(&a));
        assert!(state.dismiss(&b));
        assert!(!state.complete(&b, false, 7));
        assert!(state.take_ready(1, "sample-a", 10).is_empty());
    }

    #[test]
    fn w53_m29d_same_game_reopen_retires_pending_confirmation_and_delayed_cancel() {
        // The real IPC queue is process- and request-keyed; do not turn a
        // previous field's typed callback into a new field's result.
        use crate::ipc::protocol::GameEvent;
        for floating in [false, true] {
            let old = key(42, "fixture", 10, 91);
            let current = key(42, "fixture", 10, 92);
            let mut requests = TextRequests::default();
            assert!(requests.begin(old.clone(), floating));
            let callback = |request_id: u64, submitted: bool| if floating {
                GameEvent::FloatingGamepadTextInputDismissed { request_id }
            } else {
                GameEvent::GamepadTextInputDismissed { request_id, app_id: 42, submitted,
                    text: if submitted { "synthetic".into() } else { String::new() } }
            };
            assert!(requests.complete(&old, floating, callback(old.request_id, true)));
            assert!(requests.begin(current.clone(), floating));
            assert!(!requests.dismiss(&old));
            assert!(!requests.complete(&old, floating, callback(old.request_id, false)));
            assert!(requests.take_ready(42, "fixture", 10).is_empty());
            // Only a fresh exact confirmation may now complete the field.
            assert!(requests.complete(&current, floating, callback(current.request_id, true)));
            let events = requests.take_ready(42, "fixture", 10);
            assert_eq!(events.len(), 1);
            assert!(match &events[0] {
                GameEvent::FloatingGamepadTextInputDismissed { request_id } => floating && *request_id == current.request_id,
                GameEvent::GamepadTextInputDismissed { request_id, app_id, submitted, text } =>
                    !floating && *request_id == current.request_id && *app_id == 42 && *submitted && text == "synthetic",
                _ => false,
            });
            assert!(requests.take_ready(42, "fixture", 10).is_empty());
        }
    }

    #[test]
    fn g11_parallel_launches_and_processes_consume_only_their_current_reply() {
        let a = key(1, "sample-a", 10, 1);
        let b = key(1, "sample-b", 10, 1);
        let c = key(1, "sample-a", 11, 1);
        let mut state = TextRequests::default();
        for (source, value) in [(&a, 11), (&b, 22), (&c, 33)] {
            assert!(state.begin(source.clone(), true));
            assert!(state.complete(source, true, value));
        }
        assert!(state.take_ready(2, "sample-a", 10).is_empty());
        assert_eq!(state.take_ready(1, "sample-b", 10), [22]);
        assert_eq!(state.take_ready(1, "sample-a", 11), [33]);
        assert_eq!(state.take_ready(1, "sample-a", 10), [11]);
    }

    #[test]
    fn g11_late_open_cannot_restore_a_retired_or_newer_generation() {
        let mut state = TextRequests::default();
        let first = key(1, "sample-a", 10, 1);
        let next = key(1, "sample-a", 10, 2);
        assert!(state.begin(next.clone(), false));
        assert!(!state.begin(first.clone(), false));
        assert!(state.complete(&next, false, 2));
        assert_eq!(state.take_ready(1, "sample-a", 10), [2]);
        assert!(!state.begin(next.clone(), false));
        assert!(!state.begin(first, false));
        assert!(!state.dismiss(&next));
        assert!(state.begin(key(1, "sample-b", 10, 1), false));
    }

    #[test]
    fn w2c_roundtrip_distinguishes_modal_cancel_and_floating_dismiss_for_one_process() {
        use crate::ingame::{TextInputRequest, TextInputSession};
        use crate::ipc::protocol::GameEvent;
        let modal = key(42, "fixture", 10, 43);
        let floating = key(42, "fixture", 10, 44);
        let mut requests = TextRequests::default();
        for (owner, is_floating) in [(&modal, false), (&floating, true)] {
            assert!(requests.begin(owner.clone(), is_floating));
            let mut session = TextInputSession::begin(TextInputRequest {
                app_id: owner.app_id, floating: is_floating, password: false, multiline: false,
                description: String::new(), max_chars: Some(2), original_text: "原文、unchanged".into(),
            });
            *session.draft_mut() = "discarded".into();
            let cancelled = session.cancel();
            assert_eq!(cancelled.text, "原文、unchanged"); // even when over the new edit limit
            let event = cancelled.into_ipc_event(owner.request_id);
            assert!(requests.complete(owner, is_floating, event));
        }
        assert!(requests.take_ready(42, "fixture", 11).is_empty());
        assert!(matches!(&requests.take_ready(42, "fixture", 10)[..], [
            GameEvent::GamepadTextInputDismissed { request_id: 43, app_id: 42, submitted: false, text },
            GameEvent::FloatingGamepadTextInputDismissed { request_id: 44 },
        ] if text.is_empty())); // cancellation is not a replacement string
        assert!(requests.take_ready(42, "fixture", 10).is_empty());
        assert!(!requests.dismiss(&modal) && !requests.dismiss(&floating));
    }

    #[test]
    fn w28b_cross_mode_late_open_cannot_resurrect_a_guest_callback() {
        for floating in [true, false] {
            let mut requests = TextRequests::default();
            let old = key(9, "launch", 12, 1);
            let current = key(9, "launch", 12, 3);
            let other = key(9, "launch", 12, 4);
            assert!(requests.begin(old.clone(), floating));
            assert!(requests.dismiss(&old));
            assert!(requests.begin(current.clone(), floating));
            assert!(!requests.begin(old.clone(), !floating));
            assert!(!requests.complete(&old, !floating, "late"));
            assert!(requests.begin(other.clone(), !floating));
            assert!(requests.complete(&current, floating, "current"));
            assert!(requests.complete(&other, !floating, "other"));
            assert_eq!(requests.take_ready(9, "launch", 12), ["current", "other"]);
            assert!(requests.take_ready(9, "launch", 12).is_empty());
            assert!(requests.begin(key(9, "new-launch", 12, 1), !floating));
        }
    }

    #[test]
    fn w28b_clipped_client_bounds_include_visible_edges_at_shared_fractional_scale() {
        let clip = |r| floating_client_bounds(r, [900, 600], 2);
        assert_eq!(clip((-24, -12, 72, 42)), Some([0.0, 0.0, 48.0, 30.0]));
        assert_eq!(clip((870, 570, 120, 120)), Some([435.0, 285.0, 900.0, 600.0]));
        // At 1x this field misses horizontally: vertical extent must use
        // the same min scale (1350 / 900 = 1.5), not an impossible 1x Y.
        assert_eq!(clip((1350, 90, 120, 90)), Some([675.0, 45.0, 900.0, 120.0]));
        for r in [(-8, 0, 8, 1), (0, 1200, 1, 1), (1800, 0, 1, 1),
                  (0, 0, 0, 1), (i32::MAX, i32::MAX, i32::MAX, i32::MAX)] {
            assert!(clip(r).is_none());
        }
        for (size, scale) in [([0, 4], 1), ([1, 1], 0), ([1, 1], 9)] {
            assert!(floating_client_bounds((0, 0, 1, 1), size, scale).is_none());
        }
    }

    #[test]
    fn g11_modal_and_floating_replies_keep_completion_order() {
        let a = key(1, "sample-a", 10, 1);
        let b = key(1, "sample-a", 10, 2);
        let mut state = TextRequests::default();
        assert!(state.begin(a.clone(), false));
        assert!(state.begin(b.clone(), true));
        assert!(state.complete(&b, true, 2));
        assert!(state.complete(&a, false, 1));
        assert_eq!(state.take_ready(1, "sample-a", 10), [2, 1]);
    }

    #[test]
    fn reopened_modal_delivers_one_utf8_bounded_reply_and_never_reuses_cancelled_draft() {
        use crate::ingame::{TextInputRequest, TextInputSession};
        use crate::ipc::protocol::GameEvent;

        let old = key(42, "synthetic-launch", 10, 91);
        let cancelled = key(42, "synthetic-launch", 10, 92);
        let fresh = key(42, "synthetic-launch", 10, 93);
        let mut requests = TextRequests::default();
        let editor = || TextInputSession::begin(TextInputRequest {
            app_id: fresh.app_id,
            floating: false,
            password: false,
            multiline: false,
            description: String::new(),
            max_chars: None,
            original_text: "original\u{00e9}".into(),
        });

        assert!(requests.begin(old.clone(), false));
        let mut previous = editor();
        *previous.draft_mut() = "superseded".into();
        assert!(requests.complete(&old, false, previous.submit().into_ipc_event(old.request_id)));

        assert!(requests.begin(cancelled.clone(), false));
        let mut discarded = editor();
        *discarded.draft_mut() = "not committed".into();
        let cancel = discarded.cancel();
        assert_eq!(cancel.text, "original\u{00e9}");
        assert!(requests.complete(&cancelled, false, cancel.into_ipc_event(cancelled.request_id)));
        assert!(matches!(requests.take_ready(42, "synthetic-launch", 10).as_slice(), [
            GameEvent::GamepadTextInputDismissed { request_id: 92, app_id: 42, submitted: false, text },
        ] if text.is_empty()));

        assert!(requests.begin(fresh.clone(), false));
        assert!(!requests.complete(&cancelled, false, editor().submit().into_ipc_event(cancelled.request_id)));
        let mut current = editor();
        let prefix = "x".repeat(4092) + "\u{00e9}";
        *current.draft_mut() = prefix.clone() + "\u{1f331}";
        assert!(requests.complete(&fresh, false, current.submit().into_ipc_event(fresh.request_id)));
        assert!(!requests.complete(&fresh, false, editor().cancel().into_ipc_event(fresh.request_id)));

        assert!(requests.take_ready(42, "synthetic-launch", 11).is_empty());
        assert!(matches!(requests.take_ready(42, "synthetic-launch", 10).as_slice(), [
            GameEvent::GamepadTextInputDismissed { request_id: 93, app_id: 42, submitted: true, text },
        ] if text == &prefix && text.len() == 4094));
        assert!(requests.take_ready(42, "synthetic-launch", 10).is_empty());
    }

    #[test]
    fn m49g_reentry_preserves_opposite_mode_and_exact_utf8_terminal_reply() {
        use crate::ingame::{TextInputRequest, TextInputSession};
        use crate::ipc::protocol::GameEvent;

        let modal_old = key(42, "fixture", 10, 1);
        let float_old = key(42, "fixture", 10, 2);
        let modal = key(42, "fixture", 10, 3);
        let floating = key(42, "fixture", 10, 4);
        let sibling = key(42, "fixture", 11, 3);
        let mut requests = TextRequests::default();
        let session = |owner: &TextRequestKey, floating| {
            TextInputSession::begin(TextInputRequest {
                app_id: owner.app_id, floating, password: false, multiline: false,
                description: String::new(), max_chars: None, original_text: "未编辑".into(),
            })
        };
        let complete = |requests: &mut TextRequests<GameEvent>, owner: &TextRequestKey,
                        floating, draft: &str| {
            let mut editor = session(owner, floating);
            *editor.draft_mut() = draft.into();
            requests.complete(owner, floating, editor.submit().into_ipc_event(owner.request_id))
        };
        let late = |requests: &mut TextRequests<GameEvent>, owner: &TextRequestKey, floating| {
            assert!(!requests.dismiss(owner));
            assert!(!requests.complete(owner, floating,
                session(owner, floating).cancel().into_ipc_event(owner.request_id)));
            assert!(!complete(requests, owner, floating, "延迟的旧文本"));
        };

        assert!(requests.begin(modal_old.clone(), false));
        assert!(complete(&mut requests, &modal_old, false, "旧草稿"));
        assert!(requests.begin(float_old.clone(), true));
        assert!(complete(&mut requests, &float_old, true, ""));
        assert!(requests.begin(modal.clone(), false));
        assert!(requests.begin(floating.clone(), true));
        // Old windows report both cancel and submit while the new drafts wait.
        late(&mut requests, &modal_old, false);
        late(&mut requests, &float_old, true);
        assert!(requests.take_ready(42, "fixture", 10).is_empty());

        let emoji = "\u{1f469}\u{200d}\u{1f680}";
        let exact = "x".repeat(4095 - emoji.len()) + emoji;
        let wire = "x".repeat(4000 - emoji.len()) + emoji;
        assert!(game_keyboard_wire_text(&wire, false));
        assert!(!game_keyboard_wire_text(&(wire + "x"), false));
        assert!(complete(&mut requests, &floating, true, ""));
        assert!(complete(&mut requests, &modal, false, &exact));
        assert!(requests.begin(sibling.clone(), false));
        assert!(complete(&mut requests, &sibling, false, "另一个窗口"));
        // They can also report after the new reply has been buffered.
        late(&mut requests, &float_old, true);
        late(&mut requests, &modal_old, false);

        assert!(matches!(
            requests.take_ready(42, "fixture", 10).as_slice(),
            [GameEvent::FloatingGamepadTextInputDismissed { request_id: 4 },
             GameEvent::GamepadTextInputDismissed { request_id: 3, app_id: 42, submitted: true, text }]
            if text == &exact && text.len() == 4095
        ));
        assert!(requests.take_ready(42, "fixture", 10).is_empty());
        assert!(matches!(
            requests.take_ready(42, "fixture", 11).as_slice(),
            [GameEvent::GamepadTextInputDismissed { request_id: 3, app_id: 42, submitted: true, text }]
            if text == "另一个窗口"
        ));
        assert!(requests.take_ready(42, "fixture", 11).is_empty());
    }

    #[test]
    fn m49g_floating_reentry_bounds_keep_last_visible_pixel_and_share_scale() {
        for [x, y, w, h] in [[180, 260, 14, 15], [260, 180, 15, 14]] {
            let b = floating_client_bounds((x, y, w, h), [100, 100], 3).unwrap();
            let (x_lower, y_lower) = (f64::from(x) / 3.0, f64::from(y) / 3.0);
            let far = 194.0 / 2.6;
            let expected = if x < y {
                [x_lower, y_lower, far, 100.0]
            } else {
                [x_lower, y_lower, 100.0, far]
            };
            assert_eq!(b, expected);
            // Actual game pixel scale can vary; both axes must use one scale.
            for n in 261..=300 {
                let scale = f64::from(n) / 100.0;
                let visible = [
                    f64::from(x) / scale, f64::from(y) / scale,
                    (f64::from(x + w) / scale).min(100.0),
                    (f64::from(y + h) / scale).min(100.0),
                ];
                assert!(b[0] <= visible[0] && b[1] <= visible[1]);
                assert!(b[2] >= visible[2] && b[3] >= visible[3]);
            }
        }
        assert_eq!(floating_client_bounds((299, 299, 1, 1), [100, 100], 3),
            Some([299.0 / 3.0, 299.0 / 3.0, 100.0, 100.0]));
        for outside in [(300, 299, 1, 1), (299, 300, 1, 1), (-1, 0, 1, 1), (0, -1, 1, 1)] {
            assert!(floating_client_bounds(outside, [100, 100], 3).is_none());
        }
    }

    #[test]
    fn w53_parent_closed_field_cannot_publish_after_opposite_mode_opens() {
        use crate::ingame::{TextInputRequest, TextInputSession};
        use crate::ipc::protocol::GameEvent;

        for abandoned_is_floating in [false, true] {
            let old = key(42, "fixture", 10, 11);
            let new = key(42, "fixture", 10, 12);
            let seed = |field: &TextRequestKey, floating: bool, text: &str| {
                TextInputSession::begin(TextInputRequest {
                    app_id: field.app_id,
                    floating,
                    password: false,
                    multiline: false,
                    description: String::new(),
                    max_chars: None,
                    original_text: text.into(),
                })
            };
            let mut replies = TextRequests::default();
            assert!(replies.begin(old.clone(), abandoned_is_floating));

            let mut abandoned = seed(&old, abandoned_is_floating, "第一栏");
            *abandoned.draft_mut() = "尚未选定".into();
            let cancel = abandoned.cancel();
            assert_eq!(cancel.text, "第一栏");
            assert!(replies.complete(
                &old,
                abandoned_is_floating,
                cancel.into_ipc_event(old.request_id),
            ));
            // The old terminal event is buffered; opening the other mode does
            // not by itself retire it. Parent-driven withdrawal must do so.
            assert!(replies.begin(new.clone(), !abandoned_is_floating));
            assert!(replies.dismiss(&old));
            assert!(!replies.dismiss(&old));
            assert!(!replies.complete(
                &old,
                abandoned_is_floating,
                seed(&old, abandoned_is_floating, "陈旧候选")
                    .submit()
                    .into_ipc_event(old.request_id),
            ));
            assert!(replies.take_ready(42, "fixture", 10).is_empty());

            let mut active = seed(&new, !abandoned_is_floating, "第二栏");
            assert_eq!(active.draft(), "第二栏");
            active.draft_mut().push('界');
            assert!(replies.complete(
                &new,
                !abandoned_is_floating,
                active.submit().into_ipc_event(new.request_id),
            ));
            let events = replies.take_ready(42, "fixture", 10);
            assert!(match events.as_slice() {
                [GameEvent::GamepadTextInputDismissed {
                    request_id: 12, app_id: 42, submitted: true, text,
                }] => abandoned_is_floating && text == "第二栏界",
                [GameEvent::FloatingGamepadTextInputDismissed { request_id: 12 }] =>
                    !abandoned_is_floating,
                _ => false,
            });
            assert!(!replies.complete(
                &new,
                !abandoned_is_floating,
                seed(&new, !abandoned_is_floating, "第二栏")
                    .cancel()
                    .into_ipc_event(new.request_id),
            ));
            assert!(replies.take_ready(42, "fixture", 10).is_empty());
        }
    }

    #[test]
    fn m54w_reopened_modal_retires_unpolled_cancel_and_keeps_the_current_multiline_reply() {
        use crate::ingame::{TextInputRequest, TextInputSession};
        use crate::ipc::protocol::GameEvent;

        let old = key(42, "fixture-launch", 10, 1);
        let active = key(42, "fixture-launch", 10, 2);
        // The same app, PID and request number can occur in a new launch.
        let other = key(42, "fixture-other-launch", 10, 2);
        let make_session = |owner: &TextRequestKey, original: &str| {
            TextInputSession::begin(TextInputRequest {
                app_id: owner.app_id,
                floating: false,
                password: false,
                multiline: true,
                description: String::new(),
                max_chars: Some(4),
                original_text: original.into(),
            })
        };
        let mut queue = TextRequests::default();
        assert!(queue.begin(old.clone(), false));
        let original = "\u{5143}\n\u{1f331}\u{00e9}\u{4e59}";
        let mut editor = make_session(&old, original);
        *editor.draft_mut() = "discard".into();
        let cancelled = editor.cancel();
        assert_eq!(cancelled.text, original); // not truncated to the new edit limit
        assert_eq!(cancelled.utf8_len_with_nul(), 0);
        assert!(queue.complete(&old, false, cancelled.into_ipc_event(old.request_id)));

        // Reopen before the game polls the cancelled editor's reply.
        assert!(queue.begin(active.clone(), false));
        assert!(queue.begin(other.clone(), false));
        assert!(!queue.complete(
            &old,
            false,
            make_session(&old, "late").submit().into_ipc_event(old.request_id),
        ));
        assert!(queue.take_ready(42, "fixture-launch", 10).is_empty());
        assert!(!queue.dismiss(&old));

        let expected = "\u{4e2d}\n\u{1f331}\u{00e9}";
        let mut editor = make_session(&active, "new original");
        *editor.draft_mut() = "\u{4e2d}\0\n\u{1f331}\u{00e9}\u{4e59}".into();
        let confirmed = editor.submit();
        assert_eq!(confirmed.text, expected);
        assert_eq!(confirmed.text.chars().count(), 4);
        assert_eq!(confirmed.utf8_len_with_nul(), 11);
        assert!(queue.complete(&active, false, confirmed.into_ipc_event(active.request_id)));
        assert!(!queue.complete(
            &active,
            false,
            make_session(&active, "duplicate").cancel().into_ipc_event(active.request_id),
        ));

        // Poll an otherwise identical request first. It has no reply yet and
        // must not consume the active launch's byte-for-byte multiline result.
        assert!(queue.take_ready(42, "fixture-other-launch", 10).is_empty());
        assert!(queue.take_ready(42, "fixture-launch", 11).is_empty());
        assert!(matches!(
            queue.take_ready(42, "fixture-launch", 10).as_slice(),
            [GameEvent::GamepadTextInputDismissed {
                request_id: 2, app_id: 42, submitted: true, text,
            }] if text == expected
        ));
        assert!(queue.take_ready(42, "fixture-launch", 10).is_empty());
        assert!(queue.complete(
            &other,
            false,
            make_session(&other, "other").cancel().into_ipc_event(other.request_id),
        ));
        assert!(matches!(
            queue.take_ready(42, "fixture-other-launch", 10).as_slice(),
            [GameEvent::GamepadTextInputDismissed {
                request_id: 2, app_id: 42, submitted: false, text,
            }] if text.is_empty()
        ));
    }

    #[test]
    fn m54w_fallback_multiline_utf8_uses_its_own_wire_limit() {
        // One 4-byte scalar and one LF, together with the ASCII prefix, sit
        // exactly on the fallback byte cap, not the modal character budget.
        let text = "x".repeat(3995) + "\u{1f331}\n";
        assert_eq!(text.len(), 4000);
        assert!(game_keyboard_wire_text(&text, true));
        assert!(!game_keyboard_wire_text(&text, false));
        assert!(!game_keyboard_wire_text(&(text + "y"), true));
    }
}
