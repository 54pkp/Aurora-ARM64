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
    tearing: TearingLane,
    tearing_offered: bool,
    half_rate_observer: bool,
}

/// One native, reversible endpoint. A lease is not evidence; only the
/// per-submission surface callback can produce TearingHintSent. An outstanding
/// restore survives disconnect and blocks taking ownership of another surface.
#[derive(Default)]
struct TearingLane {
    cap: Option<(u64, u64, u64, Instant)>, // local connection, native source, submit sequence, seen
    last_submission: Option<(u64,u64,u64)>,
    command: Option<Installed>,
    owned: Option<(u64, Ticket)>,
    high: u64,
    sent: bool,
}
fn tear_scope(a: Ticket, b: Ticket) -> bool {
    (a.connection_generation,a.launch_generation,a.output_generation,a.chain_generation)
        == (b.connection_generation,b.launch_generation,b.output_generation,b.chain_generation)
}
impl TearingLane {
    fn capable(&self, local:u64, chain:u64, now:Instant) -> bool {
        self.owned.is_none_or(|(g,w)| g==local && w.chain_generation==chain)
            && self.cap.is_some_and(|(g,c,_,at)| g == local && c == chain && g != 0 && c != 0
            && now.checked_duration_since(at).is_some_and(|age| age < Duration::from_millis(1500)))
    }
    fn request(&mut self,t:Ticket,target:u32,local:u64,chain:u64,now:Instant)->Option<Ack>{
        if target > 1 || t.chain_generation == 0 || t.request_id == 0
            || t.launch_generation == 0 || t.output_generation == 0 || local == 0 {return Some(Ack::Rejected);}
        if let Some(previous)=self.command.as_mut()
            && previous.wire==t && previous.target==target
        {
            if now.checked_duration_since(previous.seen).is_some_and(|age| age < Duration::from_secs(2)) {
                previous.seen=now;
            }
            return None;
        }
        if t.request_id <= self.high {return None;}
        // Consume even a rejected, once-addressed command. A replay cannot turn
        // yesterday's rejection into a grant after the endpoint becomes available.
        self.high=t.request_id;
        // A malformed newer Off never alters an existing permit from another scope.
        let owned=self.owned.is_some_and(|(g,w)| g==local && tear_scope(w,t));
        let same=self.command.is_some_and(|v| tear_scope(v.wire,t));
        // Withdrawal of this lease must stop further On work even if the
        // source is no longer present. Keep only an exact-source restore debt;
        // never claim a surface write that could not be witnessed.
        if target==0 && (same || owned) && (t.chain_generation!=chain || !self.capable(local,chain,now)){
            self.command=None;self.sent=false;
            return Some(Ack::Rejected);
        }
        let active=self.command.is_some_and(|v|v.target!=0 || !self.sent);
        if chain != t.chain_generation || !self.capable(local,chain,now)
            || (self.owned.is_some() && !owned)
            || (active && !same) {return Some(Ack::Rejected);}
        if target==0 && !owned {
            // An unsent On may be cancelled, but there is no owned hint to
            // restore and therefore no positive surface-send receipt.
            if same {self.command=None;self.sent=false;}
            return Some(Ack::Rejected);
        }
        self.command=Some(Installed{wire:t,target,seen:now});
        self.sent=false;
        Some(Ack::Armed)
    }
    fn expire(&mut self,local:u64,chain:u64,now:Instant)->Option<Ticket>{
        let v=self.command?;
        if v.wire.chain_generation!=chain || !self.capable(local,chain,now)
            || now.checked_duration_since(v.seen).is_none_or(|age| age>=Duration::from_secs(2)){
            self.command=None;
            return (!self.sent || v.target!=0).then_some(v.wire);
        }
        None
    }
    fn submit(&mut self,local:u64,chain:u64,seq:u64,legitimate:bool,now:Instant,
              hint:impl FnOnce(bool)->bool)->Option<(Ticket,Reply)>{
        if local==0 || chain==0 || seq==0 {return None;}
        if self.last_submission.is_some_and(|(g,c,n)| (g,c)==(local,chain) && seq<=n){return None;}
        if legitimate || self.command.is_some_and(|v|v.wire.chain_generation==chain)
            || self.owned.is_some_and(|(g,w)|g==local && w.chain_generation==chain){
            self.last_submission=Some((local,chain,seq));
        }
        if legitimate {
            self.cap=Some((local,chain,seq,now));
        } else if self.cap.is_some_and(|(g,c,_,_)| (g,c)==(local,chain)) {self.cap=None;}
        let v=self.command.filter(|v| legitimate && v.wire.chain_generation==chain
            && now.checked_duration_since(v.seen).is_some_and(|age| age<Duration::from_secs(2)));
        if let Some(v)=v {
            if self.sent {return None;}
            if self.owned.is_some_and(|(g,w)| g!=local || !tear_scope(w,v.wire)){return None;}
            let allow=v.target==1;
            self.sent=true;
            if !hint(allow) {
                self.command=None;
                return Some((v.wire,Reply::Admission(Lane::WaylandTearing,Ack::Rejected)));
            }
            self.owned=allow.then_some((local,v.wire));
            return Some((v.wire,Reply::TearingHintSent{submit_sequence:seq,allow}));
        }
        // Do not write to unrelated endpoints on fallback. Only undo our own
        // earlier write for this source, even if its connection was retired.
        if self.owned.is_some_and(|(g,w)| g==local && w.chain_generation==chain) && hint(false){
            self.owned=None;
        }
        if let Some(v)=self.command.filter(|v|v.wire.chain_generation==chain) {
            self.command=None;
            if v.target!=0 || !self.sent {
                return Some((v.wire,Reply::Admission(Lane::WaylandTearing,Ack::Rejected)));
            }
        }
        None
    }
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
        Lane::PresentIntervals | Lane::WaylandTearing => {}, // observation and the independently scoped surface endpoint
        Lane::HalfRate => crate::half_rate::revoke_permit(local),
        Lane::FramePacing => crate::frame_pacing::revoke_permit(local),
    }
}
fn retire(s: &mut NativeControl, lane: Lane) {
    if matches!(lane,Lane::PresentIntervals | Lane::WaylandTearing) {return;}
    if s.slots[lane as usize].take().is_some() {
        release(lane, s.local);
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
fn half_permit(t: Ticket, local: u64) -> crate::half_rate::HalfRatePermit {
    crate::half_rate::HalfRatePermit {
        connection_generation: local,
        launch_generation: t.launch_generation,
        output_generation: t.output_generation,
        request_id: t.request_id,
        chain_generation: t.chain_generation,
    }
}

fn renew_frame_pacing_heartbeat(
    seen: &mut Instant,
    now: Instant,
    native_current: impl FnOnce() -> bool,
) -> bool {
    // The existing poll uses a two-second window. Do not let an expired
    // heartbeat reset its own timestamp while that poll is stalled.
    if !now.checked_duration_since(*seen).is_some_and(|age| age <= Duration::from_secs(2))
        || !native_current()
    {
        return false;
    }
    *seen = now;
    true
}

fn half_lease_fresh(seen: Instant, now: Instant) -> bool {
    now.checked_duration_since(seen).is_some_and(|age| age <= Duration::from_secs(2))
}

fn half_lease_current(s: &NativeControl, t: Ticket, local: u64, now: Instant) -> bool {
    local != 0 && s.local == local && s.host == t.connection_generation
        && s.chain == t.chain_generation && s.half
        && s.slots[Lane::HalfRate as usize].is_some_and(|v| v.wire == t && v.target == 1
            && half_lease_fresh(v.seen, now))
}

fn install(lane: Lane, t: Ticket, local: u64, target: u32) -> Ack {
    match lane {
        Lane::PresentIntervals | Lane::WaylandTearing => Ack::Rejected, // not handled by VRS/pacing
        Lane::HalfRate => {
            use crate::half_rate::{HalfRateAdmission as A, install_permit};
            match install_permit(half_permit(t, local)) {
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

// Public capture is an independent, bounded single-ticket lane. The local
// socket generation is never substituted for the authenticated host connection.
const PUBLIC_READY_TTL: Duration = Duration::from_millis(1500);
const PUBLIC_READY_INTERVAL: Duration = Duration::from_millis(500);
const PUBLIC_REQUEST_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PublicScope {
    local: u64,
    host: u64,
    chain: u64,
    epoch: u64,
    size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PublicShotTicket {
    scope: PublicScope,
    request: u64,
}

impl PublicShotTicket {
    fn matches_wire(self, connection: u64, chain: u64, request: u64) -> bool {
        (self.scope.host, self.scope.chain, self.request) == (connection, chain, request)
    }
}

type PublicResult = Result<(u32, u32, Vec<u8>), ()>;

enum PublicPhase {
    Pending(Arc<Frame>, Vec<TexOp>),
    Capturing,
    Queued(PublicResult),
    Writing,
}

struct PublicJob {
    ticket: PublicShotTicket,
    deadline: Instant,
    phase: PublicPhase,
}

pub(crate) struct PublicShot {
    pub(crate) ticket: PublicShotTicket,
    pub(crate) frame: Arc<Frame>,
    pub(crate) tex_ops: Vec<TexOp>,
}

#[derive(Default)]
struct PublicShotLane {
    present: Option<(PublicScope, Instant)>,
    grant: Option<Instant>, // compatible Config extension, not a screenshot request
    ready: Option<Instant>, // writer has begun sending Ready on this live socket
    ready_queued: Option<PublicScope>,
    reply_marker: Option<PublicShotTicket>,
    writer_active: Option<PublicShotTicket>,
    high: Option<(u64, u64, u64, u64)>, // local, host, chain, request high water
    job: Option<PublicJob>,
}

fn public_fresh(at: Instant, now: Instant) -> bool {
    now.checked_duration_since(at).is_some_and(|age| age < PUBLIC_READY_TTL)
}

fn public_dimensions(size: (u32, u32)) -> bool {
    let (w, h) = size;
    w != 0 && h != 0 && w <= 3840 && h <= 2160
}

impl PublicShotLane {
    fn revoke(&mut self) {
        self.grant = None;
        self.ready = None;
        // Small writer markers and an actual in-flight writer survive revocation
        // as ownership fences until drained; otherwise
        // repeated cancellation could accumulate stale markers in the old
        // ordinary unbounded channel while a socket write is blocked.
        self.job = None;
    }

    fn invalidate(&mut self) {
        self.present = None;
        self.revoke();
        // Keep high water on the same authenticated connection and chain.
        // An old request cannot acquire a new epoch after resize or cancellation.
    }

    fn expire(&mut self, epoch: u64, now: Instant) {
        if !self.present.is_some_and(|(s, at)| s.epoch == epoch && public_fresh(at, now)) {
            self.invalidate();
        } else if !self.grant.is_some_and(|at| public_fresh(at, now)) {
            self.revoke();
        } else if self.ready.is_some_and(|at| !public_fresh(at, now)) {
            self.ready = None;
            self.job = None;
        }
        if self.job.as_ref().is_some_and(|job| now >= job.deadline) {
            self.job = None;
        }
    }

    fn observe(&mut self, scope: PublicScope, now: Instant) {
        if scope.local == 0 || scope.host == 0 || scope.chain == 0 || scope.epoch == 0
            || scope.epoch == u64::MAX || !public_dimensions(scope.size)
            || self.high.is_some_and(|(local, host, chain, _)|
                (local, host) == (scope.local, scope.host) && scope.chain < chain)
        {
            self.invalidate();
            return;
        }
        // Do not revive an old grant after a gap, even for the same ID/size.
        self.expire(scope.epoch, now);
        if self.present.is_some_and(|(previous, _)| previous != scope) {
            self.invalidate();
        }
        self.present = Some((scope, now));
    }

    fn scope(&self) -> Option<PublicScope> {
        self.present.map(|(scope, _)| scope)
    }

    fn confirm(&mut self, local: u64, host: u64, chain: u64, now: Instant) -> bool {
        if !self.scope().is_some_and(|s| (s.local, s.host, s.chain) == (local, host, chain)) {
            return false;
        }
        self.grant = Some(now);
        true
    }

    fn cancel(&mut self, local: u64, connection: u64, chain: u64, request: u64) {
        if request == 0 { return; }
        if self.scope().is_some_and(|s| (s.local, s.host, s.chain) == (local, connection, chain))
            || self.high.is_some_and(|(l,h,c,_)|(l,h,c)==(local,connection,chain))
        {
            // A cancel may overtake a queued frame. Reserve its request id,
            // without granting any capability or retiring a different ticket.
            let key = (local, connection, chain);
            let high = self.high.filter(|&(l,h,c,_)| (l,h,c) == key).map_or(0, |v| v.3);
            self.high = Some((local, connection, chain, high.max(request)));
            if self.job.as_ref().is_some_and(|job| job.ticket.matches_wire(connection, chain, request)) {
                self.job = None;
            }
        }
    }

    fn ready_due(&self, now: Instant) -> bool {
        self.scope().is_some() && self.grant.is_some_and(|at| public_fresh(at, now))
            && self.ready_queued.is_none() && self.ready.is_none_or(|at|
                now.checked_duration_since(at).is_some_and(|age| age >= PUBLIC_READY_INTERVAL))
    }

    fn begin_ready(&mut self, local: u64, host: u64, chain: u64, managed:bool, now: Instant) -> bool {
        let Some(queued)=self.ready_queued.filter(|s|
            (s.local,s.host,s.chain)==(local,host,chain)) else {return false;};
        self.ready_queued=None;
        if !managed || self.scope()!=Some(queued)
            || !self.grant.is_some_and(|at|public_fresh(at,now)) {return false;}
        self.ready=Some(now);
        true
    }

    fn live(&self, scope: PublicScope, now: Instant) -> bool {
        self.scope() == Some(scope) && self.grant.is_some_and(|at| public_fresh(at, now))
            && self.ready.is_some_and(|at| public_fresh(at, now))
    }

    fn request(
        &mut self, local: u64, connection: u64, chain: u64, request: u64, now: Instant,
        frame: Arc<Frame>, tex_ops: Vec<TexOp>,
    ) -> bool {
        let Some(scope) = self.scope() else { return false; };
        if (scope.local,scope.host,scope.chain)!=(local,connection,chain)
            || !self.live(scope, now) || request == 0
        { return false; }
        let previous = self.high.filter(|&(l,h,c,_)|
            (l,h,c)==(local,connection,chain)).map_or(0, |v|v.3);
        if request <= previous { return false; }
        // Consume a newer addressed request even when busy. Replaying it later
        // cannot grant a different frame, while the prior job keeps ownership.
        self.high = Some((local, connection, chain, request));
        if self.job.is_some() || self.writer_active.is_some() { return false; }
        self.job = Some(PublicJob {
            ticket: PublicShotTicket { scope, request }, deadline: now + PUBLIC_REQUEST_TTL,
            phase: PublicPhase::Pending(frame, tex_ops),
        });
        true
    }

    fn take(&mut self, local: u64, chain: u64, size: (u32,u32), now: Instant) -> Option<PublicShot> {
        let scope = self.scope()?;
        if (scope.local,scope.chain,scope.size)!=(local,chain,size) || !self.live(scope,now) {
            return None;
        }
        let job = self.job.as_mut()?;
        if job.ticket.scope != scope || now >= job.deadline || !matches!(&job.phase,PublicPhase::Pending(..)) {
            return None;
        }
        let PublicPhase::Pending(frame,tex_ops)=std::mem::replace(&mut job.phase,PublicPhase::Capturing)
            else { unreachable!() };
        Some(PublicShot {ticket:job.ticket,frame,tex_ops})
    }

    fn owns(&self, ticket: PublicShotTicket, now: Instant) -> bool {
        self.live(ticket.scope, now)
            && self.job.as_ref().is_some_and(|job| job.ticket == ticket && now < job.deadline)
    }

    fn retire_ticket(&mut self, ticket: PublicShotTicket) {
        if self.job.as_ref().is_some_and(|job| job.ticket==ticket) { self.job=None; }
    }

    fn finish(&mut self, ticket: PublicShotTicket, result: PublicResult, now: Instant) -> Option<FromGame> {
        if !self.owns(ticket, now) { return None; }
        if self.reply_marker.is_some() {
            self.retire_ticket(ticket);
            return None;
        }
        let job=self.job.as_mut()?;
        if !matches!(&job.phase,PublicPhase::Capturing) { return None; }
        let result=result.and_then(|(w,h,rgb)| {
            let size=(w,h);
            let len=(w as usize).checked_mul(h as usize).and_then(|n|n.checked_mul(3));
            if size!=ticket.scope.size || !public_dimensions(size) || len!=Some(rgb.len())
                || rgb.len()>crate::wire::PUBLIC_SHOT_MAX_RGB { Err(()) }
            else { Ok((w,h,rgb)) }
        });
        let connection=ticket.scope.host;
        let chain=ticket.scope.chain;
        let request=ticket.request;
        let trigger=match &result {
            Ok((width,height,_))=>FromGame::PublicShotStart {connection,chain,request,width:*width,height:*height},
            Err(())=>FromGame::PublicShotEnd {connection,chain,request,ok:false},
        };
        job.phase=PublicPhase::Queued(result);
        self.reply_marker=Some(ticket);
        Some(trigger)
    }

    fn begin_reply(&mut self, local:u64, connection:u64, chain:u64, request:u64,
        now:Instant) -> Option<(PublicShotTicket,PublicResult)>
    {
        let ticket=self.reply_marker.filter(|t|
            t.scope.local==local && t.matches_wire(connection,chain,request))?;
        self.reply_marker=None;
        if !self.owns(ticket,now) {return None;}
        let job=self.job.as_mut()?;
        if !matches!(&job.phase,PublicPhase::Queued(..)) { return None; }
        let PublicPhase::Queued(result)=std::mem::replace(&mut job.phase,PublicPhase::Writing)
            else {unreachable!()};
        self.writer_active=Some(ticket);
        Some((ticket,result))
    }

    fn finish_writer(&mut self,ticket:PublicShotTicket) {
        if self.writer_active==Some(ticket) {self.writer_active=None;}
        self.retire_ticket(ticket);
    }
}

// This is the existing serial socket writer's actual packet order, factored
// so synthetic tests can prove bounds and cancellation without opening sockets.
// None is a revoked ticket, Some(false) a transport failure.
fn emit_public_reply(ticket:PublicShotTicket,result:PublicResult,
    mut emit:impl FnMut(FromGame)->Option<bool>)->Option<bool>
{
    let connection=ticket.scope.host;
    let chain=ticket.scope.chain;
    let request=ticket.request;
    match result {
        Ok((width,height,rgb))=>{
            if !emit(FromGame::PublicShotStart{connection,chain,request,width,height})? {return Some(false);}
            let mut offset=0u32;
            for chunk in rgb.chunks(crate::wire::PUBLIC_SHOT_MAX_CHUNK_BYTES) {
                if !emit(FromGame::PublicShotChunk{connection,chain,request,offset,bytes:chunk.to_vec()})? {
                    return Some(false);
                }
                offset=offset.checked_add(chunk.len() as u32)?;
            }
            emit(FromGame::PublicShotEnd{connection,chain,request,ok:true})
        }
        Err(())=>emit(FromGame::PublicShotEnd{connection,chain,request,ok:false}),
    }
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
    public_epoch: AtomicU64,
    public_shot: Mutex<PublicShotLane>,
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
            public_epoch: AtomicU64::new(1),
            public_shot: Mutex::new(PublicShotLane::default()),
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
            self.invalidate_public_shot();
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

    /// Bump before a chain becomes ambiguous or a source is retired. Any
    /// concurrent in-flight readback has the old epoch and cannot be sent.
    pub(crate) fn invalidate_public_shot(&self) {
        let _=self.public_epoch.fetch_update(Ordering::AcqRel,Ordering::Acquire,
            |value| value.checked_add(1));
        if let Ok(mut lane)=self.public_shot.try_lock() { lane.invalidate(); }
    }

    fn public_allowed(&self) -> bool {
        !self.is_open() && !self.is_shutdown()
            && self.shot_vk.load(Ordering::Acquire)!=u32::MAX
    }

    // Existing RenderWelcome is authenticated by the already deployed
    // managed host. No new auth path: the config extension is only a version
    // and permission lease hint, and the exact typed request is still needed.
    fn public_managed(&self, local:u64, chain:u64, now:Instant) -> Option<u64> {
        if local==0 || chain==0 || local!=self.connection_generation() || !self.public_allowed() {
            return None;
        }
        let c=self.control.try_lock().ok()?;
        if c.local!=local || c.host==0 || c.chain!=chain
            || !c.last_offer.is_some_and(|at|public_fresh(at,now)) {return None;}
        (self.present_window.try_lock().ok()?.stable_chain(local,now)==Some(chain)).then_some(c.host)
    }

    pub(crate) fn observe_public_present(&self, local:u64, chain:u64, size:(u32,u32), epoch:u64) {
        let now=Instant::now();
        if local==0 || local!=self.connection_generation() || !self.public_allowed()
            || epoch!=self.public_epoch.load(Ordering::Acquire) {return;}
        let Ok(c)=self.control.try_lock() else {return;};
        if c.local!=local || c.host==0 {return;}
        let host=c.host;
        drop(c);
        if self.present_window.try_lock().ok().and_then(|w|w.stable_chain(local,now))!=Some(chain) {
            return;
        }
        if let Ok(mut lane)=self.public_shot.try_lock()
            && epoch==self.public_epoch.load(Ordering::Acquire)
        {
            lane.observe(PublicScope{local,host,chain,epoch,size},Instant::now());
        }
    }

    pub(crate) fn public_present_epoch(&self) -> u64 {
        self.public_epoch.load(Ordering::Acquire)
    }

    fn public_config(&self, body:&[u8]) {
        let Some((connection,chain,cancel))=crate::wire::public_shot_config(body) else {
            // Plain old Config retains all hotkeys but advertises no new
            // capability. Do not keep a previous permission lease alive.
            self.invalidate_public_shot();
            return;
        };
        let local=self.connection_generation();
        if !self.public_allowed() {
            self.invalidate_public_shot();
            return;
        }
        // Cancellation is not a new grant. Match at least the existing
        // managed connection; it may arrive while the source is retiring.
        if cancel!=0 {
            let current=self.control.lock().ok().filter(|c|local!=0 && c.local==local
                && c.host==connection).map(|c|c.chain);
            if let Some(current)=current && let Ok(mut lane)=self.public_shot.lock() {
                if current==chain && lane.scope().is_none()
                    && lane.high.is_none_or(|(l,h,c,_)|(l,h)!=(local,connection)||chain>=c)
                {
                    // The exact current chain's cancel may arrive before a
                    // newly painted source is observed. Preserve its floor.
                    let prior=lane.high.filter(|&(l,h,c,_)|(l,h,c)==(local,connection,chain))
                        .map_or(0,|v|v.3);
                    lane.high=Some((local,connection,chain,prior.max(cancel)));
                }
                lane.cancel(local,connection,chain,cancel);
            }
            return;
        }
        if self.public_writer_managed(local,chain)!=Some(connection) {return;}
        if let Ok(mut lane)=self.public_shot.lock() {
            let now=Instant::now();
            lane.expire(self.public_present_epoch(),now);
            lane.confirm(local,connection,chain,now);
        }
    }

    // Called by the existing control worker after publishing RenderOffer.
    // Queue at most one Ready; the writer revalidates its scope.
    fn queue_public_ready(&self,c:&NativeControl,now:Instant) {
        let Ok(mut lane)=self.public_shot.try_lock() else {return;};
        let now=now.max(Instant::now());
        lane.expire(self.public_present_epoch(),now);
        if !self.public_allowed() || self.connection_generation()!=c.local
            || c.chain==0 || c.host==0 || !c.last_offer.is_some_and(|at|public_fresh(at,now))
            || !lane.scope().is_some_and(|s|(s.local,s.host,s.chain)==(c.local,c.host,c.chain))
        { return; }
        if lane.ready_due(now) && let Ok(g)=self.out_tx.try_lock() && let Some(tx)=g.as_ref() {
            if tx.send(FromGame::PublicShotReady{connection:c.host,chain:c.chain}).is_ok() {
                lane.ready_queued=lane.scope();
            }
        }
    }

    fn begin_public_ready(&self,local:u64,connection:u64,chain:u64)->bool {
        let managed=self.public_writer_managed(local,chain)==Some(connection);
        let Ok(mut lane)=self.public_shot.lock() else {return false;};
        let now=Instant::now();
        lane.expire(self.public_present_epoch(),now);
        lane.begin_ready(local,connection,chain,managed,now)
    }

    fn queue_public_frame(&self,connection:u64,chain:u64,request:u64,
        pixels_per_point:f32,set:Vec<TexSet>,free:Vec<u64>,meshes:Vec<Mesh>)
    {
        let local=self.connection_generation();
        if self.public_writer_managed(local,chain)!=Some(connection) {return;}
        // Only this strictly decoded PublicShotFrame can populate this isolated
        // namespace. The signed renderer separately proves actual visible draw.
        let frame=Arc::new(Frame{pixels_per_point,meshes});
        let mut ops=Vec::with_capacity(set.len()+free.len());
        ops.extend(set.into_iter().map(TexOp::Set));
        ops.extend(free.into_iter().map(TexOp::Free));
        if let Ok(mut lane)=self.public_shot.lock() {
            let now=Instant::now();
            lane.expire(self.public_present_epoch(),now);
            lane.request(local,connection,chain,request,now,frame,ops);
        }
    }

    pub(crate) fn take_public_shot(&self,local:u64,chain:u64,size:(u32,u32))->Option<PublicShot> {
        let now=Instant::now();
        let host=self.public_managed(local,chain,now)?;
        let mut lane=self.public_shot.try_lock().ok()?;
        let now=Instant::now();
        lane.expire(self.public_present_epoch(),now);
        if !lane.scope().is_some_and(|s|s.host==host) {return None;}
        lane.take(local,chain,size,now)
    }

    pub(crate) fn public_shot_current(&self,ticket:PublicShotTicket)->bool {
        let now=Instant::now();
        self.public_managed(ticket.scope.local,ticket.scope.chain,now)==Some(ticket.scope.host)
            && ticket.scope.epoch==self.public_present_epoch()
            && self.public_shot.try_lock().is_ok_and(|lane|
                ticket.scope.epoch==self.public_present_epoch() && lane.owns(ticket,Instant::now()))
    }

    // Off the present/driver path: briefly wait for the control worker rather
    // than dropping a valid 25MB stream on ordinary try_lock contention.
    fn public_writer_managed(&self,local:u64,chain:u64)->Option<u64>{
        if local==0 || chain==0 || local!=self.connection_generation() || !self.public_allowed(){return None;}
        let c=self.control.lock().ok()?;
        let window=self.present_window.lock().ok()?;
        let now=Instant::now(); // after obtaining both current snapshots
        if c.local!=local || c.host==0 || c.chain!=chain
            || !c.last_offer.is_some_and(|at|public_fresh(at,now)) {return None;}
        (window.stable_chain(local,now)==Some(chain)
            && local==self.connection_generation() && self.public_allowed()).then_some(c.host)
    }

    fn public_writer_current(&self,ticket:PublicShotTicket)->bool{
        self.public_writer_managed(ticket.scope.local,ticket.scope.chain)==Some(ticket.scope.host)
            && self.public_shot.lock().is_ok_and(|mut lane|{
                let now=Instant::now();
                lane.expire(self.public_present_epoch(),now);
                ticket.scope.epoch==self.public_present_epoch() && lane.owns(ticket,now)
            })
    }

    pub(crate) fn retire_public_ticket(&self,ticket:PublicShotTicket) {
        if let Ok(mut lane)=self.public_shot.lock() {lane.retire_ticket(ticket);}
    }

    /// Called only outside queue/entry/registry locks and after the *matching*
    /// native Present returned accepted. A failure has no RGB body.
    pub(crate) fn finish_public_shot(&self,ticket:PublicShotTicket,result:PublicResult) {
        if !self.public_writer_current(ticket) {self.retire_public_ticket(ticket);return;}
        let Ok(mut lane)=self.public_shot.lock() else {return;};
        let now=Instant::now();
        lane.expire(self.public_present_epoch(),now);
        let Some(trigger)=lane.finish(ticket,result,now) else {return;};
        // One small marker wakes the existing serial writer; the single bounded
        // RGB result stays in the lane rather than enqueueing many large chunks.
        if !self.out_tx.lock().is_ok_and(|g|g.as_ref().is_some_and(|tx|tx.send(trigger).is_ok())) {
            lane.retire_ticket(ticket);
            if lane.reply_marker==Some(ticket) {lane.reply_marker=None;}
        }
    }

    fn write_public_reply(&self,writer:&mut TcpStream,local:u64,connection:u64,chain:u64,request:u64)->bool {
        let managed=self.public_writer_managed(local,chain)==Some(connection);
        let Some((ticket,result))=self.public_shot.lock().ok().and_then(|mut lane|{
            let now=Instant::now();
            lane.expire(self.public_present_epoch(),now);
            lane.begin_reply(local,connection,chain,request,now)
        }) else {return true;};
        if !managed {
            if let Ok(mut lane)=self.public_shot.lock() {lane.finish_writer(ticket);}
            return true;
        }
        let ok=emit_public_reply(ticket,result,|msg|{
            if !self.public_writer_current(ticket) {return None;}
            let body=msg.encode();
            if body.is_empty() || body.len().checked_add(4).is_none_or(|n|n>=64*1024) {return Some(false);}
            Some(crate::wire::write_message(writer,&body).is_ok())
        }).unwrap_or(true); // a revoked ticket is discarded, not a socket error
        if let Ok(mut lane)=self.public_shot.lock() {lane.finish_writer(ticket);}
        ok
    }

    // Never block a game draw on the control poll or reuse its cached active
    // chain during the switch quarantine. An unknown source leaves the draw alone.
    fn current_half_chain(&self, local: u64, chain: u64) -> bool {
        local != 0 && chain != 0 && local == self.connection_generation()
            && self.present_window.try_lock().ok()
                .and_then(|w| w.stable_chain(local, Instant::now())) == Some(chain)
    }

    pub(crate) fn current_half_recording(&self, permit: crate::half_rate::HalfRatePermit) -> bool {
        self.current_half_chain(permit.connection_generation, permit.chain_generation)
            && self.control.try_lock().is_ok_and(|s| s.slots[Lane::HalfRate as usize].is_some_and(|v|
                half_permit(v.wire, s.local) == permit
                    && half_lease_current(&s, v.wire, permit.connection_generation, Instant::now())))
    }

    fn half_receipt_current(&self, t: Ticket, local: u64,
        permit_live: impl FnOnce(crate::half_rate::HalfRatePermit) -> bool) -> bool {
        self.control.lock().is_ok_and(|s| half_lease_current(&s, t, local, Instant::now()))
            && self.current_half_chain(local, t.chain_generation)
            && permit_live(half_permit(t, local))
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

    /// Call only from a known native Wayland surface's submission path,
    /// outside overlay registry locks. The caller owns the reversible endpoint;
    /// it must not touch an app/third-party object or equate a hint with scanout.
    /// Sequence is a nonzero strictly increasing submission ID for this source.
    /// The closure returns true only after sending the hint / restoring original
    /// state; no fallback may claim success and it must not reenter Shared.
    pub(crate) fn wayland_tearing_submit(&self,local:u64,chain:u64,submit_sequence:u64,
            capable:bool,apply_hint:impl FnOnce(bool)->bool) {
        // A busy worker is not a capability change. Skip rather than block the
        // game's submission path or fabricate a hint on lock contention.
        let Ok(mut s)=self.control.try_lock() else {return;};
        let now=Instant::now();
        let authorized=s.local==local && local!=0 && self.connection_generation()==local && s.host!=0;
        let live=if authorized && capable {
            let Ok(w)=self.present_window.try_lock() else {return;};
            w.stable_chain(local,now)==Some(chain)
        } else {false};
        // Old-connection callbacks may only restore an old owned source.
        if !authorized {
            if s.tearing.owned.is_some_and(|(g,w)| g==local && w.chain_generation==chain)
                && apply_hint(false) {s.tearing.owned=None;}
            return;
        }
        if let Some((t,r))=s.tearing.submit(local,chain,submit_sequence,live,now,apply_hint){
            if self.connection_generation()==local {self.send(FromGame::RenderReply(t,r));}
        }
    }
    /// Called *before* retiring a native source. Only undo this exact local
    /// connection/source's own hint. Never turn destruction into a success ACK.
    pub(crate) fn retire_wayland_tearing(&self, local:u64, chain:u64, restore:impl FnOnce()->bool) {
        let Ok(mut s)=self.control.lock() else {return;};
        if s.tearing.owned.is_some_and(|(g,w)| g==local && w.chain_generation==chain)
            && restore(){s.tearing.owned=None;}
        if s.local==local {
            if s.tearing.cap.is_some_and(|(g,c,_,_)|(g,c)==(local,chain)){s.tearing.cap=None;}
            if let Some(v)=s.tearing.command.filter(|v|v.wire.chain_generation==chain){
                s.tearing.command=None;
                self.send(FromGame::RenderReply(v.wire,Reply::Admission(Lane::WaylandTearing,Ack::Rejected)));
            }
        }
    }
    fn retire_control(&self) {
        let mut s = self.control.lock().unwrap_or_else(|e| e.into_inner());
        retire(&mut s, Lane::HalfRate);
        retire(&mut s, Lane::FramePacing);
        let restore=s.tearing.owned.take();
        *s = NativeControl::default();
        s.tearing.owned=restore; // never reuse a previous grant; preserve only the obligation to undo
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
        if lane==Lane::WaylandTearing {
            let (local,chain)=(s.local,s.chain);
            if let Some(a)=s.tearing.request(t,target,local,chain,now){
                self.send(FromGame::RenderReply(t,Reply::Admission(lane,a)));
            }
            return;
        }
        let advertised = match lane {
            Lane::PresentIntervals | Lane::WaylandTearing => return,
            Lane::HalfRate => s.half,
            Lane::FramePacing => s.pacing,
        };
        let local = s.local;
        if let Some(old) = s.slots[i].as_mut() {
            if old.wire == t && old.target == target && target != 0 {
                if lane == Lane::FramePacing {
                    let renewed = renew_frame_pacing_heartbeat(&mut old.seen, now, || {
                        crate::frame_pacing::heartbeat_current(crate::frame_pacing::FramePacingPermit {
                            connection_generation: local,
                            launch_generation: t.launch_generation,
                            output_generation: t.output_generation,
                            request_id: t.request_id,
                            chain_generation: t.chain_generation,
                            target_fps: target,
                        })
                    });
                    if !renewed {
                        retire(&mut s, Lane::FramePacing);
                        self.send(FromGame::RenderReply(t, Reply::Admission(Lane::FramePacing, Ack::Rejected)));
                    }
                } else if lane != Lane::HalfRate || half_lease_fresh(old.seen, now) {
                    // The existing HalfRate renewal and poll contract is unchanged.
                    old.seen = now;
                }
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
            if lane == Lane::HalfRate && crate::half_rate::restart_required(t.launch_generation) {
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
                let ack = if lane == Lane::HalfRate && crate::half_rate::restart_required(v.wire.launch_generation) {
                    Ack::NextLaunchRequired
                } else { Ack::Rejected };
                self.send(FromGame::RenderReply(v.wire, Reply::Admission(lane, ack)));
            }
        }
        if let Some(t)=s.tearing.expire(local,chain,now){
            self.send(FromGame::RenderReply(t,Reply::Admission(Lane::WaylandTearing,Ack::Rejected)));
        }
        let tearing=s.tearing.capable(local,chain,now);
        let changed=(s.chain,s.half,s.pacing,s.tearing_offered)!=(chain,half,pacing,tearing);
        if changed && chain == 0 && s.chain != 0 {
            self.send(FromGame::RenderOffer {
                connection: s.host,
                chain: s.chain,
                half_rate: false,
                pacing: false,
                tearing: false,
            });
        }
        (s.chain,s.half,s.pacing,s.tearing_offered)=(chain,half,pacing,tearing);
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
                tearing,
            });
            if s.half_rate_observer {
                self.send(FromGame::HalfRateReadback { connection: s.host, chain, ticket: None,
                    reason: crate::half_rate::readback(chain, None) });
            }
            s.last_offer = Some(now);
        }
        if s.half_rate_observer && let Some(v) = s.slots[0] {
            let permit = half_permit(v.wire, local);
            if half_lease_current(&s, v.wire, local, now) && crate::half_rate::permit_live(permit) {
                self.send(FromGame::HalfRateReadback { connection: s.host, chain, ticket: Some(v.wire),
                    reason: crate::half_rate::readback(chain, Some(permit)) });
            }
        }
        self.queue_public_ready(&s,now);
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
        if changed { self.invalidate_public_shot(); }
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
        self.invalidate_public_shot();
        if let Ok(mut lane)=self.public_shot.lock() { *lane=PublicShotLane::default(); }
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
        self.invalidate_public_shot();
        if let Ok(mut lane)=self.public_shot.lock() { *lane=PublicShotLane::default(); }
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
                    // A shaded frame can wait in the transport queue past a scope
                    // change or revoke. Do not publish that retired receipt.
                    if let FromGame::RenderReply(t, Reply::Shaded { submit_sequence, .. }) = &msg
                        && !shared().half_receipt_current(*t, writer_generation,
                            |p| crate::half_rate::sample_current(p, *submit_sequence)) { continue; }
                    if let FromGame::HalfRateReadback { connection, chain, ticket, reason } = &msg {
                        // The writer may lag behind a revoke or WSI replacement.
                        let current = shared().control.lock().is_ok_and(|s| s.half_rate_observer
                            && s.local == writer_generation && s.host == *connection && s.chain == *chain);
                        if !current || !shared().current_half_chain(writer_generation, *chain)
                            || ticket.is_some_and(|t| !shared().half_receipt_current(t, writer_generation, crate::half_rate::permit_live))
                            || crate::half_rate::readback(*chain, ticket.map(|t| half_permit(t, writer_generation))) != *reason {
                            continue;
                        }
                    }
                    match &msg {
                        FromGame::PublicShotReady{connection,chain} => {
                            if !shared().begin_public_ready(writer_generation,*connection,*chain) {continue;}
                        }
                        FromGame::PublicShotStart{connection,chain,request,..}
                        | FromGame::PublicShotEnd{connection,chain,request,ok:false} => {
                            if !shared().write_public_reply(&mut writer,writer_generation,*connection,*chain,*request) {break;}
                            continue;
                        }
                        // Raw chunks and success markers never enter the
                        // ordinary queue; only a validated writer owns RGB.
                        FromGame::PublicShotChunk{..}|FromGame::PublicShotEnd{ok:true,..}=>continue,
                        _=>{}
                    }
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
                        if let Some(host) = crate::wire::half_rate_observer_opt_in(&body) {
                            if let Ok(mut s) = shared().control.lock()
                                && s.host == host && s.local != 0 && s.local == shared().connection_generation() {
                                s.half_rate_observer = true;
                            }
                            continue;
                        }
                        shared().set_hotkeys(overlay_mods, overlay_vk, shot_mods, shot_vk);
                        shared().public_config(&body);
                    }
                    ToGame::PublicShotFrame { connection,chain,request,pixels_per_point,cursor:_,set,free,meshes } => {
                        shared().queue_public_frame(connection,chain,request,pixels_per_point,set,free,meshes);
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

    fn public_scope(epoch:u64)->PublicScope{PublicScope{local:7,host:29,chain:13,epoch,size:(128,200)}}

    fn public_fixture()->(Arc<Frame>,Vec<TexOp>){
        let texture=TexSet{id:0,pos:None,size:[1,1],linear:true,rgba:vec![255;4]};
        let mut vertices=Vec::new();
        for [x,y] in [[1.0f32,1.0],[5.0,1.0],[1.0,5.0]] {
            for f in [x,y,0.0,0.0] {vertices.extend_from_slice(&f.to_le_bytes());}
            vertices.extend_from_slice(&[255;4]);
        }
        let mesh=Mesh{clip:[0.0,0.0,10.0,10.0],texture:0,vertices,indices:vec![0,1,2]};
        (Arc::new(Frame{pixels_per_point:1.0,meshes:vec![mesh]}),vec![TexOp::Set(texture)])
    }

    fn public_request(lane:&mut PublicShotLane,local:u64,host:u64,chain:u64,request:u64,now:Instant)->bool{
        let (frame,ops)=public_fixture();
        lane.request(local,host,chain,request,now,frame,ops)
    }

    fn confirm_public(lane:&mut PublicShotLane,scope:PublicScope,now:Instant){
        lane.observe(scope,now);
        assert!(lane.confirm(scope.local,scope.host,scope.chain,now));
        assert!(lane.ready_due(now));
        lane.ready_queued=Some(scope);
        assert!(lane.begin_ready(scope.local,scope.host,scope.chain,true,now));
    }

    #[test]
    fn w50_public_shot_needs_new_config_exact_managed_scope_and_fresh_single_request(){
        let now=Instant::now();
        let scope=public_scope(1);
        let mut lane=PublicShotLane::default();
        let plain=ToGame::Config{overlay_mods:1,overlay_vk:9,shot_mods:0,shot_vk:123}.encode();
        assert!(crate::wire::public_shot_config(&plain).is_none(),"old host cannot get Ready");
        assert!(matches!(ToGame::decode(&plain),Ok(ToGame::Config{overlay_mods:1,overlay_vk:9,shot_mods:0,shot_vk:123})));
        lane.observe(scope,now);
        assert!(!lane.ready_due(now));
        assert!(!public_request(&mut lane,7,29,13,1,now));
        assert!(!lane.confirm(29,29,13,now)); // local socket generation != wire host
        assert!(!lane.confirm(7,7,13,now));
        assert!(!lane.confirm(7,29,14,now));
        assert!(lane.confirm(7,29,13,now));
        assert!(!public_request(&mut lane,7,29,13,1,now),"Ready has not entered writer");
        lane.ready_queued=Some(scope);
        assert!(!lane.begin_ready(7,29,13,false,now));
        lane.ready_queued=Some(scope);
        assert!(lane.begin_ready(7,29,13,true,now));
        assert!(!public_request(&mut lane,7,7,13,1,now));
        assert!(!public_request(&mut lane,7,29,14,1,now));
        assert!(!public_request(&mut lane,7,29,13,0,now));
        assert!(public_request(&mut lane,7,29,13,1,now));
        assert!(!public_request(&mut lane,7,29,13,2,now),"single job is busy");
        assert!(lane.take(7,13,(128,201),now).is_none());
        let shot=lane.take(7,13,scope.size,now).expect("one exact frame");
        assert!(lane.take(7,13,scope.size,now).is_none());
        assert_eq!(shot.ticket.request,1);
        assert_eq!(shot.frame.meshes[0].texture,0);
        assert!(matches!(&shot.tex_ops[..],[TexOp::Set(t)] if t.id==0 && t.rgba==[255;4]));
        lane.cancel(7,29,13,2);
        assert!(lane.owns(shot.ticket,now),"cancel another ticket keeps this one");
        lane.cancel(7,29,13,1);
        assert!(!lane.owns(shot.ticket,now));
        assert!(lane.finish(shot.ticket,Ok((128,200,vec![1;76800])),now).is_none());
        assert!(!public_request(&mut lane,7,29,13,1,now));
        assert!(!public_request(&mut lane,7,29,13,2,now));
        assert!(public_request(&mut lane,7,29,13,3,now));
    }

    #[test]
    fn w50_public_shot_config_in_memory_lane_never_reuses_or_mutates_ordinary_atlas(){
        // A local in-memory Shared and mpsc receiver; no listener, socket,
        // process-global env change, Vulkan or actual screen content.
        let shared=Shared::new();
        shared.shot_vk.store(123,Ordering::Release);
        shared.connection_generation.store(7,Ordering::Release);
        shared.present_connected.store(true,Ordering::Release);
        let now=Instant::now();
        {
            let mut c=shared.control.lock().unwrap();
            c.local=7;c.host=29;c.chain=13;c.last_offer=Some(now);
        }
        shared.present_window.lock().unwrap().observe((7,13),now,false);
        let scope=public_scope(shared.public_present_epoch());
        shared.public_shot.lock().unwrap().observe(scope,now);
        let (tx,rx)=mpsc::channel();
        *shared.out_tx.lock().unwrap()=Some(tx);
        let (ordinary,ops)=public_fixture();
        *shared.frame.lock().unwrap()=Some(ordinary.clone());
        // Same texture id as public, intentionally different RGBA content.
        let mut ordinary_ops=ops.into_iter();
        let Some(TexOp::Set(mut color))=ordinary_ops.next() else {panic!("set");};
        assert!(ordinary_ops.next().is_none());
        color.rgba=vec![11,22,33,255];
        shared.apply_and_queue_tex_ops(vec![color],vec![]);
        let config=ToGame::Config{overlay_mods:1,overlay_vk:9,shot_mods:0,shot_vk:123}.encode();
        let extension=|request:u64|{
            let mut body=config.clone();
            body.extend_from_slice(b"APS\x01");
            for v in [29u64,13,request] {body.extend_from_slice(&v.to_le_bytes());}
            body
        };
        // Old config never opens; use a real verified current present again
        // because normal config invalidates any queued old capability.
        shared.public_config(&config);
        {let c=shared.control.lock().unwrap();shared.queue_public_ready(&c,Instant::now());}
        assert!(rx.try_recv().is_err());
        let scope=public_scope(shared.public_present_epoch());
        shared.public_shot.lock().unwrap().observe(scope,Instant::now());
        let grant=extension(0);
        assert_eq!(crate::wire::public_shot_config(&grant),Some((29,13,0)));
        assert!(matches!(ToGame::decode(&grant),Ok(ToGame::Config{overlay_mods:1,overlay_vk:9,shot_mods:0,shot_vk:123})));
        shared.public_config(&grant);
        {let c=shared.control.lock().unwrap();shared.queue_public_ready(&c,Instant::now());}
        assert!(matches!(rx.try_recv(),Ok(FromGame::PublicShotReady{connection:29,chain:13})));
        assert!(shared.begin_public_ready(7,29,13));
        let dispatch=|request| {
            let (fresh,ops)=public_fixture();
            let sets=ops.into_iter().map(|op|match op{TexOp::Set(t)=>t,_=>panic!("set only")}).collect();
            let wire=ToGame::PublicShotFrame{connection:29,chain:13,request,pixels_per_point:1.0,
                cursor:0,set:sets,free:vec![],meshes:fresh.meshes.clone()}.encode();
            let Ok(ToGame::PublicShotFrame{connection,chain,request,pixels_per_point,set,free,meshes,..})
                = ToGame::decode(&wire) else {panic!("actual strict synthetic frame")};
            shared.queue_public_frame(connection,chain,request,pixels_per_point,set,free,meshes);
        };
        dispatch(1);
        let shot=shared.take_public_shot(7,13,scope.size).expect("one exact public frame");
        assert!(!Arc::ptr_eq(&shot.frame,&ordinary));
        assert!(matches!(&shot.tex_ops[..],[TexOp::Set(t)] if t.id==0 && t.rgba==[255;4]));
        assert!(Arc::ptr_eq(&shared.current_frame().unwrap(),&ordinary));
        assert_eq!(shared.tex.lock().unwrap().shadow[&0].rgba,[11,22,33,255]);
        shared.public_config(&extension(1));
        assert!(!shared.public_shot_current(shot.ticket));
        shared.finish_public_shot(shot.ticket,Ok((128,200,vec![0;76800])));
        assert!(rx.try_recv().is_err(),"a cancelled readback cannot leak bytes or success");
        dispatch(2);
        let next=shared.take_public_shot(7,13,scope.size).expect("new ticket remains possible");
        shared.set_open_local(true); // private overlay retires this public grant
        assert!(!shared.public_shot_current(next.ticket));
        shared.finish_public_shot(next.ticket,Err(()));
        assert!(rx.try_recv().is_err());
        assert!(Arc::ptr_eq(&shared.current_frame().unwrap(),&ordinary));
        assert_eq!(shared.tex.lock().unwrap().shadow[&0].rgba,[11,22,33,255]);
        assert_eq!(shared.tex.lock().unwrap().ops.len(),1,"ordinary queued ops untouched");
    }

    #[test]
    fn w50_public_shot_epoch_revoke_timeout_and_marker_bound_never_replay(){
        let now=Instant::now();
        let scope=public_scope(1);
        let mut lane=PublicShotLane::default();
        confirm_public(&mut lane,scope,now);
        assert!(public_request(&mut lane,7,29,13,1,now));
        let shot=lane.take(7,13,scope.size,now).unwrap();
        // A new actual image epoch must not carry an old confirmed grant or ticket.
        let next=public_scope(2);
        lane.expire(2,now);
        assert!(lane.finish(shot.ticket,Err(()),now).is_none());
        lane.observe(next,now);
        assert!(!lane.ready_due(now));
        assert!(lane.confirm(7,29,13,now));
        lane.ready_queued=Some(next);
        assert!(lane.begin_ready(7,29,13,true,now));
        assert!(!public_request(&mut lane,7,29,13,1,now),"same chain high water survived");
        assert!(public_request(&mut lane,7,29,13,2,now));
        let shot=lane.take(7,13,next.size,now).unwrap();
        assert!(matches!(lane.finish(shot.ticket,Err(()),now),Some(FromGame::PublicShotEnd{ok:false,..})));
        lane.cancel(7,29,13,2);
        assert!(public_request(&mut lane,7,29,13,3,now));
        let third=lane.take(7,13,next.size,now).unwrap();
        assert!(lane.finish(third.ticket,Err(()),now).is_none(),"still one writer marker even after cancel");
        assert!(lane.begin_reply(7,29,13,2,now).is_none(),"drain retired marker without bytes");
        assert!(public_request(&mut lane,7,29,13,4,now));
        lane.expire(2,now+PUBLIC_READY_TTL);
        assert!(lane.take(7,13,next.size,now+PUBLIC_READY_TTL).is_none());
        assert!(!lane.ready_due(now+PUBLIC_READY_TTL));
        confirm_public(&mut lane,next,now+PUBLIC_READY_TTL);
        assert!(!public_request(&mut lane,7,29,13,4,now+PUBLIC_READY_TTL));
        assert!(public_request(&mut lane,7,29,13,5,now+PUBLIC_READY_TTL));
        let deadline=now+PUBLIC_READY_TTL+PUBLIC_REQUEST_TTL;
        // Heartbeats can renew capability/present evidence, never request TTL.
        for i in 1..=5 {
            let at=now+PUBLIC_READY_TTL+Duration::from_secs(i);
            lane.observe(next,at);
            assert!(lane.confirm(7,29,13,at));
            lane.ready_queued=Some(next);
            assert!(lane.begin_ready(7,29,13,true,at));
        }
        assert!(lane.take(7,13,next.size,deadline).is_none());
        assert!(!public_request(&mut lane,7,29,13,5,deadline));
        assert!(public_request(&mut lane,7,29,13,6,deadline));
    }

    #[test]
    fn w50_public_shot_ordered_writer_revalidates_every_chunk_and_end(){
        let now=Instant::now();
        let scope=public_scope(1);
        let mut lane=PublicShotLane::default();
        confirm_public(&mut lane,scope,now);
        assert!(public_request(&mut lane,7,29,13,1,now));
        let shot=lane.take(7,13,scope.size,now).unwrap();
        let rgb=vec![42;76800];
        assert!(matches!(lane.finish(shot.ticket,Ok((128,200,rgb.clone())),now),
            Some(FromGame::PublicShotStart{connection:29,chain:13,request:1,width:128,height:200})));
        assert!(lane.begin_reply(29,29,13,1,now).is_none(),"wrong local writer cannot steal");
        let (ticket,result)=lane.begin_reply(7,29,13,1,now).unwrap();
        let mut packets=Vec::new();
        assert_eq!(emit_public_reply(ticket,result,|msg|{
            assert!(msg.encode().len()+4<64*1024);
            packets.push(msg);Some(true)
        }),Some(true));
        assert_eq!(packets.len(),4);
        assert!(matches!(&packets[0],FromGame::PublicShotStart{connection:29,chain:13,request:1,..}));
        let mut rebuilt=Vec::new();
        for msg in &packets[1..3] {
            let FromGame::PublicShotChunk{connection,chain,request,offset,bytes}=msg else {panic!("expected chunk")};
            assert_eq!((*connection,*chain,*request),(29,13,1));
            assert_eq!(*offset as usize,rebuilt.len());
            rebuilt.extend_from_slice(bytes);
        }
        assert_eq!(rebuilt,rgb);
        assert!(matches!(&packets[3],FromGame::PublicShotEnd{connection:29,chain:13,request:1,ok:true}));
        assert!(lane.begin_reply(7,29,13,1,now).is_none());
        let mut emitted=Vec::new();
        assert_eq!(emit_public_reply(ticket,Ok((128,200,rgb)),|msg|{
            if emitted.len()==1 {return None;} // real revocation before any chunk
            emitted.push(msg);Some(true)
        }),None);
        assert_eq!(emitted.len(),1);
        assert!(matches!(&emitted[0],FromGame::PublicShotStart{..}));
        lane.cancel(7,29,13,1);
        assert!(!public_request(&mut lane,7,29,13,2,now),"retired in-flight writer remains the only RGB owner until drained");
        lane.finish_writer(ticket);
        assert!(public_request(&mut lane,7,29,13,3,now));
        let invalid=lane.take(7,13,scope.size,now).unwrap();
        // A malformed/incorrect actual readback has a scoped failure only,
        // no old untagged screenshot and no Start or pixel chunk.
        assert!(matches!(lane.finish(invalid.ticket,Ok((127,200,vec![0;76800])),now),
            Some(FromGame::PublicShotEnd{connection:29,chain:13,request:3,ok:false})));
        let (ticket,result)=lane.begin_reply(7,29,13,3,now).unwrap();
        let mut count=0;
        assert_eq!(emit_public_reply(ticket,result,|p|{
            count+=1;assert!(matches!(p,FromGame::PublicShotEnd{ok:false,..}));Some(true)
        }),Some(true));
        assert_eq!(count,1);
    }

    #[test]
    fn uiw35_tearing_needs_a_fresh_owned_surface_and_later_real_send() {
        let now=Instant::now();
        let t=Ticket{connection_generation:7,launch_generation:2,output_generation:3,chain_generation:4,request_id:11};
        let mut l=TearingLane::default();
        let too_early=Ticket{request_id:10,..t};
        assert_eq!(l.request(too_early,1,1,4,now),Some(Ack::Rejected));
        assert!(l.submit(1,4,10,true,now,|_|panic!("no grant")).is_none());
        assert_eq!(l.request(too_early,1,1,4,now),None);
        assert_eq!(l.request(t,1,1,4,now),Some(Ack::Armed));
        assert_eq!(l.request(t,1,1,4,now),None); // heartbeat is not a receipt
        assert!(l.submit(1,4,10,true,now,|_|panic!("same submission")).is_none());
        assert_eq!(l.submit(1,4,11,true,now,|allow|allow),
            Some((t,Reply::TearingHintSent{submit_sequence:11,allow:true})));
        assert!(l.submit(1,4,12,true,now,|_|panic!("duplicate change")).is_none());
        let off=Ticket{request_id:13,..t};
        let forged=Ticket{output_generation:999,request_id:12,..off};
        assert_eq!(l.request(forged,0,1,4,now),Some(Ack::Rejected));
        assert_eq!(l.request(t,0,1,4,now),None);
        assert_eq!(l.request(off,0,1,4,now),Some(Ack::Armed));
        assert!(l.submit(1,4,12,true,now,|_|panic!("duplicate sequence")).is_none());
        assert_eq!(l.submit(1,4,13,true,now,|allow|!allow),
            Some((off,Reply::TearingHintSent{submit_sequence:13,allow:false})));
        assert!(l.owned.is_none());
        let retry=Ticket{request_id:14,..t};
        assert_eq!(l.request(retry,1,1,4,now),Some(Ack::Armed));
        assert_eq!(l.submit(1,4,14,true,now,|_|false),
            Some((retry,Reply::Admission(Lane::WaylandTearing,Ack::Rejected))));
        assert!(l.owned.is_none());
    }

    #[test]
    fn uiw35_tearing_withdraw_before_send_never_mutates_an_unowned_hint() {
        let at=Instant::now();let mut l=TearingLane::default();
        let t=Ticket{connection_generation:7,launch_generation:2,output_generation:3,chain_generation:4,request_id:1};
        assert!(l.submit(1,4,1,true,at,|_|panic!("no ticket")).is_none());
        assert_eq!(l.request(t,1,1,4,at),Some(Ack::Armed));
        assert_eq!(l.request(Ticket{request_id:2,..t},0,1,4,at),Some(Ack::Rejected));
        assert!(l.submit(1,4,2,true,at,|_|panic!("no owned hint to undo")).is_none());
        assert!(l.command.is_none() && l.owned.is_none());
        let again=Ticket{request_id:3,..t};
        assert_eq!(l.request(again,1,1,4,at),Some(Ack::Armed));
        assert_eq!(l.request(Ticket{request_id:4,..t},0,1,0,at),Some(Ack::Rejected));
        assert!(l.submit(1,4,3,true,at,|_|panic!("withdrawn while chain unavailable")).is_none());
    }
    #[test]
    fn uiw35_tearing_reconnect_preserves_only_exact_restore_debt() {
        let s=Shared::new(); let now=Instant::now();
        let t=Ticket{connection_generation:7,launch_generation:2,output_generation:3,chain_generation:4,request_id:21};
        {
            let mut c=s.control.lock().unwrap();
            c.host=7;c.local=1;c.chain=4;
            assert!(c.tearing.submit(1,4,1,true,now,|_|panic!("no write")).is_none());
            assert_eq!(c.tearing.request(t,1,1,4,now),Some(Ack::Armed));
            assert!(c.tearing.submit(1,4,2,true,now,|x|x).is_some());
        }
        s.retire_control();
        {let c=s.control.lock().unwrap();assert!(c.tearing.command.is_none());assert_eq!(c.tearing.owned,Some((1,t)));}
        s.wayland_tearing_submit(2,4,3,true,|_|panic!("new connection cannot inherit"));
        s.retire_wayland_tearing(1,5,||panic!("other chain cannot restore"));
        s.retire_wayland_tearing(1,4,||false);
        assert!(s.control.lock().unwrap().tearing.owned.is_some());
        s.retire_wayland_tearing(1,4,||true);
        assert!(s.control.lock().unwrap().tearing.owned.is_none());
        s.retire_wayland_tearing(1,4,||panic!("repeat cannot restore"));
    }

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
    fn w52_expired_frame_pacing_heartbeat_cannot_push_back_control_deadline() {
        let now = Instant::now();
        let mut seen = now;
        let expired = now + Duration::from_secs(2) + Duration::from_nanos(1);
        assert!(!renew_frame_pacing_heartbeat(&mut seen, expired, || panic!("stale heartbeat must not consult native")));
        assert_eq!(seen, now);
        let on_boundary = now + Duration::from_secs(2);
        assert!(!renew_frame_pacing_heartbeat(&mut seen, on_boundary, || false));
        assert_eq!(seen, now); // Source or clock already retired the native permit.
        assert!(renew_frame_pacing_heartbeat(&mut seen, on_boundary, || true));
        assert_eq!(seen, on_boundary);
        assert!(!renew_frame_pacing_heartbeat(&mut seen, now, || panic!("backward clock cannot renew")));
        assert_eq!(seen, on_boundary);
    }

    #[test]
    fn uiw38_queued_shaded_receipt_cannot_outlive_window_ticket_or_driver_permit() {
        let h = Shared::new();
        let now = Instant::now();
        let t = Ticket { connection_generation: 33, launch_generation: 12, output_generation: 5,
            chain_generation: 7, request_id: 2 };
        h.connection_generation.store(9, Ordering::Release);
        h.present_connected.store(true, Ordering::Release);
        h.present_window.lock().unwrap().observe((9, 7), now, false);
        {
            let mut s = h.control.lock().unwrap();
            (s.local, s.host, s.chain, s.half) = (9, 33, 7, true);
            s.slots[0] = Some(Installed { wire: t, target: 1, seen: now });
        }
        assert!(h.current_half_recording(half_permit(t, 9)));
        assert!(!h.current_half_recording(half_permit(Ticket { output_generation: 99, ..t }, 9)));
        assert!(h.half_receipt_current(t, 9, |p| p == half_permit(t, 9)));
        assert!(!h.half_receipt_current(t, 9, |_| false)); // driver disabled after enqueue
        assert!(!h.half_receipt_current(Ticket { request_id: 1, ..t }, 9, |_| true));
        assert!(!h.half_receipt_current(t, 8, |_| true));
        assert!(!half_lease_current(&h.control.lock().unwrap(), t, 9, now + Duration::from_secs(3)));
        // Refresh of the same ticket must not rescue a lease that already expired.
        let expired = now - Duration::from_secs(3);
        h.control.lock().unwrap().slots[0].as_mut().unwrap().seen = expired;
        h.request_control(t, Lane::HalfRate, 1);
        assert_eq!(h.control.lock().unwrap().slots[0].unwrap().seen, expired);
        assert!(!h.current_half_recording(half_permit(t, 9)));
        h.control.lock().unwrap().slots[0].as_mut().unwrap().seen = now;
        h.present_window.lock().unwrap().observe((9, 11), Instant::now(), false);
        assert!(!h.half_receipt_current(t, 9, |_| true)); // control poll still caches 7
        h.control.lock().unwrap().slots[0] = None;
        assert!(!h.half_receipt_current(t, 9, |_| true));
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
