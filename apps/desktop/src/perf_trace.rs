//! Opt-in timing of App::ui (wall time on the UI thread, not GPU/present time).
use std::{
    cell::RefCell,
    fmt,
    sync::{OnceLock, atomic::{AtomicU32, Ordering}},
    time::{Duration, Instant},
};

static ENABLED: OnceLock<bool> = OnceLock::new();
const CAP: usize = 1024;
const WINDOW: Duration = Duration::from_secs(2);
thread_local! { static WINDOW_STATE: RefCell<Option<Samples>> = const { RefCell::new(None) }; }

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
pub(crate) fn begin_frame(
    ctx: &egui::Context,
    label: impl FnOnce() -> &'static str,
) -> Option<Frame> {
    when_enabled(enabled(), || Frame {
        start: Instant::now(),
        ctx: ctx.clone(),
        screen: label(),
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
    frames: u64,
    sum: f64,
    ring: [f64; CAP],
}
impl Samples {
    fn new(since: Instant) -> Self {
        Self {
            since,
            frames: 0,
            sum: 0.0,
            ring: [0.0; CAP],
        }
    }
    fn push(&mut self, ms: f64) {
        self.ring[(self.frames % CAP as u64) as usize] = ms;
        self.frames += 1;
        self.sum += ms;
    }
}
fn p95(slice: &mut [f64]) -> f64 {
    if slice.is_empty() {
        return 0.0;
    }
    let ix = (slice.len() * 95).div_ceil(100) - 1;
    *slice.select_nth_unstable_by(ix, f64::total_cmp).1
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
        let w = slot.get_or_insert_with(|| Samples::new(frame.start));
        w.push(now.duration_since(frame.start).as_secs_f64() * 1000.);
        let span = now.duration_since(w.since);
        if span < WINDOW {
            return;
        }
        let n = w.frames.min(CAP as u64) as usize;
        let tail = p95(&mut w.ring[..n]);
        // Geometry is a snapshot of the reporting frame, not an additional rendering pass.
        let (shapes, vertices) = geometry(&frame.ctx);
        let client = ClientTop(std::array::from_fn(|i| CLIENT_COUNTS[i].swap(0, Ordering::Relaxed)));
        let mut wakes = WakeCauses(std::array::from_fn(|i| WAKE_COUNTS[i].swap(0, Ordering::Relaxed)));
        wakes.0[Wake::ClientNow as usize] = client.total();
        eprintln!(
            "{} wake_causes={}{}",
            Metrics(
                w.frames as f64 / span.as_secs_f64(),
                w.sum / w.frames as f64,
                tail,
                shapes,
                vertices,
                frame.screen
            ),
            wakes, client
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
}
