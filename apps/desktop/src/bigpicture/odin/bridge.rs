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

#[derive(Default)]
struct PauseState {
    active: bool,
    invalidated_seq: u64,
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
                invalidated_seq: 0,
            }),
            cv: Condvar::new(),
        })
    }

    fn snapshot_seq(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).invalidated_seq
    }

    fn notify_invalidated(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.invalidated_seq = guard.invalidated_seq.wrapping_add(1);
        self.cv.notify_all();
    }

    fn notify_ended(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.active = false;
        self.cv.notify_all();
    }

    fn wait_confirmed(&self, before_seq: u64, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.active && guard.invalidated_seq == before_seq {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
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
        !guard.active || guard.invalidated_seq != before_seq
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
        socket.set_write_timeout(Some(Duration::from_millis(8)))?;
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
                        wake.request();
                    } else {
                        let _ = receiver.shutdown(std::net::Shutdown::Write);
                    }
                    let mut capture = None;
                    // The exact capture owns one packet for its original
                    // publication, not for whatever game or mode is active later.
                    let mut replay_hold = ReplayGuardHold::default();
                    while receiver.read_exact(&mut buf).is_ok() {
                        let code = buf[0];
                        if receipt.as_mut().is_some_and(|r| r.update(code)) {
                            observe_capture(&mut capture, code);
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
                            observe_capture(&mut capture, code);
                            reader_pause_sync.notify_invalidated();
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
                            Event::Screenshot(crate::overlay::shot_route::capture_pad_stamp(), capture.clone())
                        } else if decode(code, false).is_some() {
                            // A Press follows successful capture on the ordered guard socket.
                            Event::Press(code, capture.clone())
                        } else {
                            continue;
                        };
                        if tx.try_send(event).is_err() {
                            // Keep draining ownership notifications, even if
                            // the UI has gone away during an in-flight write.
                            observe_capture(&mut capture, plumber::RELEASED);
                            reader_lost.store(true, Ordering::Release);
                            sending = false;
                            let _ = receiver.shutdown(std::net::Shutdown::Write);
                            continue;
                        }
                        wake.request();
                    }
                    observe_capture(&mut capture, plumber::RELEASED);
                    reader_lost.store(true, Ordering::Release);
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
        let before_seq = if paused {
            self.pause_sync.as_ref().map(|sync| sync.snapshot_seq())
        } else {
            None
        };
        let was_sent = self.reset.sent;
        self.reset.invalidate(paused);
        self.flush_reset();
        if paused
            && !was_sent
            && self.reset.sent
            && !self.lost.load(Ordering::Acquire)
            && let (Some(sync), Some(seq)) = (self.pause_sync.as_ref(), before_seq)
        {
            if !sync.wait_confirmed(seq, PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT) {
                eprintln!(
                    "aurora-menu-input: pre-sleep PAUSE confirmation timed out after {} ms",
                    PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT.as_millis()
                );
            }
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

    pub(super) fn next_scoped_press(
        &mut self,
        swap: bool,
    ) -> std::result::Result<Option<(Press, Option<CaptureEpoch>, Option<super::super::ReplayQueueStamp>,
        Option<crate::overlay::shot_route::PadStamp>)>, ()> {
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
                    return Ok(decode(code, swap).map(|press| (press, capture, None, None)));
                }
                Ok(Event::Replay(queued, capture)) if self.reset.accepts() => {
                    self.reset.opening_press(Key::SaveClip as u8, capture.as_ref());
                    return Ok(Some((Press::SaveClip, capture, queued, None)));
                }
                Ok(Event::Screenshot(queued, capture)) if self.reset.accepts() => {
                    self.reset.opening_press(Key::Screenshot as u8, capture.as_ref());
                    return Ok(Some((Press::Screenshot, capture, None, queued)));
                }
                Ok(Event::Press(..) | Event::Replay(..) | Event::Screenshot(..)) => continue,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                _ => return Err(()),
            }
            self.flush_reset();
        }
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
        k if k == Key::Left as u8 => Press::Move(Dir::Left),
        k if k == Key::Right as u8 => Press::Move(Dir::Right),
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
        let sync = PauseSync::new_active();
        let before = sync.snapshot_seq();
        let worker_sync = Arc::clone(&sync);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            worker_sync.notify_invalidated();
        });
        assert!(sync.wait_confirmed(before, PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT));
        handle.join().unwrap();

        // When the guard never replies, wait_confirmed returns false within the bound.
        let stalled_seq = sync.snapshot_seq();
        let started = Instant::now();
        assert!(!sync.wait_confirmed(stalled_seq, Duration::from_millis(25)));
        assert!(started.elapsed() >= Duration::from_millis(20));

        // Guard exit unblocks waiting immediately.
        let exit_sync = Arc::clone(&sync);
        let exit_handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            exit_sync.notify_ended();
        });
        assert!(sync.wait_confirmed(stalled_seq, PRE_SLEEP_PAUSE_CONFIRM_TIMEOUT));
        exit_handle.join().unwrap();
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
        bridge.invalidate(true);
        guard.read_exact(&mut cmd).unwrap();
        assert_eq!(cmd, [plumber::PAUSE]);
        bridge.acquire();
        tx.send(Event::Invalidated).unwrap();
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
}
