//! Opt-in timing of App::ui (UI-thread wall time) plus software inter-frame
//! swap intervals and input-to-swap completion telemetry (`AURORA_PERF_TRACE=1`).
//!
//! Input-to-swap timestamps measure internal software pipeline latency (from
//! input arrival to `gl_surface.swap_buffers()` return in `App::post_frame`).
//! They are never physical switch-contact-to-panel-light `W05.05` acceptance.
use std::{
    cell::RefCell,
    fmt,
    sync::{OnceLock, atomic::{AtomicU32, AtomicU64, Ordering}},
    time::{Duration, Instant},
};

static ENABLED: OnceLock<bool> = OnceLock::new();
static ORIGIN: OnceLock<Instant> = OnceLock::new();
/// Earliest unserved user input timestamp in monotonic microseconds since
/// `ORIGIN` (+ 1, so `0` is the empty sentinel). Lock-free across input and UI
/// threads; untouched when `AURORA_PERF_TRACE != 1`.
static PENDING_INPUT_US: AtomicU64 = AtomicU64::new(0);
const CAP: usize = 1024;
const WINDOW: Duration = Duration::from_secs(2);
thread_local! { static WINDOW_STATE: RefCell<Option<Box<Samples>>> = const { RefCell::new(None) }; }

// A fixed counter bank shared by producer threads; never store payloads/IDs.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Wake { ClientNow, ClientDeferred, Friends, Toast, Controls, Eta }

const WAKE_KEYS: [(Wake, &str); 6] = [
    (Wake::ClientNow, "client_now"), (Wake::ClientDeferred, "client_deferred"),
    (Wake::Friends, "friends"), (Wake::Toast, "toast_deadline"),
    (Wake::Controls, "controls"), (Wake::Eta, "eta"),
];
static WAKE_COUNTS: [AtomicU32; WAKE_KEYS.len()] = [const { AtomicU32::new(0) }; WAKE_KEYS.len()];

// Keep the total and per-variant snapshots coherent: client_now is derived from
// these bins, not a second atomic that could be sampled in a different window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum ClientCause {
    Unhandled, Group, Presence, Catalog, Account, Notif, Download, Game, Interactive, Other,
}
const CLIENT_KEYS: [&str; 10] = [
    "unhandled", "group", "presence", "catalog", "account", "notif",
    "download", "game", "interactive", "other",
];
static CLIENT_COUNTS: [AtomicU32; CLIENT_KEYS.len()] =
    [const { AtomicU32::new(0) }; CLIENT_KEYS.len()];

#[inline]
fn bump(counter: &AtomicU32) {
    let mut n = counter.load(Ordering::Relaxed);
    while n < u32::MAX {
        match counter.compare_exchange_weak(n, n + 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(updated) => n = updated,
        }
    }
}

#[inline]
pub(crate) fn client_now(cause: ClientCause) {
    if enabled() {
        bump(&CLIENT_COUNTS[cause as usize]);
    }
}

struct ClientTop([u32; CLIENT_KEYS.len()]);
impl ClientTop {
    fn total(&self) -> u32 {
        self.0.iter().copied().fold(0, u32::saturating_add)
    }
}
impl fmt::Display for ClientTop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Highest count first; ties are resolved in stable enum order. No
        // String, Vec, log payload, server-supplied name, ID or dynamic key.
        let mut counts = self.0;
        let mut first = true;
        loop {
            let mut best = 0;
            for i in 1..counts.len() {
                if counts[i] > counts[best] { best = i; }
            }
            if counts[best] == 0 { return Ok(()); }
            f.write_str(if first { " client_top=" } else { "," })?;
            write!(f, "{}:{}", CLIENT_KEYS[best], counts[best])?;
            counts[best] = 0;
            first = false;
        }
    }
}

#[inline]
fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        std::env::var_os("AURORA_PERF_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
    })
}

#[inline]
pub(crate) fn wake(cause: Wake) {
    if enabled() {
        bump(&WAKE_COUNTS[cause as usize]);
    }
}

struct WakeCauses([u32; WAKE_KEYS.len()]);
impl fmt::Display for WakeCauses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, &(cause, key)) in WAKE_KEYS.iter().enumerate() {
            if i != 0 { f.write_str(",")?; }
            write!(f, "{}:{}", key, self.0[cause as usize])?;
        }
        Ok(())
    }
}

pub(crate) struct Frame {
    start: Instant,
    ctx: egui::Context,
    screen: &'static str,
}

#[inline]
fn elapsed_us(origin: Instant, now: Instant) -> u64 {
    let us = u64::try_from(now.saturating_duration_since(origin).as_micros()).unwrap_or(u64::MAX - 1);
    us.saturating_add(1)
}

#[inline]
fn now_us() -> u64 {
    let origin = *ORIGIN.get_or_init(Instant::now);
    elapsed_us(origin, Instant::now())
}

#[inline]
fn stamp_earliest(slot: &AtomicU64, ts_us: u64) {
    if ts_us == 0 {
        return;
    }
    let _ = slot.compare_exchange(0, ts_us, Ordering::AcqRel, Ordering::Acquire);
}

/// Record the earliest unserved foreground user input timestamp for opt-in
/// software input-to-swap telemetry (`AURORA_PERF_TRACE=1`).
/// Zero cost when disabled; never a physical `W05.05` switch-to-light claim.
#[inline]
pub(crate) fn mark_input() {
    if enabled() {
        stamp_earliest(&PENDING_INPUT_US, now_us());
    }
}

/// Record swap completion in `App::post_frame` right after
/// `gl_surface.swap_buffers()` returns (`AURORA_PERF_TRACE=1`).
#[inline]
pub(crate) fn end_swap() {
    if !enabled() {
        return;
    }
    let now = now_us();
    WINDOW_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(w) = slot.as_deref_mut() {
            w.record_swap(now);
        }
    });
}

#[inline]
pub(crate) fn begin_frame(
    ctx: &egui::Context,
    label: impl FnOnce() -> &'static str,
) -> Option<Frame> {
    when_enabled(enabled(), || {
        let start = Instant::now();
        let pending_input = PENDING_INPUT_US.swap(0, Ordering::AcqRel);
        WINDOW_STATE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let w = slot.get_or_insert_with(|| Box::new(Samples::new(start)));
            w.on_frame_begin(start, pending_input);
        });
        Frame {
            start,
            ctx: ctx.clone(),
            screen: label(),
        }
    })
}
#[inline]
fn when_enabled<T>(enabled: bool, f: impl FnOnce() -> T) -> Option<T> {
    enabled.then(f)
}

impl Drop for Frame {
    fn drop(&mut self) {
        end_frame(self);
    }
}

// Traverse pre-tessellation shapes in fixed-size batches; never lock the context recursively.
fn geometry(ctx: &egui::Context) -> (usize, usize) {
    fn cost(s: &egui::Shape) -> usize {
        use egui::Shape::*;
        match s {
            Noop | Callback(_) => 0,
            Vec(v) => v.iter().map(cost).sum(),
            Mesh(m) => m.vertices.len(),
            Text(t) => t
                .galley
                .rows
                .iter()
                .map(|r| r.visuals.mesh.vertices.len())
                .sum(),
            Path(p) => p.points.len().saturating_mul(2),
            Circle(_) | Ellipse(_) => 32,
            QuadraticBezier(_) | CubicBezier(_) => 24,
            _ => 4,
        }
    }
    let mut total = (0, 0);
    let mut offset = 0;
    loop {
        let mut ids = [egui::LayerId::background(); 64];
        let count = ctx.memory(|m| {
            let mut n = 0;
            for id in m.layer_ids().skip(offset).take(ids.len()) {
                ids[n] = id;
                n += 1;
            }
            n
        });
        ctx.graphics(|g| {
            for id in &ids[..count] {
                if let Some(list) = g.get(*id) {
                    for entry in list.all_entries() {
                        total.0 += 1;
                        total.1 += cost(&entry.shape);
                    }
                }
            }
        });
        if count < ids.len() {
            break;
        }
        offset += count;
    }
    total
}

struct Samples {
    since: Instant,
    last_frame_end: Option<Instant>,
    frames: u64,
    sum: f64,
    ring: [f64; CAP],
    in_flight_input_us: u64,
    last_swap_us: Option<u64>,
    swap_intervals_count: u64,
    swap_intervals: [f64; CAP],
    input_swaps_count: u64,
    input_swaps: [f64; CAP],
}
impl Samples {
    fn new(since: Instant) -> Self {
        Self {
            since,
            last_frame_end: None,
            frames: 0,
            sum: 0.0,
            ring: [0.0; CAP],
            in_flight_input_us: 0,
            last_swap_us: None,
            swap_intervals_count: 0,
            swap_intervals: [0.0; CAP],
            input_swaps_count: 0,
            input_swaps: [0.0; CAP],
        }
    }

    fn on_frame_begin(&mut self, start: Instant, pending_input_us: u64) {
        // Use the time *outside* completed UI work, not time since the
        // reporting window began. An actual long UI frame is still a sample.
        if start
            .checked_duration_since(self.last_frame_end.unwrap_or(self.since))
            .is_none_or(|gap| gap >= WINDOW)
        {
            self.reanchor(start);
        }
        if self.frames == 0 {
            self.since = start;
        }
        // Preserve the earliest unswapped input timestamp across multi-pass UI.
        if self.in_flight_input_us == 0 && pending_input_us != 0 {
            self.in_flight_input_us = pending_input_us;
        }
    }

    fn reanchor(&mut self, start: Instant) {
        self.since = start;
        self.last_frame_end = None;
        self.frames = 0;
        self.sum = 0.0;
        self.in_flight_input_us = 0;
        self.last_swap_us = None;
        self.swap_intervals_count = 0;
        self.input_swaps_count = 0;
        // Ring contents needn't be zeroed: counts determine the valid prefix.
    }

    fn finish_frame(&mut self, start: Instant, end: Instant) -> Option<f64> {
        let Some(cpu_time) = end.checked_duration_since(start) else {
            self.reanchor(start);
            return None;
        };
        self.last_frame_end = Some(end);
        self.push(cpu_time.as_secs_f64() * 1000.0);
        let span = start.checked_duration_since(self.since)?;
        if span < WINDOW || self.frames < 2 {
            return None;
        }
        // N observed frame starts span N - 1 intervals. CPU time of the
        // reporting frame is not part of that throughput denominator.
        Some((self.frames - 1) as f64 / span.as_secs_f64())
    }

    fn push(&mut self, ms: f64) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        self.ring[(self.frames % CAP as u64) as usize] = ms;
        self.frames += 1;
        self.sum += ms;
    }

    fn record_swap(&mut self, now_us: u64) {
        if now_us == 0 {
            return;
        }
        if self.last_swap_us.is_some_and(|prev| now_us < prev) {
            // A late/backward completion cannot replace the monotonic
            // anchor or claim the next swap's input latency.
            self.in_flight_input_us = 0;
            return;
        }
        if let Some(prev) = self.last_swap_us
            && now_us > prev
        {
            let dt_ms = (now_us - prev) as f64 / 1000.0;
            if dt_ms.is_finite() {
                self.swap_intervals[(self.swap_intervals_count % CAP as u64) as usize] = dt_ms;
                self.swap_intervals_count += 1;
            }
        }
        self.last_swap_us = Some(now_us);
        if self.in_flight_input_us != 0 {
            let start = self.in_flight_input_us;
            self.in_flight_input_us = 0;
            if now_us >= start {
                let latency_ms = (now_us - start) as f64 / 1000.0;
                if latency_ms.is_finite() {
                    self.input_swaps[(self.input_swaps_count % CAP as u64) as usize] = latency_ms;
                    self.input_swaps_count += 1;
                }
            }
        }
    }

    fn take_frame_intervals(&mut self) -> FrameIntervals {
        let total = self.swap_intervals_count;
        self.swap_intervals_count = 0;
        let n = total.min(CAP as u64) as usize;
        let (p50, p95_val, max) = summarize(&mut self.swap_intervals[..n]);
        FrameIntervals { count: total, p50, p95: p95_val, max }
    }

    fn take_input_swaps(&mut self) -> InputSwaps {
        let total = self.input_swaps_count;
        self.input_swaps_count = 0;
        let n = total.min(CAP as u64) as usize;
        let (p50, p95_val, max) = summarize(&mut self.input_swaps[..n]);
        InputSwaps { count: total, p50, p95: p95_val, max }
    }
}

fn percentile(slice: &mut [f64], pct: usize) -> f64 {
    if slice.is_empty() {
        return 0.0;
    }
    let ix = (slice.len() * pct).div_ceil(100).saturating_sub(1);
    *slice.select_nth_unstable_by(ix, f64::total_cmp).1
}

fn p95(slice: &mut [f64]) -> f64 {
    percentile(slice, 95)
}

fn summarize(slice: &mut [f64]) -> (f64, f64, f64) {
    if slice.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let max = slice.iter().copied().fold(0.0_f64, f64::max);
    let p95_val = percentile(slice, 95);
    let p50_val = percentile(slice, 50);
    (p50_val, p95_val, max)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameIntervals {
    count: u64,
    p50: f64,
    p95: f64,
    max: f64,
}
impl fmt::Display for FrameIntervals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.count == 0 {
            return Ok(());
        }
        write!(
            f,
            " frame_ms=p50:{:.3},p95:{:.3},max:{:.3}",
            self.p50, self.p95, self.max
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct InputSwaps {
    count: u64,
    p50: f64,
    p95: f64,
    max: f64,
}
impl fmt::Display for InputSwaps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.count == 0 {
            return Ok(());
        }
        write!(
            f,
            " input_swap_ms=p50:{:.3},p95:{:.3},max:{:.3},n:{}",
            self.p50, self.p95, self.max, self.count
        )
    }
}

struct Metrics<'a>(f64, f64, f64, usize, usize, &'a str);
impl fmt::Display for Metrics<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "aurora-perf: fps={:.3} avg_cpu_ms={:.3} p95_cpu_ms={:.3} shapes={} vertices={} screen={}",
            self.0, self.1, self.2, self.3, self.4, self.5
        )
    }
}
fn end_frame(frame: &Frame) {
    let now = Instant::now();
    WINDOW_STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let w = slot.get_or_insert_with(|| Box::new(Samples::new(frame.start)));
        let Some(fps) = w.finish_frame(frame.start, now) else {
            return;
        };
        let n = w.frames.min(CAP as u64) as usize;
        let tail = p95(&mut w.ring[..n]);
        // Geometry is a snapshot of the reporting frame, not an additional rendering pass.
        let (shapes, vertices) = geometry(&frame.ctx);
        let client = ClientTop(std::array::from_fn(|i| CLIENT_COUNTS[i].swap(0, Ordering::Relaxed)));
        let mut wakes = WakeCauses(std::array::from_fn(|i| WAKE_COUNTS[i].swap(0, Ordering::Relaxed)));
        wakes.0[Wake::ClientNow as usize] = client.total();
        let frame_intervals = w.take_frame_intervals();
        let input_swaps = w.take_input_swaps();
        eprintln!(
            "{} wake_causes={}{}{}{}",
            Metrics(
                fps,
                w.sum / w.frames as f64,
                tail,
                shapes,
                vertices,
                frame.screen
            ),
            wakes, client, frame_intervals, input_swaps
        );
        w.since = now;
        w.frames = 0;
        w.sum = 0.0;
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m48a_nonempty_window_does_not_bridge_pause() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        let done = t0 + Duration::from_millis(2);
        s.on_frame_begin(t0, 998_000);
        assert!(s.finish_frame(t0, done).is_none());
        s.record_swap(1_000_000);
        s.record_swap(1_008_333);
        let resume = done + WINDOW;
        s.on_frame_begin(resume, 3_001_000);
        assert!(s.finish_frame(resume, resume + Duration::from_millis(1)).is_none());
        assert_eq!(s.since, resume);
        assert_eq!((s.frames, s.sum), (1, 1.0));
        assert_eq!(s.last_swap_us, None);
        assert_eq!(s.take_frame_intervals().count, 0);
        assert_eq!(s.take_input_swaps().count, 0);
        s.record_swap(3_002_000);
        assert_eq!(s.take_frame_intervals().count, 0);
        assert_eq!(s.take_input_swaps().p50, 1.0);
    }

    #[test]
    fn m48a_backstep_cannot_poison_next_swap_interval() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        s.record_swap(1_000_000);
        s.record_swap(1_008_333);
        s.on_frame_begin(t0, 499_000);
        s.record_swap(500_000);
        s.on_frame_begin(t0 + Duration::from_millis(8), 1_014_667);
        s.record_swap(1_016_667);
        let intervals = s.take_frame_intervals();
        assert_eq!(intervals.count, 2);
        assert_eq!((intervals.p50, intervals.p95, intervals.max), (8.333, 8.334, 8.334));
        let latency = s.take_input_swaps();
        assert_eq!((latency.count, latency.p50), (1, 2.0));
    }

    #[test]
    fn m48a_120hz_has_240_intervals_in_two_seconds() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        for i in 0..=240_u64 {
            let t = t0 + Duration::from_nanos(i * 1_000_000_000 / 120);
            s.on_frame_begin(t, 0);
            let fps = s.finish_frame(t, t + Duration::from_millis(2));
            if i < 240 {
                assert!(fps.is_none(), "reported too early at {i}: {fps:?}");
            } else {
                assert_eq!(fps, Some(120.0));
            }
            s.record_swap(1_000_000 + i * 1_000_000 / 120);
        }
        let intervals = s.take_frame_intervals();
        assert_eq!(intervals.count, 240);
        assert_eq!((intervals.p50, intervals.p95, intervals.max), (8.333, 8.334, 8.334));
    }

    #[test]
    fn m48a_subwindow_idle_and_real_render_stall_are_not_erased() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        let first_end = t0 + Duration::from_millis(2400);
        s.on_frame_begin(t0, 0);
        assert!(s.finish_frame(t0, first_end).is_none());
        assert_eq!((s.frames, s.sum), (1, 2400.0));
        let t1 = first_end + WINDOW - Duration::from_micros(1);
        s.on_frame_begin(t1, 0);
        let fps = s.finish_frame(t1, t1 + Duration::from_millis(1)).unwrap();
        assert_eq!(s.frames, 2);
        assert_eq!(s.sum, 2401.0);
        assert!((fps - 1.0 / t1.duration_since(t0).as_secs_f64()).abs() < 1e-12);
    }

    #[test]
    fn m48a_backward_frame_end_does_not_emit_zero_duration_sample() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        let t1 = t0 + Duration::from_secs(3);
        s.on_frame_begin(t1, 0);
        assert!(s.finish_frame(t1, t0).is_none());
        assert_eq!((s.frames, s.sum), (0, 0.0));
        s.on_frame_begin(t1, 0);
        assert!(s.finish_frame(t1, t1 + Duration::from_millis(1)).is_none());
        assert_eq!((s.frames, s.sum), (1, 1.0));
    }
    #[test]
    fn disabled_does_not_enter_sampler() {
        assert_eq!(
            when_enabled(false, || -> u8 { panic!("must not sample") }),
            None
        );
    }
    #[test]
    fn nearest_rank() {
        let mut v: Vec<_> = (1..=100).rev().map(f64::from).collect();
        assert_eq!(p95(&mut v), 95.0);
    }
    #[test]
    fn w36b_wake_suffix_is_bounded_and_keeps_original_prefix() {
        let metrics = Metrics(60., 2., 3., 1, 4, "bigpicture");
        let line = format!("{metrics} wake_causes={}", WakeCauses([0, 1, 2, 3, 4, u32::MAX]));
        assert!(line.starts_with(&format!("{metrics} wake_causes=client_now:0,client_deferred:1,")));
        assert!(line.ends_with("controls:4,eta:4294967295"));
        assert!(line.len() < 220);
    }

    #[test]
    fn w38a_client_suffix_optional_and_bounded() {
        let mut counts = [0; CLIENT_KEYS.len()];
        assert_eq!(ClientTop(counts).to_string(), "");
        counts[ClientCause::Catalog as usize] = 2;
        counts[ClientCause::Group as usize] = 3;
        counts[ClientCause::Notif as usize] = 2;
        let top = ClientTop(counts);
        assert_eq!(top.total(), 7);
        let wakes = WakeCauses([top.total(), 0, 0, 0, 0, 0]);
        assert_eq!(format!("{wakes}{top}"),
            "client_now:7,client_deferred:0,friends:0,toast_deadline:0,controls:0,eta:0 client_top=group:3,catalog:2,notif:2");
        let max = ClientTop([u32::MAX; CLIENT_KEYS.len()]);
        assert_eq!(max.total(), u32::MAX);
        assert!(max.to_string().len() < 256);
    }

    #[test]
    fn parseable_line() {
        assert_eq!(
            Metrics(60., 2., 3., 1, 4, "bigpicture").to_string(),
            "aurora-perf: fps=60.000 avg_cpu_ms=2.000 p95_cpu_ms=3.000 shapes=1 vertices=4 screen=bigpicture"
        );
    }

    #[test]
    fn idle_gap_reanchors_empty_window_and_clears_stale_swap_baseline() {
        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        // Simulate a flushed window followed by a 10s idle pause before active scrolling.
        s.record_swap(1_000_000);
        s.record_swap(1_008_333);
        assert_eq!(s.swap_intervals_count, 1);

        let resume = t0 + Duration::from_secs(10);
        s.on_frame_begin(resume, 11_000_000);
        assert_eq!(s.since, resume, "empty window must re-anchor to first active frame");
        assert_eq!(s.last_swap_us, None, "idle sleep must not become a 10s frame interval");
        assert_eq!(s.swap_intervals_count, 0);

        s.push(2.0);
        assert!((resume + Duration::from_millis(2)).duration_since(s.since) < WINDOW);

        // First swap after idle establishes baseline and pairs latched input latency.
        s.record_swap(11_004_500);
        assert_eq!(s.swap_intervals_count, 0);
        let swaps = s.take_input_swaps();
        assert_eq!(swaps.count, 1);
        assert!((swaps.p50 - 4.5).abs() < 1e-6);

        // Mid-window stall when frames > 0 is preserved honestly (not re-anchored).
        s.record_swap(13_504_500);
        let intervals = s.take_frame_intervals();
        assert_eq!(intervals.count, 1);
        assert!((intervals.max - 2500.0).abs() < 1e-6);
    }

    #[test]
    fn input_to_swap_keeps_earliest_pending_and_defers_mid_render_input_to_next_swap() {
        let pending = AtomicU64::new(0);
        stamp_earliest(&pending, 0);
        assert_eq!(pending.load(Ordering::Acquire), 0);
        stamp_earliest(&pending, 10_000);
        stamp_earliest(&pending, 12_000); // newer input must not mask earlier queueing delay
        assert_eq!(pending.load(Ordering::Acquire), 10_000);

        let t0 = Instant::now();
        let mut s = Samples::new(t0);
        let latched = pending.swap(0, Ordering::AcqRel);
        s.on_frame_begin(t0, latched);

        // Input arriving mid-render stays in `pending` for the NEXT frame.
        stamp_earliest(&pending, 14_000);
        s.record_swap(15_500); // completes frame 1 -> 5.5 ms latency for input at 10_000
        assert_eq!(pending.load(Ordering::Acquire), 14_000);

        let latched2 = pending.swap(0, Ordering::AcqRel);
        s.on_frame_begin(t0 + Duration::from_millis(8), latched2);
        s.record_swap(23_500); // completes frame 2 -> 9.5 ms latency for input at 14_000, 8.0 ms frame interval

        let swaps = s.take_input_swaps();
        assert_eq!(swaps.count, 2);
        assert!((swaps.p50 - 5.5).abs() < 1e-6);
        assert!((swaps.p95 - 9.5).abs() < 1e-6);
        assert!((swaps.max - 9.5).abs() < 1e-6);

        let intervals = s.take_frame_intervals();
        assert_eq!(intervals.count, 1);
        assert!((intervals.p50 - 8.0).abs() < 1e-6);
    }

    #[test]
    fn frame_and_input_swap_suffixes_are_optional_bounded_and_keep_perf_bench_prefix() {
        let empty_f = FrameIntervals { count: 0, p50: 0.0, p95: 0.0, max: 0.0 };
        let empty_i = InputSwaps { count: 0, p50: 0.0, p95: 0.0, max: 0.0 };
        assert_eq!(empty_f.to_string(), "");
        assert_eq!(empty_i.to_string(), "");

        let f = FrameIntervals { count: 240, p50: 8.333, p95: 8.400, max: 9.125 };
        let i = InputSwaps { count: 12, p50: 6.250, p95: 11.500, max: 12.100 };
        let metrics = Metrics(120., 2.1, 3.4, 42, 300, "bigpicture");
        let wakes = WakeCauses([0; WAKE_KEYS.len()]);
        let line = format!("{metrics} wake_causes={wakes}{f}{i}");
        assert!(line.starts_with(
            "aurora-perf: fps=120.000 avg_cpu_ms=2.100 p95_cpu_ms=3.400 shapes=42 vertices=300 screen=bigpicture wake_causes="
        ));
        assert!(line.contains(" frame_ms=p50:8.333,p95:8.400,max:9.125"));
        assert!(line.ends_with(" input_swap_ms=p50:6.250,p95:11.500,max:12.100,n:12"));
        assert!(line.len() < 320);
    }
}
