//! Loopback TCP client for Aurora's in-game overlay protocol.
//! Connects to `127.0.0.1:<AURORA_OVERLAY_PORT>` with `AURORA_OVERLAY_TOKEN`
//! once the first game swapchain presents.

use crate::wire::{FromGame, Input, MOD_SHIFT, Mesh, TexSet, ToGame};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use crate::wire::{
    RenderAdmission as Ack, RenderLane as Lane, RenderReply as Reply, RenderTicket as Ticket,
};

#[derive(Clone, Copy)]
struct Installed {
    wire: Ticket,
    target: u32,
    seen: Instant,
}
#[derive(Default)]
struct NativeControl {
    host: u64,
    local: u64,
    chain: u64,
    half: bool,
    pacing: bool,
    slots: [Option<Installed>; 2],
    high_water: [u64; 2],
    last_offer: Option<Instant>,
    probe: Option<(Ticket, Instant)>,
    probe_high_water: u64,
    retired_half_launch: Option<u64>,
}

// Never run Vulkan/procfs queries on the game's present thread. Native driver
// data is sampled by the control worker, not from the HUD or a guessed ICD.
// W18-04 and W19-01 are concrete providers merged with this change;
// no local scheduler, stub, registration shim, or FPS-based fallback.
fn pacing_proof(w: Ticket, local: u64, target: u32) -> Option<Reply> {
    let e = crate::frame_pacing::drain_evidence(local)
        .into_iter()
        .filter(|e| {
            let p = e.permit;
            same_permit(
                w,
                local,
                p.connection_generation,
                p.launch_generation,
                p.output_generation,
                p.request_id,
                p.chain_generation,
            ) && p.target_fps == target
                && e.present_sequence != 0
                && e.waited_ns != 0
                && e.interval_ns != 0
                && matches!(e.result, 0 | 1000001003)
                && e.per_chain_result
                    .is_none_or(|r| matches!(r, 0 | 1000001003))
        })
        .max_by_key(|e| e.present_sequence)?;
    Some(Reply::Paced {
        present_sequence: e.present_sequence,
        target_fps: target,
        waited_ns: e.waited_ns,
        interval_ns: e.interval_ns,
        present_result: e.result,
        call_duration_ns: e.call_duration_ns,
        per_chain_result: e.per_chain_result,
    })
}
fn release(lane: Lane, local: u64) {
    match lane {
        Lane::PresentIntervals => {}, // observation holds no render permit
        Lane::HalfRate => crate::half_rate::revoke_permit(local),
        Lane::FramePacing => crate::frame_pacing::revoke_permit(local),
    }
}
fn retire(s: &mut NativeControl, lane: Lane) {
    if lane == Lane::PresentIntervals { return; }
    if let Some(v) = s.slots[lane as usize].take() {
        release(lane, s.local);
        if lane == Lane::HalfRate {
            s.retired_half_launch = Some(v.wire.launch_generation);
        }
    }
}
pub(crate) fn same_permit(
    w: Ticket,
    local: u64,
    c: u64,
    l: u64,
    o: u64,
    r: u64,
    chain: u64,
) -> bool {
    (
        local,
        w.launch_generation,
        w.output_generation,
        w.request_id,
        w.chain_generation,
    ) == (c, l, o, r, chain)
}
fn install(lane: Lane, t: Ticket, local: u64, target: u32) -> Ack {
    match lane {
        Lane::PresentIntervals => Ack::Rejected, // not a feature setting
        Lane::HalfRate => {
            use crate::half_rate::{HalfRateAdmission as A, HalfRatePermit as P, install_permit};
            match install_permit(P {
                connection_generation: local,
                launch_generation: t.launch_generation,
                output_generation: t.output_generation,
                request_id: t.request_id,
                chain_generation: t.chain_generation,
            }) {
                A::Armed => Ack::Armed,
                A::NextLaunchRequired => Ack::NextLaunchRequired,
                _ => Ack::Rejected,
            }
        }
        Lane::FramePacing => {
            use crate::frame_pacing::{
                FramePacingAdmission as A, FramePacingPermit as P, install_permit,
            };
            match install_permit(P {
                connection_generation: local,
                launch_generation: t.launch_generation,
                output_generation: t.output_generation,
                request_id: t.request_id,
                chain_generation: t.chain_generation,
                target_fps: target,
            }) {
                A::Armed => Ack::Armed,
                _ => Ack::Rejected,
            }
        }
    }
}

const DEFAULT_OVERLAY_MODS: u8 = MOD_SHIFT;
const DEFAULT_OVERLAY_VK: u32 = 0x09; // VK_TAB
const DEFAULT_SHOT_MODS: u8 = 0;
const DEFAULT_SHOT_VK: u32 = 0x7B; // VK_F12

/// Parse `"<mods>:<vk>"` hotkey env format, falling back cleanly.
pub fn parse_hotkey_env(s: Option<&str>, default: (u8, u32)) -> (u8, u32) {
    let Some(raw) = s else { return default };
    let Some((m, k)) = raw.split_once(':') else { return default };
    match (m.trim().parse::<u8>(), k.trim().parse::<u32>()) {
        (Ok(mods), Ok(vk)) if vk != 0 => (mods & 0x07, vk),
        _ => default,
    }
}

/// Texture operation queued for the Vulkan render thread.
pub enum TexOp {
    ClearAll,
    Set(TexSet),
    Free(u64),
}

struct TexState {
    ops: Vec<TexOp>,
    /// CPU-side mirror of every live texture so a newly created swapchain
    /// renderer (or an overflow resync) can replay the exact live texture set.
    shadow: HashMap<u64, TexSet>,
    resync: bool,
}

/// Per authenticated connection and Wayland swapchain, never per app-name.
#[derive(Clone, Copy)]
struct AcceptedPresent {
    sequence: u64,
    accepted_at: Instant,
    included_overlay_draw: bool,
}

/// Single writer under the existing present-window guard: fixed work, no
/// allocation, network I/O or extra lock on the game's present path.
#[derive(Default)]
struct MeasuredIntervals {
    samples: [Option<(Instant, u32)>; crate::wire::PRESENT_CAP],
    next: usize,
    len: usize,
    serial: u64,
    previous: Option<Instant>,
    newest: Option<Instant>,
}
impl MeasuredIntervals {
    fn clear(&mut self) { self.len = 0; self.previous = None; }
    fn observe(&mut self, at: Instant, same_stable_source: bool) {
        // Keep a high-water mark across a time reversal; do not join either
        // side of it to an interval from a different clock epoch.
        if self.newest.is_some_and(|prev| at <= prev) { self.clear(); return; }
        self.newest = Some(at);
        self.serial = self.serial.saturating_add(1);
        if !same_stable_source { self.clear(); }
        let previous = self.previous.replace(at);
        if !same_stable_source { return; }
        let Some(start) = previous else { return };
        let us = at.duration_since(start).as_micros();
        if us == 0 || us >= u128::from(crate::wire::PRESENT_TTL_US) {
            self.len = 0; return;
        }
        self.samples[self.next] = Some((start, us as u32));
        self.next = (self.next + 1) % self.samples.len();
        self.len = (self.len + 1).min(self.samples.len());
    }
    fn after(&self, floor: Instant) -> Option<Reply> {
        if self.serial == u64::MAX { return None; }
        let mut intervals_us = [0; crate::wire::PRESENT_CAP];
        let mut count = 0usize;
        for k in 0..self.len {
            let idx = (self.next + self.samples.len() - self.len + k) % self.samples.len();
            let (start, us) = self.samples[idx]?;
            if start >= floor {
                intervals_us[count] = us;
                count += 1;
            }
        }
        (count > 0).then_some(Reply::PresentIntervals {
            last_sequence: self.serial, count: count as u8, intervals_us })
    }
}

#[derive(Default)]
struct PresentWindow {
    timing: MeasuredIntervals,
    ambiguous_until: Option<Instant>,
    source: Option<(u64, u64)>,
    start: Option<Instant>,
    frames: u32,
    last: Option<AcceptedPresent>,
}

// Only the capability for the proven active chain is eligible. Other registered
// swapchains may be dormant; duplicate records for that chain are ambiguous.
fn active_half_rate(chain: u64, caps: impl IntoIterator<Item = (u64, bool, u32)>) -> bool {
    let mut current = caps.into_iter().filter(|row| row.0 == chain);
    chain != 0 && matches!(current.next(), Some((_, true, mask)) if mask & 1 != 0)
        && current.next().is_none()
}

impl PresentWindow {
    fn stable_chain(&self, generation: u64, now: Instant) -> Option<u64> {
        let (g, chain) = self.source?;
        let last = self.last?;
        (generation != 0 && g == generation && chain != 0
            && self.ambiguous_until.is_none_or(|until| now >= until)
            && now.checked_duration_since(last.accepted_at)? < Duration::from_millis(1500))
            .then_some(chain)
    }

    fn observe(&mut self, source: (u64, u64), at: Instant, drew_overlay: bool) -> Option<u32> {
        let same = self.source == Some(source);
        if !same {
            // A process can own multiple native windows. Alternating live
            // chains aren't a single identifiable managed game root.
            if self
                .source
                .is_some_and(|(g, c)| g == source.0 && c != source.1)
            {
                self.ambiguous_until = at.checked_add(Duration::from_millis(1500));
            }
            self.source = Some(source);
            self.start = Some(at);
            self.frames = 0;
            self.last = None;
        } else if self.last.is_some_and(|p| at.checked_duration_since(p.accepted_at)
            .is_none_or(|age| age > Duration::from_secs(2)))
        {
            self.start = Some(at);
            self.frames = 0;
        }
        let unambiguous = source.0 != 0 && source.1 != 0
            && self.ambiguous_until.is_none_or(|until| at >= until);
        self.timing.observe(at, same && unambiguous);
        if !unambiguous { self.timing.clear(); } // never span the quarantine boundary
        let sequence = self.last.map_or(1, |p| p.sequence.saturating_add(1));
        self.last = Some(AcceptedPresent { sequence, accepted_at: at, included_overlay_draw: drew_overlay });
        self.frames = self.frames.saturating_add(1);
        let elapsed = at.checked_duration_since(self.start?)?;
        if elapsed < Duration::from_secs(1) { return None; }
        let fps = (f64::from(self.frames.saturating_sub(1)) / elapsed.as_secs_f64()).round() as u32;
        self.frames = 1;
        self.start = Some(at);
        (fps > 0).then_some(fps)
    }
}

/// Latest overlay frame received from Aurora.
pub struct Frame {
    pub pixels_per_point: f32,
    pub meshes: Vec<Mesh>,
}

/// Shared state between the TCP threads, the X11 input thread, and `vkQueuePresentKHR`.
pub struct Shared {
    pub open: AtomicBool,
    pub open_cv: (Mutex<bool>, Condvar),
    tex: Mutex<TexState>,
    pub frame: Mutex<Option<Arc<Frame>>>,
    pub size: Mutex<(u32, u32)>,
    shot_requested: AtomicBool,
    overlay_mods: AtomicU8,
    overlay_vk: AtomicU32,
    shot_mods: AtomicU8,
    shot_vk: AtomicU32,
    out_tx: Mutex<Option<mpsc::Sender<FromGame>>>,
    connection_generation: AtomicU64,
    present_connected: AtomicBool,
    probe_enqueued: AtomicU64,
    present_window: Mutex<PresentWindow>,
    control: Mutex<NativeControl>,
    started: AtomicBool,
    shutdown: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        let ov = parse_hotkey_env(std::env::var("AURORA_OVERLAY_HOTKEY").ok().as_deref(), (DEFAULT_OVERLAY_MODS, DEFAULT_OVERLAY_VK));
        let sh = parse_hotkey_env(std::env::var("AURORA_SCREENSHOT_KEY").ok().as_deref(), (DEFAULT_SHOT_MODS, DEFAULT_SHOT_VK));
        Self {
            open: AtomicBool::new(false),
            open_cv: (Mutex::new(false), Condvar::new()),
            tex: Mutex::new(TexState {
                ops: Vec::new(),
                shadow: HashMap::new(),
                resync: false,
            }),
            frame: Mutex::new(None),
            size: Mutex::new((0, 0)),
            shot_requested: AtomicBool::new(false),
            overlay_mods: AtomicU8::new(ov.0),
            overlay_vk: AtomicU32::new(ov.1),
            shot_mods: AtomicU8::new(sh.0),
            shot_vk: AtomicU32::new(sh.1),
            out_tx: Mutex::new(None),
            connection_generation: AtomicU64::new(0),
            present_connected: AtomicBool::new(false),
            probe_enqueued: AtomicU64::new(0),
            present_window: Mutex::new(PresentWindow::default()),
            control: Mutex::new(NativeControl::default()),
            started: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn set_open_local(&self, open: bool) {
        let prev = self.open.swap(open, Ordering::SeqCst);
        if prev != open {
            if let Ok(mut g) = self.open_cv.0.lock() {
                *g = open;
                self.open_cv.1.notify_all();
            }
        }
    }

    /// Notify Aurora that the user opened or closed the overlay.
    pub fn notify_opened(&self, open: bool) {
        self.set_open_local(open);
        self.send(FromGame::Opened(open));
    }

    pub fn overlay_hotkey(&self) -> (u8, u32) {
        (self.overlay_mods.load(Ordering::Relaxed), self.overlay_vk.load(Ordering::Relaxed))
    }

    pub fn screenshot_hotkey(&self) -> (u8, u32) {
        (self.shot_mods.load(Ordering::Relaxed), self.shot_vk.load(Ordering::Relaxed))
    }

    pub fn set_hotkeys(&self, overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32) {
        if overlay_vk != 0 {
            self.overlay_mods.store(overlay_mods & 0x07, Ordering::Relaxed);
            self.overlay_vk.store(overlay_vk, Ordering::Relaxed);
        }
        if shot_vk != 0 {
            self.shot_mods.store(shot_mods & 0x07, Ordering::Relaxed);
            self.shot_vk.store(shot_vk, Ordering::Relaxed);
        }
    }

    pub fn request_screenshot(&self) {
        self.shot_requested.store(true, Ordering::Release);
    }

    pub fn take_screenshot_request(&self) -> bool {
        self.shot_requested.swap(false, Ordering::AcqRel)
    }

    pub fn send(&self, msg: FromGame) {
        if let Ok(g) = self.out_tx.lock() {
            if let Some(tx) = g.as_ref() {
                let _ = tx.send(msg);
            }
        }
    }

    pub(crate) fn connection_generation(&self) -> u64 {
        if self.present_connected.load(Ordering::Acquire) {
            self.connection_generation.load(Ordering::Acquire)
        } else { 0 }
    }

    pub(crate) fn accepted_wayland_present(&self, generation: u64, chain: u64, drew_overlay: bool) {
        if generation == 0 || generation != self.connection_generation() { return; }
        // Timestamp the successful present callback before contending for any
        // existing guard; a late/out-of-order observer cannot manufacture jitter.
        let accepted_at = Instant::now();
        let fps = {
            let Ok(mut window) = self.present_window.lock() else { return };
            if generation != self.connection_generation() { return; }
            window.observe((generation, chain), accepted_at, drew_overlay)
        };
        if let Some(fps) = fps && let Ok(tx) = self.out_tx.lock()
            && generation == self.connection_generation() && let Some(tx) = tx.as_ref()
        {
            // The legacy field carries FPS only, not flags or sequences.
            let _ = tx.send(FromGame::Fps(fps));
        }
    }

    /// Accepted by the presentation API, not a physical scanout receipt.
    #[allow(dead_code)]
    pub(crate) fn accepted_present_readback(&self, generation: u64, chain: u64)
        -> Option<(u64, Duration, bool)>
    {
        let window = self.present_window.lock().ok()?;
        let last = window.last?;
        let age = Instant::now().checked_duration_since(last.accepted_at)?;
        (generation != 0 && generation == self.connection_generation()
            && window.source == Some((generation, chain)) && age < Duration::from_millis(1500))
            .then_some((last.sequence, age, last.included_overlay_draw))
    }

    fn retire_control(&self) {
        let mut s = self.control.lock().unwrap_or_else(|e| e.into_inner());
        retire(&mut s, Lane::HalfRate);
        retire(&mut s, Lane::FramePacing);
        *s = NativeControl::default();
    }
    fn bind_control(&self, host: u64) -> Option<u64> {
        let mut s = self.control.lock().ok()?;
        let local = self.connection_generation();
        if local == 0 || host == 0 || s.host != 0 {
            return None;
        }
        s.host = host;
        s.local = local;
        Some(local)
    }

    fn request_control(&self, t: Ticket, lane: Lane, target: u32) {
        let Ok(mut s) = self.control.lock() else {
            return;
        };
        let i = lane as usize;
        let now = Instant::now();
        if s.local == 0
            || s.local != self.connection_generation()
            || s.host != t.connection_generation
        {
            return;
        }
        if lane == Lane::PresentIntervals {
            // Bound to an already authenticated peer and a chain observed by
            // the worker. Only this request's subsequent successful presents count.
            if target == 0 && t.chain_generation != 0 && t.chain_generation == s.chain
                && t.request_id > s.probe_high_water {
                s.probe_high_water = t.request_id;
                s.probe = Some((t, now));
            }
            return;
        }
        let advertised = match lane {
            Lane::PresentIntervals => return,
            Lane::HalfRate => s.half,
            Lane::FramePacing => s.pacing,
        };
        if let Some(old) = s.slots[i].as_mut() {
            if old.wire == t && old.target == target && target != 0 {
                old.seen = now;
                return;
            }
        }
        // Duplicated or older commands (including Off) never revoke a successor.
        if t.request_id <= s.high_water[i] {
            return;
        }
        s.high_water[i] = t.request_id;
        if t.chain_generation != s.chain || (target != 0 && !advertised) {
            self.send(FromGame::RenderReply(
                t,
                Reply::Admission(lane, Ack::Rejected),
            ));
            return;
        }
        retire(&mut s, lane);
        let ack = if target == 0 {
            // C04 cannot reverse command buffers already recorded for this launch.
            if lane == Lane::HalfRate && s.retired_half_launch == Some(t.launch_generation) {
                Ack::NextLaunchRequired
            } else {
                Ack::Released
            }
        } else {
            install(lane, t, s.local, target)
        };
        if ack == Ack::Armed {
            s.slots[i] = Some(Installed {
                wire: t,
                target,
                seen: now,
            });
        }
        self.send(FromGame::RenderReply(t, Reply::Admission(lane, ack)));
    }

    fn poll_control(&self, local: u64) -> bool {
        let Ok(mut s) = self.control.lock() else {
            return false;
        };
        if local == 0 || s.local != local || self.connection_generation() != local {
            return false;
        }
        let now = Instant::now();
        let (chain, measured) = self.present_window.lock().ok().map(|w| {
            let chain = w.stable_chain(local, now).unwrap_or(0);
            let measured = s.probe.and_then(|(t, floor)| {
                let age = now.checked_duration_since(floor)?;
                if chain == 0 || t.chain_generation != chain || age < Duration::from_millis(100)
                    || age >= Duration::from_micros(u64::from(crate::wire::PRESENT_TTL_US)) {
                    return None;
                }
                Some((t, w.timing.after(floor)?))
            });
            (chain, measured)
        }).unwrap_or((0, None));
        if let Some((t, reply)) = measured {
            if let Ok(tx) = self.out_tx.try_lock()
                && let Some(tx) = tx.as_ref()
                && self.probe_enqueued.compare_exchange(0, local, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                if tx.send(FromGame::RenderReply(t, reply)).is_err() {
                    let _ = self.probe_enqueued.compare_exchange(local, 0, Ordering::AcqRel, Ordering::Acquire);
                }
                s.probe = None;
            }
        } else if s.probe.is_some_and(|(t, floor)| t.chain_generation != chain
            || now.checked_duration_since(floor).is_none_or(|age| age >= Duration::from_millis(1500))) {
            s.probe = None;
        }
        let half = active_half_rate(chain, crate::half_rate::capabilities().iter().map(|c|
            (c.chain_generation, c.supported, c.reported_2x1_sample_mask | c.reported_1x2_sample_mask)));

        let pacing = chain != 0
            && matches!(crate::frame_pacing::capabilities().as_slice(),[c] if c.chain_generation==chain && c.supported);
        for (i, lane, available) in [(0, Lane::HalfRate, half), (1, Lane::FramePacing, pacing)] {
            if let Some(v) = s.slots[i]
                && (chain != v.wire.chain_generation
                    || !available
                    || v.seen.elapsed() > Duration::from_secs(2))
            {
                retire(&mut s, lane);
                self.send(FromGame::RenderReply(
                    v.wire,
                    Reply::Admission(lane, Ack::Rejected),
                ));
            }
        }
        let changed = (s.chain, s.half, s.pacing) != (chain, half, pacing);
        if changed && chain == 0 && s.chain != 0 {
            self.send(FromGame::RenderOffer {
                connection: s.host,
                chain: s.chain,
                half_rate: false,
                pacing: false,
            });
        }
        (s.chain, s.half, s.pacing) = (chain, half, pacing);
        if chain != 0
            && (changed
                || s.last_offer
                    .is_none_or(|v| v.elapsed() >= Duration::from_millis(500)))
        {
            self.send(FromGame::RenderOffer {
                connection: s.host,
                chain,
                half_rate: half,
                pacing,
            });
            s.last_offer = Some(now);
        }
        // Bound wire traffic: publish only the newest validated receipt per
        // feature per poll. Distinct real sequence numbers survive coalescing.
        if let Some(v) = s.slots[0] {
            if let Some(e) = crate::half_rate::drain_evidence(local)
                .into_iter()
                .filter(|e| {
                    let p = e.permit;
                    same_permit(
                        v.wire,
                        local,
                        p.connection_generation,
                        p.launch_generation,
                        p.output_generation,
                        p.request_id,
                        p.chain_generation,
                    ) && e.submit_sequence != 0
                        && e.covered_draws != 0
                        && matches!((e.fragment_width, e.fragment_height), (2, 1) | (1, 2))
                })
                .max_by_key(|e| e.submit_sequence)
            {
                self.send(FromGame::RenderReply(
                    v.wire,
                    Reply::Shaded {
                        submit_sequence: e.submit_sequence,
                        image_index: e.image_index,
                        fragment_width: e.fragment_width,
                        fragment_height: e.fragment_height,
                        covered_draws: e.covered_draws,
                    },
                ));
            }
        }
        if let Some(v) = s.slots[1]
            && let Some(reply) = pacing_proof(v.wire, local, v.target)
        {
            self.send(FromGame::RenderReply(v.wire, reply));
        }
        true
    }

    pub fn send_input(&self, modifiers: u8, events: Vec<Input>) {
        if !events.is_empty() {
            self.send(FromGame::Input { modifiers, events });
        }
    }

    /// Stream an RGB screenshot frame cleanly under the 64 KiB wire limit.
    /// Holds `out_tx` across the whole Start/Chunk/End sequence so concurrent
    /// swapchains cannot interleave screenshot chunks.
    pub fn send_screenshot_rgb(&self, width: u32, height: u32, rgb: Vec<u8>) {
        if let Ok(g) = self.out_tx.lock() {
            if let Some(tx) = g.as_ref() {
                if tx.send(FromGame::ScreenshotStart { width, height }).is_err() {
                    return;
                }
                for chunk in rgb.chunks(32 * 1024) {
                    if tx.send(FromGame::ScreenshotChunk(chunk.to_vec())).is_err() {
                        return;
                    }
                }
                let _ = tx.send(FromGame::ScreenshotEnd);
            }
        }
    }

    pub fn update_size(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let changed = {
            let mut g = self.size.lock().unwrap_or_else(|e| e.into_inner());
            if *g != (width, height) {
                *g = (width, height);
                true
            } else {
                false
            }
        };
        if !self.is_shutdown() && !self.started.swap(true, Ordering::SeqCst) {
            start_client();
        } else if changed {
            self.send(FromGame::Resize { width, height });
        }
    }

    pub fn drain_tex_ops(&self) -> Vec<TexOp> {
        let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        if st.resync {
            st.resync = false;
            st.ops.clear();
            let mut out = Vec::with_capacity(st.shadow.len() + 1);
            out.push(TexOp::ClearAll);
            out.extend(st.shadow.values().cloned().map(TexOp::Set));
            return out;
        }
        std::mem::take(&mut st.ops)
    }

    /// Snapshot all live textures so a freshly created `OverlayRenderer`
    /// (after swapchain creation/recreation) gets the font atlas and images.
    pub fn snapshot_tex_ops(&self) -> Vec<TexOp> {
        let st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(st.shadow.len() + 1);
        out.push(TexOp::ClearAll);
        out.extend(st.shadow.values().cloned().map(TexOp::Set));
        out
    }

    /// Atomically update the CPU texture shadow and queue (or trigger resync)
    /// under one lock so consumers never see reordered versions across a resync.
    fn apply_and_queue_tex_ops(&self, set: Vec<TexSet>, free: Vec<u64>) {
        const MAX_SHADOW_TEXTURES: usize = 256;
        const MAX_SHADOW_BYTES: usize = 128 << 20;
        const MAX_PENDING_TEX_OPS: usize = 512;
        const MAX_PENDING_TEX_BYTES: usize = 64 << 20;

        let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        for id in &free {
            st.shadow.remove(id);
        }
        let mut shadow_bytes: usize = st.shadow.values().map(|t| t.rgba.len()).sum();
        for ts in &set {
            let Some(expected) = (ts.size[0] as usize)
                .checked_mul(ts.size[1] as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                continue;
            };
            if ts.size[0] == 0 || ts.size[1] == 0 || ts.rgba.len() != expected {
                continue;
            }
            match ts.pos {
                None => {
                    let prev_bytes = st.shadow.get(&ts.id).map_or(0, |t| t.rgba.len());
                    let next_total = shadow_bytes.saturating_sub(prev_bytes).saturating_add(ts.rgba.len());
                    if (st.shadow.contains_key(&ts.id) || st.shadow.len() < MAX_SHADOW_TEXTURES) && next_total <= MAX_SHADOW_BYTES {
                        st.shadow.insert(ts.id, ts.clone());
                        shadow_bytes = next_total;
                    } else {
                        // Shadow budget exceeded: remove any stale copy of this id so
                        // a later resync never resurrects an older version.
                        if let Some(old) = st.shadow.remove(&ts.id) {
                            shadow_bytes = shadow_bytes.saturating_sub(old.rgba.len());
                        }
                    }
                }
                Some([px, py]) => {
                    if let Some(dst) = st.shadow.get_mut(&ts.id) {
                        let dw = dst.size[0] as usize;
                        let dh = dst.size[1] as usize;
                        let sw = ts.size[0] as usize;
                        let sh = ts.size[1] as usize;
                        let px = px as usize;
                        let py = py as usize;
                        let in_bounds = px.checked_add(sw).is_some_and(|x| x <= dw)
                            && py.checked_add(sh).is_some_and(|y| y <= dh)
                            && dw.checked_mul(dh).and_then(|n| n.checked_mul(4)) == Some(dst.rgba.len());
                        if in_bounds {
                            let row_bytes = sw * 4;
                            for row in 0..sh {
                                let src_off = row * row_bytes;
                                let dst_off = ((py + row) * dw + px) * 4;
                                dst.rgba[dst_off..dst_off + row_bytes].copy_from_slice(&ts.rgba[src_off..src_off + row_bytes]);
                            }
                        }
                    }
                }
            }
        }

        if st.resync {
            return;
        }
        for t in set {
            if t.pos.is_none() {
                let id = t.id;
                st.ops.retain(|op| match op {
                    TexOp::Set(prev) => prev.id != id,
                    TexOp::Free(prev_id) => *prev_id != id,
                    TexOp::ClearAll => true,
                });
            }
            st.ops.push(TexOp::Set(t));
        }
        for id in free {
            st.ops.retain(|op| match op {
                TexOp::Set(prev) => prev.id != id,
                TexOp::Free(prev_id) => *prev_id != id,
                TexOp::ClearAll => true,
            });
            st.ops.push(TexOp::Free(id));
        }
        let pending_bytes: usize = st
            .ops
            .iter()
            .map(|op| match op {
                TexOp::Set(t) => t.rgba.len(),
                TexOp::Free(_) | TexOp::ClearAll => 0,
            })
            .sum();
        if st.ops.len() > MAX_PENDING_TEX_OPS || pending_bytes > MAX_PENDING_TEX_BYTES {
            st.ops.clear();
            st.resync = true;
        }
    }

    pub fn current_frame(&self) -> Option<Arc<Frame>> {
        self.frame.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Clear transient overlay state on disconnect/reconnect so a new session
    /// or swapchain never inherits stale frames, pending screenshot requests,
    /// or half-uploaded texture atlases.
    pub(crate) fn reset_connection_state(&self) {
        self.present_connected.store(false, Ordering::Release);
        self.retire_control();
        self.connection_generation.fetch_add(1, Ordering::AcqRel);
        self.probe_enqueued.store(0, Ordering::Release);
        *self.present_window.lock().unwrap_or_else(|e| e.into_inner()) = PresentWindow::default();
        self.set_open_local(false);
        self.shot_requested.store(false, Ordering::Release);
        *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        {
            let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
            let had_textures = !st.shadow.is_empty() || !st.ops.is_empty() || st.resync;
            st.shadow.clear();
            st.ops.clear();
            st.resync = false;
            if had_textures {
                st.ops.push(TexOp::ClearAll);
            }
        }
        *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Cleanly release overlay state when the last Vulkan instance shuts down.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.present_connected.store(false, Ordering::Release);
        self.retire_control();
        self.connection_generation.fetch_add(1, Ordering::AcqRel);
        *self.present_window.lock().unwrap_or_else(|e| e.into_inner()) = PresentWindow::default();
        self.set_open_local(false);
        self.shot_requested.store(false, Ordering::Release);
        *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        {
            let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
            st.ops.clear();
            st.shadow.clear();
            st.resync = false;
        }
        *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn shared() -> &'static Shared {
    SHARED.get_or_init(Shared::new)
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct TestEnabledGuard(Option<bool>);

#[cfg(test)]
impl Drop for TestEnabledGuard {
    fn drop(&mut self) {
        TEST_ENABLED_OVERRIDE.with(|c| c.set(self.0));
    }
}

#[cfg(test)]
pub(crate) fn set_enabled_for_test(enabled: bool) -> TestEnabledGuard {
    let prev = TEST_ENABLED_OVERRIDE.with(|c| c.replace(Some(enabled)));
    TestEnabledGuard(prev)
}

/// Returns true if the Aurora Vulkan overlay env vars are present and enabled.
/// Cached once per process so `vkQueuePresentKHR` avoids per-frame env lookups.
pub fn is_enabled() -> bool {
    #[cfg(test)]
    if let Some(override_val) = TEST_ENABLED_OVERRIDE.with(|c| c.get()) {
        return override_val;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("DISABLE_AURORA_OVERLAY").is_some_and(|v| v == "1") {
            return false;
        }
        std::env::var_os("AURORA_VK_OVERLAY").is_some_and(|v| v == "1")
            && std::env::var("AURORA_OVERLAY_PORT").ok().and_then(|s| s.parse::<u16>().ok()).is_some()
            && std::env::var_os("AURORA_OVERLAY_TOKEN").is_some_and(|t| !t.is_empty())
    })
}

fn start_client() {
    let Some(port) = std::env::var("AURORA_OVERLAY_PORT").ok().and_then(|s| s.parse::<u16>().ok()) else {
        return;
    };
    let Some(token) = std::env::var("AURORA_OVERLAY_TOKEN").ok().filter(|t| !t.is_empty()) else {
        return;
    };

    let _ = std::thread::Builder::new().name("aurora-vk-overlay-net".into()).spawn(move || {
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        while !shared().is_shutdown() {
            let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                Ok(s) => s,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(None);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

            let mut reader = match stream.try_clone() {
                Ok(s) => s,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let mut writer = stream;

            // Clear any stale screenshot requests or texture queues accumulated
            // while disconnected before starting a fresh session handshake.
            shared().reset_connection_state();

            let (width, height) = *shared().size.lock().unwrap_or_else(|e| e.into_inner());
            let (tx, rx) = mpsc::channel::<FromGame>();
            let hello = FromGame::LayerHello { token: token.clone(), pid: std::process::id(), width: width.max(128), height: height.max(128) };
            if crate::wire::write_message(&mut writer, &hello.encode()).is_err() {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            *shared().out_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            shared().present_connected.store(true, Ordering::Release);

            let writer_generation = shared().connection_generation();
            let tx_join = std::thread::Builder::new().name("aurora-vk-overlay-tx".into()).spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let measurement = matches!(msg, FromGame::RenderReply(_, Reply::PresentIntervals { .. }));
                    let ok = crate::wire::write_message(&mut writer, &msg.encode()).is_ok();
                    if measurement {
                        let _ = shared().probe_enqueued.compare_exchange(writer_generation, 0,
                            Ordering::AcqRel, Ordering::Acquire);
                    }
                    if !ok { break; }
                }
            });

            while !shared().is_shutdown() {
                let Ok(body) = crate::wire::read_message(&mut reader) else {
                    break;
                };
                let Ok(msg) = ToGame::decode(&body) else {
                    break;
                };
                match msg {
                    ToGame::RenderChallenge{host_pid,connection}=>{
                        // The kernel supplies our identity without transmitting any payload.
                        // An older host never sends this message.
                        #[cfg(target_os="linux")]
                        {
                            use std::os::{linux::net::SocketAddrExt,unix::net::{SocketAddr,UnixStream}};
                            if let Ok(addr)=SocketAddr::from_abstract_name(crate::wire::credential_socket(host_pid,connection)){
                                let _=UnixStream::connect_addr(&addr);
                            }
                        }
                        #[cfg(not(target_os="linux"))]let _=(host_pid,connection);
                    }
                    ToGame::RenderWelcome(host)=>{
                        if let Some(local)=shared().bind_control(host){
                            // Exactly one worker for the negotiated connection; a
                            // reconnect invalidates it even if the old worker wakes late.
                            let _=std::thread::Builder::new().name("aurora-vk-control".into()).spawn(move||{
                                while shared().poll_control(local){std::thread::sleep(Duration::from_millis(150));}
                            });
                        }
                    }
                    ToGame::RenderRequest{ticket,lane,target}=>shared().request_control(ticket,lane,target),
                    ToGame::SetOpen(open) => {
                        shared().set_open_local(open);
                    }
                    ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk } => {
                        shared().set_hotkeys(overlay_mods, overlay_vk, shot_mods, shot_vk);
                    }
                    ToGame::TakeScreenshot => {
                        shared().request_screenshot();
                    }
                    ToGame::Frame { pixels_per_point, cursor: _, set, free, meshes } => {
                        if !set.is_empty() || !free.is_empty() {
                            shared().apply_and_queue_tex_ops(set, free);
                        }
                        let frame = if meshes.is_empty() {
                            None
                        } else {
                            Some(Arc::new(Frame { pixels_per_point, meshes }))
                        };
                        *shared().frame.lock().unwrap_or_else(|e| e.into_inner()) = frame;
                    }
                }
            }

            // Disconnected: release grabs, pending screenshots, stale frames,
            // and texture shadow/queues before any reconnect attempt.
            shared().reset_connection_state();
            if let Ok(h) = tx_join {
                let _ = h.join();
            }
            if !shared().is_shutdown() {
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uiw15_native_present_window_separates_chain_connection_and_overlay() {
        let now = Instant::now();
        let mut window = PresentWindow::default();
        assert_eq!(window.observe((1, 10), now, true), None);
        assert!(window.last.unwrap().included_overlay_draw);
        assert_eq!(window.observe((1, 10), now + Duration::from_secs(1), false), Some(1));
        assert_eq!(window.last.unwrap().sequence, 2);
        assert!(!window.last.unwrap().included_overlay_draw);
        for source in [(1, 11), (2, 11)] {
            assert_eq!(window.observe(source, now + Duration::from_secs(2), false), None);
            assert_eq!(window.last.unwrap().sequence, 1);
        }
        assert_eq!(window.observe((2, 11), now + Duration::from_secs(5), true), None);
        assert_eq!(window.last.unwrap().sequence, 2);
    }

    #[test]
    fn uiw35_half_rate_only_unique_active_record_can_admit() {
        let (a, b) = ((17, true, 1), (22, false, 0));
        for caps in [[a, b], [b, a]] { assert!(active_half_rate(17, caps)); }
        assert!(active_half_rate(17, [a]));
        for caps in [[a, a], [a, (17, false, 0)], [(17, false, 1), b],
                     [(17, true, 2), b], [b, b]] {
            assert!(!active_half_rate(17, caps));
        }
        assert!(!active_half_rate(0, [(0, true, 1)]));
        let t = Instant::now();
        let mut w = PresentWindow::default();
        w.observe((1, 17), t, false);
        assert_eq!(w.stable_chain(1, t), Some(17));
        assert_eq!(w.stable_chain(2, t), None);
        assert_eq!(w.stable_chain(1, t + Duration::from_millis(1500)), None);
        w.observe((1, 22), t + Duration::from_millis(1), false);
        w.observe((1, 17), t + Duration::from_millis(2), false);
        assert_eq!(w.stable_chain(1, t + Duration::from_millis(3)), None);
    }

    #[test]
    fn uiw35_present_ring_keeps_real_jitter_and_drops_discontinuities() {
        let t = Instant::now();
        let mut w = PresentWindow::default();
        let dt = |us| t + Duration::from_micros(us);
        for us in [0, 8000, 32000, 96000] { w.observe((4,7),dt(us),false); }
        let Some(Reply::PresentIntervals{last_sequence,count,intervals_us}) = w.timing.after(t) else {panic!()};
        assert_eq!((last_sequence,count),(4,3));
        assert_eq!(&intervals_us[..3], &[8000,24000,64000]);
        assert!(w.timing.after(dt(40000)).is_none());
        w.observe((4,7),dt(90000),false);
        assert!(w.timing.after(t).is_none());
        w.observe((4,7),dt(97000),false);
        assert!(w.timing.after(t).is_none());
        w.observe((4,9),dt(98000),false);
        assert!(w.timing.after(t).is_none());
        for n in 0..100 { w.observe((4,9),dt(2_000_000 + 1000*n),false); }
        let Some(Reply::PresentIntervals{count,..}) = w.timing.after(t) else {panic!()};
        assert_eq!(usize::from(count), crate::wire::PRESENT_CAP);
        w.observe((5,9),dt(2_200_000),false);
        assert!(w.timing.after(t).is_none());
    }

    fn sample_tex(id: u64, rgba: Vec<u8>) -> TexSet {
        TexSet {
            id,
            pos: None,
            size: [1, 1],
            linear: true,
            rgba,
        }
    }

    #[test]
    fn reconnect_reset_clears_stale_textures_frame_and_screenshot_request() {
        let s = Shared::new();
        s.set_open_local(true);
        s.request_screenshot();
        *s.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: Vec::new(),
        }));
        s.apply_and_queue_tex_ops(vec![sample_tex(0, vec![1, 2, 3, 255])], vec![]);

        // Disconnect / reconnect reset must clear all transient state and queue
        // a single ClearAll so any live swapchain drops old GPU textures.
        s.reset_connection_state();
        assert!(!s.is_open());
        assert!(!s.take_screenshot_request());
        assert!(s.current_frame().is_none());

        // Snapshot for a newly created swapchain must not inherit old textures.
        let snap = s.snapshot_tex_ops();
        assert_eq!(snap.len(), 1);
        assert!(matches!(snap[0], TexOp::ClearAll));

        // Live swapchain drains the single ClearAll, then sees an empty queue.
        let drained = s.drain_tex_ops();
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0], TexOp::ClearAll));
        assert!(s.drain_tex_ops().is_empty());

        // Fresh textures uploaded after reconnect populate the snapshot cleanly.
        s.apply_and_queue_tex_ops(vec![sample_tex(2, vec![9, 8, 7, 255])], vec![]);
        let snap_after = s.snapshot_tex_ops();
        assert_eq!(snap_after.len(), 2);
        assert!(matches!(snap_after[0], TexOp::ClearAll));
        assert!(matches!(&snap_after[1], TexOp::Set(t) if t.id == 2 && t.rgba == [9, 8, 7, 255]));
    }

    #[test]
    fn shutdown_clears_all_overlay_state() {
        let s = Shared::new();
        s.set_open_local(true);
        s.request_screenshot();
        *s.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: Vec::new(),
        }));
        s.apply_and_queue_tex_ops(vec![sample_tex(1, vec![4, 5, 6, 255])], vec![]);

        s.shutdown();
        assert!(s.is_shutdown());
        assert!(!s.is_open());
        assert!(!s.take_screenshot_request());
        assert!(s.current_frame().is_none());
        assert!(s.drain_tex_ops().is_empty());
        let snap = s.snapshot_tex_ops();
        assert_eq!(snap.len(), 1);
        assert!(matches!(snap[0], TexOp::ClearAll));
    }
}
