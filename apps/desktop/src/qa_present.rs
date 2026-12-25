//! QA-only observations of the existing root surface, not a frame-pacing mechanism.
use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle, RawWindowHandle};
use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Duration,
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{wl_callback, wl_registry, wl_surface::WlSurface},
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};

const MAX_PENDING: usize = 32;
// This is an observation deadline measured in subsequent root swaps, not refreshes.
const MISSING_AFTER_SUBMITS: u64 = 120;
const TRACE_CAPACITY: usize = 256;

#[derive(Clone, Copy, Default)]
struct Key {
    seq: u64,
    pass: u64, // Raw completed ROOT pass count at the hook, not a claimed paint index.
    paint_pass: Option<u64>, // Actual in-paint index, only with a matching end-pass receipt.
    surface: Option<u64>, // Process-local generation, never an address.
}

#[derive(Clone, Copy, Default)]
struct Timing {
    seconds: u64,
    nanos: u32,
    refresh_ns: u32,
    refresh_seq: u64,
    flags: u32,
}

#[derive(Clone, Copy)]
struct Row {
    key: Key,
    outcome: &'static str,
    swap: Option<bool>,
    clock: Option<u32>,
    output: Option<u32>, // Connection-local wl_output object ID; never a connector name.
    output_events: u32,
    timing: Option<Timing>,
    late: bool,
}

impl Row {
    fn new(key: Key, outcome: &'static str) -> Self {
        Self { key, outcome, swap: None, clock: None, output: None, output_events: 0, timing: None, late: false }
    }

    fn trace(self) {
        tracing::info!(target: "aurora::qa_present", submit_seq = self.key.seq,
            egui_pass = self.key.pass, paint_pass = ?self.key.paint_pass,
            surface_generation = ?self.key.surface, outcome = self.outcome,
            swap_ok = ?self.swap, clock_id = ?self.clock, sync_output = ?self.output,
            sync_output_events = self.output_events, late = self.late,
            presented_sec = ?self.timing.map(|t| t.seconds), presented_nsec = ?self.timing.map(|t| t.nanos),
            refresh_ns = ?self.timing.map(|t| t.refresh_ns), refresh_seq = ?self.timing.map(|t| t.refresh_seq),
            flags = ?self.timing.map(|t| t.flags), "qa_root_present");
    }
}

// Never synchronously write to a tracing subscriber (including a slow terminal)
// on the swap thread. The writer owns no display, surface, queue or GUI context.
struct Sink {
    tx: SyncSender<Row>,
    lost: Arc<AtomicU64>,
}
impl Sink {
    fn start() -> Option<(Self, mpsc::Receiver<()>)> {
        let (tx, rx) = mpsc::sync_channel::<Row>(TRACE_CAPACITY);
        let (done, ack) = mpsc::channel();
        let lost = Arc::new(AtomicU64::new(0));
        let dropped = lost.clone();
        let _writer = std::thread::Builder::new().name("qa-present-trace".into()).spawn(move || {
            let mut reported_loss = 0;
            while let Ok(row) = rx.recv() {
                let n = dropped.load(Ordering::Relaxed);
                if n != reported_loss {
                    tracing::info!(target: "aurora::qa_present", dropped_trace_rows = n, "qa_root_present_trace_gap");
                    reported_loss = n;
                }
                row.trace();
            }
            tracing::info!(target: "aurora::qa_present", dropped_trace_rows = dropped.load(Ordering::Relaxed),
                "qa_root_present_end");
            let _ = done.send(());
        }).ok()?;
        Some((Self { tx, lost }, ack))
    }
    fn put(&self, row: Row) {
        if self.tx.try_send(row).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Entry {
    row: Row,
    missing: bool,
}
struct State {
    sink: Sink,
    manager: Option<(u32, wp_presentation::WpPresentation)>,
    enumerated: bool,
    clock: Option<u32>,
    pending: Vec<Entry>,
}
impl State {
    fn get(&mut self, seq: u64) -> Option<&mut Entry> {
        self.pending.iter_mut().find(|e| e.row.key.seq == seq)
    }
    fn missing_before(&mut self, newest: u64) {
        for entry in &mut self.pending {
            if !entry.missing && newest.saturating_sub(entry.row.key.seq) >= MISSING_AFTER_SUBMITS {
                self.sink.put(Row { outcome: "missing_by_submit_deadline", ..entry.row });
                // Feedback has no client destructor. Keep this slot until the
                // terminal event; dropping a Rust proxy would not free the server object.
                entry.missing = true;
            }
        }
    }
    fn finish(&mut self, seq: u64, presented: Option<Timing>) {
        let Some(i) = self.pending.iter().position(|e| e.row.key.seq == seq) else { return };
        let entry = self.pending.swap_remove(i);
        let outcome = terminal(entry.row.swap, presented.is_some());
        self.sink.put(Row { outcome, timing: presented, late: entry.missing, ..entry.row });
    }
}

fn terminal(swap: Option<bool>, presented: bool) -> &'static str {
    match (swap, presented) {
        (Some(true), true) => "presented",
        (Some(true), false) => "discarded",
        // A failed swap can leave a request pending for a *later* surface
        // commit. Its compositor event is genuine but cannot identify this swap.
        (_, true) => "unattributable_presented",
        (_, false) => "unattributable_discarded",
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, reg: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match event {
            wl_registry::Event::Global { name, interface, version } if interface == "wp_presentation" && version >= 1 && s.manager.is_none() => {
                let manager = reg.bind::<wp_presentation::WpPresentation,_,_>(name, 1, qh, ());
                s.manager = Some((name, manager));
            }
            wl_registry::Event::GlobalRemove { name } if s.manager.as_ref().is_some_and(|(n,_)| *n == name) => {
                if let Some((_, p)) = s.manager.take() { p.destroy(); }
                s.clock = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. }) { s.enumerated = true; }
    }
}

impl Dispatch<wp_presentation::WpPresentation, ()> for State {
    fn event(s: &mut Self, manager: &wp_presentation::WpPresentation, event: wp_presentation::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            if s.manager.as_ref().is_some_and(|(_, p)| p == manager) { s.clock = Some(clk_id); }
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u64> for State {
    fn event(s: &mut Self, _: &wp_presentation_feedback::WpPresentationFeedback, event: wp_presentation_feedback::Event, seq: &u64, _: &Connection, _: &QueueHandle<Self>) {
        use wp_presentation_feedback::Event;
        match event {
            Event::SyncOutput { output } => {
                if let Some(e) = s.get(*seq) {
                    let id = output.id().protocol_id();
                    if output.is_alive() && id != 0 { e.row.output.get_or_insert(id); }
                    e.row.output_events = e.row.output_events.saturating_add(1);
                }
            }
            Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, flags, .. } => {
                let flags = match flags { WEnum::Value(v) => v.bits(), WEnum::Unknown(v) => v };
                s.finish(*seq, Some(Timing {
                    seconds: pair(tv_sec_hi, tv_sec_lo), nanos: tv_nsec, refresh_ns: refresh,
                    refresh_seq: pair(seq_hi, seq_lo), flags,
                }));
            }
            Event::Discarded => s.finish(*seq, None),
            _ => {}
        }
    }
}

fn pair(hi: u32, lo: u32) -> u64 { (u64::from(hi) << 32) | u64::from(lo) }

struct Capture {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    previous: Option<ObjectId>,
    generation: u64,
    last_seq: Option<u64>,
    current: Option<Key>,
    broken: bool,
}
impl Capture {
    fn drain(&mut self) {
        // Guest mode: dispatch_pending also drains the guest's *pending* libwayland
        // events. Only winit reads the socket. No roundtrip, poll, flush wait or repaint.
        if !self.broken && self.queue.dispatch_pending(&mut self.state).is_err() {
            self.broken = true;
        }
    }
    fn before(&mut self, display: RawDisplayHandle, window: RawWindowHandle, seq: u64, pass: u64, paint_pass: Option<u64>) {
        self.drain();
        self.state.missing_before(seq);
        let mut key = Key { seq, pass, paint_pass, surface: None };
        if let Some(old) = self.current.take() {
            self.state.sink.put(Row::new(old, "missing_swap_result"));
        }
        if self.last_seq.is_some_and(|last| seq <= last) {
            self.state.sink.put(Row::new(key, "missing_nonmonotonic_submit"));
            return;
        }
        self.last_seq = Some(seq);
        let cause = (|| {
            if self.broken { return Err("missing_dispatch_error"); }
            let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (display, window) else {
                return Err("missing_non_wayland");
            };
            if self.conn.backend().display_ptr().cast() != d.display.as_ptr() {
                return Err("missing_display_changed");
            }
            // SAFETY: the internal eframe hook holds this root Window throughout
            // the call. The two handles came from that same live window. The ID
            // is for comparison only; the surface is reborrowed on every call.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr().cast()) }
                .map_err(|_| "missing_invalid_surface")?;
            let surface = WlSurface::from_id(&self.conn, id.clone()).map_err(|_| "missing_invalid_surface")?;
            if self.previous.as_ref() != Some(&id) {
                self.generation = self.generation.checked_add(1).ok_or("missing_generation_exhausted")?;
                self.previous = Some(id);
            }
            key.surface = Some(self.generation);
            let Some((_, mgr)) = self.state.manager.as_ref() else {
                return Err(if self.state.enumerated { "missing_protocol_unavailable" } else { "missing_registry_pending" });
            };
            // The server announces its presentation timebase once per manager.
            // Do not guess MONOTONIC or mix two manager generations.
            let clock = self.state.clock.ok_or("missing_clock_id")?;
            if self.state.pending.len() >= MAX_PENDING { return Err("missing_pending_capacity"); }
            let feedback = mgr.feedback(&surface, &self.queue.handle(), seq);
            if !feedback.is_alive() { return Err("missing_feedback_request_failed"); }
            self.state.pending.push(Entry { row: Row { clock: Some(clock), ..Row::new(key, "requested") }, missing: false });
            Ok(())
        })();
        self.current = Some(key);
        self.state.sink.put(Row { clock: self.state.clock, ..Row::new(key, cause.err().unwrap_or("requested")) });
    }
    fn after(&mut self, seq: u64, pass: u64, ok: bool) {
        let key = match self.current.take() {
            Some(key) if key.seq == seq && key.pass == pass => key,
            old => {
                if let Some(old) = old {
                    if let Some(e) = self.state.get(old.seq) { e.row.key.paint_pass = None; }
                }
                if let Some(e) = self.state.get(seq) { e.row.key.paint_pass = None; }
                self.state.sink.put(Row::new(Key { seq, pass, paint_pass: None, surface: None }, "missing_matching_before"));
                return;
            }
        };
        if let Some(e) = self.state.get(seq) { e.row.swap = Some(ok); }
        self.state.sink.put(Row { swap: Some(ok), ..Row::new(key, if ok { "swap_returned_ok" } else { "swap_failed" }) });
        self.drain();
    }
    fn stop(mut self) {
        self.drain();
        if let Some(key) = self.current.take() { self.state.sink.put(Row::new(key, "missing_swap_result")); }
        for e in self.state.pending.drain(..) {
            self.state.sink.put(Row { outcome: "missing_at_stop", ..e.row });
        }
        if let Some((_, manager)) = self.state.manager.take() { manager.destroy(); }
        // Never own, destroy, commit or configure the host surface/display.
    }
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

// Must live across ui::native::run and stay on its owning thread. Only the
// run-and-return implementation is supported: vendor/eframe native/run.rs's
// with_event_loop retains winit's EventLoop (and its owning Wayland Connection)
// in TLS across the call. We release all guest objects on return *or unwind*,
// before the owning thread can exit. The same display survives root remaps.
pub(super) struct Run {
    ack: RefCell<Option<mpsc::Receiver<()>>>,
    _main_thread: PhantomData<Rc<()>>,
}
impl Run {
    pub(super) fn for_session(validated: bool, requested: Option<&std::ffi::OsStr>, run_and_return: bool) -> Option<Self> {
        (validated && requested == Some(std::ffi::OsStr::new("1")) && run_and_return)
            .then(|| Self { ack: RefCell::new(None), _main_thread: PhantomData })
    }
    pub(super) fn install(&self, cc: &eframe::CreationContext<'_>) {
        let Some(root) = cc.winit_window() else {
            tracing::info!(target: "aurora::qa_present", outcome = "missing_root_window", "qa_root_present_unavailable");
            return;
        };
        let Ok(display) = root.display_handle() else {
            tracing::info!(target: "aurora::qa_present", outcome = "missing_display_handle", "qa_root_present_unavailable");
            return;
        };
        let RawDisplayHandle::Wayland(d) = display.as_raw() else {
            tracing::info!(target: "aurora::qa_present", outcome = "missing_non_wayland", "qa_root_present_unavailable");
            return;
        };
        if CAPTURE.with(|c| c.borrow().is_some()) { return; }
        let Some((sink, ack)) = Sink::start() else {
            tracing::warn!(target: "aurora::qa_present", outcome = "missing_trace_worker", "qa_root_present_unavailable");
            return;
        };
        if !eframe::set_root_present_hook(observe) {
            tracing::warn!(target: "aurora::qa_present", outcome = "missing_hook_already_installed", "qa_root_present_unavailable");
            return;
        }
        crate::qa_pass::install(&cc.egui_ctx);
        // SAFETY: root belongs to this run's process-local, retained winit event
        // loop. Run::drop destroys the guest backend and all its clones first.
        let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(d.display.as_ptr().cast()) });
        let queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let _async_registry_end = conn.display().sync(&qh, ());
        let cap = Capture { conn, queue, state: State { sink, manager: None, enumerated: false, clock: None,
            pending: Vec::with_capacity(MAX_PENDING) }, previous: None, generation: 0, last_seq: None, current: None, broken: false };
        *self.ack.borrow_mut() = Some(ack);
        CAPTURE.with(|c| *c.borrow_mut() = Some(cap));
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        CAPTURE.with(|slot| { if let Some(c) = slot.borrow_mut().take() { c.stop(); } });
        // A stalled log sink never blocks a swap or shutdown indefinitely.
        if let Some(ack) = self.ack.get_mut().take() { let _ = ack.recv_timeout(Duration::from_millis(200)); }
    }
}

fn observe(ctx: &egui::Context, display: RawDisplayHandle, window: RawWindowHandle, seq: u64, result: Option<bool>) {
    let pass = ctx.cumulative_pass_nr_for(egui::ViewportId::ROOT);
    CAPTURE.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else { return };
        if let Some(c) = slot.as_mut() {
            match result {
                None => c.before(display, window, seq, pass, crate::qa_pass::take(ctx)),
                Some(ok) => c.after(seq, pass, ok),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_needs_verified_isolation_literal_opt_in_and_retained_loop() {
        let one = Some(std::ffi::OsStr::new("1"));
        assert!(Run::for_session(false, one, true).is_none());
        assert!(Run::for_session(true, None, true).is_none());
        assert!(Run::for_session(true, Some(std::ffi::OsStr::new("true")), true).is_none());
        assert!(Run::for_session(true, one, false).is_none());
        assert!(Run::for_session(true, one, true).is_some());
    }
    #[test]
    fn failed_or_missing_swap_never_proves_a_presentation() {
        for swap in [None, Some(false)] {
            assert_eq!(terminal(swap, true), "unattributable_presented");
            assert_eq!(terminal(swap, false), "unattributable_discarded");
        }
        assert_eq!(terminal(Some(true), false), "discarded");
        assert_eq!(terminal(Some(true), true), "presented");
        assert_eq!(pair(1, 7), 4_294_967_303);
    }
    #[test]
    fn missing_receipt_holds_its_slot_and_late_terminal_keeps_its_key() {
        let (tx, rx) = mpsc::sync_channel(4);
        let mut state = State {
            sink: Sink { tx, lost: Arc::new(AtomicU64::new(0)) },
            manager: None, enumerated: true, clock: None, pending: Vec::new(),
        };
        let key = Key { seq: 11, pass: 28, paint_pass: Some(27), surface: Some(2) };
        state.pending.push(Entry { row: Row { clock: Some(1), swap: Some(true),
            ..Row::new(key, "requested") }, missing: false });
        state.missing_before(11 + MISSING_AFTER_SUBMITS - 1);
        assert!(rx.try_recv().is_err());
        state.missing_before(11 + MISSING_AFTER_SUBMITS);
        assert_eq!(rx.try_recv().unwrap().outcome, "missing_by_submit_deadline");
        state.missing_before(12 + MISSING_AFTER_SUBMITS);
        assert!(rx.try_recv().is_err());
        assert_eq!(state.pending.len(), 1);
        state.finish(11, None);
        let row = rx.try_recv().unwrap();
        assert!(row.late && row.outcome == "discarded");
        assert_eq!((row.key.seq, row.key.pass, row.key.surface, row.clock, row.output),
            (11, 28, Some(2), Some(1), None));
        assert!(row.timing.is_none() && state.pending.is_empty());
    }
    #[test]
    fn saturated_sink_records_loss_instead_of_waiting() {
        let (tx, rx) = mpsc::sync_channel(1);
        let sink = Sink { tx, lost: Arc::new(AtomicU64::new(0)) };
        sink.put(Row::new(Key::default(), "first"));
        sink.put(Row::new(Key::default(), "second"));
        assert_eq!(sink.lost.load(Ordering::Relaxed), 1);
        assert_eq!(rx.try_recv().unwrap().outcome, "first");
    }
}
