//! Per-invocation zwp_input_method_v2 session. The game keeps keyboard
//! focus. No global keyboard grabs, key simulation, text logging or
//! clipboard access. Only one complete UTF-8 string is committed.
use super::{Message, State};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop, globals::GlobalList, protocol::wl_seat};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{ContentHint, ContentPurpose};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Waiting,
    Active,
    Unsupported,
    Busy,
    Protected,
    Lost,
}

#[derive(Default)]
pub(super) struct Session {
    method: Option<ZwpInputMethodV2>,
    state: Status,
    active: bool,
    blocked: bool,
    serial: u32,
    expecting_done: bool,
    synchronized: bool,
}

impl Session {
    pub(super) fn bind(globals: &GlobalList, seat: Option<&wl_seat::WlSeat>, q: &QueueHandle<State>) -> Self {
        let mut session = Self::default();
        if let Some(seat) = seat
            && let Ok(manager) = globals.bind::<ZwpInputMethodManagerV2, _, _>(q, 1..=1, ())
        {
            session.method = Some(manager.get_input_method(seat, q, ()));
            manager.destroy();
        } else {
            session.state = Status::Unsupported;
        }
        session
    }

    pub(super) fn status(&self) -> Status {
        self.state
    }

    fn activate(&mut self) {
        // A new activation could be a different field even in the same
        // process. Never reuse an earlier draft after a focus transition.
        if self.active || self.state != Status::Waiting {
            self.state = Status::Lost;
        } else {
            self.active = true;
            self.expecting_done = true;
        }
    }
    fn revoke(&mut self, reason: Status) {
        self.active = false;
        self.state = reason;
    }
    fn content_type(&mut self, hint: WEnum<ContentHint>, purpose: WEnum<ContentPurpose>) {
        self.expecting_done = true;
        let safe = matches!(hint,WEnum::Value(flags) if !flags.intersects(ContentHint::HiddenText|ContentHint::SensitiveData))
            && matches!(purpose,WEnum::Value(k) if !matches!(k,ContentPurpose::Password|ContentPurpose::Pin|ContentPurpose::Terminal));
        if !safe {
            self.blocked = true;
            self.revoke(Status::Protected);
        }
    }
    fn done(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        self.expecting_done = false;
        if self.active && !self.blocked && self.state == Status::Waiting {
            self.state = Status::Active;
        }
    }

    fn can_send(&self, text: &str) -> bool {
        self.state == Status::Active
            && self.active
            && !self.blocked
            && !self.expecting_done
            && !text.is_empty()
            && text.len() <= 4000
            && !text.chars().any(char::is_control)
    }
    pub(super) fn commit(&mut self, text: String) -> bool {
        if !self.can_send(&text) {
            return false;
        }
        let Some(method) = self.method.as_ref() else {
            return false;
        };
        method.commit_string(text);
        method.commit(self.serial);
        self.revoke(Status::Lost);
        true
    }
}

struct Barrier;

impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, Barrier> for State {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        _: &Barrier,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(session) = &mut state.text {
            session.synchronized = true;
        }
    }
}

/// Drain changes to keyboard focus and the current field before the single
/// commit. Never block on a suspended display or ignore a cancelled drawer.
pub(super) fn synchronize(
    conn: &Connection,
    queue: &mut wayland_client::EventQueue<State>,
    state: &mut State,
    wake: &std::os::unix::net::UnixStream,
) -> super::Result<bool> {
    use std::{
        io,
        os::fd::{AsFd, AsRawFd},
        time::{Duration, Instant},
    };
    if !state
        .text
        .as_ref()
        .is_some_and(|t| t.state == Status::Active && !t.synchronized)
    {
        return Ok(false);
    }
    conn.display().sync(&queue.handle(), Barrier);
    queue.flush()?;
    let deadline = Instant::now() + Duration::from_millis(320);
    loop {
        queue.dispatch_pending(state)?;
        let Some(session) = state.text.as_ref() else {
            return Ok(false);
        };
        if state.closed || session.state != Status::Active || Instant::now() >= deadline {
            return Ok(false);
        }
        let complete = session.synchronized;
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let timeout = if complete {
            0
        } else {
            deadline.saturating_duration_since(Instant::now()).as_millis() as i32
        };
        // SAFETY: both live descriptors are borrowed for this call. poll
        // only writes revents in this two-entry stack allocation.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        if ready == 0 {
            return Ok(complete);
        }
        if fds[1].revents != 0 || fds[0].revents != libc::POLLIN {
            return Ok(false);
        }
        guard.read()?;
    }
}

delegate_noop!(State: ignore ZwpInputMethodManagerV2);
impl Dispatch<ZwpInputMethodV2, ()> for State {
    fn event(
        s: &mut State,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(session) = s.text.as_mut() else { return };
        let before = session.state;
        use zwp_input_method_v2::Event::*;
        match event {
            Activate => session.activate(),
            Deactivate => session.revoke(Status::Lost),
            Unavailable => session.revoke(Status::Busy),
            ContentType { hint, purpose } => session.content_type(hint, purpose),
            Done => session.done(),
            // Discard any surrounding text. It does not belong to the
            // keyboard editor, and is never forwarded into the frontend.
            SurroundingText { .. } | TextChangeCause { .. } => session.expecting_done = true,
            _ => {}
        }
        let after = session.state;
        if before != after {
            s.send(Message::Text(after));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_single_active_field_and_complete_safe_utf8_are_required() {
        let mut s = Session::default();
        s.activate();
        assert!(!s.can_send("字"));
        s.done();
        assert_eq!(s.serial, 1);
        assert!(s.can_send("你好"));
        for bad in ["", "bad\0name", "\n", "\t"] {
            assert!(!s.can_send(bad));
        }
        assert!(!s.can_send(&"字".repeat(1334)));
        s.content_type(WEnum::Value(ContentHint::empty()), WEnum::Value(ContentPurpose::Name));
        assert!(!s.can_send("名"));
        s.done();
        assert!(s.can_send("名"));
        s.revoke(Status::Lost);
        s.activate();
        s.done();
        assert!(!s.can_send("名"));
    }
    #[test]
    fn sensitive_or_replaced_fields_never_become_an_input_sink() {
        for (hint, purpose) in [
            (ContentHint::HiddenText, ContentPurpose::Normal),
            (ContentHint::SensitiveData, ContentPurpose::Name),
            (ContentHint::empty(), ContentPurpose::Password),
            (ContentHint::empty(), ContentPurpose::Pin),
            (ContentHint::empty(), ContentPurpose::Terminal),
        ] {
            let mut s = Session::default();
            s.activate();
            s.content_type(WEnum::Value(hint), WEnum::Value(purpose));
            s.done();
            assert_eq!(s.state, Status::Protected);
            assert!(!s.can_send("X"));
        }
        let mut s = Session::default();
        s.activate();
        s.done();
        s.activate();
        s.done();
        assert_eq!(s.state, Status::Lost);
    }
}
