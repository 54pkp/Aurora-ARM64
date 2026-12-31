//! On-demand layer-shell surface for game-mode menus. The compositor must
//! stop seeing the layer when it closes, including if the frontend goes away.
mod egl;
mod navigation;
pub(crate) use navigation::Navigation;
mod seat;
#[cfg(test)]
pub(crate) use seat::GameSeatFixture;
pub(crate) mod text;
use crate::odin_sway::text_target::{self, FloatingPlacement, Guard, Owner, ShortcutBatteryWindow};
pub(crate) use crate::odin_sway::text_target::ShortcutBatteryScope;

use std::{
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, Sender, SyncSender}},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_callback, wl_compositor, wl_output, wl_region, wl_registry, wl_surface},
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self as layer, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Wake {
    main: egui::Context,
    logic: Option<eframe::LogicWake>,
}

impl Wake {
    pub fn new(main: &egui::Context) -> Self {
        Self {
            main: main.clone(),
            logic: eframe::LogicWake::for_context(main),
        }
    }

    pub fn request(&self) {
        if self.logic.as_ref().is_some_and(eframe::LogicWake::request) { return; }
        // The root backend may have installed/replaced the handle after this
        // host opened. A parked ROOT needs a logic event, not only a repaint.
        if eframe::LogicWake::for_context(&self.main).is_some_and(|live| live.request()) { return; }
        self.main.request_repaint_of(egui::ViewportId::ROOT);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagedHudDraw {
    pub key: crate::overlay::ManagedHudTarget,
    pub level: crate::bigpicture::perf_hud_layout::PerfOverlayLevel,
    pub sequence: u64,
}

/// A cancel-only witness. It cannot send an input event or acquire the
/// Steam menu protocol. The worker may only attest the exact existing layer.
#[derive(Clone)]
pub(crate) struct ShortcutBatteryTicket {
    pub scope: ShortcutBatteryScope,
    pub input: u64,
    inner: Arc<std::sync::Mutex<ShortcutBatteryState>>,
}

#[derive(Default)]
struct ShortcutBatteryState {
    ready: bool,
    revoked: bool,
    next: u64,
    pending: Option<(u64, Instant)>,
    checked: Option<Instant>,
}

const SHORTCUT_CHECK_TTL: Duration = Duration::from_millis(600);
const SHORTCUT_RECEIPT_TTL: Duration = Duration::from_millis(180);

impl ShortcutBatteryTicket {
    pub(crate) fn new(scope: ShortcutBatteryScope, input: u64) -> Option<Self> {
        (scope.valid() && input != 0).then(|| Self {
            scope, input, inner: Arc::default(),
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.scope == other.scope && self.input == other.input && Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub(crate) fn ready(&self) -> bool {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.ready && !s.revoked
    }

    fn mark_ready(&self) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !s.revoked { s.ready = true; }
    }

    pub(crate) fn revoke(&self) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.revoked = true;
        s.ready = false;
        s.pending = None;
        s.checked = None;
    }

    fn begin(&self, now: Instant) -> Option<u64> {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !s.ready || s.revoked || s.pending.is_some() { return None; }
        let seq = s.next.checked_add(1)?;
        s.next = seq; s.pending = Some((seq, now)); s.checked = None;
        Some(seq)
    }

    fn finish(&self, seq: u64, now: Instant, valid: bool) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !s.ready || s.revoked || s.checked.is_some() || !s.pending.is_some_and(|(n, at)|
            n == seq && now.checked_duration_since(at).is_some_and(|d| d < SHORTCUT_CHECK_TTL))
        { return; }
        if valid { s.checked = Some(now); }
        else { s.revoked = true; s.ready = false; s.pending = None; s.checked = None; }
    }

    pub(crate) fn pending(&self, now: Instant) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if s.pending.is_some_and(|(_, at)| now.checked_duration_since(at).is_none_or(|d| d >= SHORTCUT_CHECK_TTL)) {
            s.pending = None; s.checked = None;
        }
        !s.revoked && s.pending.is_some()
    }

    /// One use; a late receipt or a replaced scope can never be replayed.
    pub(crate) fn take_verified(&self, now: Instant) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(checked) = s.checked.take() else { return false; };
        let pending = s.pending.take();
        s.ready && !s.revoked
            && pending.is_some_and(|(_, at)| now.checked_duration_since(at).is_some_and(|d| d < SHORTCUT_CHECK_TTL))
            && now.checked_duration_since(checked).is_some_and(|d| d < SHORTCUT_RECEIPT_TTL)
    }
}

struct ShortcutBatteryLease {
    ticket: ShortcutBatteryTicket,
    window: ShortcutBatteryWindow,
}
impl Drop for ShortcutBatteryLease {
    fn drop(&mut self) { self.ticket.revoke(); }
}

#[cfg(test)]
#[test]
fn w26_shortcut_battery_ticket_is_single_use_expiring_and_irrevocable() {
    let scope = ShortcutBatteryScope { owner:1, login:2, account_generation:3, serial:4, pid:50, birth:6 };
    let t = ShortcutBatteryTicket::new(scope, 7).unwrap();
    let now = Instant::now();
    assert!(t.begin(now).is_none()); // no worker proof, even with a valid scope
    t.mark_ready();
    let seq = t.begin(now).unwrap();
    assert!(t.begin(now).is_none());
    t.finish(seq+1, now, true); assert!(!t.take_verified(now));
    t.finish(seq, now, true); assert!(t.take_verified(now));
    assert!(!t.take_verified(now));
    let seq = t.begin(now).unwrap();
    t.finish(seq, now, true);
    assert!(!t.take_verified(now + SHORTCUT_RECEIPT_TTL));
    let seq = t.begin(now).unwrap();
    t.finish(seq, now + SHORTCUT_CHECK_TTL, true);
    assert!(!t.pending(now + SHORTCUT_CHECK_TTL));
    assert!(!t.take_verified(now + SHORTCUT_CHECK_TTL));
    t.revoke(); t.mark_ready();
    assert!(!t.ready() && t.begin(now).is_none());
}

pub(crate) struct Frame {
    pub navigation: Option<Navigation>,
    pub shortcut_battery: Option<ShortcutBatteryTicket>,
    pub input_epoch:u64,
    pub managed_hud:Option<ManagedHudDraw>,
    pub layout_size: [u32; 2],
    pub floating_placement: Option<FloatingPlacement>,
    pub ppp: f32,
    pub primitives: std::sync::Arc<[egui::ClippedPrimitive]>,
    pub textures: egui::TexturesDelta,
    pub probe_label: Option<&'static str>,
}

// A cancelled/undelivered frame is never uploaded. epaint requires an
// explicit clear for unapplied deltas, including when a queue is dropped.
impl Drop for Frame {
    fn drop(&mut self) {
        self.textures.clear();
    }
}

pub(crate) use client::text_request::TextRequestKey;

#[derive(Clone)]
pub(crate) struct KeyboardTarget {
    pub owner: Owner,
    pub floating: Option<TextRequestKey>,
    // Explicit request kind: a native text method may be Active behind a
    // Steamworks password dialog. That alone is not an ordinary hotkey draft.
    ordinary_hotkey_draft: bool,
}

impl KeyboardTarget {
    pub(crate) fn steamworks(owner: Owner, floating: Option<TextRequestKey>) -> Self {
        Self { owner, floating, ordinary_hotkey_draft: false }
    }

    pub(crate) fn hotkey(owner: Owner, probe: bool) -> Self {
        Self { owner, floating: None, ordinary_hotkey_draft: !probe && owner != Owner::Demo }
    }
}

pub(crate) enum Message {
    Configure([u32; 2], u64),
    FloatingPlacement { request: TextRequestKey, placement: Option<FloatingPlacement> },
    /// A queued layout was superseded before commit. No frame callback is due.
    Redraw,
    Ready,
    Input(egui::Event), // Converted at State::send, including navigation protocol edges.
    InputStamped(u64,egui::Event),
    MediaKey(u64, Option<crate::odin_resume::InputStamp>, crate::bigpicture::soundtrack::MediaKeyTicket),
    ManagedHudPresented(ManagedHudDraw),
    ManagedOutput {generation:u64,selected:bool},
    ShortcutHudObserved { request: u64, key: Option<crate::overlay::ManagedShortcutHudKey> },
    /// None restores virtual controller focus when there is no keyboard.
    KeyboardFocus(Option<bool>),
    Text(text::Status),
    /// The compositor acknowledged the submitted requests; not an application text readback.
    CommitSent,
    NotInserted,
    /// Layer surface and EGLSurface were unmapped/destroyed while EGLContext,
    /// GLES3 shaders, and font atlas remain warm for instant reopen.
    Hidden,
    Closed,
}

enum Work {
    Show { trace: bool },
    WakeAt(Instant),
    Render(Frame),
    ShortcutBatteryCheck(ShortcutBatteryTicket, u64),
    ShortcutHudProbe { request: u64, lease: crate::builtin::library::ShortcutRunLease, live: Arc<AtomicBool> },
    Commit(String),
    CommitFallback(String),
    Hide,
}

// Each non-pooled keyboard host accepts at most one outstanding commit. The
// terminal worker path also resolves the latch, including work abandoned before
// dispatch by a socket error, compositor shutdown or a hide in the same burst.
#[derive(Default)]
struct CommitLatch(AtomicBool);
impl CommitLatch {
    fn begin(&self) -> bool { !self.0.swap(true, Ordering::AcqRel) }
    fn finish(&self, ok: bool) -> Option<Message> {
        self.0.swap(false, Ordering::AcqRel).then_some(if ok { Message::CommitSent } else { Message::NotInserted })
    }
}

// Worker termination before Guard construction (including unwinding) must
// retire its reservation. The exact-ticket helper cannot touch a replacement.
struct KeyboardWorkerTicket(u64);
impl Drop for KeyboardWorkerTicket {
    fn drop(&mut self) { text_target::retire_focus_ticket(self.0); }
}

pub(crate) struct Host {
    pub events: Receiver<Message>,
    frames: SyncSender<Work>,
    commit_latch: Arc<CommitLatch>,
    wake: UnixStream,
    // The game text target is reserved by this host before its async worker
    // can connect; 0 is a non-game keyboard/menu, not input authority.
    keyboard_ticket: u64,
    track_pages: bool,
    drew_pages: bool,
}

impl Host {
    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn passive_lifecycle_fixture() -> (Self, impl FnOnce() -> bool) {
        use std::io::Read;
        let (_sender, events) = mpsc::channel();
        let (frames, queued) = mpsc::sync_channel(8);
        let (wake, mut worker) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        worker.set_nonblocking(true).unwrap();
        let host = Self {
            events, frames, wake, commit_latch: Arc::new(CommitLatch::default()),
            keyboard_ticket: 0, track_pages: false, drew_pages: false,
        };
        // A late Hide could still reach the mpsc queue, but it could not
        // signal the worker after shutdown. Require the real wake before EOF.
        let hidden_before_close = move || {
            let mut signal = [0];
            matches!(queued.try_recv(), Ok(Work::Hide))
                && matches!(queued.try_recv(), Err(mpsc::TryRecvError::Disconnected))
                && matches!(worker.read(&mut signal), Ok(1))
                && signal == [1]
                && matches!(worker.read(&mut signal), Ok(0))
        };
        (host, hidden_before_close)
    }

    pub fn open(repaint: egui::Context, keyboard: Option<KeyboardTarget>, trace: bool) -> io::Result<Self> {
        Self::spawn(repaint, keyboard, trace, false, false, false)
    }

    pub fn open_warm(repaint: egui::Context, trace: bool) -> io::Result<Self> {
        Self::spawn(repaint, None, trace, true, false, false)
    }

    /// Open a strictly passive overlay surface (no keyboard focus, no seat
    /// listeners, and an empty `wl_region` input mask) so in-game toasts never
    /// intercept game touch or pointer input.
    pub fn open_passive(repaint: egui::Context, trace: bool) -> io::Result<Self> {
        Self::spawn(repaint, None, trace, false, true, false)
    }

    /// Open a strictly passive overlay surface for explicit user-initiated
    /// feedback toasts (e.g. screenshot receipt) that may briefly surface during
    /// DRM direct scanout and tear down immediately upon expiry.
    pub fn open_passive_feedback(repaint: egui::Context, trace: bool) -> io::Result<Self> {
        Self::spawn(repaint, None, trace, false, true, true)
    }

    fn spawn(
        repaint: egui::Context,
        keyboard: Option<KeyboardTarget>,
        trace: bool,
        warm: bool,
        passive: bool,
        allow_scanout_bypass: bool,
    ) -> io::Result<Self> {
        let (sender, events) = mpsc::channel();
        let (frames, receiver) = mpsc::sync_channel(8);
        let (wake, socket) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let keyboard_ticket = keyboard.as_ref().map_or(0, |target| text_target::reserve_focus_ticket(target.owner));
        // Bounded queue preserves every textures_delta (including frees) while
        // leaving headroom for Hide/Show lifecycle commands.
        let commit_latch = Arc::new(CommitLatch::default());
        let state = State {
            commit_latch: Arc::clone(&commit_latch),
            trace,
            sender,
            repaint: Wake::new(&repaint),
            phase: WorkerPhase::Active,
            surface_epoch: 0,
            input_epoch:0,
            navigation: Default::default(),
            navigation_first_frame_pending: false,
            first_menu_callback: false,
            menu_keyboard_entered: std::cell::Cell::new(false),
            menu_keyboard_revoked: std::cell::Cell::new(false),
            closed: false,
            size: None,
            exact_size: None,
            watch_outputs: false,
            watch_managed_output:false,
            placement_outputs: Vec::new(),
            output_epoch: 0,
            clock_id: None,
            shortcut_hud: None,
            shortcut_hud_drawn: false,
            seat: Default::default(),
            text: None,
            clipboard: Default::default(),
        };
        let spawned = std::thread::Builder::new().name("odin-layer".into()).spawn(move || {
            let worker_ticket = KeyboardWorkerTicket(keyboard_ticket);
            let mut state = state;
            let has_keyboard = keyboard.is_some();
            if let Err(e) = worker(&mut state, socket, receiver, keyboard, keyboard_ticket, warm, passive, allow_scanout_bypass) {
                if has_keyboard {
                    eprintln!("aurora-layer: private game keyboard unavailable");
                } else {
                    eprintln!("aurora-layer: {e}");
                }
            }
            // Even failure before Guard construction retires only the exact
            // reserved ticket, never an overlapping same-game replacement.
            drop(worker_ticket);
            state.finish_commit(false);
            state.send(Message::Closed);
        });
        if let Err(e) = spawned {
            text_target::retire_focus_ticket(keyboard_ticket);
            return Err(e);
        }
        Ok(Self {
            events, frames, wake, commit_latch, keyboard_ticket,
            track_pages: warm && !passive && crate::odin_session::is_drm_session(),
            drew_pages: false,
        })
    }

    fn enqueue(&mut self, work: Work) -> bool {
        if self.frames.try_send(work).is_err() { return false; }
        self.signal()
    }

    fn signal(&mut self) -> bool {
        loop {
            match self.wake.write(&[1]) {
                Ok(1) => return true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // Already readable: the consumer drains all queued work.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                _ => { self.close(); return false; }
            }
        }
    }

    /// Wake logic on the existing surface worker; no new surface swap or frame slot.
    pub fn wake_at(&mut self, when: Instant) -> bool { self.enqueue(Work::WakeAt(when)) }

    pub fn show(&mut self, trace: bool) -> bool {
        self.enqueue(Work::Show { trace })
    }

    pub fn hide(&mut self) -> bool {
        if self.track_pages && (self.drew_pages || crate::bigpicture::frame_pacer::drew_drawer_page()) {
            // Existing caller maps false to Close and discards both the egui
            // context/atlas and the matching renderer. Simple drawers stay warm.
            self.close();
            return false;
        }
        self.enqueue(Work::Hide)
    }

    pub fn submit(&mut self, frame: Frame) -> bool {
        if self.track_pages {
            self.drew_pages |= crate::bigpicture::frame_pacer::drew_drawer_page();
        }
        self.enqueue(Work::Render(frame))
    }

    /// Enqueue only a read-only proof request; no synthetic input or guard action.
    pub(crate) fn check_shortcut_battery(&mut self, ticket: &ShortcutBatteryTicket, now: Instant) -> bool {
        if ticket.pending(now) { return true; }
        let Some(sequence) = ticket.begin(now) else { return false; };
        if !self.enqueue(Work::ShortcutBatteryCheck(ticket.clone(), sequence)) {
            ticket.revoke(); return false;
        }
        true
    }

    /// Read-only foreground/output proof on the actual passive Wayland host.
    pub(crate) fn probe_shortcut_hud(&mut self, request: u64,
        lease: crate::builtin::library::ShortcutRunLease, live: Arc<AtomicBool>) -> bool {
        request != 0 && live.load(Ordering::Acquire) && lease.is_live()
            && self.enqueue(Work::ShortcutHudProbe { request, lease, live })
    }

    fn enqueue_commit(&mut self, work: Work) -> bool {
        if !self.commit_latch.begin() { return false; }
        if self.frames.try_send(work).is_err() {
            let _ = self.commit_latch.finish(false);
            return false; // a full/disconnected channel did not accept the text
        }
        // After try_send, only the worker knows whether it sent anything. Even
        // a failed wake closes the socket and reaches its terminal receipt.
        let _ = self.signal();
        true
    }

    pub fn commit_text(&mut self, text: String) -> bool {
        self.enqueue_commit(Work::Commit(text))
    }

    pub fn commit_fallback_text(&mut self, text: String) -> bool {
        self.enqueue_commit(Work::CommitFallback(text))
    }

    pub(crate) fn keyboard_ticket(&self) -> Option<u64> {
        (self.keyboard_ticket != 0).then_some(self.keyboard_ticket)
    }

    // Keep the receiver alive until the worker has released the EGL surface,
    // flushed the destruction requests and dropped its Wayland connection.
    pub fn close(&self) {
        // Cancel delivery before waking/closing the worker, not after its
        // asynchronous socket teardown. A commit already enqueued under the
        // old exact lock cannot be retroactively withdrawn.
        text_target::revoke_focus_ticket(self.keyboard_ticket);
        let _ = self.wake.shutdown(std::net::Shutdown::Both);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Wake the worker even when frame delivery has stopped (output off).
        self.close();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPhase {
    Active,
    Teardown,
    Parked,
}

struct State {
    // A signed-out, synthetic menu can report phase names, never input.
    trace: bool,
    sender: Sender<Message>,
    commit_latch: Arc<CommitLatch>,
    repaint: Wake,
    phase: WorkerPhase,
    surface_epoch: u64,
    input_epoch:u64,
    navigation: navigation::Route,
    // Grant messages may precede the sync receipt. No native input is sent
    // from this pending surface until its first confirmed buffer is committed.
    navigation_first_frame_pending: bool,
    first_menu_callback: bool,
    // Actual keyboard Enter/Leave of our native menu surface. A former
    // exclusive lease cannot be revived when another layer takes the seat.
    menu_keyboard_entered: std::cell::Cell<bool>,
    menu_keyboard_revoked: std::cell::Cell<bool>,
    closed: bool,
    size: Option<[u32; 2]>,
    exact_size: Option<[u32; 2]>,
    watch_outputs: bool,
    watch_managed_output:bool,
    placement_outputs: Vec<PlacementOutput>,
    output_epoch: u64,
    clock_id: Option<u32>,
    shortcut_hud: Option<ShortcutHudWitness>,
    shortcut_hud_drawn: bool,
    seat: seat::Input,
    text: Option<text::Session>,
    clipboard: text::ClipboardState,
}

fn surface_input_current(phase: WorkerPhase, navigation_pending: bool, configured: bool, input_epoch: u64) -> bool {
    phase == WorkerPhase::Active && !navigation_pending && configured && input_epoch != 0
}

impl State {
    fn input_current(&self) -> bool {
        surface_input_current(self.phase, self.navigation_first_frame_pending, self.size.is_some(), self.input_epoch)
    }

    fn finish_commit(&self, ok: bool) {
        if let Some(result) = self.commit_latch.finish(ok) { self.send(result); }
    }

    fn media_key(&self, key: eframe::NativeMediaKey) {
        use crate::odin_resume::Input;
        let wake = Input::current_stamp(&self.repaint.main);
        if self.input_current()
            && Input::queued_native_edge_current(&self.repaint.main, wake)
            && let Some(ticket) = crate::bigpicture::soundtrack::capture_media_key(key)
        {
            self.send(Message::MediaKey(self.input_epoch, wake, ticket));
        }
    }

    fn send(&self, message: Message) {
        let message=match message {
            Message::Input(event) if self.input_current()=>
                Message::InputStamped(self.input_epoch,event),
            Message::Input(_)=>return,
            other=>other,
        };
        if let Message::KeyboardFocus(focus) = &message {
            if *focus == Some(true) { self.menu_keyboard_entered.set(true); }
            else if self.menu_keyboard_entered.get() { self.menu_keyboard_revoked.set(true); }
        }
        if self.sender.send(message).is_ok() {
            self.repaint.request();
        }
    }
}

struct ShortcutHudWitness {
    request: u64,
    lease: crate::builtin::library::ShortcutRunLease,
    live: Arc<AtomicBool>,
    key: crate::overlay::ManagedShortcutHudKey,
}
impl ShortcutHudWitness {
    fn verify(&self, conn: &Connection, generation: u64, output: Option<&str>,
        key: crate::overlay::ManagedShortcutHudKey) -> bool {
        self.live.load(Ordering::Acquire) && self.key == key && key.matches_lease(&self.lease)
            && output.is_some_and(|name| crate::odin_sway::text_target::observe_shortcut_hud(
                &self.lease, conn.as_fd().as_raw_fd(), generation, name) == Some(key))
            && self.live.load(Ordering::Acquire)
    }
}

struct PlacementOutput {
    global: u32,
    output: wl_output::WlOutput,
    name: Option<String>,
    scale: Option<i32>,
    entered: bool,
    done: bool,
    unambiguous: bool,
}

impl PlacementOutput {
    fn new(global: u32, output: wl_output::WlOutput) -> Self {
        Self { global, output, name: None, scale: None, entered: false, done: false, unambiguous: true }
    }
}

impl State {
    // A real compositor output observation. Unlike a DPI/frame counter,
    // generation is renewed on actual output/configure events, and remains
    // absent unless the private compositor exposes exactly one entered output.
    fn report_output(&mut self) {
        self.output_epoch=next_input_epoch();
        if let Some(witness) = self.shortcut_hud.take() {
            self.send(Message::ShortcutHudObserved { request: witness.request, key: None });
            // This surface may still show the old buffer. Retire it rather
            // than displaying a previous output's HUD during a hotplug/mode.
            if self.shortcut_hud_drawn { self.closed = true; }
        }
        if self.watch_managed_output {
            self.send(Message::ManagedOutput {generation:self.output_epoch,
                selected:self.output_epoch!=0 && self.placement_outputs.len()==1
                    && self.entered_output_name().is_some()});
        }
    }
    fn entered_output_name(&self) -> Option<&str> {
        let mut entered = self.placement_outputs.iter().filter(|o| o.entered);
        let o = entered.next()?;
        (entered.next().is_none() && o.unambiguous && o.done && o.scale.is_some_and(|s| s > 0))
            .then(|| o.name.as_deref()).flatten().filter(|name| !name.is_empty())
    }

    fn bind_placement_output(&mut self, registry: &wl_registry::WlRegistry,
        global: u32, version: u32, q: &QueueHandle<Self>) {
        if self.watch_outputs && version >= 4 && !self.placement_outputs.iter().any(|o| o.global == global) {
            self.placement_outputs.push(PlacementOutput::new(global, registry.bind(global, 4, q, ())));
            if self.watch_managed_output {self.report_output();}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        conn: &Connection,
        q: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version, .. } if interface == "wl_output" => {
                state.bind_placement_output(registry, name, version, q);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(idx) = state.placement_outputs.iter().position(|o| o.global == name) {
                    state.placement_outputs.remove(idx).output.release();
                    state.report_output();
                }
                state.seat_global_removed(name, conn);
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore ZwlrLayerShellV1);

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(info) = state.placement_outputs.iter_mut().find(|p| p.output.id() == output.id()) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => {
                info.unambiguous &= info.name.as_deref().is_none_or(|old| old == name.as_str());
                info.name = Some(name);
                info.done = false;
            }
            wl_output::Event::Scale { factor } => {
                info.scale = Some(factor);
                info.done = false;
            }
            wl_output::Event::Geometry{..} | wl_output::Event::Mode{..}=>info.done=false,
            wl_output::Event::Done => info.done = true,
            _ => {}
        }
        state.report_output();
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.phase!=WorkerPhase::Active {return;}
        let (output, entered) = match event {
            wl_surface::Event::Enter { output } => (output, true),
            wl_surface::Event::Leave { output } => (output, false),
            _ => return,
        };
        if let Some(info) = state.placement_outputs.iter_mut().find(|p| p.output.id() == output.id()) {
            info.entered = entered;
            state.report_output();
        }
    }
}

fn next_input_epoch()->u64 {
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_update(Ordering::AcqRel,Ordering::Acquire,|v|v.checked_add(1)).unwrap_or(0)
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(state: &mut Self, layer: &ZwlrLayerSurfaceV1, event: layer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            layer::Event::Closed => state.closed = true,
            layer::Event::Configure { serial, width, height } => {
                layer.ack_configure(serial);
                if state.phase != WorkerPhase::Active {
                    return;
                }
                if state.trace { eprintln!("aurora-layer-step: ack"); }
                state.exact_size = (width != 0 && height != 0).then_some([width, height]);
                // The layer anchors to all edges. A zero dimension leaves
                // that choice to the client. Prefer the previous size then.
                let old = state.size.unwrap_or([1920, 1080]);
                let size = [
                    if width == 0 { old[0] } else { width },
                    if height == 0 { old[1] } else { height },
                ];
                // Every compositor configure, including a same-size one,
                // retires the former pointer/layout visit. Never replay input
                // collected for another scale or a previous warm surface.
                let first=state.size.is_none();
                // An acquired menu navigation lease was tied to the previous
                // surface layout; its old capture cannot be reinterpreted.
                if !first && state.navigation.active() {state.navigation.revoke();}
                let retired_buttons = state.seat.retire_configure();
                state.input_epoch=next_input_epoch();
                if state.input_epoch==0 {state.closed=true;return;}
                state.size=Some(size);
                state.send(Message::Configure(size,state.input_epoch));
                // The consumer clears the previous queue on Configure.
                state.native_inputs(retired_buttons);
                state.report_output();
                if first {state.send(Message::Ready);}

            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u64> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        epoch: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The server owns wl_callback's destructor. Ignore a late done
        // instead of granting a frame slot to the next surface.
        if state.phase != WorkerPhase::Active || *epoch != state.surface_epoch {
            return;
        }
        if std::mem::take(&mut state.first_menu_callback) {
            crate::odin_sway::feedback::next_menu_frame();
        }
        if state.trace { eprintln!("aurora-layer-step: frame_done"); }
        state.send(Message::Ready);
    }
}

impl Dispatch<wp_presentation::WpPresentation, ()> for State {
    fn event(
        s: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            s.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, &'static str> for State {
    fn event(
        s: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        label: &&'static str,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            ..
        } = event
            && s.clock_id == Some(libc::CLOCK_MONOTONIC as u32)
        {
            let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
            let nanos = Duration::new(secs, tv_nsec).as_nanos();
            eprintln!("aurora-layer-present: {label} {nanos}");
        }
    }
}

struct ManagedHudFeedback {
    draw:ManagedHudDraw,
    surface:u64,
    input:u64,
    output:u64,
    synced:AtomicBool,
    invalid:AtomicBool,
}
impl Dispatch<wp_presentation_feedback::WpPresentationFeedback,ManagedHudFeedback> for State {
    fn event(s:&mut Self,_:&wp_presentation_feedback::WpPresentationFeedback,
        event:wp_presentation_feedback::Event,ticket:&ManagedHudFeedback,conn:&Connection,_:&QueueHandle<Self>) {
        if s.phase!=WorkerPhase::Active || s.closed || s.surface_epoch!=ticket.surface
            || s.input_epoch!=ticket.input || s.output_epoch!=ticket.output
            || s.placement_outputs.len()!=1 || s.entered_output_name().is_none()
            || ticket.draw.key.output_generation()!=ticket.output {return;}
        match event {
            wp_presentation_feedback::Event::SyncOutput{output} => {
                let exact=s.placement_outputs.iter().any(|o|o.entered && o.output.id()==output.id());
                if exact {ticket.synced.store(true,Ordering::Release);}
                else {ticket.invalid.store(true,Ordering::Release);}
            }
            wp_presentation_feedback::Event::Presented{tv_sec_hi,tv_sec_lo,tv_nsec,flags,..}
                if ticket.synced.load(Ordering::Acquire) && !ticket.invalid.load(Ordering::Acquire) => {
                match ticket.draw.key {
                    crate::overlay::ManagedHudTarget::Steam(_) => s.send(Message::ManagedHudPresented(ticket.draw)),
                    crate::overlay::ManagedHudTarget::Shortcut(key) => {
                        // Real presentation on the same physical output, not a
                        // Wayland frame callback or an EGL buffer swap.
                        let hw = matches!(flags, wayland_client::WEnum::Value(f)
                            if f.contains(wp_presentation_feedback::Kind::HwClock | wp_presentation_feedback::Kind::HwCompletion));
                        let timestamp = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                        let valid = hw && s.clock_id == Some(libc::CLOCK_MONOTONIC as u32)
                            && tv_nsec < 1_000_000_000 && (timestamp != 0 || tv_nsec != 0)
                            && s.shortcut_hud.as_ref().is_some_and(|w| w.verify(conn, s.output_epoch, s.entered_output_name(), key));
                        if valid { s.send(Message::ManagedHudPresented(ticket.draw)); }
                        else {
                            if let Some(w) = s.shortcut_hud.take() {
                                s.send(Message::ShortcutHudObserved { request: w.request, key: None });
                            }
                            // No stale physical HUD on a retired/lost scope.
                            s.closed = true;
                        }
                    }
                }
            }
            _=>{}
        }
    }
}

fn layout_field_available(status: text::Status, xwayland: bool) -> bool {
    status == text::Status::Active || (xwayland && matches!(status, text::Status::Waiting | text::Status::Unsupported))
}

// Only a live Steamworks floating keyboard with a verifiable game target
// refreshes geometry. The guard uses read-only IPC on the same compositor.
struct FloatingRefresh {
    request: TextRequestKey,
    configured: Option<[u32; 2]>,
    current: Option<FloatingPlacement>,
    refresh_at: Instant,
}

impl FloatingRefresh {
    fn new(request: TextRequestKey) -> Self {
        Self { request, configured: None, current: None, refresh_at: Instant::now() }
    }

    fn update(
        &mut self,
        configured: Option<[u32; 2]>,
        locate: impl FnOnce() -> Option<FloatingPlacement>,
    ) -> Option<Message> {
        if self.configured == configured && (configured.is_none() || Instant::now() < self.refresh_at) {
            return None;
        }
        self.configured = configured;
        let placement = configured.and_then(|size| locate().filter(|g| g.output_size_px == size));
        self.refresh_at = Instant::now() + Duration::from_millis(200);
        if self.current == placement {
            return None;
        }
        self.current = placement;
        Some(Message::FloatingPlacement { request: self.request.clone(), placement })
    }

    fn poll_timeout(&self) -> Option<i32> {
        self.configured?;
        let millis = self.refresh_at.saturating_duration_since(Instant::now()).as_millis();
        Some(millis.clamp(1, i32::MAX as u128) as i32)
    }
}

// After a native commit, bound the display.sync receipt without resending the
// text. This acknowledges transport, not whether a game consumed the string.
struct CommitAck(Arc<AtomicBool>);
impl Dispatch<wl_callback::WlCallback, CommitAck> for State {
    fn event(_: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event,
             ack: &CommitAck, _: &Connection, _: &QueueHandle<Self>) {
        ack.0.store(true, Ordering::Release);
    }
}

fn commit_acknowledged(
    conn: &Connection, queue: &mut wayland_client::EventQueue<State>, state: &mut State, wake: &UnixStream,
) -> bool {
    let ack = Arc::new(AtomicBool::new(false));
    conn.display().sync(&queue.handle(), CommitAck(Arc::clone(&ack)));
    if queue.flush().is_err() { return false; }
    let until = Instant::now() + Duration::from_millis(320);
    loop {
        if queue.dispatch_pending(state).is_err() || state.closed { return false; }
        if ack.load(Ordering::Acquire) { return true; }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() { return false; }
        let Some(guard) = queue.prepare_read() else { continue; };
        let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd, events: libc::POLLIN, revents: 0,
        });
        // SAFETY: poll writes only the revents fields of these two live descriptors.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, left.as_millis().max(1) as i32) };
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
        if ready <= 0 || fds[1].revents != 0 || fds[0].revents != libc::POLLIN { return false; }
        if guard.read().is_err() { return false; }
    }
}

// The same worker owns navigation, configure, input and teardown. Never use
// a blocking roundtrip for the first-frame acquire: the compositor may not
// answer, or a Hide/physical capture revocation may happen while it waits.
const NAVIGATION_SYNC_TIMEOUT: Duration = Duration::from_millis(320);
const NAVIGATION_TEARDOWN_TIMEOUT: Duration = Duration::from_millis(120);
const NAVIGATION_POLL_SLICE_MS: u128 = 20;
const NAVIGATION_DEFERRED_LIMIT: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavigationSyncStep { Wait, Confirmed, Abort }
fn navigation_sync_step(ack: bool, current: bool, controls_live: bool,
    deadline_elapsed: bool, quiescent: bool) -> NavigationSyncStep {
    // Cancellation/timeout has priority over a confirmation already queued
    // in the same dispatch. Confirmation is not authority after revocation.
    if !current || !controls_live || deadline_elapsed {
        NavigationSyncStep::Abort
    } else if ack && quiescent {
        NavigationSyncStep::Confirmed
    } else {
        NavigationSyncStep::Wait
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavigationFirstFrame { Granted, Refused, Abort }
fn navigation_first_frame(confirmed: bool, granted: bool) -> NavigationFirstFrame {
    if !confirmed { NavigationFirstFrame::Abort }
    else if granted { NavigationFirstFrame::Granted }
    else { NavigationFirstFrame::Refused }
}

// Preserve harmless commands and their texture order. A bounded deferred
// backlog is enough for one first-frame negotiation; pressure aborts rather
// than growing the worker or dropping individual texture updates on a warm pool.
fn drain_navigation_controls(frames: &Receiver<Work>, deferred: &mut std::collections::VecDeque<Work>) -> bool {
    loop {
        match frames.try_recv() {
            Ok(Work::Hide) | Err(mpsc::TryRecvError::Disconnected) => return false,
            Err(mpsc::TryRecvError::Empty) => return true,
            Ok(work) if deferred.len() < NAVIGATION_DEFERRED_LIMIT => deferred.push_back(work),
            Ok(_) => return false,
        }
    }
}

// Recheck the actual wake socket immediately before acquire and before swap:
// Host::close may shut it down without sending Work::Hide or dropping Sender.
fn navigation_controls_current(wake: &mut UnixStream, frames: &Receiver<Work>,
    deferred: &mut std::collections::VecDeque<Work>) -> bool {
    use std::io::Read;
    if !drain_navigation_controls(frames, deferred) { return false; }
    let mut fd = libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: the only descriptor remains live; poll writes revents only.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    if ready < 0 { return false; }
    if ready == 0 { return drain_navigation_controls(frames, deferred); }
    if fd.revents != libc::POLLIN { return false; }
    let mut bytes = [0u8; 16];
    match wake.read(&mut bytes) {
        Ok(n) if n > 0 => drain_navigation_controls(frames, deferred),
        _ => false,
    }
}

fn navigation_frame_current(state: &State, ticket: &Navigation, epoch: u64, size: [u32; 2]) -> bool {
    state.phase == WorkerPhase::Active && !state.closed && !state.menu_keyboard_revoked.get()
        && state.input_epoch == epoch && state.size == Some(size)
        && ticket.live() && !state.navigation.revoked()
}

fn navigation_acknowledged(
    conn: &Connection, queue: &mut wayland_client::EventQueue<State>, state: &mut State,
    wake: &mut UnixStream, frames: &Receiver<Work>, deferred: &mut std::collections::VecDeque<Work>,
    ticket: &Navigation, epoch: u64, size: [u32; 2],
) -> bool {
    use std::io::Read;
    let ack = Arc::new(AtomicBool::new(false));
    let until = Instant::now() + NAVIGATION_SYNC_TIMEOUT;
    conn.display().sync(&queue.handle(), CommitAck(Arc::clone(&ack)));
    if queue.flush().is_err() { return false; }
    loop {
        let current = navigation_frame_current(state, ticket, epoch, size);
        let controls_live = drain_navigation_controls(frames, deferred);
        if navigation_sync_step(false, current, controls_live, Instant::now() >= until, false)
            == NavigationSyncStep::Abort { return false; }
        if queue.dispatch_pending(state).is_err() || queue.flush().is_err() { return false; }
        let current = navigation_frame_current(state, ticket, epoch, size);
        let controls_live = drain_navigation_controls(frames, deferred);
        if navigation_sync_step(false, current, controls_live, Instant::now() >= until, false)
            == NavigationSyncStep::Abort { return false; }
        let acknowledged = ack.load(Ordering::Acquire);
        let Some(guard) = queue.prepare_read() else { continue; };
        let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd, events: libc::POLLIN, revents: 0,
        });
        // After an ack, zero-poll both descriptors so a simultaneous close or
        // revocation wins. Otherwise periodically observe the independent pad
        // capture even if it is withdrawn without a wake notification.
        let ms = if acknowledged { 0 } else {
            until.saturating_duration_since(Instant::now()).as_millis().clamp(1, NAVIGATION_POLL_SLICE_MS) as i32
        };
        // SAFETY: two borrowed live descriptors and a stack pollfd array; no
        // external control or input is generated by this readiness check.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if ready < 0 {
            drop(guard);
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
            return false;
        }
        if ready == 0 {
            drop(guard);
            match navigation_sync_step(acknowledged,
                navigation_frame_current(state, ticket, epoch, size),
                drain_navigation_controls(frames, deferred), Instant::now() >= until, true) {
                NavigationSyncStep::Confirmed => return true,
                NavigationSyncStep::Abort => return false,
                NavigationSyncStep::Wait => continue,
            }
        }
        // The control channel wins over a simultaneously readable peer.
        if fds[1].revents != 0 {
            if fds[1].revents != libc::POLLIN { drop(guard); return false; }
            let mut bytes = [0u8; 16];
            match wake.read(&mut bytes) {
                Ok(0) => { drop(guard); return false; }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {
                    drop(guard); continue;
                }
                Err(_) => { drop(guard); return false; }
            }
            if !drain_navigation_controls(frames, deferred) { drop(guard); return false; }
        }
        if fds[0].revents != 0 {
            if fds[0].revents != libc::POLLIN { drop(guard); return false; }
            if guard.read().is_err() { return false; }
        } else { drop(guard); }
    }
}

// A cancelled first-frame route closes cold. If a responsive peer really
// confirms destruction, preserve the established nested release receipt;
// otherwise drop the connection without inventing that receipt. No second
// unbounded roundtrip, and no new grant/first frame in Teardown.
fn navigation_teardown_acknowledged(
    conn: &Connection, queue: &mut wayland_client::EventQueue<State>, state: &mut State,
) -> bool {
    let ack = Arc::new(AtomicBool::new(false));
    let until = Instant::now() + NAVIGATION_TEARDOWN_TIMEOUT;
    conn.display().sync(&queue.handle(), CommitAck(Arc::clone(&ack)));
    if queue.flush().is_err() { return false; }
    loop {
        if queue.dispatch_pending(state).is_err() || queue.flush().is_err() { return false; }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() { return false; }
        if ack.load(Ordering::Acquire) { return true; }
        let Some(guard) = queue.prepare_read() else { continue; };
        let mut fd = libc::pollfd { fd: conn.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: the descriptor remains live and poll only writes revents.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1) as i32) };
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
        if ready <= 0 || fd.revents != libc::POLLIN || guard.read().is_err() { return false; }
    }
}

fn worker(
    state: &mut State,
    mut wake: UnixStream,
    frames: Receiver<Work>,
    keyboard: Option<KeyboardTarget>,
    keyboard_ticket: u64,
    warm: bool,
    passive: bool,
    allow_scanout_bypass: bool,
) -> Result<()> {
    use std::io::Read;
    if !allow_scanout_bypass
        && passive_toast_suppressed_for_scanout(
            passive,
            crate::odin_session::is_drm_session(),
            std::env::var("AURORA_TOAST_ALLOW_COMPOSITION").ok().as_deref(),
        )
    {
        return Ok(());
    }
    let policy = SurfaceInputPolicy::for_mode(passive, keyboard.is_some());
    let (target, conn) = if let Some(request) = &keyboard {
        Guard::connect(request.owner, keyboard_ticket)?
    } else {
        (None, Connection::connect_to_env()?)
    };
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let q = queue.handle();
    let floating = keyboard.as_ref().and_then(|request| request.floating.as_ref())
        .filter(|req| target.as_ref().is_some_and(|t| t.can_locate_floating(req.pid)));
    state.watch_outputs = floating.is_some() || passive;
    state.watch_managed_output=passive;
    if state.watch_outputs {
        // Observe output enter/leave and later hotplug without changing surface placement.
        let outputs = globals.contents().with_list(|list| list.iter().filter(|g| g.interface == "wl_output")
            .map(|g| (g.name, g.version)).collect::<Vec<_>>());
        for (global, version) in outputs {
            state.bind_placement_output(&globals.registry(), global, version, &q);
        }
    }
    let compositor: wl_compositor::WlCompositor = globals.bind(&q, 1..=5, ())?;
    let shell: ZwlrLayerShellV1 = globals.bind(&q, 1..=4, ())?;
    let namespace = policy.namespace;
    let mut renderer: Option<egl::Renderer<'_>> = None;
    let mut presentation: Option<Option<wp_presentation::WpPresentation>> = None;

    'session: loop {
        let return_layer = (!passive).then(crate::odin_sway::nested::Layer::enter).flatten();
        state.phase = WorkerPhase::Active;
        state.surface_epoch = state.surface_epoch.wrapping_add(1);
        state.input_epoch=0;
        state.navigation_first_frame_pending = false;
        state.first_menu_callback = namespace == "aurora-game-menu"
            && crate::odin_session::is_drm_session();
        state.menu_keyboard_entered.set(false);
        state.menu_keyboard_revoked.set(false);
        // Capture the correctly fullscreen underlying game BEFORE creating
        // this real managed menu. Passive toasts and nonexclusive OSK never
        // obtain this lease; they keep their established input semantics.
        let mut fullscreen_return = (namespace == "aurora-game-menu" && crate::odin_session::is_drm_session())
            .then(crate::odin_sway::text_target::ManagedMenuFullscreen::begin).flatten();
        state.closed = false;
        state.size = None;
        state.exact_size = None;
        state.shortcut_hud = None;
        state.shortcut_hud_drawn = false;
        let mut placement = floating.cloned().map(FloatingRefresh::new);
        let mut placement_epoch = state.output_epoch;
        for output in &mut state.placement_outputs { output.entered = false; }
        if passive {state.report_output();}
        // This controls geometry polling only. Commits retain their independent
        // peer/field/focus verification and protected-input checks.
        let xwayland = target.as_ref().is_some_and(Guard::floating_is_xwayland);
        state.seat = seat::Input::for_draft_route(
            keyboard.as_ref().is_some_and(|request| request.ordinary_hotkey_draft),
        );
        if policy.bind_seat {
            state.seat.bind(&globals, &q);
        }
        if target.is_some() {
            let session = text::Session::bind(&globals, state.seat.proxy(), &q);
            state.send(Message::Text(session.status()));
            state.text = Some(session);
        } else if keyboard.is_some() {
            state.send(Message::Text(text::Status::Unsupported));
        }
        let surface = compositor.create_surface(&q, ());
        if policy.empty_input_region {
            let empty = compositor.create_region(&q, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
        }
        let layer = shell.get_layer_surface(&surface, None, Layer::Overlay, namespace.into(), &q, ());
        layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        // Passive toasts and game keyboards must never take keyboard focus.
        layer.set_keyboard_interactivity(if policy.keyboard_interactivity_none {
            KeyboardInteractivity::None
        } else {
            KeyboardInteractivity::Exclusive
        });
        // The first commit must be empty. No EGL surface until configure/ack.
        surface.commit();
        let mut has_buffer = false;
        let mut shortcut_battery: Option<ShortcutBatteryLease> = None;
        let started = std::time::Instant::now();
        let mut shutdown = !warm;
        let mut reopen = None;
        let mut logic_deadline: Option<Instant> = None;
        let mut aborted_navigation = false;

        // A render/configure error must take the same resource teardown as
        // an explicit hide. Propagate it only after the native owners retire.
        let active_result: Result<()> = (|| 'active: loop {
            queue.dispatch_pending(state)?;
            if state.navigation.revoked() {
                eprintln!("aurora-layer: native menu navigation revoked");
                shutdown = true;
                break 'active Ok(());
            }
            if state.closed {
                shutdown = true;
                break 'active Ok(());
            }
            if let Some(refresh) = &mut placement {
                if placement_epoch != state.output_epoch {
                    placement_epoch = state.output_epoch;
                    refresh.refresh_at = Instant::now();
                }
                let output = state.entered_output_name();
                let configured = state.exact_size.filter(|_| output.is_some()
                    && state.text.as_ref().is_some_and(|s| layout_field_available(s.status(), xwayland)));
                let pid = refresh.request.pid;
                if let Some(message) = refresh.update(configured, || target.as_ref()?.floating_placement(pid, output?)) {
                    state.send(message);
                }
            }
            if let Some(size) = state.size {
                if renderer.is_none() {
                    renderer = Some(egl::Renderer::new(&conn, &surface, size)?);
                    if state.trace { eprintln!("aurora-layer-step: renderer"); }
                } else if !renderer.as_ref().unwrap().has_surface() {
                    renderer.as_mut().unwrap().attach_surface(&surface, size)?;
                    if state.trace { eprintln!("aurora-layer-step: reattach"); }
                }
            }
            queue.flush()?;
            let Some(guard) = queue.prepare_read() else { continue };
            let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let placement_timeout = placement.as_ref().and_then(FloatingRefresh::poll_timeout);
            let timeout = if state.size.is_none() {
                let deadline = Duration::from_secs(3).saturating_sub(started.elapsed());
                deadline.as_millis() as i32
            } else {
                placement_timeout.unwrap_or(-1)
            };
            let timeout = if let Some(at) = logic_deadline {
                let d = at.saturating_duration_since(Instant::now());
                if d.is_zero() {
                    drop(guard);
                    logic_deadline = None;
                    state.repaint.request();
                    continue;
                }
                let ms = ((d.as_millis() + 1).min(i32::MAX as u128)) as i32;
                if timeout < 0 { ms } else { timeout.min(ms) }
            } else { timeout };
            // SAFETY: both descriptors are borrowed from live owners. poll only
            // writes revents on the two stack entries.
            let count = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            if count == 0 {
                drop(guard);
                if logic_deadline.is_some_and(|at| Instant::now() >= at) || (state.size.is_some() && placement_timeout.is_some()) {
                    continue;
                }
                return Err("layer configure timed out".into());
            }
            if count < 0 {
                drop(guard);
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.into());
            }
            if fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                drop(guard);
                shutdown = true;
                break 'active Ok(());
            }
            if fds[0].revents != 0 {
                guard.read()?;
                queue.dispatch_pending(state)?;
                if state.closed {
                    shutdown = true;
                    break 'active Ok(());
                }
            } else {
                drop(guard);
            }
            if fds[1].revents & libc::POLLIN != 0 {
                let mut buf = [0u8; 16];
                if wake.read(&mut buf)? == 0 {
                    shutdown = true;
                    break 'active Ok(());
                }
                // Drain the burst first so any queued Hide or Disconnect aborts
                // stale Work::Render items without committing a buffer (W15.03/W15.04).
                let mut pending = Vec::new();
                let mut disconnected = false;
                let mut has_hide = false;
                loop {
                    match frames.try_recv() {
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                        Ok(work) => {
                            has_hide |= matches!(work, Work::Hide);
                            pending.push(work);
                        }
                    }
                }
                match classify_active_batch(disconnected, has_hide) {
                    ActiveBatchAction::ShutdownWithoutCommit => {
                        shutdown = true;
                        break 'active Ok(());
                    }
                    ActiveBatchAction::HideWithoutCommit => {
                        reopen = show_after_hide(&pending);
                        // Drop stale primitives but consume their atlas deltas
                        // in queue order while the warm context is still current.
                        for item in pending {
                            if !shutdown && let Work::Render(f) = item && !f.textures.is_empty() {
                                if let Some(r) = renderer.as_mut().filter(|r| r.has_surface()) {
                                    r.update_textures_only(f);
                                } else {
                                    shutdown = true; // missing atlas history: retire both halves
                                }
                            }
                        }
                        break 'active Ok(());
                    }
                    ActiveBatchAction::Process => {}
                }
                let mut pending = std::collections::VecDeque::from(pending);
                while let Some(work) = pending.pop_front() {
                    let frame = match work {
                        Work::WakeAt(at) => {
                            logic_deadline = Some(logic_deadline.map_or(at, |old| old.min(at)));
                            continue;
                        }
                        Work::Hide => break 'active Ok(()),
                        Work::Show { trace } => {
                            state.trace = trace;
                            continue;
                        }
                        Work::Render(frame) => frame,
                        Work::ShortcutHudProbe { request, lease, live } => {
                            let key = if passive && has_buffer && !state.closed && live.load(Ordering::Acquire)
                                && state.placement_outputs.len() == 1 {
                                state.entered_output_name().and_then(|name|
                                    crate::odin_sway::text_target::observe_shortcut_hud(&lease,
                                        conn.as_fd().as_raw_fd(), state.output_epoch, name))
                            } else { None };
                            let key = key.filter(|k| live.load(Ordering::Acquire) && k.matches_lease(&lease));
                            let changed = state.shortcut_hud.as_ref().is_some_and(|w| Some(w.key) != key);
                            state.shortcut_hud = key.map(|key| ShortcutHudWitness { request, lease, live, key });
                            state.send(Message::ShortcutHudObserved { request, key });
                            if state.shortcut_hud_drawn && (changed || key.is_none()) {
                                shutdown = true; break 'active Ok(());
                            }
                            continue;
                        }
                        Work::ShortcutBatteryCheck(ticket, seq) => {
                            let proven = has_buffer && namespace == "aurora-game-menu"
                                && state.input_epoch == ticket.input && ticket.ready()
                                && state.menu_keyboard_entered.get() && !state.menu_keyboard_revoked.get()
                                && shortcut_battery.as_ref().is_some_and(|lease| lease.ticket.same(&ticket)
                                    && lease.window.recheck(ticket.scope, conn.as_fd().as_raw_fd()));
                            let checked_at = Instant::now();
                            // Bounded compositor barrier: a newer queued command or lost seat
                            // rejects this specific request; do not send any input. The receipt
                            // clock starts at the actual window proof, not a delayed barrier.
                            let valid = proven && commit_acknowledged(&conn, &mut queue, state, &wake)
                                && checked_at.elapsed() < SHORTCUT_RECEIPT_TTL
                                && state.input_epoch == ticket.input && !state.closed
                                && state.menu_keyboard_entered.get() && !state.menu_keyboard_revoked.get();
                            ticket.finish(seq, checked_at, valid);
                            if !valid && shortcut_battery.as_ref().is_some_and(|lease| lease.ticket.same(&ticket)) {
                                shortcut_battery = None;
                            }
                            state.repaint.request();
                            continue;
                        }
                        Work::Commit(value) => {
                            // A compositor that stops dispatching must not keep
                            // the pad captured. The barrier monitors cancellation
                            // and never waits indefinitely for a display.sync.
                            let ok = target.as_ref().is_some_and(Guard::unchanged)
                                && text::synchronize(&conn, &mut queue, state, &wake).unwrap_or(false)
                                && !state.closed
                                && target.as_ref().and_then(|guard| guard.with_current_focus(|| {
                                    state.text.as_mut().is_some_and(|t| t.commit(value))
                                })) == Some(true)
                                && commit_acknowledged(&conn, &mut queue, state, &wake);
                            state.finish_commit(ok);
                            shutdown = true;
                            break 'active Ok(());
                        }
                        Work::CommitFallback(value) => {
                            // The active visit owns its current seat in State. Clone only
                            // this exact proxy before the fallback borrows State mutably
                            // and dispatches its existing focus/removal checks.
                            let seat = state.seat.clone_current_proxy();
                            let ok = text::commit_fallback(
                                &conn,
                                &mut queue,
                                &globals,
                                seat.as_ref(),
                                state,
                                target.as_ref(),
                                value,
                            );
                            state.finish_commit(ok);
                            shutdown = true;
                            break 'active Ok(());
                        }
                    };
                    let size = state.size.ok_or("frame before configure")?;
                    if renderer.is_none() {
                        renderer = Some(egl::Renderer::new(&conn, &surface, size)?);
                        if state.trace { eprintln!("aurora-layer-step: renderer"); }
                    } else if !renderer.as_ref().unwrap().has_surface() {
                        renderer.as_mut().unwrap().attach_surface(&surface, size)?;
                        if state.trace { eprintln!("aurora-layer-step: reattach"); }
                    }
                    // Do not submit a frame still using geometry already revoked by
                    // a resize, a lost native field, or a changed Sway target.
                    let floating_configured = state.exact_size == Some(size)
                        && placement_epoch == state.output_epoch
                        && state.entered_output_name().is_some()
                        && state.text.as_ref().is_some_and(|s| layout_field_available(s.status(), xwayland));
                    let stale_placement = frame.floating_placement.is_some()
                        && (!floating_configured
                            || frame.floating_placement != placement.as_ref().and_then(|p| p.current));
                    // Return the slot without registering a callback or mapping a stale buffer.
                    if frame.input_epoch!=state.input_epoch || frame.layout_size != size || stale_placement {
                        renderer.as_mut().unwrap().update_textures_only(frame);
                        if state.trace { eprintln!("aurora-layer-step: skip"); }
                        state.send(Message::Redraw);
                        continue;
                    }
                    // A shortcut gets a read-only cancel witness, never a Steam
                    // navigation request. Only the FIRST valid frame can obtain it.
                    if let Some(lease) = shortcut_battery.as_ref()
                        && (lease.ticket.input != state.input_epoch || !frame.shortcut_battery.as_ref().is_some_and(|t| t.same(&lease.ticket)))
                    { shortcut_battery = None; }
                    if !has_buffer && namespace == "aurora-game-menu" && frame.navigation.is_none()
                        && let Some(ticket) = frame.shortcut_battery.as_ref()
                    {
                        if ticket.input == state.input_epoch
                            && let Some(window) = ShortcutBatteryWindow::begin(ticket.scope, conn.as_fd().as_raw_fd())
                        {
                            shortcut_battery = Some(ShortcutBatteryLease { ticket: ticket.clone(), window });
                        } else { ticket.revoke(); }
                    }
                    // ACQUIRE is allowed only after the empty configure commit
                    // and before the first real buffer. A denied or absent
                    // protocol retains the normal exclusive keyboard policy.
                    if !has_buffer && namespace == "aurora-game-menu"
                        && let Some(ticket) = frame.navigation.as_ref()
                    {
                        let request = ticket.live().then_some(()).ok_or("capture").and_then(|()| {
                            let pid = crate::odin_sway::text_target::ManagedMenuFullscreen::navigation_peer(
                                fullscreen_return.as_ref(), conn.as_fd().as_raw_fd(), ticket.game,
                            )?;
                            if !ticket.live() { return Err("capture"); }
                            let menu = globals.bind::<navigation::Menu, _, _>(&q, 1..=1, state.surface_epoch)
                                .map_err(|_| "protocol_unavailable")?;
                            Ok((menu, pid))
                        });
                        // The peer proof above has its own finite budget. Do
                        // not send acquire when a Hide or capture retirement
                        // reached the worker in that interval.
                        if !navigation_frame_current(state, ticket, frame.input_epoch, size)
                            || !navigation_controls_current(&mut wake, &frames, &mut pending)
                        {
                            if let Ok((menu, _)) = request { menu.destroy(); }
                            aborted_navigation = true;
                            shutdown = true;
                            break 'active Ok(());
                        }
                        match request {
                            Err(reason) => eprintln!("aurora-layer: native menu navigation unavailable reason={reason}"),
                            Ok((menu, pid)) => {
                                state.navigation_first_frame_pending = true;
                                menu.acquire(&surface, pid, ticket.game.1);
                                state.navigation.binding = Some((menu, ticket.clone()));
                                let confirmed = navigation_acknowledged(&conn, &mut queue, state, &mut wake, &frames,
                                    &mut pending, ticket, frame.input_epoch, size);
                                match navigation_first_frame(confirmed, state.navigation.active()) {
                                    NavigationFirstFrame::Abort => {
                                        // Retire the exact route before dispatch or
                                        // teardown. Any later Grant/Action has no
                                        // binding; the unconfirmed frame never maps.
                                        state.navigation.revoke();
                                        state.navigation.destroy();
                                        eprintln!("aurora-layer: native menu navigation first-frame barrier aborted");
                                        aborted_navigation = true;
                                        shutdown = true;
                                        break 'active Ok(());
                                    }
                                    NavigationFirstFrame::Granted => {
                                        fullscreen_return = None;
                                        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                                        eprintln!("aurora-layer: native menu navigation granted");
                                    }
                                    NavigationFirstFrame::Refused => {
                                        let reason = state.navigation.refusal();
                                        eprintln!("aurora-layer: native menu navigation unavailable reason={reason}");
                                        state.navigation.destroy();
                                    }
                                }
                            }
                        }
                    }
                    let revoked = !state.closed && state.navigation.revoked();
                    if state.closed || revoked {
                        if revoked {
                            eprintln!("aurora-layer: native menu navigation revoked");
                        }
                        if state.navigation_first_frame_pending {
                            state.navigation.revoke();
                            state.navigation.destroy();
                            aborted_navigation = true;
                        }
                        shutdown = true;
                        break 'active Ok(());
                    }
                    // The queued egui meshes may already contain a shortcut
                    // HUD. If its lease/window/output changed, discard before
                    // swap (do not merely suppress the receipt).
                    if let Some(draw) = frame.managed_hud
                        && let crate::overlay::ManagedHudTarget::Shortcut(key) = draw.key
                    {
                        let valid = passive && state.shortcut_hud.as_ref().is_some_and(|w|
                            w.verify(&conn, state.output_epoch, state.entered_output_name(), key));
                        if !valid {
                            renderer.as_mut().unwrap().update_textures_only(frame);
                            if let Some(w) = state.shortcut_hud.take() {
                                state.send(Message::ShortcutHudObserved { request: w.request, key: None });
                            }
                            shutdown = true; break 'active Ok(());
                        }
                        state.shortcut_hud_drawn = true;
                    }
                    if state.navigation_first_frame_pending
                        && (!frame.navigation.as_ref().is_some_and(|ticket|
                            navigation_frame_current(state, ticket, frame.input_epoch, size))
                            || !navigation_controls_current(&mut wake, &frames, &mut pending))
                    {
                        state.navigation.revoke();
                        state.navigation.destroy();
                        aborted_navigation = true;
                        shutdown = true;
                        break 'active Ok(());
                    }
                    surface.frame(&q, state.surface_epoch);
                    // Only the isolated test drawer supplies a label. Normal sessions
                    // incur no feedback objects, per-frame logging or capture.
                    if let Some(label) = frame.probe_label {
                        let feedback: &mut Option<wp_presentation::WpPresentation> =
                            presentation.get_or_insert_with(|| globals.bind(&q, 1..=1, ()).ok());
                        if let Some(p) = feedback {
                            p.feedback(&surface, &q, label);
                        }
                    }
                    if let Some(draw)=frame.managed_hud.filter(|d|d.sequence!=0)
                        && passive && draw.key.output_generation()==state.output_epoch
                        && state.placement_outputs.len()==1 && state.entered_output_name().is_some()
                    {
                        let feedback=presentation.get_or_insert_with(||globals.bind(&q,1..=1,()).ok());
                        if let Some(p)=feedback {
                            p.feedback(&surface,&q,ManagedHudFeedback {
                                draw,surface:state.surface_epoch,input:state.input_epoch,
                                output:state.output_epoch,synced:AtomicBool::new(false),invalid:AtomicBool::new(false),
                            });
                        }
                    }
                    if state.trace { eprintln!("aurora-layer-step: paint"); }
                    renderer.as_mut().unwrap().paint(frame, size)?;
                    if state.trace { eprintln!("aurora-layer-step: swap"); }
                    if !has_buffer && let Some(lease) = shortcut_battery.as_ref() {
                        lease.ticket.mark_ready();
                        state.repaint.request();
                    }
                    has_buffer = true;
                    state.navigation_first_frame_pending = false;
                }
            }
        })();
        drop(shortcut_battery);
        if active_result.is_err() {
            shutdown = true;
            if state.navigation_first_frame_pending && !has_buffer {
                state.navigation.revoke();
                state.navigation.destroy();
                aborted_navigation = true;
            }
        }

        // Observe the actual 1->0 under our still-mapped exclusive layer.
        // Do not issue a fullscreen command here: Sway may briefly focus the
        // game during fullscreen-enable, before reinstalling the layer.
        if has_buffer && !state.closed && active_result.is_ok()
            && state.menu_keyboard_entered.get() && !state.menu_keyboard_revoked.get()
            && let Some(lease) = fullscreen_return.as_mut()
        {
            lease.before_unmap();
            // Deliver pending actual seat notifications while the layer is
            // still active. A third-party takeover/leave retires this lease.
            if queue.roundtrip(state).is_err() || state.closed || state.menu_keyboard_revoked.get() {
                fullscreen_return = None;
            }
        } else {
            fullscreen_return = None;
        }
        // Release cursor and seat bindings before unmapping so Sway never keeps a
        // software cursor or exclusive keyboard grab over the fullscreen game
        // after multi-page menu return (W15.03/W15.04).
        state.phase = WorkerPhase::Teardown;
        let close = (has_buffer && !state.closed && namespace == "aurora-game-menu"
            && crate::odin_session::is_drm_session())
            .then(crate::odin_sway::feedback::DrawerCloseWindow::begin);
        state.seat.clear_cursor();
        // wl_pointer.release invalidates the object. Submit the hide while
        // the last active enter serial still belongs to that object.
        conn.flush()?;
        // Also consumes the bound seat. An earlier GlobalRemove may
        // already have retired it; never release the same proxy twice.
        state.seat.release_on_close();
        // wl_egl_window can already own a native buffer before our first
        // successful swap. It needs the same null-attach transaction.
        let teardown = TeardownPlan::for_surface(
            has_buffer,
            renderer.as_ref().is_some_and(egl::Renderer::has_surface),
            state.closed,
        );
        // Remove the full-output layer before detaching EGLSurface. A
        // null-buffer commit with cleared keyboard interactivity and input/opaque
        // regions unmaps a layer surface cleanly without destroying the native
        // window that EGL still owns.
        if teardown.release_interactivity_and_regions {
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            let empty = compositor.create_region(&q, ());
            surface.set_input_region(Some(&empty));
            surface.set_opaque_region(None);
            empty.destroy();
        }
        if teardown.unmap_null_buffer {
            surface.attach(None, 0, 0);
            if surface.version() >= 4 {
                surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            } else {
                surface.damage(0, 0, i32::MAX, i32::MAX);
            }
        }
        if teardown.commit_before_egl_drop {
            surface.commit();
            conn.flush()?;
            if teardown.unmap_null_buffer && presentation.is_some() {
                mark_teardown("unmap");
            }
        }

        let park = !shutdown && warm && !state.closed;
        if park {
            if let Some(r) = &mut renderer {
                r.detach_surface();
            }
        } else {
            // Drop destroys the painter with its context current, then detaches
            // EGL before either Wayland object can be destroyed.
            drop(renderer.take());
        }
        state.navigation.destroy();
        layer.destroy();
        surface.destroy();
        drop(layer);
        drop(surface);
        // Even compositor-closed roles must drain their destroy requests;
        // the protocol barrier is not evidence of physical presentation.
        if aborted_navigation {
            // The peer just failed (or was cancelled inside) a bounded sync.
            // Flush destruction and give a responsive peer a short bounded
            // chance to confirm release; never park or reopen the old route.
            // Timeout/disconnect leaves the nested guard uncommitted.
            if navigation_teardown_acknowledged(&conn, &mut queue, state) {
                if let Some(layer) = return_layer { layer.released(); }
            }
            return active_result;
        }
        queue.roundtrip(state)?;
        // The compositor has released interactivity and destroyed the native
        // surface. Only an exact, directly focused original game can be
        // restored now. Input mode, controller capture and OSK stay unchanged.
        if let Some(lease) = fullscreen_return { lease.after_unmap(); }
        if let Some(close) = close {
            close.released();
        }
        if presentation.is_some() {
            mark_teardown("destroy");
        }
        active_result?;
        // Only the actual destroy roundtrip releases a pending game exit.
        // An error drops the guard uncommitted and revokes the handoff.
        if let Some(layer) = return_layer { layer.released(); }
        if park {
            state.size = None;
            state.seat = Default::default();
            state.phase = WorkerPhase::Parked;
            if let Some(trace) = reopen {
                // The null commit, destroy and roundtrip have completed. An
                // obsolete Hidden must not dismiss the newly requested surface.
                state.trace = trace;
                state.repaint.request();
                continue 'session;
            }
            state.send(Message::Hidden);

            'parked: loop {
                queue.dispatch_pending(state)?;
                queue.flush()?;
                let Some(guard) = queue.prepare_read() else { continue };
                let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                // SAFETY: both descriptors are borrowed from live owners.
                let count = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if count < 0 {
                    drop(guard);
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e.into());
                }
                if fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    drop(guard);
                    break 'session;
                }
                if fds[0].revents != 0 {
                    guard.read()?;
                    queue.dispatch_pending(state)?;
                } else {
                    drop(guard);
                }
                if fds[1].revents & libc::POLLIN != 0 {
                    let mut buf = [0u8; 16];
                    if wake.read(&mut buf)? == 0 {
                        break 'session;
                    }
                    let mut outcome = ParkedOutcome::StayParked { ack_hidden: false };
                    loop {
                        match frames.try_recv() {
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                outcome = fold_parked_work(outcome, None);
                                break;
                            }
                            Ok(work) => {
                                outcome = fold_parked_work(outcome, Some(&work));
                            }
                        }
                    }
                    match outcome {
                        ParkedOutcome::Exit => break 'session,
                        ParkedOutcome::Wake { trace } => {
                            state.trace = trace;
                            break 'parked;
                        }
                        ParkedOutcome::StayParked { ack_hidden } => {
                            if ack_hidden {
                                state.send(Message::Hidden);
                            }
                        }
                    }
                }
            }
        } else {
            break 'session;
        }
    }

    drop(renderer);
    if shell.version() >= 3 {
        shell.destroy();
    }
    conn.flush()?;
    Ok(())
}

/// Suppress mapping passive `aurora-game-toast` Wayland `Layer::Overlay`
/// surfaces during dedicated Odin DRM direct-scanout sessions unless the user
/// explicitly opts into composited toasts (`AURORA_TOAST_ALLOW_COMPOSITION=1`).
/// Preserves clean zero-layer idle state for DRM primary-plane promotion.
fn passive_toast_suppressed_for_scanout(
    passive: bool,
    drm_session: bool,
    allow_composition: Option<&str>,
) -> bool {
    passive && drm_session && allow_composition != Some("1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SurfaceInputPolicy {
    namespace: &'static str,
    keyboard_interactivity_none: bool,
    empty_input_region: bool,
    bind_seat: bool,
}

impl SurfaceInputPolicy {
    fn for_mode(passive: bool, keyboard: bool) -> Self {
        if passive {
            Self {
                namespace: "aurora-game-toast",
                keyboard_interactivity_none: true,
                empty_input_region: true,
                bind_seat: false,
            }
        } else if keyboard {
            Self {
                namespace: "aurora-game-keyboard",
                keyboard_interactivity_none: true,
                empty_input_region: false,
                bind_seat: true,
            }
        } else {
            Self {
                namespace: "aurora-game-menu",
                keyboard_interactivity_none: false,
                empty_input_region: false,
                bind_seat: true,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveBatchAction {
    Process,
    HideWithoutCommit,
    ShutdownWithoutCommit,
}

fn classify_active_batch(disconnected: bool, has_hide: bool) -> ActiveBatchAction {
    if disconnected {
        ActiveBatchAction::ShutdownWithoutCommit
    } else if has_hide {
        ActiveBatchAction::HideWithoutCommit
    } else {
        ActiveBatchAction::Process
    }
}

/// A Hide always tears down the old surface. Only the last subsequent Show
/// can reopen it, after the teardown barrier, never by painting a stale frame.
fn show_after_hide(batch: &[Work]) -> Option<bool> {
    let mut seen_hide = false;
    let mut reopen = None;
    for item in batch {
        match item {
            Work::Hide => { seen_hide = true; reopen = None; }
            Work::Show { trace } if seen_hide => reopen = Some(*trace),
            _ => {}
        }
    }
    reopen
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParkedOutcome {
    StayParked { ack_hidden: bool },
    Wake { trace: bool },
    Exit,
}

fn fold_parked_work(current: ParkedOutcome, item: Option<&Work>) -> ParkedOutcome {
    match (current, item) {
        (ParkedOutcome::Exit, _) | (_, None) => ParkedOutcome::Exit,
        (_, Some(Work::Render(f))) if !f.textures.is_empty() => ParkedOutcome::Exit,
        (_, Some(Work::Show { trace })) => ParkedOutcome::Wake { trace: *trace },
        (_, Some(Work::Hide)) => ParkedOutcome::StayParked { ack_hidden: true },
        // W15.03/W15.04: Drop stale renders/commits while parked without
        // recreating wl_surface / zwlr_layer_surface_v1.
        (other, Some(Work::WakeAt(_) | Work::Render(_) | Work::Commit(_) | Work::CommitFallback(_) | Work::ShortcutBatteryCheck(..) | Work::ShortcutHudProbe { .. })) => other,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TeardownPlan {
    release_interactivity_and_regions: bool,
    unmap_null_buffer: bool,
    commit_before_egl_drop: bool,
}

impl TeardownPlan {
    fn for_surface(has_buffer: bool, egl_attached: bool, compositor_closed: bool) -> Self {
        if compositor_closed {
            Self {
                release_interactivity_and_regions: false,
                unmap_null_buffer: false,
                commit_before_egl_drop: false,
            }
        } else {
            Self {
                release_interactivity_and_regions: true,
                unmap_null_buffer: has_buffer || egl_attached,
                commit_before_egl_drop: true,
            }
        }
    }
}

// A probe label is available only on disposable, signed-out test surfaces.
// These timestamps bound client work. They do not imply KMS completion.
fn mark_teardown(stage: &str) {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts refers to writable timespec storage.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
        let ns = i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec);
        eprintln!("aurora-layer-release: {stage} {ns}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveBatchAction, CommitLatch, FloatingPlacement, FloatingRefresh, Frame, Host, Message,
        ParkedOutcome, SurfaceInputPolicy, TeardownPlan, TextRequestKey, UnixStream, Work,
        classify_active_batch, fold_parked_work, mpsc, passive_toast_suppressed_for_scanout,
        NavigationSyncStep, NavigationFirstFrame, NAVIGATION_DEFERRED_LIMIT, navigation_sync_step,
        navigation_first_frame, surface_input_current, WorkerPhase,
        drain_navigation_controls, navigation_controls_current, navigation_acknowledged,
        NAVIGATION_SYNC_TIMEOUT, Navigation, State, Wake,
    };
    use std::{io::{Read, Write}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

    fn dummy_frame() -> Frame {
        Frame {
            navigation: None,
            shortcut_battery: None,
            input_epoch: 0,
            managed_hud: None,
            layout_size: [1920, 1080],
            floating_placement: None,
            ppp: 1.5,
            primitives: std::sync::Arc::from([]),
            textures: egui::TexturesDelta::default(),
            probe_label: None,
        }
    }

    #[test]
    fn w53_m29i_navigation_barrier_confirmation_never_beats_hide_revoke_or_timeout() {
        use NavigationSyncStep::*;
        // Actual worker decision: pre-ack or a readable descriptor remains
        // pending. Only a live, current, quiescent acknowledged visit maps.
        assert_eq!(navigation_sync_step(false, true, true, false, true), Wait);
        assert_eq!(navigation_sync_step(true, true, true, false, false), Wait);
        assert_eq!(navigation_sync_step(true, true, true, false, true), Confirmed);
        for ack in [false, true] {
            assert_eq!(navigation_sync_step(ack, false, true, false, true), Abort); // seat/capture/epoch
            assert_eq!(navigation_sync_step(ack, true, false, false, true), Abort); // hide/disconnect
            assert_eq!(navigation_sync_step(ack, true, true, true, true), Abort); // no/late ack
        }
    }

    #[test]
    fn w53_m29i_only_confirmed_route_can_map_and_no_pending_input_is_delivered() {
        assert_eq!(navigation_first_frame(true, true), NavigationFirstFrame::Granted);
        assert_eq!(navigation_first_frame(true, false), NavigationFirstFrame::Refused);
        assert_eq!(navigation_first_frame(false, false), NavigationFirstFrame::Abort);
        // A real grant notification without the sync receipt is historical
        // provenance only: no first buffer or pending input may escape it.
        assert_eq!(navigation_first_frame(false, true), NavigationFirstFrame::Abort);
        assert!(!surface_input_current(WorkerPhase::Active, true, true, 17));
        assert!(surface_input_current(WorkerPhase::Active, false, true, 17));
        assert!(!surface_input_current(WorkerPhase::Teardown, false, true, 17));
        assert!(!surface_input_current(WorkerPhase::Active, false, true, 0));
    }

    #[test]
    fn w53_m29i_navigation_control_drain_preserves_order_and_hide_wins() {
        let (tx, rx) = mpsc::sync_channel(8);
        let mut pending = std::collections::VecDeque::new();
        let first = Instant::now();
        let second = first + Duration::from_millis(1);
        pending.push_back(Work::WakeAt(first));
        assert!(tx.try_send(Work::Render(dummy_frame())).is_ok());
        assert!(tx.try_send(Work::WakeAt(second)).is_ok());
        assert!(drain_navigation_controls(&rx, &mut pending));
        assert!(matches!(pending.pop_front(), Some(Work::WakeAt(at)) if at == first));
        assert!(matches!(pending.pop_front(), Some(Work::Render(_))));
        assert!(matches!(pending.pop_front(), Some(Work::WakeAt(at)) if at == second));
        assert!(tx.try_send(Work::Render(dummy_frame())).is_ok());
        assert!(tx.try_send(Work::Hide).is_ok());
        assert!(!drain_navigation_controls(&rx, &mut pending));
        let (tx, rx) = mpsc::sync_channel(1);
        drop(tx);
        assert!(!drain_navigation_controls(&rx, &mut pending));
    }

    #[test]
    fn w53_m29i_navigation_wake_closure_and_deferred_pressure_abort_without_peer() {
        // Actual wake check on synthetic socketpair/channel only, not a
        // compositor, input seat or live surface.
        let (mut wake, mut peer) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(2);
        let mut pending = std::collections::VecDeque::new();
        assert!(navigation_controls_current(&mut wake, &rx, &mut pending));
        assert!(tx.try_send(Work::WakeAt(Instant::now())).is_ok());
        peer.write_all(&[1]).unwrap();
        assert!(navigation_controls_current(&mut wake, &rx, &mut pending));
        assert_eq!(pending.len(), 1);
        // Host close may leave its Sender alive. HUP/EOF still aborts.
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(!navigation_controls_current(&mut wake, &rx, &mut pending));
        while pending.len() < NAVIGATION_DEFERRED_LIMIT { pending.push_back(Work::WakeAt(Instant::now())); }
        assert!(tx.try_send(Work::WakeAt(Instant::now())).is_ok());
        assert!(!drain_navigation_controls(&rx, &mut pending));
        assert_eq!(pending.len(), NAVIGATION_DEFERRED_LIMIT);
    }

    #[test]
    fn w53_m29i_navigation_real_sync_helper_with_synthetic_wayland_peer() {
        // The actual Wayland event queue/poll/dispatch helper is exercised
        // against an isolated socketpair, not the compositor or any input seat.
        #[derive(Clone, Copy, Debug)]
        enum Case { Confirm, NoConfirm, LateConfirm, HideWithConfirm, RevokeWithConfirm }
        for case in [Case::Confirm, Case::NoConfirm, Case::LateConfirm,
            Case::HideWithConfirm, Case::RevokeWithConfirm]
        {
            let (client, mut peer) = UnixStream::pair().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let conn = wayland_client::Connection::from_socket(client).unwrap();
            let mut queue = conn.new_event_queue::<State>();
            let (sender, _events) = mpsc::channel();
            let mut state = State {
                trace: false, sender, commit_latch: Default::default(),
                repaint: Wake::new(&egui::Context::default()), phase: WorkerPhase::Active,
                surface_epoch: 1, input_epoch: 17, navigation: Default::default(),
                navigation_first_frame_pending: true, first_menu_callback: false,
                menu_keyboard_entered: Default::default(), menu_keyboard_revoked: Default::default(),
                closed: false, size: Some([640, 480]), exact_size: Some([640, 480]),
                watch_outputs: false, watch_managed_output: false, placement_outputs: Vec::new(),
                output_epoch: 1, clock_id: None, shortcut_hud: None, shortcut_hud_drawn: false,
                seat: Default::default(), text: None, clipboard: Default::default(),
            };
            let capture = Arc::new(AtomicBool::new(true));
            let ticket = Navigation::new((1, 42, 3), Arc::clone(&capture));
            let (mut wake, mut signal) = UnixStream::pair().unwrap();
            let (tx, frames) = mpsc::sync_channel(8);
            let (finished, finish_rx) = mpsc::channel();
            let server = std::thread::spawn(move || {
                // wl_display.sync(object=1, opcode=0, size=12, callback id).
                // The synthetic peer only recognizes this fixed request.
                let mut request = [0u8; 12];
                peer.read_exact(&mut request).unwrap();
                let word = |at: usize| u32::from_ne_bytes(request[at..at + 4].try_into().unwrap());
                assert_eq!(word(0), 1);
                assert_eq!(word(4), 12u32 << 16);
                let callback = word(8);
                let confirm = |peer: &mut UnixStream| {
                    // wl_callback.done + wl_display.delete_id for precisely
                    // the received callback, no surface or input protocol.
                    for value in [callback, 12u32 << 16, 1, 1, (12u32 << 16) | 1, callback] {
                        peer.write_all(&value.to_ne_bytes()).unwrap();
                    }
                };
                match case {
                    Case::Confirm => confirm(&mut peer),
                    Case::HideWithConfirm => {
                        assert!(tx.try_send(Work::Hide).is_ok());
                        signal.write_all(&[1]).unwrap();
                        confirm(&mut peer);
                    }
                    Case::RevokeWithConfirm => {
                        capture.store(false, Ordering::Release);
                        confirm(&mut peer);
                    }
                    Case::NoConfirm | Case::LateConfirm => {}
                }
                // Keep both synthetic endpoints alive while waiting: no
                // accidental HUP can masquerade as a genuine timeout.
                finish_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                if matches!(case, Case::LateConfirm) { confirm(&mut peer); }
            });
            let mut pending = std::collections::VecDeque::new();
            let start = Instant::now();
            let confirmed = navigation_acknowledged(&conn, &mut queue, &mut state, &mut wake,
                &frames, &mut pending, &ticket, 17, [640, 480]);
            let elapsed = start.elapsed();
            finished.send(()).unwrap();
            server.join().unwrap();
            assert_eq!(confirmed, matches!(case, Case::Confirm), "{case:?}");
            if matches!(case, Case::NoConfirm | Case::LateConfirm) {
                assert!(elapsed >= NAVIGATION_SYNC_TIMEOUT.saturating_sub(Duration::from_millis(10)), "{case:?}: {elapsed:?}");
            }
            assert!(elapsed < Duration::from_secs(2), "{case:?}: {elapsed:?}");
            // No fake input or map, even if the peer wrote a late confirmation.
            assert!(_events.try_recv().is_err());
        }
    }

    #[test]
    fn w36b_commit_latch_resolves_once_even_on_worker_exit() {
        let latch = CommitLatch::default();
        assert!(latch.finish(false).is_none());
        assert!(latch.begin() && !latch.begin());
        assert!(matches!(latch.finish(false), Some(Message::NotInserted)));
        assert!(latch.finish(false).is_none());
        assert!(latch.begin());
        assert!(matches!(latch.finish(true), Some(Message::CommitSent)));
        assert!(latch.finish(false).is_none());
    }

    #[test]
    fn w36b_disconnected_worker_rejects_both_enqueue_routes() {
        let (frames, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        let (_, events) = mpsc::channel();
        let (wake, _peer) = UnixStream::pair().unwrap();
        let mut host = Host { frames, events, wake, commit_latch: Default::default(), keyboard_ticket: 0, track_pages: false, drew_pages: false };
        assert!(!host.commit_text("test".into()));
        assert!(!host.commit_fallback_text("test".into()));
        assert!(host.commit_latch.finish(false).is_none());
    }

    #[test]
    fn w2c_xwayland_geometry_is_paint_only_and_never_available_to_protected_fields() {
        use super::{layout_field_available, text::Status};
        assert!(layout_field_available(Status::Active, false));
        assert!(layout_field_available(Status::Waiting, true));
        assert!(layout_field_available(Status::Unsupported, true));
        assert!(!layout_field_available(Status::Waiting, false));
        for blocked in [Status::Protected, Status::Lost, Status::Busy] {
            assert!(!layout_field_available(blocked, false) && !layout_field_available(blocked, true));
        }
    }

    #[test]
    fn g11_03_layer_retires_unmatched_or_stale_floating_geometry() {
        let request = TextRequestKey { app_id: 1, token: "sample".into(), pid: 42, request_id: 7 };
        let known = FloatingPlacement {
            output_size_px: [1920, 1080],
            window_origin_px: [240, 570],
            window_size_px: [1440, 480],
            max_game_pixel_scale: 1,
        };
        let mut refresh = FloatingRefresh::new(request.clone());
        assert!(refresh.update(Some([1920, 1079]), || Some(known)).is_none());
        assert!(matches!(
            refresh.update(Some([1920, 1080]), || Some(known)),
            Some(Message::FloatingPlacement { request: current, placement: Some(p) }) if current == request && p == known
        ));
        assert!(matches!(
            refresh.update(None, || unreachable!("no exact active configure")),
            Some(Message::FloatingPlacement { request: current, placement: None }) if current == request
        ));
        assert!(refresh.poll_timeout().is_none());
        assert!(refresh.update(Some([1920, 1080]), || Some(known)).is_some());
        refresh.refresh_at = std::time::Instant::now();
        assert!(matches!(
            refresh.update(Some([1920, 1080]), || None),
            Some(Message::FloatingPlacement { placement: None, .. })
        ));
    }

    #[test]
    fn passive_toast_surface_sets_empty_input_region_and_skips_seat_and_keyboard_grab() {
        assert_eq!(
            SurfaceInputPolicy::for_mode(true, false),
            SurfaceInputPolicy {
                namespace: "aurora-game-toast",
                keyboard_interactivity_none: true,
                empty_input_region: true,
                bind_seat: false,
            }
        );
        assert_eq!(
            SurfaceInputPolicy::for_mode(false, true),
            SurfaceInputPolicy {
                namespace: "aurora-game-keyboard",
                keyboard_interactivity_none: true,
                empty_input_region: false,
                bind_seat: true,
            }
        );
        assert_eq!(
            SurfaceInputPolicy::for_mode(false, false),
            SurfaceInputPolicy {
                namespace: "aurora-game-menu",
                keyboard_interactivity_none: false,
                empty_input_region: false,
                bind_seat: true,
            }
        );
    }

    #[test]
    fn teardown_plan_unmaps_mapped_layers_and_releases_regions_for_scanout_recovery() {
        assert_eq!(
            TeardownPlan::for_surface(true, true, false),
            TeardownPlan {
                release_interactivity_and_regions: true,
                unmap_null_buffer: true,
                commit_before_egl_drop: true,
            }
        );
        // A failed first swap can still leave wl_egl_window's buffer attached.
        assert!(TeardownPlan::for_surface(false, true, false).unmap_null_buffer);
        // No EGL surface was ever attached: no null buffer needed, but still
        // release interactivity/regions, commit, destroy and roundtrip.
        assert_eq!(
            TeardownPlan::for_surface(false, false, false),
            TeardownPlan {
                release_interactivity_and_regions: true,
                unmap_null_buffer: false,
                commit_before_egl_drop: true,
            }
        );
        // A closed layer no longer accepts state changes. Still drain destroy requests.
        assert_eq!(
            TeardownPlan::for_surface(true, true, true),
            TeardownPlan {
                release_interactivity_and_regions: false,
                unmap_null_buffer: false,
                commit_before_egl_drop: false,
            }
        );
    }

    #[test]
    fn parked_work_drops_renders_and_suppresses_spurious_show_hide_bursts() {
        let initial = ParkedOutcome::StayParked { ack_hidden: false };
        // Stale Work::Render and Work::Commit while parked never recreate a surface.
        let frame = dummy_frame();
        assert_eq!(frame.input_epoch, 0);
        assert!(frame.managed_hud.is_none());
        assert!(frame.shortcut_battery.is_none());
        let after_render = fold_parked_work(initial, Some(&Work::Render(frame)));
        assert_eq!(after_render, ParkedOutcome::StayParked { ack_hidden: false });
        let after_commit = fold_parked_work(after_render, Some(&Work::Commit("abc".into())));
        assert_eq!(after_commit, ParkedOutcome::StayParked { ack_hidden: false });

        // Show followed immediately by Hide in the same wake burst stays parked with zero surfaces.
        let woken = fold_parked_work(initial, Some(&Work::Show { trace: true }));
        assert_eq!(woken, ParkedOutcome::Wake { trace: true });
        let cancelled = fold_parked_work(woken, Some(&Work::Hide));
        assert_eq!(cancelled, ParkedOutcome::StayParked { ack_hidden: true });

        // Hide followed by Show wakes cleanly; trailing stale Render does not override wake.
        let reopened = fold_parked_work(cancelled, Some(&Work::Show { trace: false }));
        let reopened = fold_parked_work(reopened, Some(&Work::Render(dummy_frame())));
        assert_eq!(reopened, ParkedOutcome::Wake { trace: false });

        // Disconnect always exits immediately.
        assert_eq!(fold_parked_work(reopened, None), ParkedOutcome::Exit);
    }

    #[test]
    fn cancelled_parked_atlas_delta_retires_renderer_without_painting() {
        let mut f = dummy_frame();
        f.textures.free(egui::TextureId::Managed(1));
        let action = fold_parked_work(ParkedOutcome::StayParked { ack_hidden: false }, Some(&Work::Render(f)));
        assert_eq!(action, ParkedOutcome::Exit);
    }

    #[test]
    fn active_hide_then_show_reopens_only_after_teardown_and_ignores_old_ticks() {
        let tick = Work::WakeAt(std::time::Instant::now());
        assert_eq!(super::show_after_hide(&[Work::Show { trace: true }, Work::Hide]), None);
        assert_eq!(super::show_after_hide(&[Work::Hide, tick, Work::Show { trace: false }]), Some(false));
        assert_eq!(super::show_after_hide(&[Work::Hide, Work::Show { trace: true }, Work::Hide]), None);
    }

    #[test]
    fn active_batch_aborts_pending_renders_on_hide_or_disconnect() {
        assert_eq!(classify_active_batch(false, false), ActiveBatchAction::Process);
        assert_eq!(classify_active_batch(false, true), ActiveBatchAction::HideWithoutCommit);
        assert_eq!(classify_active_batch(true, false), ActiveBatchAction::ShutdownWithoutCommit);
        assert_eq!(classify_active_batch(true, true), ActiveBatchAction::ShutdownWithoutCommit);
    }

    #[test]
    fn passive_toast_surface_is_suppressed_in_drm_direct_scanout_unless_opted_in() {
        assert!(passive_toast_suppressed_for_scanout(true, true, None));
        assert!(passive_toast_suppressed_for_scanout(true, true, Some("0")));
        assert!(!passive_toast_suppressed_for_scanout(true, true, Some("1")));
        assert!(!passive_toast_suppressed_for_scanout(true, false, None));
        assert!(!passive_toast_suppressed_for_scanout(false, true, None));
    }
}
