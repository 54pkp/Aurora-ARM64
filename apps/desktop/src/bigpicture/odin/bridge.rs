//! Full-duplex socket inherited as the guard's stdin. No listener in the
//! user runtime directory. Closing the last client endpoint initiates
//! rollback even when the GUI panics or is terminated.
use super::{
    gate::Key,
    plumber::{self, Lease, Result},
};
use crate::{
    bigpicture::{Dir, Press, quick_access::chord_bridge::ReplayGuardHold},
    odin_layer::Wake,
};
use std::{
    env,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::parent_id},
    },
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::timeout,
};

/// One capture attempt on the guard socket. A later TAKING never revalidates
/// a queued press from the previous capture, even if the same drawer remains.
#[derive(Clone)]
pub(super) struct CaptureEpoch(Arc<AtomicBool>);

impl CaptureEpoch {
    pub(super) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    pub(super) fn is_live(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(super) fn revoke(&self) {
        self.0.store(false, Ordering::Release);
    }
}

fn observe_capture(capture: &mut Option<CaptureEpoch>, code: u8) {
    if !matches!(code, plumber::TAKING | plumber::RELEASED | plumber::INVALIDATED) {
        return;
    }
    if let Some(previous) = capture.take() {
        previous.revoke();
    }
    if code == plumber::TAKING {
        *capture = Some(CaptureEpoch::new());
    }
}

/// One native guard capture owns at most one screenshot pad stamp, bound to
/// the ROOT publication already live when `TAKING` arrived. Missing route,
/// revocation, or route change spends/clears the hold without stamping B.
#[derive(Default)]
struct ShotGuardHold(Option<crate::overlay::shot_route::GuardHold>);

impl ShotGuardHold {
    fn taking(&mut self, hold: Option<crate::overlay::shot_route::GuardHold>) {
        self.0 = hold;
    }

    fn clear(&mut self) {
        self.0 = None;
    }

    fn take(&mut self, capture_live: bool) -> Option<crate::overlay::shot_route::GuardHold> {
        self.0.take().filter(|_| capture_live)
    }
}

fn step_guard_screenshot_byte(
    capture: &mut Option<CaptureEpoch>,
    shot_hold: &mut ShotGuardHold,
    code: u8,
    observe_hold: impl FnOnce() -> Option<crate::overlay::shot_route::GuardHold>,
    stamp_hold: impl FnOnce(crate::overlay::shot_route::GuardHold) -> Option<crate::overlay::shot_route::PadStamp>,
) -> Option<Event> {
    if matches!(code, plumber::TAKING | plumber::RELEASED | plumber::INVALIDATED) {
        observe_capture(capture, code);
        if code == plumber::TAKING {
            shot_hold.taking(observe_hold());
        } else {
            shot_hold.clear();
        }
        return (code == plumber::INVALIDATED).then_some(Event::Invalidated);
    }
    if code == Key::Screenshot as u8 {
        let live = capture.as_ref().is_some_and(CaptureEpoch::is_live);
        let queued = shot_hold.take(live).and_then(stamp_hold);
        return Some(Event::Screenshot(queued, capture.clone()));
    }
    None
}

enum Event {
    Ready,
    Captured(CaptureEpoch),
    Invalidated,
    Press(u8, Option<CaptureEpoch>),
    // The guard's ordered socket reader stamps the replay before try_send.
    // Even unknown ownership is delivered as a non-action to release capture.
    Replay(Option<super::super::ReplayQueueStamp>, Option<CaptureEpoch>),
    // Stamp on the ordered native guard socket before enqueue, not ROOT drain.
    Screenshot(Option<crate::overlay::shot_route::PadStamp>, Option<CaptureEpoch>),
    Ended,
}

/// Bounded wait for `--odin-menu-guard` to confirm `CompositeDevice0.InterceptMode == 0`
/// via `plumber::INVALIDATED` in response to pre-sleep `PAUSE` before releasing the
/// `logind` sleep delay inhibitor fd.
const PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT: Duration = Duration::from_millis(400);
const COMMAND_WRITE_TIMEOUT: Duration = Duration::from_millis(8);

#[derive(Debug, PartialEq, Eq)]
enum PauseWait {
    Ended,
    TimedOut,
}

#[derive(Default)]
struct PauseState {
    active: bool,
    control_seq: u64,
}

struct PauseSync {
    state: Mutex<PauseState>,
    cv: Condvar,
}

impl PauseSync {
    fn new_active() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PauseState {
                active: true,
                control_seq: 0,
            }),
            cv: Condvar::new(),
        })
    }

    fn snapshot_seq(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).control_seq
    }

    fn notify_control(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.control_seq = guard.control_seq.wrapping_add(1);
        self.cv.notify_all();
    }

    fn notify_ended(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.active = false;
        self.cv.notify_all();
    }

    fn wait_for_control(&self, before_seq: u64, deadline: Instant) -> std::result::Result<(), PauseWait> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.active && guard.control_seq == before_seq {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PauseWait::TimedOut);
            }
            let (next, res) = self
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
            if res.timed_out() {
                break;
            }
        }
        if !guard.active {
            Err(PauseWait::Ended)
        } else if guard.control_seq == before_seq {
            Err(PauseWait::TimedOut)
        } else {
            Ok(())
        }
    }
}

pub(super) struct Bridge {
    events: mpsc::Receiver<Event>,
    socket: UnixStream,
    reset: Reset,
    // Fail closed immediately, but keep the reader alive through guard rollback.
    lost: Arc<AtomicBool>,
    pause_sync: Option<Arc<PauseSync>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MapPhase {
    #[default]
    Idle,
    BeforeMap,
    Mapped,
}

/// Never put a command ahead of the receipt handshake. At most one reset
/// is in flight. Coalesce later transitions but require their own reply.
#[derive(Default)]
struct Reset {
    ready: bool,
    paused: bool,
    pending: bool,
    sent: bool,
    acquire_pending: bool,
    map_after_acquire: bool,
    phase: MapPhase,
    opening_epoch: Option<CaptureEpoch>,
    confirmed: Option<CaptureEpoch>,
}

impl Reset {
    fn invalidate(&mut self, paused: bool) {
        self.paused = paused;
        self.pending = true;
        self.acquire_pending = false;
        self.clear_opening();
    }

    fn clear_opening(&mut self) {
        if let Some(epoch) = self.confirmed.take() { epoch.revoke(); }
        self.phase = MapPhase::Idle;
        self.map_after_acquire = false;
        if let Some(epoch) = self.opening_epoch.take() {
            epoch.revoke();
        }
    }

    fn opening_press(&mut self, code: u8, epoch: Option<&CaptureEpoch>) {
        if ![Key::Guide as u8, Key::Quick as u8, Key::Keyboard as u8].contains(&code) {
            return;
        }
        let Some(epoch) = epoch.filter(|e| e.is_live()) else { return };
        if self.opening_epoch.as_ref().is_none_or(|old| !Arc::ptr_eq(&old.0, &epoch.0)) {
            // A host-initiated ACQUIRE may already have mapped before its
            // first button exposes the epoch. Do not retire a mapped grab early.
            if self.phase != MapPhase::Mapped || self.opening_epoch.is_some() {
                self.phase = MapPhase::BeforeMap;
            }
            self.opening_epoch = Some(epoch.clone());
        }
    }

    fn request_acquire(&mut self) {
        if !self.paused {
            self.confirmed = None;
            self.acquire_pending = true;
            self.phase = MapPhase::BeforeMap;
        }
    }

    fn cancel_before_map(&mut self) -> bool {
        if std::mem::take(&mut self.phase) != MapPhase::BeforeMap { return false; }
        self.acquire_pending = false;
        self.clear_opening();
        // No mapped layer exists to drain. RESYNC itself revokes capture
        // and establishes a fresh input fence. Appending RETIRE behind an
        // in-flight fence would leave the guard ignoring the next Guide.
        if self.ready && !self.paused && !self.sent {
            self.pending = true;
        }
        true
    }

    fn mapped(&mut self) -> bool {
        if self.acquire_pending {
            // A host can map its first frame while waiting for INVALIDATED.
            self.map_after_acquire = true;
            return false;
        }
        if !self.accepts() { return false; }
        self.phase = MapPhase::Mapped;
        true
    }

    fn command(&mut self) -> Option<u8> {
        if !self.ready || self.sent {
            return None;
        }
        if self.pending {
            self.pending = false;
            self.sent = true;
            return Some(if self.paused { plumber::PAUSE } else { plumber::RESYNC });
        }
        if self.acquire_pending && !self.paused {
            self.acquire_pending = false;
            return Some(plumber::ACQUIRE);
        }
        if self.map_after_acquire && !self.paused {
            self.map_after_acquire = false;
            self.phase = MapPhase::Mapped;
            return Some(plumber::MAPPED);
        }
        None
    }

    fn accepts(&self) -> bool {
        self.ready && !self.paused && !self.pending && !self.sent
    }
}

pub(super) fn enabled() -> bool {
    env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && env::var("AURORA_MENU_CONTROLLER").as_deref() == Ok("1")
        && env::var_os("AURORA_WAYLAND_PROBE").is_none()
        && env::var_os("AURORA_ISOLATED_PROBE").is_none()
        && env::var_os("WAYLAND_DISPLAY").is_some()
        && !env::args_os().any(|arg| arg == "--demo")
}

pub(crate) fn guard() -> Result<()> {
    if !enabled() {
        return Err("dedicated session required".into());
    }
    let parent = parent_id();
    if parent <= 1 || !crate::odin_controller::same_parent(parent, &Path::new("/proc").join(parent.to_string()))? {
        return Err("missing Aurora parent".into());
    }
    let channel = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    channel.set_nonblocking(true)?;
    let mut bytes = [0; 12];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let tag = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut channel = tokio::net::UnixStream::from_std(channel)?;
            if channel.peer_cred()?.pid() != Some(parent as i32) {
                return Err("unverified control socket".into());
            }
            let mut term = signal(SignalKind::terminate())?;
            let mut intr = signal(SignalKind::interrupt())?;
            let mut hangup = signal(SignalKind::hangup())?;
            // Handlers stay installed until the rollback is complete.
            let mut lease = timeout(Duration::from_secs(4), async {
                Lease::new(zbus::Connection::system().await?, &tag).await
            })
            .await??;
            timeout(Duration::from_secs(3), lease.handshake(&mut channel, &tag)).await??;
            let result = tokio::select! {
                result=lease.run(channel)=>result,
                _=term.recv()=>Ok(()),
                _=intr.recv()=>Ok(()),
                _=hangup.recv()=>Ok(()),
            };
            timeout(Duration::from_secs(4), lease.restore()).await??;
            result
        })
}

impl Bridge {
    pub fn start(ctx: &egui::Context) -> Result<Self> {
        if !enabled() {
            return Err("menu control is not enabled".into());
        }
        let (socket, child) = UnixStream::pair()?;
        socket.set_write_timeout(Some(COMMAND_WRITE_TIMEOUT))?;
        let mut receiver = socket.try_clone()?;
        let (tx, events) = mpsc::sync_channel(64);
        let lost = Arc::new(AtomicBool::new(false));
        let reader_lost = lost.clone();
        let pause_sync = PauseSync::new_active();
        let reader_pause_sync = Arc::clone(&pause_sync);
        let wake = Wake::new(ctx);
        let mut cmd = Command::new(env::current_exe()?);
        cmd.arg("--odin-menu-guard")
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null());
        std::thread::Builder::new().name("odin-menu-input".into()).spawn(move || {
            match cmd.spawn() {
                Ok(mut process) => {
                    drop(cmd);
                    let mut receipt = match plumber::Receipt::accept(&mut receiver) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            eprintln!("aurora-menu-input: {e}");
                            let _ = receiver.shutdown(std::net::Shutdown::Write);
                            None
                        }
                    };
                    let mut buf = [0];
                    let mut sending = receipt.is_some() && tx.try_send(Event::Ready).is_ok();
                    if sending {
                        reader_pause_sync.notify_control();
                        wake.request();
                    } else {
                        reader_lost.store(true, Ordering::Release);
                        reader_pause_sync.notify_ended();
                        let _ = receiver.shutdown(std::net::Shutdown::Write);
                    }
                    let mut capture = None;
                    // The exact capture owns one packet for its original
                    // publication, not for whatever game or mode is active later.
                    let mut replay_hold = ReplayGuardHold::default();
                    let mut shot_hold = ShotGuardHold::default();
                    while receiver.read_exact(&mut buf).is_ok() {
                        let code = buf[0];
                        if receipt.as_mut().is_some_and(|r| r.update(code)) {
                            let _ = step_guard_screenshot_byte(
                                &mut capture,
                                &mut shot_hold,
                                code,
                                crate::overlay::shot_route::guard_hold_publication,
                                crate::overlay::shot_route::capture_guard_pad_stamp,
                            );
                            if code == plumber::TAKING {
                                replay_hold.taking(super::super::guard_replay_publication());
                            }
                            if sending && code == plumber::RELEASED {
                                // The layer may still be waiting for Hidden/Closed.
                                wake.request();
                            }
                            continue;
                        }
                        if !sending {
                            continue;
                        }
                        let event = if code == plumber::CAPTURED {
                            let Some(epoch) = capture.as_ref().filter(|e| e.is_live()) else { continue };
                            Event::Captured(epoch.clone())
                        } else if code == plumber::INVALIDATED {
                            let _ = step_guard_screenshot_byte(
                                &mut capture,
                                &mut shot_hold,
                                code,
                                crate::overlay::shot_route::guard_hold_publication,
                                crate::overlay::shot_route::capture_guard_pad_stamp,
                            );
                            Event::Invalidated
                        } else if code == Key::Keyboard as u8
                            && !capture.as_ref().is_some_and(CaptureEpoch::is_live)
                        {
                            // Never route a direct OSK without the guard's preceding TAKING.
                            continue;
                        } else if code == Key::SaveClip as u8 {
                            // Spend even a refused edge. A late report may
                            // neither borrow a new publication nor replay this hold.
                            let queued = replay_hold.take(capture.as_ref().is_some_and(CaptureEpoch::is_live))
                                .and_then(super::super::capture_guard_replay_queue_stamp);
                            Event::Replay(queued, capture.clone())
                        } else if code == Key::Screenshot as u8 {
                            step_guard_screenshot_byte(
                                &mut capture,
                                &mut shot_hold,
                                code,
                                crate::overlay::shot_route::guard_hold_publication,
                                crate::overlay::shot_route::capture_guard_pad_stamp,
                            ).expect("screenshot byte yields Event::Screenshot")
                        } else if decode(code, false).is_some() {
                            // A Press follows successful capture on the ordered guard socket.
                            Event::Press(code, capture.clone())
                        } else {
                            continue;
                        };
                        let is_reset_receipt = matches!(&event, Event::Invalidated);
                        if tx.try_send(event).is_err() {
                            // Keep draining ownership notifications, even if
                            // the UI has gone away during an in-flight write.
                            observe_capture(&mut capture, plumber::RELEASED);
                            shot_hold.clear();
                            reader_lost.store(true, Ordering::Release);
                            reader_pause_sync.notify_ended();
                            sending = false;
                            let _ = receiver.shutdown(std::net::Shutdown::Write);
                            wake.request();
                            continue;
                        }
                        if is_reset_receipt {
                            // A woken PAUSE waiter must be able to drain the receipt.
                            reader_pause_sync.notify_control();
                        }
                        wake.request();
                    }
                    observe_capture(&mut capture, plumber::RELEASED);
                    shot_hold.clear();
                    reader_lost.store(true, Ordering::Release);
                    reader_pause_sync.notify_ended();
                    wake.request(); // close any live route before waiting for recovery
                    let needs_rescue = match process.wait() {
                        Ok(status) => !status.success() || receipt.as_ref().is_some_and(plumber::Receipt::owns_mode),
                        Err(_) => true,
                    };
                    if needs_rescue
                        && let Some(receipt) = receipt
                    {
                        if let Err(e) = receipt.rescue() {
                            eprintln!("aurora-menu-input: emergency restore: {e}");
                        }
                    }
                }
                Err(e) => eprintln!("aurora-menu-input: {e}"),
            }
            // A full queue cannot take Ended. Drop the sender before waking
            // so the UI can still observe disconnection after draining it.
            reader_pause_sync.notify_ended();
            let _ = tx.try_send(Event::Ended);
            drop(tx);
            wake.request();
        })?;
        Ok(Self { events, socket, reset: Reset::default(), lost, pause_sync: Some(pause_sync) })
    }

    pub(super) fn invalidate(&mut self, paused: bool) {
        self.reset.invalidate(paused);
        let Some(sync) = self.pause_sync.clone().filter(|_| paused) else {
            self.flush_reset();
            return;
        };
        let deadline = Instant::now() + PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT;
        if self.confirm_pause_until(&sync, deadline) == Err(PauseWait::TimedOut) {
            eprintln!(
                "aurora-menu-input: pre-sleep PAUSE confirmation timed out after {} ms",
                PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT.as_millis()
            );
        }
    }

    fn confirm_pause_until(
        &mut self,
        sync: &PauseSync,
        deadline: Instant,
    ) -> std::result::Result<(), PauseWait> {
        loop {
            // Take the wake sequence before dequeuing, so publication between
            // an empty queue and waiting cannot be missed. A wake is not a
            // receipt: only the ordered Invalidated event can retire a reset.
            let before = sync.snapshot_seq();
            loop {
                if self.lost.load(Ordering::Acquire) {
                    return Err(PauseWait::Ended);
                }
                if Instant::now() >= deadline {
                    return Err(PauseWait::TimedOut);
                }
                match self.events.try_recv() {
                    Ok(Event::Ready) if !self.reset.ready => self.reset.ready = true,
                    Ok(Event::Invalidated) if self.reset.sent => self.reset.sent = false,
                    // PAUSE revoked the capture; never dispatch queued input here.
                    Ok(Event::Captured(_) | Event::Press(..) | Event::Replay(..) | Event::Screenshot(..)) => {}
                    Ok(Event::Ended) | Err(mpsc::TryRecvError::Disconnected) => return Err(PauseWait::Ended),
                    Err(mpsc::TryRecvError::Empty) => break,
                    // Malformed controls fail closed, without overtaking a reset.
                    Ok(Event::Ready | Event::Invalidated) => {
                        self.lost.store(true, Ordering::Release);
                        let _ = self.socket.shutdown(std::net::Shutdown::Write);
                        return Err(PauseWait::Ended);
                    }
                }
            }
            if !self.reset.pending && !self.reset.sent {
                return Ok(());
            }
            // Flush only after draining the previous receipt. Reserve the
            // socket's bounded write time out of the same total PAUSE budget.
            if self.reset.ready && !self.reset.sent {
                if deadline.saturating_duration_since(Instant::now()) <= COMMAND_WRITE_TIMEOUT {
                    return Err(PauseWait::TimedOut);
                }
                self.flush_reset();
                if self.lost.load(Ordering::Acquire) {
                    return Err(PauseWait::Ended);
                }
            }
            sync.wait_for_control(before, deadline)?;
        }
    }

    pub(super) fn acquire(&mut self) {
        self.reset.request_acquire();
        self.flush_reset();
    }

    fn flush_reset(&mut self) {
        while let Some(command) = self.reset.command() {
            self.write_command(command);
        }
    }

    pub(super) fn accepts_capture(&self, capture: &CaptureEpoch) -> bool {
        self.reset.accepts() && !self.lost.load(Ordering::Acquire) && capture.is_live()
    }

    pub(super) fn navigation(&self, game: (u64, u32, u64), opening: Option<&CaptureEpoch>) -> Option<crate::odin_layer::Navigation> {
        let proof = self.reset.confirmed.as_ref()?;
        if self.reset.phase != MapPhase::BeforeMap || !self.accepts_capture(proof)
            || opening.is_some_and(|e| !Arc::ptr_eq(&e.0, &proof.0))
        { return None; }
        Some(crate::odin_layer::Navigation::new(game, proof.0.clone()))
    }

    pub(super) fn next_scoped_press_with_direction(
        &mut self,
        swap: bool,
    ) -> std::result::Result<Option<(Press, Option<CaptureEpoch>, Option<super::super::ReplayQueueStamp>,
        Option<crate::overlay::shot_route::PadStamp>, bool)>, ()> {
        loop {
            match self.events.try_recv() {
                Ok(Event::Ended) => return Err(()),
                Ok(_) if self.lost.load(Ordering::Acquire) => continue,
                Ok(Event::Ready) if !self.reset.ready => self.reset.ready = true,
                Ok(Event::Invalidated) if self.reset.sent => self.reset.sent = false,
                Ok(Event::Captured(epoch)) => {
                    if self.accepts_capture(&epoch) { self.reset.confirmed = Some(epoch); }
                }
                Ok(Event::Press(code, capture)) if self.reset.accepts() => {
                    self.reset.opening_press(code, capture.as_ref());
                    let fresh = (code == Key::FreshLeft as u8 || code == Key::FreshRight as u8)
                        && capture.as_ref().is_some_and(|epoch| self.accepts_capture(epoch));
                    return Ok(decode(code, swap).map(|press| (press, capture, None, None, fresh)));
                }
                Ok(Event::Replay(queued, capture)) if self.reset.accepts() => {
                    self.reset.opening_press(Key::SaveClip as u8, capture.as_ref());
                    return Ok(Some((Press::SaveClip, capture, queued, None, false)));
                }
                Ok(Event::Screenshot(queued, capture)) if self.reset.accepts() => {
                    self.reset.opening_press(Key::Screenshot as u8, capture.as_ref());
                    return Ok(Some((Press::Screenshot, capture, None, queued, false)));
                }
                Ok(Event::Press(..) | Event::Replay(..) | Event::Screenshot(..)) => continue,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                _ => return Err(()),
            }
            self.flush_reset();
        }
    }

    #[cfg(test)]
    fn next_scoped_press(
        &mut self,
        swap: bool,
    ) -> std::result::Result<Option<(Press, Option<CaptureEpoch>, Option<super::super::ReplayQueueStamp>,
        Option<crate::overlay::shot_route::PadStamp>)>, ()> {
        self.next_scoped_press_with_direction(swap)
            .map(|result| result.map(|(press, capture, replay, shot, _)| (press, capture, replay, shot)))
    }

    #[cfg(test)]
    fn next_captured_press(&mut self, swap: bool) -> std::result::Result<Option<(Press, Option<CaptureEpoch>)>, ()> {
        self.next_scoped_press(swap).map(|result| result.map(|(press, capture, _, _)| (press, capture)))
    }

    #[cfg(test)]
    fn next_press(&mut self, swap: bool) -> std::result::Result<Option<Press>, ()> {
        self.next_captured_press(swap).map(|result| result.map(|(press, _)| press))
    }

    pub(super) fn finish_drawer(&mut self, resync: bool, was_closing: bool, drain_chord: bool) {
        if self.reset.cancel_before_map() {
            self.flush_reset();
            return;
        }
        if drain_chord {
            self.notify(plumber::RETIRE);
        }
        if resync {
            self.invalidate(false);
        } else if !was_closing && !drain_chord {
            self.notify(plumber::CLOSED);
        }
    }

    pub fn notify(&mut self, command: u8) {
        debug_assert!(matches!(
            command,
            plumber::MAPPED
                | plumber::ACK
                | plumber::CLOSED
                | plumber::PAUSE
                | plumber::RESYNC
                | plumber::RETIRE
                | plumber::ACQUIRE
        ));
        if matches!(command, plumber::RETIRE | plumber::CLOSED) {
            if self.reset.cancel_before_map() {
                self.flush_reset();
                return;
            }
            if !self.reset.accepts() { return; }
        }
        if command == plumber::MAPPED && !self.reset.mapped() { return; }
        self.write_command(command);
    }

    fn write_command(&mut self, command: u8) {
        if self.lost.load(Ordering::Acquire) { return; }
        if self.socket.write_all(&[command]).is_err() {
            self.reset.clear_opening();
            self.lost.store(true, Ordering::Release);
            let _ = self.socket.shutdown(std::net::Shutdown::Write);
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.reset.clear_opening();
        let _ = self.socket.shutdown(std::net::Shutdown::Write);
    }
}

pub(super) fn decode(code: u8, swap: bool) -> Option<Press> {
    let button = match code {
        k if k == Key::Guide as u8 => Press::Guide,
        k if k == Key::Quick as u8 => Press::QuickAccess,
        k if k == Key::South as u8 => if swap { Press::B } else { Press::A },
        k if k == Key::East as u8 => if swap { Press::A } else { Press::B },
        k if k == Key::North as u8 => Press::Y,
        k if k == Key::West as u8 => Press::X,
        k if k == Key::Up as u8 => Press::Move(Dir::Up),
        k if k == Key::Down as u8 => Press::Move(Dir::Down),
        k if k == Key::Left as u8 || k == Key::FreshLeft as u8 => Press::Move(Dir::Left),
        k if k == Key::Right as u8 || k == Key::FreshRight as u8 => Press::Move(Dir::Right),
        k if k == Key::L1 as u8 => Press::Lb,
        k if k == Key::R1 as u8 => Press::Rb,
        k if k == Key::L2 as u8 => Press::Lt,
        k if k == Key::R2 as u8 => Press::Rt,
        k if k == Key::L3 as u8 => Press::L3,
        k if k == Key::R3 as u8 => Press::R3,
        k if k == Key::Start as u8 => Press::Start,
        k if k == Key::Select as u8 => Press::B,
        k if k == Key::Keyboard as u8 => Press::ToggleOsk,
        k if k == Key::Screenshot as u8 => Press::Screenshot,
        k if k == Key::SaveClip as u8 => Press::SaveClip,
        _ => return None,
    };
    Some(button)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_press(code: u8) -> Event {
        Event::Press(code, None)
    }

    #[test]
    fn menu_navigation_needs_confirmed_live_capture_before_map() {
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        tx.send(Event::Ready).unwrap();
        bridge.next_press(false).unwrap();
        bridge.acquire();
        let epoch = CaptureEpoch::new();
        assert!(bridge.navigation((1, 42, 3), None).is_none());
        tx.send(Event::Captured(epoch.clone())).unwrap();
        bridge.next_press(false).unwrap();
        let ticket = bridge.navigation((1, 42, 3), Some(&epoch)).unwrap();
        assert!(ticket.live());
        assert!(bridge.navigation((1, 42, 3), Some(&CaptureEpoch::new())).is_none());
        bridge.notify(plumber::MAPPED);
        assert!(bridge.navigation((1, 42, 3), None).is_none());
        bridge.invalidate(false);
        assert!(!ticket.live());
    }

    #[test]
    fn capture_release_revokes_delivered_and_queued_presses_across_a_new_take() {
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        tx.send(Event::Ready).unwrap();
        let mut current = None;
        observe_capture(&mut current, plumber::TAKING);
        tx.send(Event::Press(Key::Keyboard as u8, current.clone())).unwrap();
        tx.send(Event::Press(Key::Keyboard as u8, current.clone())).unwrap();
        let (press, delivered) = bridge.next_captured_press(false).unwrap().unwrap();
        assert_eq!(press, Press::ToggleOsk);
        let delivered = delivered.unwrap();
        assert!(bridge.accepts_capture(&delivered));

        observe_capture(&mut current, plumber::RELEASED);
        observe_capture(&mut current, plumber::TAKING);
        assert!(!bridge.accepts_capture(&delivered));
        let (_press, queued) = bridge.next_captured_press(false).unwrap().unwrap();
        assert!(!bridge.accepts_capture(&queued.unwrap()));
        let next = current.as_ref().unwrap().clone();
        assert!(bridge.accepts_capture(&next));
        observe_capture(&mut current, plumber::INVALIDATED);
        assert!(!bridge.accepts_capture(&next));
    }

    #[test]
    fn g10_bridge_resync_rearms_acquire_after_pre_map_retire() {
        // Pure transitions: no timing, device, socket or InputPlumber needed.
        let mut r = Reset { ready: true, ..Reset::default() };
        let old = CaptureEpoch::new();
        r.opening_press(Key::Keyboard as u8, Some(&old));
        assert!(r.cancel_before_map());
        assert!(!old.is_live());
        assert_eq!(r.command(), Some(plumber::RESYNC));
        assert!(!r.accepts());

        // An unsent acquire/mapped pair is cancelled by pre-map close,
        // without RETIRE overtaking the fence or resurrecting an old epoch.
        r.request_acquire();
        assert!(!r.mapped());
        assert!(r.cancel_before_map());
        r.sent = false; // INVALIDATED
        assert_eq!(r.command(), None);
        assert!(r.accepts());

        r.invalidate(true);
        assert_eq!(r.command(), Some(plumber::PAUSE));
        r.request_acquire(); // ignored in PAUSE
        r.invalidate(false);
        r.request_acquire(); // new generation, waits for both replies
        assert!(!r.mapped());
        assert_eq!(r.command(), None);
        r.sent = false; // acknowledgement of PAUSE
        assert_eq!(r.command(), Some(plumber::RESYNC));
        assert_eq!(r.command(), None);
        r.sent = false; // acknowledgement of RESYNC
        assert_eq!(r.command(), Some(plumber::ACQUIRE));
        assert_eq!(r.command(), Some(plumber::MAPPED));
        assert_eq!(r.command(), None);
        let host_epoch = CaptureEpoch::new();
        r.opening_press(Key::Guide as u8, Some(&host_epoch));
        assert!(!r.cancel_before_map()); // already mapped before the first button
        host_epoch.revoke();
        let fresh = CaptureEpoch::new();
        r.opening_press(Key::Guide as u8, Some(&fresh));
        assert!(r.accepts() && fresh.is_live() && !old.is_live());
        assert!(r.cancel_before_map());
        assert_eq!(r.command(), Some(plumber::RESYNC));
    }

    #[test]
    fn drawer_start_failures_send_retire_before_resync_only_for_the_chord_path() {
        for (was_closing, drain, expected) in [
            (true, true, vec![plumber::RETIRE, plumber::RESYNC]),
            (false, true, vec![plumber::RETIRE, plumber::RESYNC]),
            (false, false, vec![plumber::RESYNC]),
        ] {
            let (socket, mut guard) = UnixStream::pair().unwrap();
            guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let (tx, events) = mpsc::channel();
            let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
            tx.send(Event::Ready).unwrap();
            assert_eq!(bridge.next_press(false), Ok(None));
            bridge.finish_drawer(true, was_closing, drain);
            let mut seen = vec![0; expected.len()];
            guard.read_exact(&mut seen).unwrap();
            assert_eq!(seen, expected);
            guard.set_nonblocking(true).unwrap();
            assert_eq!(guard.read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }
    }

    #[test]
    fn handshake_and_each_reset_barrier_precede_new_presses() {
        let mut reset = Reset::default();
        reset.invalidate(true);
        assert_eq!(reset.command(), None);
        reset.ready = true;
        assert_eq!(reset.command(), Some(plumber::PAUSE));
        reset.invalidate(false);
        assert_eq!(reset.command(), None);
        assert!(!reset.accepts());
        reset.sent = false;
        assert_eq!(reset.command(), Some(plumber::RESYNC));
        assert!(!reset.accepts());
        reset.sent = false;
        assert!(reset.accepts());
        reset.invalidate(true);
        assert_eq!(reset.command(), Some(plumber::PAUSE));
        reset.sent = false;
        assert!(!reset.accepts());
    }
    #[test]
    fn channel_distinguishes_controls_from_input() {
        for swap in [false, true] {
            assert_eq!(decode(Key::Guide as u8, swap), Some(Press::Guide));
            assert_eq!(decode(Key::Quick as u8, swap), Some(Press::QuickAccess));
            assert_eq!(decode(Key::R1 as u8, swap), Some(Press::Rb));
            assert_eq!(decode(Key::Keyboard as u8, swap), Some(Press::ToggleOsk));
            assert_eq!(decode(Key::Screenshot as u8, swap), Some(Press::Screenshot));
            assert_eq!(decode(Key::SaveClip as u8, swap), Some(Press::SaveClip));
            assert_eq!(decode(Key::Select as u8, swap), Some(Press::B));
            assert_eq!(decode(Key::South as u8, swap), Some(if swap { Press::B } else { Press::A }));
            assert_eq!(decode(Key::East as u8, swap), Some(if swap { Press::A } else { Press::B }));
            assert_eq!(decode(plumber::CLOSED, swap), None);
            assert_eq!(decode(plumber::INVALIDATED, swap), None);
            assert_eq!(decode(plumber::RETIRE, swap), None);
            assert_eq!(decode(u8::MAX, swap), None);
        }
    }

    #[test]
    fn input_loss_drops_queued_confirmation_before_guard_rollback_ends() {
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::sync_channel(1);
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        tx.send(Event::Ready).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        tx.send(test_press(Key::South as u8)).unwrap();
        assert!(tx.try_send(Event::Ended).is_err());
        bridge.lost.store(true, Ordering::Release);
        assert_eq!(bridge.next_press(false), Ok(None));
        drop(tx);
        assert_eq!(bridge.next_press(false), Err(()));
    }

    #[test]
    fn queued_keys_wait_for_the_last_reset_and_end_is_preserved() {
        let (socket, mut guard) = UnixStream::pair().unwrap();
        guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        bridge.invalidate(true);
        tx.send(Event::Ready).unwrap();
        tx.send(test_press(Key::Guide as u8)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        let mut command = [0];
        guard.read_exact(&mut command).unwrap();
        assert_eq!(command, [plumber::PAUSE]);
        bridge.invalidate(false);
        tx.send(Event::Invalidated).unwrap();
        tx.send(test_press(Key::South as u8)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        guard.read_exact(&mut command).unwrap();
        assert_eq!(command, [plumber::RESYNC]);
        tx.send(Event::Invalidated).unwrap();
        tx.send(test_press(Key::Select as u8)).unwrap();
        assert_eq!(bridge.next_press(true), Ok(Some(Press::B)));
        bridge.invalidate(true);
        tx.send(Event::Ended).unwrap();
        assert_eq!(bridge.next_press(false), Err(()));
    }

    #[test]
    fn decode_exhaustive_byte_space_maps_all_keys_and_rejects_control_or_unknown_bytes() {
        for swap in [false, true] {
            let expected = [
                (Key::Guide as u8, Press::Guide),
                (Key::Quick as u8, Press::QuickAccess),
                (Key::South as u8, if swap { Press::B } else { Press::A }),
                (Key::East as u8, if swap { Press::A } else { Press::B }),
                (Key::North as u8, Press::Y),
                (Key::West as u8, Press::X),
                (Key::Up as u8, Press::Move(Dir::Up)),
                (Key::Down as u8, Press::Move(Dir::Down)),
                (Key::Left as u8, Press::Move(Dir::Left)),
                (Key::Right as u8, Press::Move(Dir::Right)),
                (Key::FreshLeft as u8, Press::Move(Dir::Left)),
                (Key::FreshRight as u8, Press::Move(Dir::Right)),
                (Key::L1 as u8, Press::Lb),
                (Key::L2 as u8, Press::Lt),
                (Key::L3 as u8, Press::L3),
                (Key::R1 as u8, Press::Rb),
                (Key::R2 as u8, Press::Rt),
                (Key::R3 as u8, Press::R3),
                (Key::Start as u8, Press::Start),
                (Key::Select as u8, Press::B),
                (Key::Keyboard as u8, Press::ToggleOsk),
                (Key::Screenshot as u8, Press::Screenshot),
                (Key::SaveClip as u8, Press::SaveClip),
            ];

            for (code, press) in expected {
                assert_eq!(decode(code, swap), Some(press), "code={code} swap={swap}");
            }

            let control_bytes = [
                plumber::MAPPED,
                plumber::ACK,
                plumber::CLOSED,
                plumber::PREPARED,
                plumber::TAKING,
                plumber::RELEASED,
                plumber::PAUSE,
                plumber::RESYNC,
                plumber::INVALIDATED,
                plumber::RETIRE,
                plumber::ACQUIRE,
            ];
            for ctrl in control_bytes {
                assert_eq!(decode(ctrl, swap), None, "control byte {ctrl} must not decode as Press");
            }

            for byte in 0u8..=u8::MAX {
                let is_known_key = expected.iter().any(|(k, _)| *k == byte);
                if !is_known_key {
                    assert_eq!(decode(byte, swap), None, "unknown byte {byte} must return None");
                }
            }
        }
    }

    #[test]
    fn m29zt_guard_direction_proof_requires_live_capture_without_changing_nav() {
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        let live = CaptureEpoch::new();
        let retired = CaptureEpoch::new();
        retired.revoke();
        tx.send(Event::Ready).unwrap();
        for (key, epoch, want) in [
            (Key::Right, Some(live.clone()), false),
            (Key::FreshRight, Some(retired), false),
            (Key::FreshRight, None, false),
            (Key::FreshRight, Some(live), true),
        ] {
            tx.send(Event::Press(key as u8, epoch)).unwrap();
            let (press, _, _, _, fresh) = bridge.next_scoped_press_with_direction(false).unwrap().unwrap();
            assert_eq!(press, Press::Move(Dir::Right));
            assert_eq!(fresh, want);
        }
    }

    #[test]
    fn w52_manual_clip_key_one_edge_per_actual_guard_capture_even_before_approval(){
        let mut edge = ReplayGuardHold::default();
        let a = CaptureEpoch::new();
        assert_eq!(edge.take(false), None);
        assert_eq!(edge.take(a.is_live()), None); // no publication observed at TAKING
        edge.taking(Some(1));
        assert_eq!(edge.take(a.is_live()), Some(1));
        assert_eq!(edge.take(a.is_live()), None);
        a.revoke();
        edge.taking(Some(2));
        assert_eq!(edge.take(a.is_live()), None);
        let b = CaptureEpoch::new();
        assert_eq!(edge.take(b.is_live()), None); // cannot rescue a revoked press
        edge.taking(Some(3));
        assert_eq!(edge.take(b.is_live()), Some(3));
        assert_eq!(edge.take(b.is_live()), None);
    }

    #[test]
    fn w37_guard_replay_keeps_queue_stamp_and_screenshot_distinct() {
        use crate::bigpicture::{ReplayQueueOwner, ReplayQueueTarget};
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        let mut owner = ReplayQueueOwner::default();
        owner.publish(Some(ReplayQueueTarget {
            scope: crate::bigpicture::system::recording::RecordingScope {
                account: 1, app_id: 2, session: 3, output: "synthetic".into(),
            },
            launch_epoch: 4, login_generation: 5, game_instance: 6,
        }));
        let old = owner.stamp(Instant::now()).unwrap();
        tx.send(Event::Ready).unwrap();
        tx.send(Event::Replay(Some(old.clone()), None)).unwrap();
        owner.publish(None);
        let shot = crate::overlay::shot_route::synthetic_pad_stamp(Instant::now());
        tx.send(Event::Screenshot(Some(shot), None)).unwrap();
        tx.send(test_press(Key::Screenshot as u8)).unwrap(); // unscoped legacy edge
        let (press, _, stamp, shot_stamp) = bridge.next_scoped_press(false).unwrap().unwrap();
        assert_eq!(press, Press::SaveClip);
        assert_eq!(stamp, Some(old)); // receiver does not rebind to current owner
        assert!(shot_stamp.is_none());
        let (press, _, stamp, shot_stamp) = bridge.next_scoped_press(false).unwrap().unwrap();
        assert_eq!(press, Press::Screenshot);
        assert!(stamp.is_none()); // distinct from original replay route
        assert_eq!(shot_stamp, Some(shot));
        let (press, _, stamp, shot_stamp) = bridge.next_scoped_press(false).unwrap().unwrap();
        assert_eq!(press, Press::Screenshot);
        assert!(stamp.is_none() && shot_stamp.is_none());
        tx.send(Event::Replay(None, None)).unwrap();
        let (press, _, stamp, shot_stamp) = bridge.next_scoped_press(false).unwrap().unwrap();
        assert_eq!(press, Press::SaveClip);
        assert!(stamp.is_none() && shot_stamp.is_none()); // unscoped edge only drains/releases, no save
    }

    #[test]
    fn next_press_handles_screenshot_osk_spurious_events_and_broken_pipe_fail_closed() {
        let (socket, guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge { socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None };

        // Presses before Ready are dropped.
        tx.send(test_press(Key::Screenshot as u8)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));

        // Ready enables press delivery.
        tx.send(Event::Ready).unwrap();
        tx.send(test_press(Key::Screenshot as u8)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(Some(Press::Screenshot)));

        tx.send(test_press(Key::SaveClip as u8)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(Some(Press::SaveClip)));

        tx.send(test_press(Key::Keyboard as u8)).unwrap();
        assert_eq!(bridge.next_press(true), Ok(Some(Press::ToggleOsk)));

        // Unrecognized packet byte yields Ok(None) rather than terminating the bridge.
        tx.send(test_press(0)).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));

        // Protocol violations (duplicate Ready or unexpected Invalidated while not resetting)
        // must fail closed with Err(()).
        tx.send(Event::Ready).unwrap();
        assert_eq!(bridge.next_press(false), Err(()));
        tx.send(Event::Invalidated).unwrap();
        assert_eq!(bridge.next_press(false), Err(()));

        // Broken peer socket causes notify() to mark lost=true and drop queued presses fail-closed.
        let (socket2, guard2) = UnixStream::pair().unwrap();
        let (tx2, events2) = mpsc::channel();
        let mut bridge2 = Bridge { socket: socket2, events: events2, reset: Reset::default(), lost: Arc::default(), pause_sync: None };
        tx2.send(Event::Ready).unwrap();
        assert_eq!(bridge2.next_press(false), Ok(None));
        drop(guard2);
        bridge2.notify(plumber::ACK);
        assert!(bridge2.lost.load(Ordering::Acquire));
        tx2.send(test_press(Key::Screenshot as u8)).unwrap();
        assert_eq!(bridge2.next_press(false), Ok(None));
        drop(guard);
    }

    #[test]
    fn pre_sleep_pause_confirms_invalidated_within_timeout_and_bounds_stall() {
        let (socket, mut guard) = UnixStream::pair().unwrap();
        guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let (tx, events) = mpsc::channel();
        let sync = PauseSync::new_active();
        let mut bridge = Bridge {
            socket,
            events,
            reset: Reset::default(),
            lost: Arc::default(),
            pause_sync: Some(sync.clone()),
        };
        tx.send(Event::Ready).unwrap();
        let reply = tx.clone();
        let worker_sync = sync.clone();
        let worker = std::thread::spawn(move || {
            let mut cmd = [0];
            guard.read_exact(&mut cmd).unwrap();
            assert_eq!(cmd, [plumber::PAUSE]);
            reply.send(Event::Invalidated).unwrap();
            worker_sync.notify_control();
            guard
        });
        bridge.invalidate(true);
        let _guard = worker.join().unwrap();
        assert!(bridge.reset.ready && bridge.reset.paused);
        assert!(!bridge.reset.pending && !bridge.reset.sent);

        // A fresh PAUSE with no receipt spends only its remaining deadline.
        bridge.reset.invalidate(true);
        let deadline = Instant::now() + Duration::from_millis(40);
        assert_eq!(bridge.confirm_pause_until(&sync, deadline), Err(PauseWait::TimedOut));
        assert!(Instant::now() >= deadline);
        assert!(bridge.reset.sent, "a timeout does not fabricate a receipt");

        // EOF/overflow releases a waiter before guard recovery has finished.
        // Keep the event sender alive, as the real reader does during rollback.
        let exit_sync = sync.clone();
        let worker = std::thread::spawn(move || exit_sync.notify_ended());
        assert_eq!(
            bridge.confirm_pause_until(&sync, Instant::now() + PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT),
            Err(PauseWait::Ended),
        );
        worker.join().unwrap();
        assert!(bridge.reset.sent);
        drop(tx);
    }

    #[test]
    fn m29h_pre_sleep_pause_flushes_and_confirms_after_inflight_resync() {
        for queued in [true, false] {
            let (socket, mut guard) = UnixStream::pair().unwrap();
            guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let (tx, events) = mpsc::channel();
            let sync = PauseSync::new_active();
            let mut bridge = Bridge {
                socket,
                events,
                reset: Reset::default(),
                lost: Arc::default(),
                pause_sync: Some(sync.clone()),
            };
            tx.send(Event::Ready).unwrap();
            bridge.next_press(false).unwrap();
            bridge.invalidate(false);
            let mut cmd = [0];
            guard.read_exact(&mut cmd).unwrap();
            assert_eq!(cmd, [plumber::RESYNC]);
            bridge.acquire();
            assert!(bridge.reset.acquire_pending);

            if queued {
                tx.send(Event::Invalidated).unwrap();
                sync.notify_control();
            }
            let reply = tx.clone();
            let worker = std::thread::spawn(move || {
                if !queued {
                    guard.set_read_timeout(Some(Duration::from_millis(15))).unwrap();
                    assert!(matches!(
                        guard.read_exact(&mut cmd).unwrap_err().kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ), "PAUSE overtook RESYNC");
                    guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                    reply.send(Event::Invalidated).unwrap();
                    sync.notify_control();
                }
                guard.read_exact(&mut cmd).unwrap();
                assert_eq!(cmd, [plumber::PAUSE]);
                reply.send(test_press(Key::Guide as u8)).unwrap();
                reply.send(Event::Invalidated).unwrap();
                sync.notify_control();
                guard
            });
            bridge.invalidate(true);
            let mut guard = worker.join().unwrap();
            assert!(bridge.reset.paused && !bridge.reset.pending && !bridge.reset.sent);
            assert!(!bridge.reset.acquire_pending);
            assert_eq!(bridge.next_press(false), Ok(None));
            guard.set_nonblocking(true).unwrap();
            assert_eq!(guard.read(&mut cmd).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }

        // If the previous receipt stalls, do not put PAUSE on the wire
        // in parallel or discard its pending intent.
        let (socket, mut guard) = UnixStream::pair().unwrap();
        guard.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let (tx, events) = mpsc::channel();
        let sync = PauseSync::new_active();
        let mut bridge = Bridge {
            socket,
            events,
            reset: Reset::default(),
            lost: Arc::default(),
            pause_sync: Some(sync.clone()),
        };
        tx.send(Event::Ready).unwrap();
        bridge.next_press(false).unwrap();
        bridge.invalidate(false);
        let mut cmd = [0];
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::RESYNC]);
        bridge.reset.invalidate(true);
        let deadline = Instant::now() + Duration::from_millis(40);
        assert_eq!(bridge.confirm_pause_until(&sync, deadline), Err(PauseWait::TimedOut));
        assert!(Instant::now() >= deadline);
        assert!(bridge.reset.pending && bridge.reset.sent);
        guard.set_nonblocking(true).unwrap();
        assert_eq!(guard.read(&mut cmd).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        drop(tx);
    }

    #[test]
    fn programmatic_acquire_waits_for_ready_and_resync_and_cancels_on_pause_or_retire() {
        let (socket, mut guard) = UnixStream::pair().unwrap();
        guard.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge {
            socket,
            events,
            reset: Reset::default(),
            lost: Arc::default(),
            pause_sync: None,
        };

        // ACQUIRE before Event::Ready must not be written ahead of the receipt handshake.
        bridge.acquire();
        let mut cmd = [0];
        assert!(guard.read_exact(&mut cmd).is_err());

        // Event::Ready flushes the queued ACQUIRE command.
        tx.send(Event::Ready).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::ACQUIRE]);

        // Steady-state acquire writes immediately.
        bridge.acquire();
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::ACQUIRE]);

        // Acquire while RESYNC is in flight waits for Event::Invalidated, then flushes ACQUIRE.
        bridge.invalidate(false);
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::RESYNC]);
        bridge.acquire();
        assert!(guard.read_exact(&mut cmd).is_err());
        tx.send(Event::Invalidated).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::ACQUIRE]);

        // Paused bridge ignores acquire requests; RETIRE cancels any queued acquire.
        let sync = PauseSync::new_active();
        bridge.pause_sync = Some(sync.clone());
        let reply = tx.clone();
        let pause = std::thread::spawn(move || {
            let mut cmd = [0];
            guard.read_exact(&mut cmd).unwrap();
            assert_eq!(cmd, [plumber::PAUSE]);
            reply.send(Event::Invalidated).unwrap();
            sync.notify_control();
            guard
        });
        bridge.invalidate(true);
        let mut guard = pause.join().unwrap();
        assert!(!bridge.reset.sent);
        bridge.acquire();
        assert_eq!(bridge.next_press(false), Ok(None));
        assert!(guard.read_exact(&mut cmd).is_err());

        bridge.invalidate(false);
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::RESYNC]);
        bridge.acquire();
        bridge.notify(plumber::RETIRE);
        // The outstanding RESYNC already fences the cancelled, unsent ACQUIRE.
        // Writing RETIRE after that fence would disable the next physical press.
        assert!(guard.read_exact(&mut cmd).is_err());
        tx.send(Event::Invalidated).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));
        assert!(guard.read_exact(&mut cmd).is_err());
    }

    #[test]
    fn w53_guard_screenshot_binds_route_at_taking_and_never_retargets() {
        use crate::overlay::shot_route::{Identity, TestRoute};
        let game_a = Identity {
            owner: 11, login: 12, app: 101, revision: 14,
            login_generation: 15, game_instance: 16, include_ui: false,
        };
        let game_b = Identity {
            app: 202, revision: 24, game_instance: 26, ..game_a
        };
        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge {
            socket, events, reset: Reset::default(), lost: Arc::default(), pause_sync: None,
        };
        tx.send(Event::Ready).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));

        let mut route = TestRoute::new();
        let mut capture = None;
        let mut hold = ShotGuardHold::default();
        let mut now = Instant::now();
        let mut admitted_a = 0usize;
        let mut admitted_b = 0usize;
        let mut total_admitted = 0usize;

        // Drive synthetic bridge bytes through the real byte-step logic and
        // Bridge::next_scoped_press, counting admissions with a fake consumer.
        let feed = |code: u8,
                    now: Instant,
                    route: &mut TestRoute,
                    capture: &mut Option<CaptureEpoch>,
                    hold: &mut ShotGuardHold,
                    bridge: &mut Bridge,
                    tx: &mpsc::Sender<Event>,
                    admitted_a: &mut usize,
                    admitted_b: &mut usize,
                    total_admitted: &mut usize| {
            let taking_hold = (code == plumber::TAKING).then(|| route.guard_hold(now)).flatten();
            let event = step_guard_screenshot_byte(
                capture,
                hold,
                code,
                || taking_hold,
                |h| route.stamp_guard_hold(h, now),
            );
            if let Some(event) = event {
                tx.send(event).unwrap();
                if let Some((press, epoch, _, stamp)) = bridge.next_scoped_press(false).unwrap() {
                    assert_eq!(press, Press::Screenshot);
                    let epoch_live = epoch.as_ref().is_some_and(|e| bridge.accepts_capture(e));
                    if epoch_live && let Some(stamp) = stamp && route.admit(stamp, now) {
                        *total_admitted += 1;
                        if route.pending(now) == Some(game_a) {
                            *admitted_a += 1;
                        } else if route.pending(now) == Some(game_b) {
                            *admitted_b += 1;
                        }
                        route.finish_pending(now);
                    }
                }
            }
        };

        // 1. No initial ticket at TAKING: even if ROOT later publishes A, RB admits 0.
        feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        now += Duration::from_millis(10);
        route.publish(Some(game_a), now);
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (0, 0, 0));
        feed(plumber::RELEASED, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);

        // 2. A -> A admits A once; late duplicate RB in the same capture admits 0.
        now += Duration::from_millis(10);
        route.publish(Some(game_a), now);
        feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        now += Duration::from_millis(20);
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
        now += Duration::from_millis(10);
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
        feed(plumber::RELEASED, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);

        // 3. A -> B during one still-live capture: never retargets to B (0 admissions).
        now += Duration::from_millis(10);
        route.publish(Some(game_a), now);
        feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        now += Duration::from_millis(10);
        route.publish(Some(game_b), now);
        now += Duration::from_millis(10);
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
        feed(plumber::RELEASED, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);

        // 4. A -> B -> A and A -> None -> A: route generation changed, 0 admissions.
        for intermediate in [Some(game_b), None] {
            now += Duration::from_millis(10);
            route.publish(Some(game_a), now);
            feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
            now += Duration::from_millis(5);
            route.publish(intermediate, now);
            now += Duration::from_millis(5);
            route.publish(Some(game_a), now);
            feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
            assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
            feed(plumber::RELEASED, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
        }

        // 5. TAKING never extends ROOT_TTL.
        now += Duration::from_millis(10);
        route.publish(Some(game_a), now);
        feed(plumber::TAKING, now + Duration::from_millis(200), &mut route, &mut capture, &mut hold,
            &mut bridge, &tx, &mut admitted_a, &mut admitted_b, &mut total_admitted);
        now += TestRoute::ROOT_TTL;
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
        feed(plumber::RELEASED, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);

        // 6. After RELEASED or INVALIDATED: late RB admits 0.
        for end_byte in [plumber::RELEASED, plumber::INVALIDATED] {
            now += Duration::from_millis(10);
            route.publish(Some(game_a), now);
            feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
            if end_byte == plumber::INVALIDATED {
                bridge.reset.sent = true;
            }
            feed(end_byte, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
            now += Duration::from_millis(5);
            feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
                &mut admitted_a, &mut admitted_b, &mut total_admitted);
            assert_eq!((admitted_a, admitted_b, total_admitted), (1, 0, 1));
        }

        // 7. New complete gesture for B succeeds once; duplicate still admits 0.
        now += Duration::from_millis(10);
        route.publish(Some(game_b), now);
        feed(plumber::TAKING, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        now += Duration::from_millis(15);
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 1, 2));
        feed(Key::Screenshot as u8, now, &mut route, &mut capture, &mut hold, &mut bridge, &tx,
            &mut admitted_a, &mut admitted_b, &mut total_admitted);
        assert_eq!((admitted_a, admitted_b, total_admitted), (1, 1, 2));
    }

    #[test]
    fn w56w_guard_shot_fifo_release_switch_and_failed_retry() {
        use super::super::gate::{Gate, Step};
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        use crate::overlay::shot_route::{Identity, PadStamp, TestRoute};

        let (socket, _guard) = UnixStream::pair().unwrap();
        let (tx, events) = mpsc::channel();
        let mut bridge = Bridge {
            socket,
            events,
            reset: Reset::default(),
            lost: Arc::default(),
            pause_sync: None,
        };
        tx.send(Event::Ready).unwrap();
        assert_eq!(bridge.next_press(false), Ok(None));

        let original = Identity {
            owner: 11,
            login: 12,
            app: 42,
            revision: 14,
            login_generation: 15,
            game_instance: 16,
            include_ui: false,
        };
        let reopened = Identity { game_instance: 17, ..original };
        let mut route = TestRoute::new();
        let mut capture = None;
        let mut hold = ShotGuardHold::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);

        let feed = |route: &mut TestRoute,
                    capture: &mut Option<CaptureEpoch>,
                    hold: &mut ShotGuardHold,
                    byte,
                    now| {
            let publication = (byte == plumber::TAKING).then(|| route.guard_hold(now)).flatten();
            if let Some(event) = step_guard_screenshot_byte(capture, hold, byte, || publication,
                |binding| route.stamp_guard_hold(binding, now))
            {
                tx.send(event).unwrap();
            }
        };
        let read_shot = |bridge: &mut Bridge| -> (CaptureEpoch, Option<PadStamp>) {
            let (press, epoch, replay, shot) = bridge.next_scoped_press(false).unwrap().unwrap();
            assert_eq!(press, Press::Screenshot);
            assert!(replay.is_none());
            (epoch.unwrap(), shot)
        };

        route.publish(Some(original), t);
        let mut gate = Gate::default();
        assert_eq!(gate.event("ui_guide", 1.0, t), Step::Acquire);
        feed(&mut route, &mut capture, &mut hold, plumber::TAKING, t);
        let Step::Key(key) = gate.event("ui_r1", 1.0, at(10)) else { panic!("first chord missing") };
        assert_eq!(key, Key::Screenshot);
        feed(&mut route, &mut capture, &mut hold, key as u8, at(10));
        assert_eq!(gate.event("ui_r1", 1.0, t + CHORD_DEBOUNCE + Duration::from_millis(20)), Step::Ignore);
        // Also cover a duplicate already on the transport, independent of Gate.
        feed(&mut route, &mut capture, &mut hold, key as u8, at(205));
        assert_eq!(gate.event("ui_r1", 0.0, at(210)), Step::Ignore);
        assert_eq!(gate.event("ui_guide", 0.0, at(215)), Step::Release);
        feed(&mut route, &mut capture, &mut hold, plumber::RELEASED, at(215));
        feed(&mut route, &mut capture, &mut hold, plumber::TAKING, at(220));
        let (released, previously_stamped) = read_shot(&mut bridge);
        assert!(previously_stamped.is_some(), "edge had been stamped before release");
        assert!(!bridge.accepts_capture(&released), "a new take cannot authenticate the queued old edge");
        let (repeated, duplicate) = read_shot(&mut bridge);
        assert!(!bridge.accepts_capture(&repeated));
        assert!(duplicate.is_none());
        assert!(route.pending(at(220)).is_none());

        // While the capture is live, ROOT itself rejects a stamped edge after
        // foreground/QAM retired the route and the same AppID started again.
        feed(&mut route, &mut capture, &mut hold, key as u8, at(225));
        route.publish(None, at(226));
        route.publish(Some(reopened), at(227));
        let (live, old_session_stamp) = read_shot(&mut bridge);
        assert!(bridge.accepts_capture(&live));
        assert!(!route.admit(old_session_stamp.unwrap(), at(228)));
        assert!(route.pending(at(228)).is_none());

        // An ordinary right-shoulder tap and the QAM/OSK/replay edges retain
        // their distinct Press kinds; none can be mistaken for a screenshot.
        for (code, expected) in [(Key::R1, Press::Rb), (Key::Guide, Press::Guide),
            (Key::Quick, Press::QuickAccess), (Key::Keyboard, Press::ToggleOsk)]
        {
            tx.send(Event::Press(code as u8, capture.clone())).unwrap();
            let (press, epoch, replay, shot) = bridge.next_scoped_press(false).unwrap().unwrap();
            assert_eq!(press, expected);
            assert!(bridge.accepts_capture(&epoch.unwrap()));
            assert!(replay.is_none() && shot.is_none());
        }
        tx.send(Event::Replay(None, capture.clone())).unwrap();
        let (press, _, replay, shot) = bridge.next_scoped_press(false).unwrap().unwrap();
        assert_eq!(press, Press::SaveClip);
        assert!(replay.is_none() && shot.is_none());

        let mut fresh_edge = |route: &mut TestRoute, bridge: &mut Bridge, capture: &mut Option<CaptureEpoch>,
                              hold: &mut ShotGuardHold, ms| {
            feed(route, capture, hold, plumber::RELEASED, at(ms));
            assert_eq!(gate.event("ui_guide", 1.0, at(ms + 1)), Step::Acquire);
            feed(route, capture, hold, plumber::TAKING, at(ms + 1));
            let Step::Key(key) = gate.event("ui_r1", 1.0, at(ms + 2)) else { panic!("fresh chord missing") };
            assert_eq!(key, Key::Screenshot);
            feed(route, capture, hold, key as u8, at(ms + 2));
            let (epoch, stamp) = read_shot(bridge);
            assert!(bridge.accepts_capture(&epoch));
            assert_eq!(gate.event("ui_r1", 0.0, at(ms + 3)), Step::Ignore);
            assert_eq!(gate.event("ui_guide", 0.0, at(ms + 4)), Step::Release);
            // At this point the producer edge has already reached the consumer.
            feed(route, capture, hold, plumber::RELEASED, at(ms + 4));
            stamp.unwrap()
        };
        let first = fresh_edge(&mut route, &mut bridge, &mut capture, &mut hold, 250);
        assert!(route.admit(first, at(253)));
        let stamped_while_pending = fresh_edge(&mut route, &mut bridge, &mut capture, &mut hold, 450);
        assert_eq!(route.pending(at(453)), Some(reopened));
        route.finish_pending(at(454)); // exact request terminal; no capture worker or file
        assert!(!route.admit(stamped_while_pending, at(455)), "ending the failed request cannot replay a busy press");
        let retry = fresh_edge(&mut route, &mut bridge, &mut capture, &mut hold, 650);
        assert!(route.admit(retry, at(653)));
        assert_eq!(route.pending(at(653)), Some(reopened));
        assert_eq!(bridge.next_press(false), Ok(None));
    }
}
