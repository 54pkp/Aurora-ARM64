//! Private supervisor/client lifecycle channel. A channel is replaced for each
//! direct child; an inherited descriptor alone is not authorization (it could
//! leak to a game). Linux credentials identify the actual sender on each packet.
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixDatagram as StdDatagram;
use std::time::Duration;
use tokio::io::Interest;
use tokio::net::UnixDatagram;
use tokio::process::Command;
use tokio::time::{Instant, timeout};

pub(crate) const FD_ENV: &str = "AURORA_CLIENT_LIFECYCLE_FD";
pub(crate) const RESTART_ENV: &str = "AURORA_CLIENT_LIFECYCLE_RESTART_ID";
pub(crate) const NEXT_ENV: &str = "AURORA_CLIENT_LIFECYCLE_NEXT_ID";
pub(crate) const UNAVAILABLE_ENV: &str = "AURORA_CLIENT_LIFECYCLE_UNAVAILABLE";
pub(super) const READY_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action { Quit, Restart }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Request { pub action: Action, pub id: u64 }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Message { Ready, Request(Request) }

fn parse(bytes: &[u8]) -> Option<Message> {
    let s = std::str::from_utf8(bytes).ok()?;
    if s == "READY 1" { return Some(Message::Ready); }
    let mut words = s.split(' ');
    let action = match words.next()? {
        "QUIT" => Action::Quit,
        "RESTART" => Action::Restart,
        _ => return None,
    };
    if words.next()? != "1" { return None; }
    let raw = words.next()?;
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) || words.next().is_some() {
        return None;
    }
    let id = raw.parse().ok()?;
    if id == 0 { return None; }
    Some(Message::Request(Request { action, id }))
}

pub(super) struct State {
    pub next_id: u64,
    pub ready: bool,
    ever_ready: bool,
    pending: Option<(Request, Instant)>,
}
impl State {
    pub fn new(next_id: u64) -> Self {
        Self { next_id, ready: false, ever_ready: false, pending: None }
    }

    pub fn ever_ready(&self) -> bool { self.ever_ready }

    fn mark_ready(&mut self) -> bool {
        let first = !self.ever_ready;
        self.ready = true;
        self.ever_ready = true;
        first
    }

    fn lose_channel(&mut self) {
        // Disable new lifecycle requests on the broken channel while keeping
        // ever_ready latched so a later crash is not swallowed as pre-ready.
        self.ready = false;
    }

    fn rejection(&self, req: Request) -> Option<&'static str> {
        if !self.ready { return Some("NOT_READY"); }
        if let Some((pending, _)) = self.pending {
            return if pending == req { None } else { Some("BUSY") };
        }
        if req.id < self.next_id { return Some("DUPLICATE"); }
        if req.id != self.next_id || self.next_id == u64::MAX { return Some("BAD_ID"); }
        None
    }

    fn accept(&mut self, req: Request, now: Instant) {
        if self.pending.is_none() {
            self.pending = Some((req, now + EXIT_TIMEOUT));
            self.next_id += 1;
        }
    }

    pub fn pending(&self) -> Option<Request> { self.pending.map(|(req, _)| req) }
    pub fn exit_deadline(&self) -> Option<Instant> { self.pending.map(|(_, at)| at) }
    pub fn take_pending(&mut self) -> Option<Request> { self.pending.take().map(|(req, _)| req) }

    // Consume the ticket exactly once. An expired ticket is returned only to
    // report EXIT_TIMEOUT, never to authorize an operation after the child exits.
    fn take_pending_on_exit(&mut self, observed_at: Instant) -> Result<Option<Request>, Request> {
        match self.pending.take() {
            Some((req, expires_at)) if observed_at >= expires_at => Err(req),
            Some((req, _)) => Ok(Some(req)),
            None => Ok(None),
        }
    }
}

pub(super) async fn deadline(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Drop the child endpoint in the parent immediately after spawn. The launcher
/// must exec the client rather than forward traffic from another PID.
pub(super) struct ChildEnd { _socket: StdDatagram }
pub(super) struct Control { sock: UnixDatagram }

pub(super) fn prepare(cmd: &mut Command, enabled: bool, next_id: u64)
    -> io::Result<Option<(Control, ChildEnd)>> {
    cmd.env_remove(FD_ENV).env_remove(NEXT_ENV).env_remove(RESTART_ENV).env_remove(UNAVAILABLE_ENV);
    if !enabled {
        cmd.env(UNAVAILABLE_ENV, "UNMANAGED_SESSION");
        return Ok(None);
    }

    let (supervisor, client) = StdDatagram::pair()?;
    supervisor.set_nonblocking(true)?;
    client.set_nonblocking(true)?;
    let yes: libc::c_int = 1;
    // SAFETY: valid socket and pointer to a correctly sized integer.
    if unsafe { libc::setsockopt(supervisor.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PASSCRED,
        (&yes as *const libc::c_int).cast(), mem::size_of_val(&yes) as libc::socklen_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let sock = UnixDatagram::from_std(supervisor)?;
    let fd = client.as_raw_fd();
    cmd.env(FD_ENV, fd.to_string()).env(NEXT_ENV, next_id.to_string());
    // SAFETY: only async-signal-safe fcntl calls run between fork and exec.
    // The parent keeps the endpoint alive until spawn() returns; only the child
    // clears CLOEXEC, and the client must restore it before spawning helpers.
    unsafe {
        cmd.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(Some((Control { sock }, ChildEnd { _socket: client })))
}

/// Unlike SO_PEERCRED on a pre-fork socketpair, SCM_CREDENTIALS applies to the
/// sending child, not the supervisor who created the sockets. Reject truncated
/// packets/ancillary data and close any unexpectedly delivered SCM_RIGHTS.
fn recv_packet(fd: RawFd, pid: u32) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = [0u8; 128];
    let mut control = [0usize; 16];
    let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
    // SAFETY: zero is the valid initial value for the unused msghdr fields.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = mem::size_of_val(&control);
    // SAFETY: each referenced buffer lives for the entire nonblocking call.
    let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC) };
    if n < 0 { return Err(io::Error::last_os_error()); }
    let mut identity = None;
    let mut unexpected = false;
    // SAFETY: kernel initialized the ancillary records in this aligned buffer.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let header = &*cmsg;
            let data = libc::CMSG_DATA(cmsg);
            if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_CREDENTIALS
                && header.cmsg_len == libc::CMSG_LEN(mem::size_of::<libc::ucred>() as u32) as usize {
                if identity.is_some() { unexpected = true; }
                let cred = data.cast::<libc::ucred>().read_unaligned();
                identity = Some((cred.pid, cred.uid));
            } else {
                unexpected = true;
                if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS {
                    let payload = header.cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
                    for i in 0..payload / mem::size_of::<RawFd>() {
                        libc::close(data.cast::<RawFd>().add(i).read_unaligned());
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        if !unexpected && msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) == 0
            && identity == Some((pid as i32, libc::geteuid())) && (n as usize) <= bytes.len() {
            return Ok(Some(bytes[..n as usize].to_vec()));
        }
    }
    Ok(None)
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Event { Ready, Request, Ignored }
impl Control {
    async fn send(&self, s: &str) -> io::Result<()> {
        match timeout(SEND_TIMEOUT, self.sock.send(s.as_bytes())).await {
            Ok(Ok(n)) if n == s.len() => Ok(()),
            Ok(Err(err)) => Err(err),
            _ => Err(io::ErrorKind::TimedOut.into()),
        }
    }

    pub async fn result(&self, req: Request, success: bool, reason: &str) -> io::Result<()> {
        let word = if success { "RESULT" } else { "FAILED" };
        self.send(&format!("{word} 1 {} {reason}", req.id)).await
    }

    // Read one packet. The outer supervisor selects this alongside child exit,
    // signals and bounded deadlines; an unrelated datagram cannot starve them.
    pub async fn read(&self, pid: u32, state: &mut State) -> io::Result<Event> {
        let data = loop {
            self.sock.readable().await?;
            match self.sock.try_io(Interest::READABLE, || recv_packet(self.sock.as_raw_fd(), pid)) {
                Ok(data) => break data,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(err),
            }
        };
        match data.as_deref().and_then(parse) {
            Some(Message::Ready) => {
                self.send("READY 1").await?;
                let first = state.mark_ready();
                Ok(if first { Event::Ready } else { Event::Ignored })
            }
            Some(Message::Request(req)) => {
                if let Some(reason) = state.rejection(req) {
                    self.send(&format!("REJECTED 1 {} {reason}", req.id)).await?;
                    return Ok(Event::Ignored);
                }
                self.send(&format!("ACCEPTED 1 {}", req.id)).await?;
                // Never arm a lifecycle operation before the acceptance is sent.
                let first = state.pending().is_none();
                state.accept(req, Instant::now());
                Ok(if first { Event::Request } else { Event::Ignored })
            }
            None => Ok(Event::Ignored),
        }
    }
}

pub(super) async fn read(control: Option<&Control>, pid: u32, state: &mut State)
    -> io::Result<Event> {
    match control { Some(control) => control.read(pid, state).await, None => std::future::pending().await }
}

pub(super) async fn receipt(control: Option<&Control>, req: Request, success: bool, reason: &'static str) {
    // This receipt also covers spawn/ready failures after the old client has
    // reaped and hence no longer has a descriptor to receive a reply.
    eprintln!("aurora-sway: lifecycle {} 1 {} {reason}", if success { "RESULT" } else { "FAILED" }, req.id);
    if let Some(control) = control {
        if let Err(err) = control.result(req, success, reason).await {
            eprintln!("aurora-sway: lifecycle result delivery unavailable: {err}");
        }
    }
}


/// Monitor exactly one direct child. The caller keeps the Sway child and its
/// event/headroom futures independently supervised while this function waits.
pub(super) async fn monitor(
    app: &mut tokio::process::Child,
    pid: u32,
    control: &mut Option<Control>,
    state: &mut State,
    restart: &mut Option<Request>,
    mut ready_deadline: Option<Instant>,
) -> (io::Result<std::process::ExitStatus>, Option<Request>) {
    loop {
        let exit_deadline = state.exit_deadline();
        tokio::select! {
            biased;
            result = app.wait() => {
                // The biased wait can win with the exit timer also ready.
                // Sample immediately, before any receipt delivery can delay it.
                let pending = state.take_pending_on_exit(Instant::now());
                if let Some(req) = restart.take() {
                    receipt(control.as_ref(), req, false, "REPLACEMENT_EXITED_BEFORE_READY").await;
                }
                let pending = match pending {
                    Ok(req) => req,
                    Err(req) => {
                        receipt(control.as_ref(), req, false, "EXIT_TIMEOUT").await;
                        None
                    }
                };
                return (result, pending);
            },
            _ = deadline(ready_deadline) => {
                ready_deadline = None;
                if let Some(req) = restart.take() {
                    receipt(control.as_ref(), req, false, "READY_TIMEOUT").await;
                }
            },
            _ = deadline(exit_deadline) => {
                if let Some(req) = state.take_pending() {
                    receipt(control.as_ref(), req, false, "EXIT_TIMEOUT").await;
                }
                // Do not kill or restart a child that has not completed its
                // graceful shutdown. Its previous ID remains consumed.
            },
            result = read(control.as_ref(), pid, state) => {
                match result {
                    Ok(Event::Ready) => {
                        ready_deadline = None;
                        if let Some(req) = restart.take() {
                            receipt(control.as_ref(), req, true, "RESTARTED").await;
                        }
                    },
                    Ok(Event::Request | Event::Ignored) => {},
                    Err(err) => {
                        eprintln!("aurora-sway: lifecycle unavailable: channel error: {err}");
                        state.lose_channel();
                        *control = None;
                        ready_deadline = None;
                        if let Some(req) = restart.take() {
                            receipt(None, req, false, "CHANNEL_LOST").await;
                        }
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_generation_quit_restart_duplicate_and_ready_failure() {
        // Fake subprocess lifecycle: no compositor, shell, session, or user
        // process is started, signalled or restarted.
        let mut first = State::new(1);
        let restart = Request { action: Action::Restart, id: 1 };
        assert_eq!(first.rejection(restart), Some("NOT_READY"));
        first.ready = true;
        assert_eq!(first.rejection(restart), None);
        first.accept(restart, Instant::now());
        let original_deadline = first.exit_deadline();
        first.accept(restart, Instant::now());
        assert_eq!(first.exit_deadline(), original_deadline);
        assert_eq!(first.next_id, 2);
        let quit = Request { action: Action::Quit, id: 2 };
        assert_eq!(first.rejection(quit), Some("BUSY"));
        assert_eq!(first.take_pending(), Some(restart)); // fake old child reaped
        let mut replacement = State::new(first.next_id);
        assert_eq!(replacement.rejection(quit), Some("NOT_READY")); // failed ready
        replacement.ready = true; // explicit ready from replacement
        assert_eq!(replacement.rejection(restart), Some("DUPLICATE"));
        assert_eq!(replacement.rejection(quit), None);
        replacement.accept(quit, Instant::now());
        assert_eq!(replacement.take_pending(), Some(quit)); // fake normal quit
        assert_eq!(replacement.rejection(quit), Some("DUPLICATE"));
    }

    #[test]
    fn w52_reaped_child_checks_the_absolute_exit_deadline() {
        let accepted_at = Instant::now();
        let at = accepted_at + EXIT_TIMEOUT;
        let step = Duration::from_millis(1);
        for action in [Action::Restart, Action::Quit] {
            let req = Request { action, id: 7 };
            for (observed_at, expected) in [
                (at - step, Ok(Some(req))),
                (at, Err(req)),
                (at + step, Err(req)),
            ] {
                let mut state = State::new(req.id);
                state.ready = true;
                state.accept(req, accepted_at);
                assert_eq!(state.exit_deadline(), Some(at));
                assert_eq!(state.take_pending_on_exit(observed_at), expected);
                // Neither a later wait result nor the timer can consume it again.
                assert_eq!(state.take_pending_on_exit(at + step), Ok(None));
                assert_eq!(state.take_pending(), None);
                assert_eq!(state.exit_deadline(), None);
                assert_eq!(state.next_id, req.id + 1);
                assert_eq!(state.rejection(req), Some("DUPLICATE"));
            }
        }
    }

    #[test]
    fn w52_exit_after_timer_consumed_ticket_has_no_second_receipt() {
        let accepted_at = Instant::now();
        let req = Request { action: Action::Restart, id: 7 };
        let mut state = State::new(req.id);
        state.ready = true;
        state.accept(req, accepted_at);
        let at = state.exit_deadline().unwrap();
        // This is the timer-first select branch's one EXIT_TIMEOUT ticket.
        assert_eq!(state.take_pending(), Some(req));
        assert_eq!(state.take_pending_on_exit(at), Ok(None));
        assert_eq!(state.take_pending_on_exit(at + Duration::from_millis(1)), Ok(None));
        assert_eq!(state.take_pending(), None);
        assert_eq!(state.exit_deadline(), None);
        assert_eq!(state.rejection(req), Some("DUPLICATE"));
    }

    #[test]
    fn acknowledged_restart_survives_channel_loss_without_releasing_the_replacement() {
        let accepted_at = Instant::now();
        let step = Duration::from_millis(1);
        let previous = Request { action: Action::Restart, id: 7 };
        let mut old = State::new(previous.id);
        assert!(old.mark_ready());
        assert_eq!(old.rejection(previous), None);
        old.accept(previous, accepted_at);
        let cutoff = old.exit_deadline().unwrap();
        old.lose_channel();
        assert!(old.ever_ready());
        assert_eq!(old.rejection(previous), Some("NOT_READY"));
        assert_eq!(old.exit_deadline(), Some(cutoff));
        assert_eq!(old.take_pending_on_exit(cutoff - step), Ok(Some(previous)));
        assert_eq!(old.take_pending_on_exit(cutoff), Ok(None));

        let mut current = State::new(old.next_id);
        let replay = Request { action: Action::Quit, id: previous.id };
        let incoming = Request { action: Action::Quit, id: old.next_id };
        assert_eq!(current.rejection(replay), Some("NOT_READY"));
        assert!(current.mark_ready());
        // Replay the retired ID as a different action, not the original
        // restart. Neither that stale quit nor the old wait can arm this child.
        assert_eq!(current.rejection(replay), Some("DUPLICATE"));
        assert_eq!(current.pending(), None);
        assert_eq!(current.rejection(incoming), None);
        current.accept(incoming, cutoff);
        assert_eq!(old.take_pending_on_exit(cutoff + step), Ok(None));
        assert_eq!(current.take_pending_on_exit(cutoff + step), Ok(Some(incoming)));
        assert_eq!(current.take_pending_on_exit(cutoff + step), Ok(None));
    }

    #[test]
    fn after_channel_loss_expired_quit_cannot_arm_a_replacement() {
        let accepted_at = Instant::now();
        let step = Duration::from_millis(1);
        let old_quit = Request { action: Action::Quit, id: 31 };
        // Cover both legal orderings with the channel already retired: the
        // original wait and the timeout compete to consume one exact ticket.
        for timer_first in [false, true] {
            let mut old = State::new(old_quit.id);
            old.mark_ready();
            assert_eq!(old.rejection(old_quit), None);
            old.accept(old_quit, accepted_at);
            let cutoff = old.exit_deadline().unwrap();
            old.lose_channel();
            if timer_first {
                assert_eq!(old.take_pending(), Some(old_quit));
                assert_eq!(old.take_pending_on_exit(cutoff), Ok(None));
            } else {
                assert_eq!(old.take_pending_on_exit(cutoff), Err(old_quit));
                assert_eq!(old.take_pending(), None);
            }
            assert_eq!(old.take_pending_on_exit(cutoff + step), Ok(None));

            let mut current = State::new(old.next_id);
            assert!(current.mark_ready());
            assert_eq!(current.rejection(old_quit), Some("DUPLICATE"));
            assert_eq!(current.exit_deadline(), None);
            assert!(current.ready);
            assert!(current.ever_ready());
            assert_eq!(current.take_pending_on_exit(cutoff + step), Ok(None));
        }
    }

    #[test]
    fn request_parser_is_bounded_and_versioned() {
        assert_eq!(parse(b"READY 1"), Some(Message::Ready));
        assert_eq!(parse(b"QUIT 1 1"), Some(Message::Request(Request { action: Action::Quit, id: 1 })));
        for wrong in [b"READY 2".as_slice(), b"RESTART 1 0", b"RESTART 1 +1", b"RESTART 1 1\n", b"QUIT 1 1 1", b"QUIT 2 1", b"QUIT 1 18446744073709551616"] {
            assert_eq!(parse(wrong), None);
        }
    }

    #[tokio::test]
    async fn channel_checks_each_packets_credentials() {
        let (parent, child) = StdDatagram::pair().unwrap();
        let yes: libc::c_int = 1;
        assert_eq!(unsafe { libc::setsockopt(parent.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PASSCRED,
            (&yes as *const libc::c_int).cast(), mem::size_of_val(&yes) as libc::socklen_t) }, 0);
        child.send(b"READY 1").unwrap();
        assert!(recv_packet(parent.as_raw_fd(), std::process::id().wrapping_add(1)).unwrap().is_none());
        child.send(b"READY 1").unwrap();
        assert_eq!(recv_packet(parent.as_raw_fd(), std::process::id()).unwrap().as_deref(), Some(b"READY 1".as_slice()));
    }
    // Only the dedicated harness subprocess uses this environment variable.
    // It never executes the actual desktop entrypoint or contacts a compositor.
    const FIXTURE: &str = "AURORA_LIFECYCLE_TEST_FIXTURE";

    #[test]
    fn fake_client_helper() {
        let Ok(mode) = std::env::var(FIXTURE) else { return; };
        if mode == "fail-ready" { return; }
        if mode == "fail-ready-crash" { std::process::exit(1); }
        use std::os::fd::FromRawFd;
        let fd: RawFd = std::env::var(FD_ENV).unwrap().parse().unwrap();
        let id: u64 = std::env::var(NEXT_ENV).unwrap().parse().unwrap();
        // SAFETY: the harness assigned this live descriptor to precisely this
        // fixture child, which adopts ownership exactly once.
        let sock = unsafe { StdDatagram::from_raw_fd(fd) };
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) }, 0);
        sock.set_nonblocking(false).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let recv = || {
            let mut s = [0u8; 128];
            let n = sock.recv(&mut s).unwrap();
            String::from_utf8(s[..n].to_vec()).unwrap()
        };
        let wait_channel_dropped_and_crash = || -> ! {
            sock.set_write_timeout(Some(Duration::from_secs(4))).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while std::time::Instant::now() < deadline {
                match sock.send(b"PROBE") {
                    Ok(_) => std::thread::sleep(Duration::from_millis(5)),
                    Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                    Err(_) => std::process::exit(1),
                }
            }
            panic!("supervisor did not close lifecycle channel");
        };
        if mode == "channel-loss-before-ready-crash" {
            sock.shutdown(std::net::Shutdown::Read).unwrap();
            sock.send(b"READY 1").unwrap();
            wait_channel_dropped_and_crash();
        }
        sock.send(b"READY 1").unwrap();
        assert_eq!(recv(), "READY 1");
        if mode == "quit" || mode == "channel-loss-after-ready-crash" {
            assert_eq!(recv(), format!("RESULT 1 {} RESTARTED", id - 1));
        }
        if mode == "channel-loss-after-ready-crash" {
            sock.shutdown(std::net::Shutdown::Read).unwrap();
            sock.send(format!("QUIT 1 {id}").as_bytes()).unwrap();
            wait_channel_dropped_and_crash();
        }
        let action = if mode == "quit" { "QUIT" } else { "RESTART" };
        sock.send(format!("{action} 1 {id}").as_bytes()).unwrap();
        assert_eq!(recv(), format!("ACCEPTED 1 {id}"));
        // Returning from this one test gracefully reaps the fake child.
    }

    async fn run_fake_outcome(mode: &str, next_id: u64, mut restart: Option<Request>)
        -> (std::process::ExitStatus, Option<Request>, State, Option<Request>, bool) {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        let path = module_path!().split_once("::").map(|(_, path)| path).unwrap_or(module_path!());
        // Keep the nested libtest runner out of the outer CI result stream.
        // Let fixture panics still reach the inherited stderr without capture.
        cmd.arg("--exact").arg(format!("{path}::fake_client_helper"))
            .arg("--nocapture")
            .stdout(std::process::Stdio::null())
            .env(FIXTURE, mode).kill_on_drop(true);
        let (control, end) = prepare(&mut cmd, true, next_id).unwrap().unwrap();
        let mut child = cmd.spawn().unwrap();
        drop(end);
        let pid = child.id().unwrap();
        let mut control = Some(control);
        let mut state = State::new(next_id);
        let deadline = restart.as_ref().map(|_| Instant::now() + READY_TIMEOUT);
        let (status, req) = timeout(Duration::from_secs(8),
            monitor(&mut child, pid, &mut control, &mut state, &mut restart, deadline))
            .await.expect("isolated fixture timeout");
        (status.unwrap(), req, state, restart, control.is_some())
    }

    async fn run_fake(mode: &str, next_id: u64, restart: Option<Request>)
        -> (Option<Request>, u64, bool, Option<Request>) {
        let (status, req, state, restart, _) = run_fake_outcome(mode, next_id, restart).await;
        assert!(status.success());
        (req, state.next_id, state.ready, restart)
    }

    #[tokio::test]
    async fn fake_direct_child_restart_ready_quit_and_failed_ready() {
        let (old, next, ready, _) = run_fake("restart", 1, None).await;
        let request = Request { action: Action::Restart, id: 1 };
        assert_eq!((old, next, ready), (Some(request), 2, true));
        let (new, next, ready, ticket) = run_fake("quit", next, old).await;
        assert_eq!((new, next, ready, ticket),
            (Some(Request { action: Action::Quit, id: 2 }), 3, true, None));
        // A replacement that exits before READY yields no new operation and
        // consumes its outstanding failure receipt, rather than retrying.
        let (new, next, ready, ticket) = run_fake("fail-ready", 2, Some(request)).await;
        assert_eq!((new, next, ready, ticket), (None, 2, false, None));
    }

    #[tokio::test]
    async fn w53_channel_loss_after_ready_preserves_ever_ready_while_disabling_requests() {
        let replacement_never_completed_ready =
            |managed_generation: bool, state: &State| managed_generation && !state.ever_ready();
        let restart = Request { action: Action::Restart, id: 1 };
        let next_quit = Request { action: Action::Quit, id: 2 };
        let next_restart = Request { action: Action::Restart, id: 2 };

        // Direct socket/state path: READY latches ever_ready; a subsequent
        // channel error clears ready and rejects new requests while keeping ever_ready.
        let (parent, child) = StdDatagram::pair().unwrap();
        parent.set_nonblocking(true).unwrap();
        child.set_nonblocking(true).unwrap();
        let yes: libc::c_int = 1;
        assert_eq!(unsafe {
            libc::setsockopt(
                parent.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&yes as *const libc::c_int).cast(),
                mem::size_of_val(&yes) as libc::socklen_t,
            )
        }, 0);
        let control = Control { sock: UnixDatagram::from_std(parent).unwrap() };
        let mut state = State::new(2);
        assert!(!state.ready);
        assert!(!state.ever_ready());
        assert!(replacement_never_completed_ready(true, &state));
        assert!(!replacement_never_completed_ready(false, &state));
        assert_eq!(state.rejection(next_quit), Some("NOT_READY"));
        assert_eq!(state.rejection(next_restart), Some("NOT_READY"));

        let self_pid = std::process::id();
        child.send(b"READY 1").unwrap();
        assert_eq!(control.read(self_pid, &mut state).await.unwrap(), Event::Ready);
        let mut reply = [0u8; 32];
        let n = child.recv(&mut reply).unwrap();
        assert_eq!(&reply[..n], b"READY 1".as_slice());
        assert!(state.ready);
        assert!(state.ever_ready());
        assert!(!replacement_never_completed_ready(true, &state));
        assert_eq!(state.rejection(next_quit), None);
        assert_eq!(state.rejection(next_restart), None);

        child.send(b"READY 1").unwrap();
        assert_eq!(control.read(self_pid, &mut state).await.unwrap(), Event::Ignored);
        let n = child.recv(&mut reply).unwrap();
        assert_eq!(&reply[..n], b"READY 1".as_slice());
        assert!(state.ready);
        assert!(state.ever_ready());

        // Trigger a real channel send error after READY: peer sends a request
        // and closes its socket before the reply can be delivered.
        child.send(b"QUIT 1 2").unwrap();
        drop(child);
        assert!(control.read(self_pid, &mut state).await.is_err());
        assert_eq!(state.pending(), None);
        state.lose_channel();
        assert!(!state.ready);
        assert!(state.ever_ready());
        assert_eq!(state.rejection(next_quit), Some("NOT_READY"));
        assert_eq!(state.rejection(next_restart), Some("NOT_READY"));
        assert!(!replacement_never_completed_ready(true, &state));

        // End-to-end monitor path: a replacement that completes READY, then
        // loses the channel and crashes non-zero must not be swallowed as
        // replacement never completed ready.
        let (status, req, state, ticket, control_alive) =
            run_fake_outcome("channel-loss-after-ready-crash", 2, Some(restart)).await;
        assert!(!status.success());
        assert_eq!((req, ticket, control_alive), (None, None, false));
        assert_eq!(state.next_id, 2);
        assert!(!state.ready);
        assert!(state.ever_ready());
        assert_eq!(state.rejection(next_quit), Some("NOT_READY"));
        assert_eq!(state.rejection(next_restart), Some("NOT_READY"));
        assert!(!replacement_never_completed_ready(true, &state));

        // Only a replacement that truly never completed READY (exiting or losing
        // its channel before READY completes) is classified as never ready.
        let (status, req, state, ticket, _) =
            run_fake_outcome("fail-ready-crash", 2, Some(restart)).await;
        assert!(!status.success());
        assert_eq!((req, ticket), (None, None));
        assert!(!state.ready);
        assert!(!state.ever_ready());
        assert!(replacement_never_completed_ready(true, &state));
        assert!(!replacement_never_completed_ready(false, &state));

        let (status, req, state, ticket, control_alive) =
            run_fake_outcome("channel-loss-before-ready-crash", 2, Some(restart)).await;
        assert!(!status.success());
        assert_eq!((req, ticket, control_alive), (None, None, false));
        assert!(!state.ready);
        assert!(!state.ever_ready());
        assert_eq!(state.rejection(next_quit), Some("NOT_READY"));
        assert_eq!(state.rejection(next_restart), Some("NOT_READY"));
        assert!(replacement_never_completed_ready(true, &state));
        assert!(!replacement_never_completed_ready(false, &state));
    }

}
