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
        if self.0.iter().any(|entry| entry.key == key) {
            return false;
        }
        if let Some(index) = self.0.iter().position(|entry| {
            entry.floating == floating && entry.key.from_source(key.app_id, &key.token, key.pid)
        }) {
            if key.request_id <= self.0[index].key.request_id {
                return false;
            }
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
}
